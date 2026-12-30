//! A sender on the socket the desktop portal gave us. The reader handles pings and invalidates
//! the session on pause or removal, even while the agent isn't sending anything.
use super::{layout, portal::Stream, Event};
use reis::{
    ei::{self, button::ButtonState, keyboard::KeyState},
    event::{Connection, Device, DeviceCapability as Cap, EiEvent, Keymap, Region},
};
use rustix::time::{clock_gettime, ClockId};
use std::{
    collections::HashMap,
    ffi::{c_char, c_void},
    fs::File,
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use xkeysym::{key, Keysym};

type Layout = HashMap<u32, (u32, bool)>; // keysym -> evdev key and Shift

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Modifiers {
    group: u32,
    depressed: u32,
    latched: u32,
    locked: u32,
}

#[derive(Default)]
struct Keyboard {
    // Per group, the layouts under the supported XKB lock masks. No raw
    // XKB pointers are shared between the EIS reader and the input thread.
    layouts: Vec<HashMap<u32, Layout>>,
    shift: u32,
    control: u32,
    alt: u32,
    super_key: u32,
}

impl Keyboard {
    fn held_mask(&self, held: &Layout) -> u32 {
        let mut mask = 0;
        for (&sym, &(_, shift)) in held {
            if shift {
                mask |= self.shift;
            }
            mask |= match sym {
                key::Shift_L | key::Shift_R => self.shift,
                key::Control_L | key::Control_R => self.control,
                key::Alt_L | key::Alt_R => self.alt,
                key::Super_L | key::Super_R => self.super_key,
                _ => 0,
            };
        }
        mask
    }

    fn layout(&self, state: Modifiers, held: &Layout) -> Result<&Layout, String> {
        let own = self.held_mask(held);
        if state.latched != 0 || state.depressed & !own != 0 {
            return Err("EIS keyboard has an external or latched modifier; release it before typing".into());
        }
        let group = self.layouts.get(state.group as usize).ok_or("unknown EIS keyboard layout")?;
        let layout = group.get(&state.locked).ok_or("unsupported locked EIS modifier")?;
        // An explicit chord asks for physical keys. Turning Ctrl+v into
        // Ctrl+Shift+v under Caps Lock would invoke a different shortcut.
        Ok(if own != 0 { &group[&0] } else { layout })
    }
}

fn exact_region(r: &Region, (x, y): (i32, i32), size: Option<(i32, i32)>) -> bool {
    size.is_some_and(|(w, h)| [x, y, w, h].map(i64::from) == [r.x, r.y, r.width, r.height].map(i64::from))
}

struct Monitors {
    layout: layout::Layout,
    streams: Vec<Stream>,
}

impl Monitors {
    fn matches(s: &Stream, r: &Region) -> bool {
        if let Some(origin) = s.separate_position {
            return exact_region(r, origin, s.size);
        }
        // A matching rectangle may belong to an unshared output while the device
        // with the requested ID is still starting. Never substitute it for an ID.
        if let Some(id) = s.mapping.as_deref().filter(|id| !id.is_empty()) {
            return r.mapping_id.as_deref() == Some(id);
        }
        s.position.is_some_and(|origin| exact_region(r, origin, s.size))
    }

    fn region<'a, T>(&self, index: usize, regions: impl Iterator<Item = (T, &'a Region)>) -> Option<(T, &'a Region)> {
        let mut matching = regions.filter(|(_, r)| Self::matches(&self.streams[index], r));
        let (device, region) = matching.next()?;
        // Require a one-to-one match in both directions, including when one
        // stream has an ID and another is matched by geometry alone.
        if matching.next().is_some() || self.streams.iter().filter(|s| Self::matches(s, region)).count() != 1 {
            return None;
        }
        Some((device, region))
    }
}

#[derive(Default)]
struct Devices {
    active: Vec<Device>,
    monitors: Option<Monitors>,
    single: Stream,
    keyboard: Keyboard,
    modifiers: HashMap<Device, Modifiers>,
    closed: Option<String>,
}

impl Devices {
    fn get<T: ei::Interface>(&self) -> Option<(&Device, T)> {
        self.active.iter().find_map(|d| Some((d, d.interface()?)))
    }

    fn matches_region(&self, r: &Region) -> bool {
        // Separate ScreenCast and RemoteDesktop sessions have no shared mapping ID.
        // Restrict both discovery and motion to the exact logical monitor rectangle.
        if let Some(origin) = self.single.separate_position {
            return exact_region(r, origin, self.single.size);
        }
        self.single.mapping.is_none() || self.single.mapping == r.mapping_id
    }

