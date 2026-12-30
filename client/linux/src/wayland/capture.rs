//! One authorized PipeWire stream. The appsink drops old frames while the model is thinking.
//! A still desktop may send nothing at all until it changes, so keep the last good picture.
use super::layout::Picture;
use kalino_agent_core::frame::Frame;
use libloading::Library;
use std::{
    ffi::{c_char, c_void, CStr, CString},
    os::fd::{AsRawFd, OwnedFd},
    ptr,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

type Handle = *mut c_void;
const GST_STATE_NULL: i32 = 1;
const GST_STATE_PLAYING: i32 = 4;
const GST_MESSAGE_EOS: u32 = 1;
const GST_MESSAGE_ERROR: u32 = 1 << 1;
const FIRST_FRAME: Duration = Duration::from_secs(8);

#[repr(C)]
struct GError {
    domain: u32,
    code: i32,
    message: *const c_char,
}

// Public prefix of GStreamer's GstVideoMeta, through the strides (gst/video/gstvideometa.h).
// The negotiated BGRA image has one plane, but the arrays in the ABI always have four slots.
#[repr(C)]
struct VideoMeta {
    meta_flags: u32,
    meta_info: Handle,
    buffer: Handle,
    flags: u32,
    format: i32,
    id: i32,
    width: u32,
    height: u32,
    planes: u32,
    offset: [usize; 4],
    stride: [i32; 4],
}

// Load only for Wayland. Both libraries depend on libgstreamer and GLib. Keep their handles alive
// for the process, including after shutdown of our pipeline, as WebKit can use GStreamer too.
macro_rules! gst_api {
    ($($name:ident ($($arg:ty),*) $(-> $result:ty)?;)*) => {
        struct Gst {
            _libs: [Library; 2],
            $($name: unsafe extern "C" fn($($arg),*) $(-> $result)?,)*
        }
        impl Gst {
            unsafe fn load() -> Result<Self, String> {
                let app = Library::new("libgstapp-1.0.so.0").map_err(|e| e.to_string())?;
                let video = Library::new("libgstvideo-1.0.so.0").map_err(|e| e.to_string())?;
                Ok(Self {
                    $($name: *app.get(stringify!($name)).or_else(|_| video.get(stringify!($name)))
                        .map_err(|e| e.to_string())?,)*
                    _libs: [app, video],
                })
            }
        }
    };
}

gst_api! {
    gst_init_check(*mut i32, *mut *mut *mut c_char, *mut *mut GError) -> i32;
    gst_element_factory_find(*const c_char) -> Handle;
    gst_parse_launch(*const c_char, *mut *mut GError) -> Handle;
    gst_bin_get_by_name(Handle, *const c_char) -> Handle;
    gst_element_set_state(Handle, i32) -> i32;
    gst_element_get_bus(Handle) -> Handle;
    gst_bus_pop_filtered(Handle, u32) -> Handle;
    gst_message_get_structure(Handle) -> Handle;
    gst_message_parse_error(Handle, *mut *mut GError, *mut *mut c_char);
    gst_message_unref(Handle);
    gst_app_sink_try_pull_sample(Handle, u64) -> Handle;
    gst_app_sink_is_eos(Handle) -> i32;
    gst_sample_get_caps(Handle) -> Handle;
    gst_caps_get_structure(Handle, u32) -> Handle;
    gst_structure_get_int(Handle, *const c_char, *mut i32) -> i32;
    gst_sample_get_buffer(Handle) -> Handle;
    gst_buffer_get_video_meta(Handle) -> *const VideoMeta;
    gst_buffer_get_size(Handle) -> usize;
    gst_buffer_extract(Handle, usize, *mut u8, usize) -> usize;
    gst_sample_unref(Handle);
    gst_object_unref(Handle);
    g_error_free(*mut GError);
}

impl Gst {
    fn get() -> Result<&'static Self, String> {
        static API: OnceLock<Result<Gst, String>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let api =
                Self::load().map_err(|e| format!("Wayland capture needs GStreamer 1.0 and its base plugins ({e})"))?;
            let mut error = ptr::null_mut();
            if (api.gst_init_check)(ptr::null_mut(), ptr::null_mut(), &mut error) == 0 {
                return Err(api.error(error));
            }
            Ok(api)
        })
        .as_ref()
        .map_err(Clone::clone)
    }

    unsafe fn error(&self, error: *mut GError) -> String {
        if error.is_null() {
            return "GStreamer failed".into();
        }
        let message = CStr::from_ptr((*error).message).to_string_lossy().into_owned();
        (self.g_error_free)(error);
        format!("GStreamer: {message}")
    }

    // The sample owns its caps, buffer and video metadata until gst_sample_unref.
    unsafe fn frame(&self, sample: Handle) -> Result<Frame, String> {
        let caps = (self.gst_sample_get_caps)(sample);
        let buffer = (self.gst_sample_get_buffer)(sample);
        if caps.is_null() || buffer.is_null() {
            return Err("PipeWire returned an empty sample".into());
        }
        let description = (self.gst_caps_get_structure)(caps, 0);
        let (mut w, mut h) = (0, 0);
        if description.is_null()
            || (self.gst_structure_get_int)(description, c"width".as_ptr(), &mut w) == 0
            || (self.gst_structure_get_int)(description, c"height".as_ptr(), &mut h) == 0
            || w <= 0
            || h <= 0
        {
            return Err("PipeWire returned no video dimensions".into());
        }
        let (width, height) = (w as usize, h as usize);
        let (offset, stride) = match (self.gst_buffer_get_video_meta)(buffer).as_ref() {
            Some(m) if m.planes == 1 => (m.offset[0], m.stride[0] as isize),
            Some(_) => return Err("Expected a single BGRA plane".into()),
            None => (0, width as isize * 4),
        };
        plane(width, height, (self.gst_buffer_get_size)(buffer), offset, stride, |at, out| {
            (self.gst_buffer_extract)(buffer, at, out.as_mut_ptr(), out.len()) == out.len()
        })
    }
}

