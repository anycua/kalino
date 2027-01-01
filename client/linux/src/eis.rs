//! Input on the socket granted by RemoteDesktop.ConnectToEIS. The reader handles pings, device
//! changes and keyboard state even between actions. The Wayland action lock serializes sends.
mod keyboard;

use crate::portal::Stream;
use keyboard::{Keyboard, Modifiers};
use reis::{
    ei::{self, button::ButtonState, keyboard::KeyState},
    event::{Connection, Device, DeviceCapability as Cap, EiEvent, EiEventConverter, Region},
    handshake::ei_handshake_blocking,
    Interface, PendingRequestResult,
};
use rustix::{
    event::{poll, PollFd, PollFlags},
    time::{clock_gettime, ClockId},
};
use std::{
    collections::HashMap,
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use xkeysym::key;

const START: Duration = Duration::from_secs(3);
const SYNC: Duration = Duration::from_secs(1);

fn error(e: impl std::fmt::Display) -> String {
    format!("EIS: {e}")
}

#[derive(Default)]
struct Devices {
    active: Vec<Device>,
    keyboard: Option<Keyboard>,
    modifiers: HashMap<Device, Modifiers>,
    pending: Option<(ei::Callback, mpsc::Sender<()>)>,
    changed_locks: bool,
    closed: bool,
}

impl Devices {
    fn get<T: ei::Interface>(&self) -> Option<(&Device, T)> {
        self.active.iter().find_map(|d| Some((d, d.interface()?)))
    }

    // A seat may have several absolute devices, or one device with several regions.
    // Never choose by enumeration order or substitute another monitor for a missing mapping ID.
    fn pointer(&self, stream: &Stream) -> Option<(&Device, &Region)> {
        let mut found = None;
        for device in self.active.iter().filter(|d| d.has_capability(Cap::PointerAbsolute)) {
            for region in device.regions() {
                if matches_stream(stream, region) && found.replace((device, region)).is_some() {
                    return None;
                }
            }
        }
        found
    }

    fn ready(&self, stream: &Stream) -> bool {
        self.pointer(stream).is_some()
            && self.get::<ei::Button>().is_some()
            && self.get::<ei::Scroll>().is_some()
            && self.get::<ei::Keyboard>().is_some()
    }

    fn modifiers(&self) -> Modifiers {
        // A keyboard can report its initial state before it is resumed.
        self.get::<ei::Keyboard>().and_then(|(device, _)| self.modifiers.get(device).copied()).unwrap_or_default()
    }
}

fn matches_stream(stream: &Stream, r: &Region) -> bool {
    if r.width == 0 || r.height == 0 {
        return false;
    }
    if let Some(id) = &stream.mapping_id {
        return r.mapping_id.as_ref() == Some(id);
    }
    let Some((x, y)) = stream.position else { return false };
    let (w, h) = stream.size;
    [x, y, w, h].map(i64::from) == [r.x, r.y, r.width, r.height].map(i64::from)
}

// Convert from a fraction of the captured frame to an absolute logical coordinate.
// Rounding to a protocol float must not land on the next monitor.
fn coordinate(value: f64, origin: u32, length: u32) -> Result<f32, String> {
    if !(0.0..1.0).contains(&value) {
        return Err(error("point outside the shared screen"));
    }
    let start = f64::from(origin);
    let end = start + f64::from(length);
    let mut point = (start + value * f64::from(length)) as f32;
    if f64::from(point) >= end {
        point = point.next_down();
    } else if f64::from(point) < start {
        point = point.next_up();
    }
    (start..end).contains(&f64::from(point)).then_some(point).ok_or_else(|| error("unrepresentable point"))
}

pub struct Eis {
    socket: UnixStream,
    connection: Connection,
    devices: Arc<Mutex<Devices>>,
    stream: Stream,
    revoked: Arc<AtomicBool>,
}

impl Drop for Eis {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

impl Eis {
    pub fn connect(fd: OwnedFd, stream: &Stream, revoked: Arc<AtomicBool>) -> Result<Self, String> {
        let socket = UnixStream::from(fd);
        let reader = socket.try_clone().map_err(error)?;
        let abort = socket.try_clone().map_err(error)?;
        let devices = Arc::new(Mutex::new(Devices::default()));
        let state = devices.clone();
        let monitor = stream.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("kalino-eis".into())
            .spawn(move || {
                let result = listen(reader, &monitor, &state, &tx);
                let _ = abort.shutdown(Shutdown::Both);
                let mut d = state.lock().unwrap();
                d.closed = true;
                d.pending = None;
                if let Err(why) = result {
                    let _ = tx.send(Err(why));
                }
            })
            .map_err(error)?;
        let connection = rx.recv_timeout(START).map_err(|_| {
            let _ = socket.shutdown(Shutdown::Both);
            error("timed out waiting for input devices")
        })??;
        let eis = Self { socket, connection, devices, stream: stream.clone(), revoked };
        // Include all the initial devices and modifiers, even if the first region looked sufficient.
        eis.sync()?;
        Ok(eis)
    }

    pub fn closed(&self) -> bool {
        self.devices.lock().unwrap().closed
    }

    fn devices(&self) -> Result<std::sync::MutexGuard<'_, Devices>, String> {
        let d = self.devices.lock().unwrap();
        if d.closed || self.revoked.load(SeqCst) {
            Err(error("input disconnected"))
        } else {
            Ok(d)
        }
    }

    fn flush(&self, devices: &mut Devices) -> Result<(), String> {
        self.connection.flush().map_err(|e| {
            devices.closed = true;
            let _ = self.socket.shutdown(Shutdown::Both);
            error(e)
        })
    }

    fn sync(&self) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        {
            let mut d = self.devices()?;
            d.pending = Some((self.connection.connection().sync(1), tx));
            self.flush(&mut d)?;
        }
        if rx.recv_timeout(SYNC).is_err() {
            self.devices.lock().unwrap().closed = true;
            let _ = self.socket.shutdown(Shutdown::Both);
            return Err(error("no synchronization reply"));
        }
        self.devices()?.changed_locks = false;
        Ok(())
    }

    fn frame(&self, d: &mut Devices, device: Device) -> Result<(), String> {
        let now = clock_gettime(ClockId::Monotonic);
        let micros = now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000;
        device.device().frame(self.connection.serial(), micros);
        self.flush(d)
    }

    pub fn motion(&self, x: f64, y: f64) -> Result<(), String> {
        let mut d = self.devices()?;
        let (device, r) = d.pointer(&self.stream).ok_or_else(|| error("missing or ambiguous screen region"))?;
        let pointer = device.interface::<ei::PointerAbsolute>().ok_or_else(|| error("pointer removed"))?;
        pointer.motion_absolute(coordinate(x, r.x, r.width)?, coordinate(y, r.y, r.height)?);
        let device = device.clone();
        self.frame(&mut d, device)
    }

    pub fn button(&self, code: i32, down: bool) -> Result<(), String> {
        let mut d = self.devices()?;
        let (device, button) = d.get::<ei::Button>().ok_or_else(|| error("buttons removed"))?;
        button.button(code as u32, if down { ButtonState::Press } else { ButtonState::Released });
        let device = device.clone();
        self.frame(&mut d, device)
    }

    pub fn scroll(&self, axis: u32, steps: i32) -> Result<(), String> {
        let delta = steps.checked_mul(120).ok_or_else(|| error("scroll too large"))?;
        let mut d = self.devices()?;
        let (device, wheel) = d.get::<ei::Scroll>().ok_or_else(|| error("wheel removed"))?;
        match axis {
            0 => wheel.scroll_discrete(0, delta),
            1 => wheel.scroll_discrete(delta, 0),
            _ => return Err(error("unknown scroll axis")),
        }
        let device = device.clone();
        self.frame(&mut d, device)
    }

    pub fn preflight(&self, text: &str) -> Result<(), String> {
        self.sync()?;
        let d = self.devices()?;
        d.keyboard.as_ref().ok_or_else(|| error("keyboard removed"))?.preflight(d.modifiers(), text)
    }

    pub fn check_paste(&self, combo: &[u32]) -> Result<(), String> {
        self.sync()?;
        let d = self.devices()?;
        d.keyboard.as_ref().ok_or_else(|| error("keyboard removed"))?.check_paste(d.modifiers(), combo)
    }

    pub fn key(&self, sym: u32, down: bool) -> Result<(), String> {
        let mut d = self.devices()?;
        // A modifier report can lag behind our Shift release. Let the compositor process
        // earlier events before deciding a key is being held by somebody else.
        if down && (d.changed_locks || d.keyboard.as_ref().is_some_and(|kb| kb.conflict(d.modifiers()))) {
            drop(d);
            self.sync()?;
            d = self.devices()?;
        }
        let modifiers = d.modifiers();
        let (device, keyboard) = d.get::<ei::Keyboard>().ok_or_else(|| error("keyboard removed"))?;
        let device = device.clone();
        let keys = d.keyboard.as_mut().ok_or_else(|| error("missing keymap"))?.key(modifiers, sym, down)?;
        if keys.is_empty() {
            return Ok(());
        }
        for (code, press) in keys {
            keyboard.key(code, if press { KeyState::Press } else { KeyState::Released });
        }
        d.changed_locks |= matches!(sym, key::Caps_Lock | key::Num_Lock | key::Scroll_Lock);
        self.frame(&mut d, device)
    }
}