    fn regions(&self) -> impl Iterator<Item = (&Device, &Region)> {
        self.active
            .iter()
            .filter(|d| d.has_capability(Cap::PointerAbsolute))
            .flat_map(|d| d.regions().iter().map(move |r| (d, r)))
            .filter(move |(_, r)| r.width > 0 && r.height > 0 && self.matches_region(r))
    }

    fn area(&self) -> Option<(u32, u32, u32, u32)> {
        let stream = &self.single;
        // Without a mapping ID the position can disambiguate equal-sized
        // monitors. Keep all regions available for a workspace-sized stream.
        let at_origin =
            |x: u32, y: u32| stream.position.is_none_or(|p| [p.0, p.1].map(i64::from) == [x, y].map(i64::from));
        let mut regions = self.regions().map(|(_, r)| r).filter(|r| {
            stream.mapping.is_some()
                || (at_origin(r.x, r.y) && stream.size.is_none_or(|s| s == (r.width as i32, r.height as i32)))
        });
        if let Some(r) = regions.next() {
            // Never guess between identical displays.
            return regions.next().is_none().then_some((r.x, r.y, r.width, r.height));
        }
        // Plasma can offer one stream for the entire workspace. Use it only when
        // its size matches the bounding box of the offered logical regions.
        if stream.mapping.is_some() || stream.separate_position.is_some() {
            return None;
        }
        let (w, h) = stream.size?;
        let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
        for (_, r) in self.regions() {
            left = left.min(r.x);
            top = top.min(r.y);
            right = right.max(r.x.checked_add(r.width)?);
            bottom = bottom.max(r.y.checked_add(r.height)?);
        }
        (at_origin(left, top) && right.checked_sub(left)? == w as u32 && bottom.checked_sub(top)? == h as u32)
            .then_some((left, top, w as u32, h as u32))
    }

    fn motion(&self, x: f64, y: f64) -> Result<(&Device, f32, f32), String> {
        if let Some(monitors) = &self.monitors {
            let (i, x, y) = monitors.layout.locate(x, y).ok_or("point outside the shared displays")?;
            let (dev, r) = monitors.region(i, self.regions()).ok_or("no unique EIS region for this monitor")?;
            let (x, y) = position((r.x, r.y, r.width, r.height), x, y)?;
            return Ok((dev, x, y));
        }
        let area = self.area().ok_or("EIS pointer removed")?;
        let (x, y) = position(area, x, y)?;
        // Retain the unique region selected by size even if another device's
        // smaller region overlaps it. Only a whole-workspace stream spans regions.
        if let Some((dev, _)) = self.regions().find(|(_, r)| area == (r.x, r.y, r.width, r.height)) {
            return Ok((dev, x, y));
        }
        let mut under_pointer = self.regions().filter(|(_, r)| {
            (0.0..r.width as f64).contains(&(x as f64 - r.x as f64))
                && (0.0..r.height as f64).contains(&(y as f64 - r.y as f64))
        });
        let (dev, _) = under_pointer.next().ok_or("point outside the shared displays")?;
        if under_pointer.next().is_some() {
            return Err("ambiguous EIS region at this point".into());
        }
        Ok((dev, x, y))
    }

    fn check(&self) -> Result<(), String> {
        if let Some(why) = &self.closed {
            return Err(why.clone());
        }
        if let Some(monitors) = &self.monitors {
            for i in 0..monitors.streams.len() {
                if monitors.region(i, self.regions()).is_none() {
                    return Err(format!("no unique EIS pointer region for monitor {}", i + 1));
                }
            }
        } else if self.area().is_none() {
            return Err("no unique EIS pointer region for this display".into());
        }
        if self.get::<ei::Button>().is_none()
            || self.get::<ei::Scroll>().is_none()
            || self.get::<ei::Keyboard>().is_none()
        {
            return Err("EIS did not provide the required keyboard, buttons and scroll devices".into());
        }
        Ok(())
    }

    fn modifiers(&self) -> Modifiers {
        // EIS can publish a device's initial modifiers before it resumes.
        self.get::<ei::Keyboard>().and_then(|(dev, _)| self.modifiers.get(dev).copied()).unwrap_or_default()
    }

    fn key(&self, sym: u32) -> Option<(u32, bool)> {
        self.keyboard.layouts.get(self.modifiers().group as usize)?.get(&0)?.get(&sym).copied()
    }
}

pub struct Eis {
    socket: Arc<UnixStream>,
    connection: Connection,
    devices: Arc<Mutex<Devices>>,
    held: Layout, // key releases must use the same codes, even if the layout changes
    auto_shift: Option<u32>,
}