// Copy contiguously where possible. Respect aligned rows and bottom-up buffers otherwise.
fn plane(
    width: usize,
    height: usize,
    size: usize,
    offset: usize,
    stride: isize,
    extract: impl Fn(usize, &mut [u8]) -> bool,
) -> Result<Frame, String> {
    let malformed = || "Invalid PipeWire BGRA buffer geometry".to_string();
    let row = width.checked_mul(4).ok_or_else(malformed)?;
    let last =
        stride.checked_mul(height as isize - 1).and_then(|n| offset.checked_add_signed(n)).ok_or_else(malformed)?;
    if width == 0
        || height == 0
        || stride.unsigned_abs() < row
        || last.max(offset).checked_add(row).is_none_or(|end| end > size)
    {
        return Err(malformed());
    }
    let mut pixels = vec![0; row * height];
    let complete = if stride == row as isize {
        extract(offset, &mut pixels)
    } else {
        pixels
            .chunks_exact_mut(row)
            .enumerate()
            .all(|(y, dest)| extract(offset.wrapping_add_signed(stride * y as isize), dest))
    };
    if !complete {
        return Err("Cannot read the PipeWire video buffer".into());
    }
    Frame::new(width, height, pixels)
}

/// Check for the runtime plugins before asking the user for access to the screen.
pub fn available() -> Result<(), String> {
    let gst = Gst::get()?;
    for name in [c"pipewiresrc", c"videoconvert", c"appsink"] {
        unsafe {
            let factory = (gst.gst_element_factory_find)(name.as_ptr());
            if factory.is_null() {
                let missing = name.to_string_lossy();
                return Err(format!(
                    "GStreamer plugin {missing} missing. Install the PipeWire and base plugins \
                                    (on Debian, gstreamer1.0-pipewire and gstreamer1.0-plugins-base)"
                ));
            }
            (gst.gst_object_unref)(factory);
        }
    }
    Ok(())
}

pub struct Capture {
    gst: &'static Gst,
    pipeline: Handle,
    sink: Handle,
    bus: Handle,
    _remote: Option<OwnedFd>,
    latest: Option<Arc<Picture>>,
    failure: OnceLock<String>,
}

// GstElement, GstAppSink and GstBus are thread-safe. We exclusively own the references obtained at
// creation, and the caller serializes grabs and shutdown with a mutex.
unsafe impl Send for Capture {}

impl Capture {
    #[cfg(test)]
    pub(super) fn synthetic() -> Result<Self, String> {
        Self::start("videotestsrc is-live=true pattern=red ! video/x-raw,width=41,height=23,framerate=1/1", None)
    }

    pub fn open(fd: OwnedFd, node: u32, serial: Option<u64>) -> Result<Self, String> {
        let target = match serial {
            Some(s) => format!("target-object={s}"),
            None => format!("path={node}"),
        };
        let source = format!("pipewiresrc fd={} {target}", fd.as_raw_fd());
        Self::start(&source, Some(fd))
    }