// Keep callbacks in order with modifier changes. The high-level blocking iterator hides callbacks.
fn listen(
    socket: UnixStream,
    stream: &Stream,
    devices: &Mutex<Devices>,
    ready: &mpsc::Sender<Result<Connection, String>>,
) -> Result<(), String> {
    let ctx = ei::Context::new(socket).map_err(error)?;
    let handshake = ei_handshake_blocking(&ctx, "Kalino", ei::handshake::ContextType::Sender).map_err(error)?;
    if !handshake.negotiated_interfaces.contains_key("ei_callback") {
        return Err(error("no synchronization support"));
    }
    let mut events = EiEventConverter::new(&ctx, handshake);
    let c = events.connection().clone();
    let mut started = false;
    let mut bound = false;
    loop {
        while let Some(raw) = ctx.pending_event() {
            let PendingRequestResult::Request(event) = raw else { return Err(error("invalid event")) };
            if let ei::Event::Callback(cb, ei::callback::Event::Done { callback_data: 0 }) = event {
                let mut d = devices.lock().unwrap();
                let Some((expected, done)) = d.pending.take() else { return Err(error("unexpected reply")) };
                if cb != expected {
                    return Err(error("wrong synchronization reply"));
                }
                // Done destroys this one-shot object. reis 0.7 keeps client IDs until removed.
                if let Some(backend) = cb.as_object().backend() {
                    backend.remove_id(cb.as_object().id());
                }
                let _ = done.send(());
                continue;
            }
            events.handle_event(event).map_err(error)?;
            while let Some(event) = events.next_event() {
                match event {
                    EiEvent::SeatAdded(e) => {
                        if bound {
                            return Err(error("multiple input seats"));
                        }
                        bound = true;
                        e.seat.bind_capabilities(Cap::PointerAbsolute | Cap::Keyboard | Cap::Scroll | Cap::Button);
                        c.flush().map_err(error)?;
                    }
                    EiEvent::DeviceResumed(e) => {
                        let mut d = devices.lock().unwrap();
                        if e.device.has_capability(Cap::Keyboard) {
                            if d.keyboard.is_some() {
                                return Err(error("multiple keyboards"));
                            }
                            d.keyboard = Some(Keyboard::new(e.device.keymap())?);
                        }
                        e.device.device().start_emulating(c.serial(), d.active.len() as u32 + 1);
                        c.flush().map_err(error)?;
                        d.active.push(e.device);
                        if d.ready(stream) {
                            if !started {
                                ready.send(Ok(c.clone())).map_err(error)?;
                                started = true;
                            }
                        } else if started {
                            return Err(error("screen mapping changed"));
                        }
                    }
                    EiEvent::KeyboardModifiers(e) => {
                        let state =
                            Modifiers { group: e.group, depressed: e.depressed, latched: e.latched, locked: e.locked };
                        devices.lock().unwrap().modifiers.insert(e.device, state);
                    }
                    EiEvent::DevicePaused(_)
                    | EiEvent::DeviceRemoved(_)
                    | EiEvent::SeatRemoved(_)
                    | EiEvent::Disconnected(_) => return Err(error("input device unavailable")),
                    _ => (),
                }
            }
        }
        match poll(&mut [PollFd::new(&ctx, PollFlags::IN)], None) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(error(e)),
            Ok(_) => {
                ctx.read().map_err(error)?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