impl Drop for Eis {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

fn error(e: impl std::fmt::Display) -> String {
    format!("EIS: {e}")
}

fn listen(
    socket: UnixStream,
    devices: &Mutex<Devices>,
    ready: &mpsc::Sender<Result<Connection, String>>,
) -> Result<(), String> {
    let context = ei::Context::new(socket).map_err(error)?;
    let (connection, events) =
        context.handshake_blocking("Kalino", ei::handshake::ContextType::Sender).map_err(error)?;
    let mut started = false;
    for event in events {
        match event.map_err(error)? {
            EiEvent::SeatAdded(e) => {
                e.seat.bind_capabilities(
                    Cap::Pointer | Cap::PointerAbsolute | Cap::Keyboard | Cap::Scroll | Cap::Button | Cap::Text,
                );
                connection.flush().map_err(error)?;
            }
            EiEvent::DeviceResumed(e) => {
                let mut d = devices.lock().unwrap();
                if e.device.has_capability(Cap::Keyboard) && d.keyboard.layouts.is_empty() {
                    d.keyboard = layouts(e.device.keymap())?;
                }
                e.device.device().start_emulating(connection.serial(), d.active.len() as u32 + 1);
                connection.flush().map_err(error)?;
                d.active.push(e.device);
                if started {
                    // A late device can make a previously unique mapping ambiguous.
                    // Disconnect immediately, even if a drag is holding a button.
                    d.check()?;
                } else if d.check().is_ok() {
                    ready.send(Ok(connection.clone())).map_err(error)?;
                    started = true;
                }
            }
            EiEvent::KeyboardModifiers(e) => {
                devices.lock().unwrap().modifiers.insert(
                    e.device,
                    Modifiers { group: e.group, depressed: e.depressed, latched: e.latched, locked: e.locked },
                );
            }
            EiEvent::DevicePaused(_) | EiEvent::DeviceRemoved(_) | EiEvent::SeatRemoved(_) => {
                return Err("EIS input device paused or removed".into());
            }
            EiEvent::Disconnected(_) => break,
            _ => {}
        }
    }
    Err("EIS disconnected".into())
}

fn frame(connection: &Connection, device: &Device) {
    let now = clock_gettime(ClockId::Monotonic);
    device.device().frame(connection.serial(), now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000);
}

fn position((left, top, w, h): (u32, u32, u32, u32), x: f64, y: f64) -> Result<(f32, f32), String> {
    if !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
        return Err("point outside EIS region".into());
    }
    // EIS expects logical coordinates relative to its desktop, including the output's offset.
    let at = |v: f64, start: u32, length: u32| {
        let offset = start as f64;
        let end = offset + length as f64;
        let mut coordinate = (offset + v * length as f64) as f32;
        // Round inward at seams. An extreme offset may leave no representable point.
        if coordinate as f64 >= end {
            coordinate = coordinate.next_down();
        } else if (coordinate as f64) < offset {
            coordinate = coordinate.next_up();
        }
        (offset..end).contains(&(coordinate as f64)).then_some(coordinate).ok_or("unrepresentable EIS point")
    };
    Ok((at(x, left, w)?, at(y, top, h)?))
}

fn printable(sym: u32) -> Option<char> {
    Keysym::new(sym).key_char().filter(|c| !c.is_control())
}

impl Eis {
    pub fn connect(fd: OwnedFd, stream: &Stream) -> Result<Self, String> {
        Self::open(fd, Devices { single: stream.clone(), ..Default::default() })
    }

    pub fn connect_multi(fd: OwnedFd, streams: &[Stream]) -> Result<Self, String> {
        let monitors = Monitors { layout: layout::Layout::new(streams)?, streams: streams.to_vec() };
        Self::open(fd, Devices { monitors: Some(monitors), ..Default::default() })
    }