    pub(super) fn start(source: &str, remote: Option<OwnedFd>) -> Result<Self, String> {
        let gst = Gst::get()?;
        // Only numeric values from the portal enter this description.
        let spec = CString::new(format!(
            "{source} ! videoconvert ! video/x-raw,format=BGRA ! appsink name=frames \
             max-buffers=1 drop=true sync=false enable-last-sample=false wait-on-eos=false"
        ))
        .unwrap();
        unsafe {
            let mut error = ptr::null_mut();
            let pipeline = (gst.gst_parse_launch)(spec.as_ptr(), &mut error);
            if !error.is_null() || pipeline.is_null() {
                if !pipeline.is_null() {
                    (gst.gst_object_unref)(pipeline);
                }
                return Err(gst.error(error));
            }
            let mut capture = Self {
                gst,
                pipeline,
                sink: (gst.gst_bin_get_by_name)(pipeline, c"frames".as_ptr()),
                bus: (gst.gst_element_get_bus)(pipeline),
                _remote: remote,
                latest: None,
                failure: OnceLock::new(),
            };
            if capture.sink.is_null() || capture.bus.is_null() {
                return Err("Could not create the GStreamer capture pipeline".into());
            }
            if (gst.gst_element_set_state)(pipeline, GST_STATE_PLAYING) == 0 {
                capture.check()?;
                return Err("Could not start the GStreamer capture pipeline".into());
            }
            let start = Instant::now();
            while capture.latest.is_none() {
                capture.pull(100_000_000)?;
                if start.elapsed() > FIRST_FRAME {
                    return Err("Timed out waiting for a PipeWire video frame".into());
                }
            }
            Ok(capture)
        }
    }

    /// A lost source invalidates the cached frame and input, even if a buffer was still queued.
    pub fn check(&self) -> Result<(), String> {
        if let Some(why) = self.failure.get() {
            return Err(why.clone());
        }
        unsafe {
            let message = (self.gst.gst_bus_pop_filtered)(self.bus, GST_MESSAGE_ERROR | GST_MESSAGE_EOS);
            if message.is_null() && (self.gst.gst_app_sink_is_eos)(self.sink) == 0 {
                return Ok(());
            }
            let mut why = "PipeWire screen sharing ended".to_string();
            if !message.is_null() {
                // Of the two message types above, only an error has a payload.
                if !(self.gst.gst_message_get_structure)(message).is_null() {
                    let mut error = ptr::null_mut();
                    (self.gst.gst_message_parse_error)(message, &mut error, ptr::null_mut());
                    why = self.gst.error(error);
                }
                (self.gst.gst_message_unref)(message);
            }
            Err(self.failure.get_or_init(|| why).clone())
        }
    }

    fn pull(&mut self, timeout_ns: u64) -> Result<(), String> {
        unsafe {
            let sample = (self.gst.gst_app_sink_try_pull_sample)(self.sink, timeout_ns);
            if !sample.is_null() {
                let result = self.gst.frame(sample);
                (self.gst.gst_sample_unref)(sample);
                let dimensions = self.latest.as_ref().map(|f| (f.raw.width, f.raw.height));
                match result {
                    Ok(frame) if dimensions.is_some_and(|size| size != (frame.width, frame.height)) => {
                        let _ = self.failure.set("The shared display size changed. Restart screen sharing.".into());
                    }
                    Ok(frame) => self.latest = Some(Arc::new(Picture::new(frame))),
                    Err(why) => {
                        let _ = self.failure.set(why);
                    }
                }
            }
        }
        self.check()
    }

    pub fn refresh(&mut self) -> Result<(), String> {
        self.pull(0)
    }

    pub fn latest(&self) -> &Arc<Picture> {
        self.latest.as_ref().expect("capture starts with a frame")
    }

    pub fn grab(&mut self) -> Result<Frame, String> {
        self.refresh()?;
        Ok(self.latest().raw.clone())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            (self.gst.gst_element_set_state)(self.pipeline, GST_STATE_NULL);
            for object in [self.sink, self.bus, self.pipeline] {
                if !object.is_null() {
                    (self.gst.gst_object_unref)(object);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_and_bottom_up_bgra() {
        let source = [0, 1, 2, 3, 4, 0, 0, 5, 6, 7, 8];
        let frame = |offset, stride| {
            plane(1, 2, source.len(), offset, stride, |at, out| {
                out.copy_from_slice(&source[at..at + out.len()]);
                true
            })
        };
        assert_eq!(frame(1, 6).unwrap().pixels, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame(7, -6).unwrap().pixels, [5, 6, 7, 8, 1, 2, 3, 4]);
        assert!(frame(1, -6).is_err());
        assert!(frame(2, 6).is_err());
        assert!(frame(usize::MAX, 6).is_err());
        assert!(frame(0, 3).is_err());
    }

    #[test]
    #[ignore = "requires GStreamer and its base plugins, no desktop or portal"]
    fn synthetic_screen() {
        let mut capture = Capture::synthetic().unwrap();
        for _ in 0..2 {
            let f = capture.grab().unwrap();
            assert_eq!((f.width, f.height), (41, 23));
            assert_eq!(&f.pixels[..4], &[0, 0, 255, 255]);
        }
    }

    #[test]
    #[ignore = "requires GStreamer and its base plugins, no desktop or portal"]
    fn a_lost_source_invalidates_the_cached_frame() {
        for stop in ["eos-after=4", "error-after=4"] {
            let mut capture = Capture::start(&format!("videotestsrc is-live=true ! identity {stop}"), None).unwrap();
            let start = Instant::now();
            while capture.check().is_ok() && start.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let why = capture.check().unwrap_err();
            assert_eq!(capture.grab().err(), Some(why));
        }
    }
}
