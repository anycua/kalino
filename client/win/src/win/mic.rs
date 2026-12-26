//! The default microphone through WASAPI in shared mode, Windows converting it to 16 kHz mono 16-bit samples,
//! attaching real WASAPI QPC timestamps so `duplex::TimedAligner` can align microphone capture with loopback render.

use crate::duplex::{Whole, RATE};
use crate::wire::{unable, Error};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

const PIECE: usize = 3200;          // 0.1 s (1600 samples * 2 bytes)
const LOOK: Duration = Duration::from_millis(10);
const DEFAULT_POLL: Duration = Duration::from_secs(1);

fn failed<T>(what: &str, e: windows::core::Error) -> Result<T, Error> {
    unable(format!("the microphone: {what}: {e}"))
}

/// Seconds on the Windows QPC performance counter, matching WASAPI `pu64QPCPosition` (100 ns units).
pub(super) fn now() -> f64 {
    let (mut count, mut rate) = (0i64, 1i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut rate);
    }
    count as f64 / rate.max(1) as f64
}

fn reg_sz(subkey: &str, value: &str) -> Option<String> {
    let sub = HSTRING::from(subkey);
    let val = HSTRING::from(value);
    let mut size = 0u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if err.0 != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize + 1) / 2];
    let err = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if err.0 != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

pub(super) fn friendly_name(flow: &str, id: &str) -> String {
    let Some(guid) = id.rsplit('.').next() else {
        return id.to_string();
    };
    let props = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\{flow}\{guid}\Properties");
    let dev = reg_sz(&props, "{a45c254e-df1c-4efd-8020-67d146a850e0},2");
    let iface = reg_sz(&props, "{b3f8fa53-0004-438e-9003-51a46e139bfc},6");
    match (dev, iface) {
        (Some(d), Some(i)) if !d.is_empty() && !i.is_empty() => format!("{d} ({i})"),
        (Some(d), _) if !d.is_empty() => d,
        _ => id.to_string(),
    }
}

pub(super) unsafe fn endpoint_id(device: &IMMDevice) -> Result<(Vec<u16>, String), Error> {
    let id = device.GetId().or_else(|e| unable(format!("audio endpoint id unavailable: {e}")))?;
    let wide = id.as_wide().to_vec();
    let text = String::from_utf16_lossy(&wide);
    CoTaskMemFree(Some(id.0 as *const _));
    Ok((wide, text))
}

// Both S_OK and S_FALSE require a matching CoUninitialize. A preexisting STA stays owned by its caller.
pub(super) struct AudioApartment(bool);

impl AudioApartment {
    pub(super) fn enter() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for AudioApartment {
    fn drop(&mut self) {
        if self.0 { unsafe { windows::Win32::System::Com::CoUninitialize() } }
    }
}

/// The microphone programs record from unless they choose another.
fn default() -> Result<IMMDevice, Error> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .or_else(|e| failed("no device list", e))?;
        devices.GetDefaultAudioEndpoint(eCapture, eConsole).or_else(|e| failed("none is set up", e))
    }
}

/// Whether there is one: many a desktop computer has none.
pub fn there() -> bool {
    let _com = AudioApartment::enter();
    default().is_ok()
}

/// The samples in about 0.1 s pieces until `take` answers false.
pub fn stream(take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
    stream_timed(&mut |_, piece| take(piece))
}

/// The samples in 0.1 s pieces with their real QPC start timestamp (seconds of sample 0), filling gaps via QPC.
pub fn stream_timed(take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
    unsafe {
        let _com = AudioApartment::enter();
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .or_else(|e| failed("no device list", e))?;
        let device = devices
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .or_else(|e| failed("none is set up", e))?;
        let (id_wide, id_str) = endpoint_id(&device)?;
        if let Ok(mm_dev) = devices.GetDefaultAudioEndpoint(eCapture, eMultimedia) {
            if let Ok((_, mm_id)) = endpoint_id(&mm_dev) {
                if mm_id != id_str {
                    eprintln!(
                        "[skyvox-audio] capture endpoint mismatch: eConsole={} vs eMultimedia={}; using eConsole",
                        friendly_name("Capture", &id_str),
                        friendly_name("Capture", &mm_id)
                    );
                }
            }
        }
        let label = friendly_name("Capture", &id_str);
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).or_else(|e| failed("cannot open it", e))?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: (RATE * 2) as u32,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                10_000_000,
                0,
                &format,
                None,
            )
            .or_else(|e| failed("16 kHz is refused", e))?;
        let capture: IAudioCaptureClient = client.GetService().or_else(|e| failed("no capture", e))?;
        client.Start().or_else(|e| failed("cannot start", e))?;
        eprintln!("[skyvox-audio] mic capture bound: {label} ({id_str})");

        let mut whole = Whole::default();
        let mut held: Vec<u8> = Vec::with_capacity(PIECE * 4);
        let mut tail_qpc: Option<f64> = None;
        let mut warned_ts_err = false;
        let mut looked = Instant::now();
        loop {
            std::thread::sleep(LOOK);
            loop {
                let n = capture.GetNextPacketSize().or_else(|e| {
                    eprintln!("[skyvox-audio] mic capture lost ({label}): {e}");
                    failed("lost", e)
                })?;
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags, mut qpc_100ns) = (0u32, 0u32, 0u64);
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc_100ns))
                    .or_else(|e| {
                        eprintln!("[skyvox-audio] mic GetBuffer failed ({label}): {e}");
                        failed("lost", e)
                    })?;
                let bytes = frames as usize * 2;
                let dur = frames as f64 / RATE as f64;
                let ts_err = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0) || qpc_100ns == 0;
                let at = if ts_err {
                    if !warned_ts_err {
                        warned_ts_err = true;
                        eprintln!("[skyvox-audio] mic QPC timestamp error flag set ({label}); falling back to QueryPerformanceCounter");
                    }
                    (now() - dur).max(0.0)
                } else {
                    qpc_100ns as f64 / 1e7
                };
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    whole.append_silent(at, bytes, &mut held);
                } else {
                    let pcm = std::slice::from_raw_parts(data, bytes);
                    whole.append_timed(at, pcm, &mut held);
                }
                tail_qpc = Some(at + dur);
                let _ = capture.ReleaseBuffer(frames);
            }
            while held.len() >= PIECE {
                let chunk_at = tail_qpc.map(|tail| tail - (held.len() / 2) as f64 / RATE as f64);
                if !take(chunk_at, &held[..PIECE]) {
                    let _ = client.Stop();
                    return Ok(());
                }
                held.drain(..PIECE);
            }
            if looked.elapsed() >= DEFAULT_POLL {
                looked = Instant::now();
                let changed = devices
                    .GetDefaultAudioEndpoint(eCapture, eConsole)
                    .ok()
                    .and_then(|d| endpoint_id(&d).ok())
                    .map_or(true, |(other, _)| other != id_wide);
                if changed {
                    eprintln!("[skyvox-audio] default mic changed from {label}; ending capture stream");
                    let _ = client.Stop();
                    return Ok(());
                }
            }
        }
    }
}