    fn open(fd: OwnedFd, devices: Devices) -> Result<Self, String> {
        let socket = Arc::new(UnixStream::from(fd));
        let reader = socket.try_clone().map_err(error)?;
        let abort = socket.clone();
        let devices = Arc::new(Mutex::new(devices));
        let state = devices.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Err(why) = listen(reader, &state, &tx) {
                let _ = abort.shutdown(Shutdown::Both);
                state.lock().unwrap().closed = Some(why.clone());
                let _ = tx.send(Err(why));
            }
        });
        let connection = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(answer) => answer?,
            Err(e) => {
                let _ = socket.shutdown(Shutdown::Both); // wake the blocked reader, including during handshake
                let why = devices.try_lock().ok().and_then(|d| d.check().err()).unwrap_or_else(|| e.to_string());
                return Err(format!("EIS initialization failed: {why}"));
            }
        };
        Ok(Self { socket, connection, devices, held: Layout::new(), auto_shift: None })
    }

    pub fn check(&self) -> Result<(), String> {
        self.devices.lock().unwrap().check()
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        let d = self.devices.lock().unwrap();
        d.check().is_ok() && d.motion(x, y).is_ok()
    }

    pub fn check_modifiers(&self) -> Result<(), String> {
        let d = self.devices.lock().unwrap();
        d.keyboard.layout(d.modifiers(), &self.held).map(|_| ())
    }

    pub fn has_key(&self, sym: u32) -> bool {
        self.devices.lock().unwrap().key(sym).is_some()
    }

    pub fn can_type(&self, sym: u32) -> bool {
        let d = self.devices.lock().unwrap();
        d.key(sym).is_some() || (printable(sym).is_some() && d.get::<ei::Text>().is_some())
    }

    pub fn send(&mut self, event: Event) -> Result<(), String> {
        let mut d = self.devices.lock().unwrap();
        d.check()?;
        let c = &self.connection;
        let dev = match event {
            Event::Motion(x, y) => {
                let (dev, x, y) = d.motion(x, y)?;
                dev.interface::<ei::PointerAbsolute>().ok_or("EIS pointer removed")?.motion_absolute(x, y);
                dev
            }
            Event::Button(code, down) => {
                let (dev, button) = d.get::<ei::Button>().ok_or("EIS buttons removed")?;
                button.button(code as u32, if down { ButtonState::Press } else { ButtonState::Released });
                dev
            }
            Event::Scroll(horizontal, steps) => {
                let (dev, wheel) = d.get::<ei::Scroll>().ok_or("EIS scroll removed")?;
                let delta = steps.checked_mul(120).ok_or("EIS scroll too large")?;
                if horizontal {
                    wheel.scroll_discrete(delta, 0)
                } else {
                    wheel.scroll_discrete(0, delta)
                }
                dev
            }
            Event::Key(sym, down) => {
                // Consult current state for every press. Always release the
                // original code even after the group or modifier mask changed.
                let key = if down {
                    d.keyboard.layout(d.modifiers(), &self.held)?.get(&sym).copied()
                } else {
                    self.held.remove(&sym)
                };
                if let Some((code, shifted)) = key {
                    let (dev, keyboard) = d.get::<ei::Keyboard>().ok_or("EIS keyboard removed")?;
                    let shift = shifted
                        && !self.held.contains_key(&key::Shift_L)
                        && !self.held.contains_key(&key::Shift_R)
                        && !self.held.values().any(|&(_, held)| held);
                    let state = if down { KeyState::Press } else { KeyState::Released };
                    if down && shift {
                        let (left_shift, _) = d.key(key::Shift_L).ok_or("Shift missing from EIS keymap")?;
                        keyboard.key(left_shift, state);
                        self.auto_shift = Some(left_shift);
                    }
                    keyboard.key(code, state);
                    if !down && shift {
                        if let Some(left_shift) = self.auto_shift.take() {
                            keyboard.key(left_shift, state);
                        }
                    }
                    if down {
                        self.held.insert(sym, (code, shifted));
                    }
                    dev
                } else if down {
                    let (dev, text) =
                        d.get::<ei::Text>().ok_or_else(|| format!("keysym {sym:#x} missing from EIS keymap"))?;
                    if !self.held.is_empty() {
                        return Err("text cannot substitute for a shortcut key".into());
                    }
                    text.utf8(&printable(sym).ok_or("invalid text keysym")?.to_string());
                    dev
                } else {
                    return Ok(()); // ei_text.utf8 has no key release
                }
            }
        };
        frame(c, dev);
        c.flush().map_err(|e| {
            // Never replay a partly written gesture on the next request.
            let why = error(e);
            d.closed = Some(why.clone());
            let _ = self.socket.shutdown(Shutdown::Both);
            why
        })
    }
}

