//! The shared monitors and their corresponding input devices.
mod capture;
mod eis;
mod input;
mod layout;
mod portal;

use capture::Capture;
use eis::Eis;
use kalino_agent_core::{
    frame::Frame,
    wire::{unable, Error},
};
use portal::Portal;
use std::sync::{
    atomic::{AtomicBool, AtomicU64},
    Mutex,
};

pub fn unicode_fallback() -> bool {
    std::env::var("KALINO_WAYLAND_TEXT_FALLBACK").as_deref() == Ok("unicode")
}

/// Motion is relative to the shared image, in [0,1). Keys use XKB symbols,
/// buttons use Linux evdev codes. Positive scrolling goes down or right.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Motion(f64, f64),
    Key(u32, bool),
    Button(i32, bool),
    Scroll(bool, i32),
}

pub struct Wayland {
    portal: Portal,
    state: Mutex<input::State>,
    capture: Mutex<Vec<Capture>>,
    eis: Mutex<Option<Eis>>,
    pub size: (f64, f64, f64),
    pub generation: AtomicU64,
    pub observed: AtomicU64,
    pub panel_focused: AtomicBool,
}

impl Wayland {
    pub fn open() -> Result<Self, String> {
        capture::available()?;
        let (portal, pipes, ei) =
            Portal::open().map_err(|e| format!("Desktop portal (RemoteDesktop + ScreenCast): {e}"))?;
        let capture = pipes
            .into_iter()
            .zip(&portal.streams)
            .map(|(pipe, stream)| Capture::open(pipe, stream.node, stream.serial))
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_sources(portal, capture, ei)
    }

    fn from_sources(portal: Portal, capture: Vec<Capture>, ei: Option<std::os::fd::OwnedFd>) -> Result<Self, String> {
        if capture.is_empty() || capture.len() != portal.streams.len() {
            return Err("missing PipeWire stream".into());
        }
        let stream = &portal.streams[0];
        let eis = ei
            .map(|fd| match &portal.layout {
                Some(_) => Eis::connect_multi(fd, &portal.streams),
                None => Eis::connect(fd, stream),
            })
            .transpose()?;
        let size = match &portal.layout {
            Some(layout) => (layout.width as f64, layout.height as f64, 1.),
            None => {
                let first = &capture[0].latest().raw;
                let (w, h) = stream.size.unwrap_or((first.width as i32, first.height as i32));
                (w as f64, h as f64, first.width as f64 / w as f64)
            }
        };
        let desktop = Self {
            portal,
            state: Mutex::default(),
            capture: Mutex::new(capture),
            eis: Mutex::new(eis),
            size,
            generation: AtomicU64::new(0),
            observed: AtomicU64::new(0),
            panel_focused: AtomicBool::new(false),
        };
        desktop.check().map_err(|e| e.to_string())?;
        Ok(desktop)
    }

    pub fn watch(self: &std::sync::Arc<Self>, agent: &std::sync::Arc<kalino_agent_core::agent::Agent>) {
        portal::shortcut(agent);
        use signal_hook::{
            consts::{SIGHUP, SIGINT, SIGTERM},
            iterator::Signals,
        };
        let mut signals =
            Signals::new([SIGINT, SIGTERM, SIGHUP]).unwrap_or_else(|e| kalino_agent_core::launch::fail(&e.to_string()));
        let ending = self.clone();
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                ending.interrupt();
                std::process::exit(0);
            }
        });
        let desktop = self.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if let Err(e) = desktop.check() {
                desktop.interrupt();
                eprintln!("Wayland: {e}");
                std::process::exit(1);
            }
        });
    }

    pub fn check(&self) -> Result<(), Error> {
        if self.portal.closed() {
            return unable("Wayland desktop sharing ended");
        }
        for source in self.capture.lock().unwrap().iter() {
            source.check().map_err(Error::Unable)?;
        }
        if let Some(eis) = self.eis.lock().unwrap().as_ref() {
            eis.check().map_err(Error::Unable)?;
        }
        Ok(())
    }

    pub fn grab(&self) -> Result<Frame, Error> {
        self.check()?;
        let mut sources = self.capture.lock().unwrap();
        let Some(layout) = &self.portal.layout else {
            return sources[0].grab().map_err(Error::Unable);
        };
        for source in sources.iter_mut() {
            source.refresh().map_err(Error::Unable)?;
        }
        // Resampling a HiDPI screen must not block the session and input checks.
        let frames: Vec<_> = sources.iter().map(Capture::latest).cloned().collect();
        drop(sources);
        let frame = layout.compose(&frames).map_err(Error::Unable)?;
        self.check()?;
        Ok(frame)
    }

    pub fn stream_count(&self) -> usize {
        self.portal.streams.len()
    }

    pub fn monitor_bounds(&self) -> Option<Vec<[usize; 4]>> {
        self.portal.layout.as_ref().map(layout::Layout::bounds)
    }

    /// Only sizes, never application names, titles or image data.
    pub fn report_streams(&self) {
        let sources = self.capture.lock().unwrap();
        for (i, (source, stream)) in sources.iter().zip(&self.portal.streams).enumerate() {
            let frame = &source.latest().raw;
            let (w, h) = stream.size.unwrap_or((frame.width as i32, frame.height as i32));
            println!("  Stream {}: {}x{} source pixels, {w}x{h} logical", i + 1, frame.width, frame.height);
        }
    }

    pub fn input(&self) -> &'static str {
        if self.eis.lock().unwrap().is_some() {
            "eis"
        } else {
            "portal"
        }
    }
}