/// Resolve keys through XKB so the case and shift level include keyboard locks. Load the system library at run time so
/// this agent still builds without the development headers and works without it on X11.
fn layouts(keymap: Option<&Keymap>) -> Result<Keyboard, String> {
    let mut bytes = Vec::new();
    if let Some(k) = keymap {
        if !(1..=16 * 1024 * 1024).contains(&k.size) {
            return Err("invalid EIS keymap size".into());
        }
        bytes.resize(k.size as usize, 0);
        File::from(k.fd.try_clone().map_err(error)?).read_exact_at(&mut bytes, 0).map_err(error)?;
        if bytes.last() == Some(&0) {
            bytes.pop();
        }
    }
    type Ptr = *mut c_void;
    // SAFETY: libxkbcommon.so.0 ABI. Load all functions before allocating. The buffer stays
    // alive through compilation and all XKB objects are freed before unloading the library.
    unsafe {
        let lib = libloading::Library::new("libxkbcommon.so.0").map_err(error)?;
        let context = lib.get::<unsafe extern "C" fn(u32) -> Ptr>("xkb_context_new").map_err(error)?;
        let free_context = lib.get::<unsafe extern "C" fn(Ptr)>("xkb_context_unref").map_err(error)?;
        let compile = lib
            .get::<unsafe extern "C" fn(Ptr, *const c_char, usize, u32, u32) -> Ptr>("xkb_keymap_new_from_buffer")
            .map_err(error)?;
        let default_map =
            lib.get::<unsafe extern "C" fn(Ptr, Ptr, u32) -> Ptr>("xkb_keymap_new_from_names").map_err(error)?;
        let free_map = lib.get::<unsafe extern "C" fn(Ptr)>("xkb_keymap_unref").map_err(error)?;
        let groups = lib.get::<unsafe extern "C" fn(Ptr) -> u32>("xkb_keymap_num_layouts").map_err(error)?;
        let index =
            lib.get::<unsafe extern "C" fn(Ptr, *const c_char) -> u32>("xkb_keymap_mod_get_index").map_err(error)?;
        let new_state = lib.get::<unsafe extern "C" fn(Ptr) -> Ptr>("xkb_state_new").map_err(error)?;
        let free_state = lib.get::<unsafe extern "C" fn(Ptr)>("xkb_state_unref").map_err(error)?;
        let update = lib
            .get::<unsafe extern "C" fn(Ptr, u32, u32, u32, u32, u32, u32) -> u32>("xkb_state_update_mask")
            .map_err(error)?;
        let sym = lib.get::<unsafe extern "C" fn(Ptr, u32) -> u32>("xkb_state_key_get_one_sym").map_err(error)?;
        let ctx = context(0);
        if ctx.is_null() {
            return Err("cannot initialize XKB".into());
        }
        let map = if keymap.is_some() {
            compile(ctx, bytes.as_ptr().cast(), bytes.len(), 1, 0)
        } else {
            default_map(ctx, std::ptr::null_mut(), 0)
        };
        free_context(ctx);
        if map.is_null() {
            return Err("cannot compile EIS keymap".into());
        }
        let state = new_state(map);
        if state.is_null() {
            free_map(map);
            return Err("cannot initialize XKB state".into());
        }
        let mask = |name: &std::ffi::CStr| 1u32.checked_shl(index(map, name.as_ptr())).unwrap_or(0);
        let (caps, num) = (mask(c"Lock"), mask(c"Mod2"));
        let mut keyboard = Keyboard {
            shift: mask(c"Shift"),
            control: mask(c"Control"),
            alt: mask(c"Mod1"),
            super_key: mask(c"Mod4"),
            ..Keyboard::default()
        };
        for group in 0..groups(map) {
            let mut locks = HashMap::new();
            for locked in [0, caps, num, caps | num] {
                let mut layout = Layout::new();
                for shift in [false, true] {
                    update(state, if shift { keyboard.shift } else { 0 }, 0, locked, 0, 0, group);
                    for code in 1..=767 {
                        // Linux KEY_MAX, XKB codes start eight above evdev.
                        let symbol = sym(state, code + 8);
                        if symbol != 0 {
                            layout.entry(symbol).or_insert((code, shift));
                        }
                    }
                }
                locks.insert(locked, layout);
            }
            keyboard.layouts.push(locks);
        }
        free_state(state);
        free_map(map);
        Ok(keyboard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_region_uses_its_own_logical_units() {
        let r = (1200, 100, 800, 600);
        assert_eq!(position(r, 0.75, 0.5).unwrap(), (1800., 400.));
        assert!(position(r, 1., 0.).is_err());
        assert!(position(r, f64::NAN, 0.).is_err());
        assert!(position(r, 1. - f64::EPSILON, 0.).unwrap().0 < 2000.);
        assert_eq!(position((1 << 24, 0, 1, 1), 0.5, 0.).unwrap().0, 16_777_216.);
        assert!(position((u32::MAX, 0, 1, 1), 0., 0.).is_err());
    }

    #[test]
    fn separate_session_requires_matching_logical_geometry() {
        let r = Region { x: 1200, y: 100, width: 800, height: 600, scale: 2., mapping_id: None };
        let mut d = Devices::default();
        d.single.separate_position = Some((1200, 100));
        assert!(!d.matches_region(&r));
        d.single.size = Some((1600, 1200));
        assert!(!d.matches_region(&r));
        d.single.size = Some((800, 600));
        assert!(d.matches_region(&r));
        d.single.separate_position = Some((1200, 0));
        assert!(!d.matches_region(&r));
    }

    fn monitor(node: u32, position: (i32, i32), size: (i32, i32), id: &str) -> Stream {
        Stream { node, position: Some(position), size: Some(size), mapping: Some(id.into()), ..Default::default() }
    }

    #[test]
    fn multi_monitor_matching_is_exact_and_one_to_one() {
        let a = monitor(1, (0, 0), (800, 600), "one");
        let mut b = monitor(2, (800, 0), (800, 600), "two");
        b.mapping = None;
        let streams = vec![a, b];
        let mut m = Monitors { layout: layout::Layout::new(&streams).unwrap(), streams };
        let mut r = Region { x: 0, y: 0, width: 800, height: 600, scale: 2., mapping_id: Some("other".into()) };
        assert!(m.region(0, [((), &r)].into_iter()).is_none()); // wrong ID even though geometry matches
        assert!(m.region(1, [((), &r)].into_iter()).is_none()); // same size, wrong origin
        r.x = 800;
        assert!(m.region(1, [((), &r)].into_iter()).is_some());
        assert!(m.region(1, [((), &r), ((), &r)].into_iter()).is_none()); // ambiguous devices
        r.mapping_id = Some("one".into());
        for i in [0, 1] {
            assert!(m.region(i, [((), &r)].into_iter()).is_none()); // both streams select this region
        }
        for s in &mut m.streams {
            s.separate_position = s.position;
        }
        assert!(m.region(0, [((), &r)].into_iter()).is_none()); // ignore ID from another session
        assert!(m.region(1, [((), &r)].into_iter()).is_some());
        r.width = 799;
        assert!(m.region(1, [((), &r)].into_iter()).is_none());
    }

    #[test]
    fn closed_before_handshake() {
        let (client, server) = UnixStream::pair().unwrap();
        drop(server);
        assert!(Eis::connect(client.into(), &Stream::default()).is_err());
    }

    #[test]
    #[ignore = "requires the Wayland runtime's libxkbcommon"]
    fn simulated_compositor() {
        simulate(false);
    }

    #[test]
    #[ignore = "requires the Wayland runtime's libxkbcommon"]
    fn simulated_multi_monitor_compositor() {
        simulate(true);
    }

    fn simulate(multi: bool) {
        use reis::{
            eis::{self, Request},
            handshake::EisHandshaker,
            PendingRequestResult,
        };
        use rustix::{
            event::{poll, PollFd, PollFlags},
            fs::{memfd_create, MemfdFlags},
        };
        use std::{io::Write, os::fd::AsFd};
        let (client, server) = UnixStream::pair().unwrap();
        let sender = std::thread::spawn(move || {
            if multi {
                let left = monitor(1, (-400, -300), (400, 300), "shared");
                let right = monitor(2, (0, -300), (400, 600), "second");
                Eis::connect_multi(client.into(), &[left, right]).unwrap()
            } else {
                Eis::connect(client.into(), &monitor(1, (-400, -300), (400, 300), "shared")).unwrap()
            }
        });
        let ctx = eis::Context::new(server).unwrap();
        let request = || loop {
            if let Some(req) = ctx.pending_request() {
                if let PendingRequestResult::Request(r) = req {
                    break r;
                }
                panic!("bad EI request");
            }
            let timeout = Duration::from_secs(2).try_into().unwrap();
            assert_eq!(poll(&mut [PollFd::new(&ctx, PollFlags::IN)], Some(&timeout)).unwrap(), 1);
            ctx.read().unwrap();
        };
        let mut handshake = EisHandshaker::new(&ctx, 1);
        let connection = loop {
            if let Some(resp) = handshake.handle_request(request()).unwrap() {
                break resp.connection;
            }
        };
        let seat = connection.seat(1);
        let caps = ["ei_pointer_absolute", "ei_keyboard", "ei_button", "ei_scroll", "ei_text"];
        for (n, cap) in caps.into_iter().enumerate() {
            seat.capability(1 << n, cap);
        }
        seat.done();
        ctx.flush().unwrap();
        assert!(matches!(request(), Request::Seat(_, eis::seat::Request::Bind { capabilities: 31 })));
        // This device covers the target point, but it is not the selected monitor.
        let overlap = seat.device(3);
        overlap.device_type(eis::device::DeviceType::Virtual);
        overlap.interface::<eis::PointerAbsolute>(1);
        overlap.region(800, 0, 700, 600, 1.);
        overlap.done();
        overlap.resumed(1);
        let dev = seat.device(3);
        dev.device_type(eis::device::DeviceType::Virtual);
        let keyboard = dev.interface::<eis::Keyboard>(1);
        let map = br#"xkb_keymap {
          xkb_keycodes "k" { minimum=8; maximum=255; <RET>=36; <AC01>=38; <LFSH>=51; };
          xkb_types "t" { type "ALPHABETIC" {
              modifiers=Shift+Lock; map[Shift]=Level2; map[Lock]=Level2; map[Shift+Lock]=Level1;
          }; };
          xkb_compatibility "c" {};
          xkb_symbols "s" { key <RET>{[Return]}; key <AC01>{type="ALPHABETIC", [a,A]}; key <LFSH>{[Shift_L]}; };
        };"#;
        let mut fd = File::from(memfd_create("keymap", MemfdFlags::CLOEXEC).unwrap());
        fd.write_all(map).unwrap();
        keyboard.keymap(eis::keyboard::KeymapType::Xkb, map.len() as u32, fd.as_fd());
        dev.interface::<eis::Text>(1);
        dev.interface::<eis::Scroll>(1);
        dev.interface::<eis::Button>(1);
        let pointer = dev.interface::<eis::PointerAbsolute>(1);
        dev.region_mapping_id("other");
        dev.region(0, 0, 800, 600, 1.);
        dev.region_mapping_id("shared");
        dev.region(800, 0, 800, 600, 2.);
        dev.done();
        keyboard.modifiers(1, 0, 2, 0, 0);
        dev.resumed(2);
        ctx.flush().unwrap();
        assert!(matches!(request(), Request::Device(_, eis::device::Request::StartEmulating { .. })));
        assert!(matches!(request(), Request::Device(_, eis::device::Request::StartEmulating { last_serial: 2, .. })));
        if multi {
            // The first device has all the capabilities, but a monitor is still missing.
            assert!(!sender.is_finished());
            let add_second = |serial| {
                let second = seat.device(3);
                second.device_type(eis::device::DeviceType::Virtual);
                let other = second.interface::<eis::PointerAbsolute>(1);
                second.region_mapping_id("second");
                second.region(1600, 100, 400, 600, 1.);
                second.done();
                second.resumed(serial);
                ctx.flush().unwrap();
                assert!(matches!(
                    request(),
                    Request::Device(_, eis::device::Request::StartEmulating { last_serial, .. }) if last_serial == serial
                ));
                other
            };
            let other = add_second(3);
            let mut input = sender.join().unwrap();
            assert!(!input.contains(0.25, 0.5)); // gap below the left monitor
            assert!(input.send(Event::Motion(0.25, 0.5)).is_err());
            let button = |input: &mut Eis, down| {
                input.send(Event::Button(272, down)).unwrap();
                assert!(matches!(
                    request(),
                    Request::Button(_, eis::button::Request::Button { button: 272, state })
                        if (state == ButtonState::Press) == down
                ));
                assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
            };
            // Start a drag on one device and release at the seam on the other.
            for (x, y, expected, coords, down) in
                [(0.25, 0.125, pointer, (1200., 150.), true), (0.5, 0.5, other, (1600., 400.), false)]
            {
                assert!(input.contains(x, y));
                input.send(Event::Motion(x, y)).unwrap();
                assert!(matches!(
                    request(),
                    Request::PointerAbsolute(id, eis::pointer_absolute::Request::MotionAbsolute { x, y })
                        if id == expected && (x, y) == coords
                ));
                assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
                button(&mut input, down);
            }
            // While a button is held, a late duplicate mapping must disconnect
            // the sender without waiting for another action or the watchdog.
            button(&mut input, true);
            add_second(4);
            let timeout = Duration::from_secs(2).try_into().unwrap();
            let mut fds = [PollFd::new(&ctx, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
            assert!(fds[0].revents().contains(PollFlags::HUP));
            assert!(input.check().is_err());
            assert!(!input.contains(0.25, 0.125));
            assert!(input.send(Event::Motion(0.5, 0.5)).is_err());
            return;
        }
        let mut input = sender.join().unwrap();
        assert!(input.contains(0.5, 0.25));
        assert!(!input.contains(1., 0.25));
        assert!(!input.contains(f64::NAN, 0.25));
        assert!(input.can_type(key::Return));
        let devices = input.devices.clone();
        let modifiers = |serial, depressed, locked, latched, group| {
            keyboard.modifiers(serial, depressed, locked, latched, group);
            ctx.flush().unwrap();
            let expected = Modifiers { depressed, locked, latched, group };
            let end = std::time::Instant::now() + Duration::from_secs(2);
            while devices.lock().unwrap().modifiers() != expected {
                assert!(std::time::Instant::now() < end, "modifier update was not received");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let stroke = |want, expected| {
            assert!(matches!(request(), Request::Keyboard(_, eis::keyboard::Request::Key { key: actual, state })
                if actual == want && expected == state));
        };
        let finish = || assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
        assert_eq!(devices.lock().unwrap().modifiers().locked, 2); // Caps Lock: lower case requires Shift
        input.send(Event::Key(key::a, true)).unwrap();
        stroke(51 - 8, KeyState::Press);
        stroke(30, KeyState::Press);
        finish();
        modifiers(4, 0, 0, 0, 1); // release both keys with the original mapping
        input.send(Event::Key(key::a, false)).unwrap();
        stroke(30, KeyState::Released);
        stroke(51 - 8, KeyState::Released);
        finish();
        modifiers(5, 0, 2, 0, 0);
        for (down, state) in [(true, KeyState::Press), (false, KeyState::Released)] {
            input.send(Event::Key(key::A, down)).unwrap();
            stroke(30, state);
            finish();
        }
        for (serial, depressed, locked, latched, group) in
            [(6, 4, 0, 0, 0), (7, 0, 0, 1, 0), (8, 0, 4, 0, 0), (9, 0, 0, 0, 1)]
        {
            modifiers(serial, depressed, locked, latched, group);
            assert!(input.check_modifiers().is_err());
            assert!(input.send(Event::Key(key::a, true)).is_err());
        }
        modifiers(10, 0, 0, 0, 0);
        input.check_modifiers().unwrap();
        input.send(Event::Motion(0.5, 0.25)).unwrap();
        assert!(matches!(
            request(),
            Request::PointerAbsolute(_, eis::pointer_absolute::Request::MotionAbsolute { x: 1200., y: 150. })
        ));
        assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
        input.send(Event::Scroll(false, -2)).unwrap();
        assert!(matches!(request(), Request::Scroll(_, eis::scroll::Request::ScrollDiscrete { x: 0, y: -240 })));
        assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
        for (down, expected) in [(true, KeyState::Press), (false, KeyState::Released)] {
            input.send(Event::Key(key::Return, down)).unwrap();
            assert!(matches!(request(), Request::Keyboard(_,
                eis::keyboard::Request::Key { key: 28, state }) if expected == state));
            assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
        }
        let sym = Keysym::from_char('汉').raw();
        assert!(!input.has_key(sym));
        assert!(input.can_type(sym));
        input.send(Event::Key(sym, true)).unwrap();
        input.send(Event::Key(sym, false)).unwrap();
        assert!(matches!(request(), Request::Text(_, eis::text::Request::Utf8 { text }) if text == "汉"));
        assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
        {
            let mut d = input.devices.lock().unwrap();
            assert_eq!(d.key(key::A), Some((30, true)));
            d.single = Stream { size: Some((700, 600)), ..Default::default() };
            d.active.reverse(); // the unselected 800-wide device is enumerated first
            let (selected, _, _) = d.motion(0.5, 0.25).unwrap();
            assert!(std::ptr::eq(selected, &d.active[1]));
            d.active.reverse();
            d.single.size = Some((800, 600));
            assert!(d.area().is_none()); // two choices of the same size
            d.single.position = Some((800, 0));
            assert_eq!(d.area(), Some((800, 0, 800, 600)));
            assert_eq!(d.motion(0.5, 0.25).unwrap().1, 1200.);
            d.single.position = Some((801, 0));
            assert!(d.area().is_none());
            d.single.size = Some((1600, 600));
            assert!(d.area().is_none()); // wrong workspace origin
            d.single.position = Some((0, 0));
            assert_eq!(d.area(), Some((0, 0, 1600, 600)));
            assert!(d.motion(0.75, 0.25).is_err()); // overlapping workspace regions
            assert!(d.motion(0.25, 0.25).is_ok());
            d.single.separate_position = Some((0, 0));
            assert!(d.area().is_none()); // no workspace fallback for a separate session
            d.single.size = Some((800, 600));
            d.single.separate_position = Some((801, 0));
            assert!(d.area().is_none());
            d.single.separate_position = Some((800, 0));
            d.single.mapping = Some("other".into()); // IDs from another session are irrelevant
            assert_eq!(d.area(), Some((800, 0, 800, 600)));
            let duplicate = d.active.last().unwrap().clone();
            d.active.push(duplicate);
            assert!(d.area().is_none());
            d.active.pop();
        }
        input.send(Event::Motion(0.5, 0.25)).unwrap();
        assert!(matches!(
            request(),
            Request::PointerAbsolute(id, eis::pointer_absolute::Request::MotionAbsolute { x: 1200., y: 150. })
                if id == pointer
        ));
        assert!(matches!(request(), Request::Device(_, eis::device::Request::Frame { .. })));
        dev.paused(3);
        ctx.flush().unwrap();
        for _ in 0..100 {
            if input.check().is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(input.send(Event::Button(272, true)).is_err());
    }
}
