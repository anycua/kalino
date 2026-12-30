//! Request screen and input access together by default. Two independent grants
//! are an explicit option for desktops that omit video from a combined grant.
use super::{layout::Layout, Event};
use async_io::Timer;
use futures_lite::{future, StreamExt};
use kalino_agent_core::lang::tr;
use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc,
    },
    time::Duration,
};
use zbus::{
    blocking::{connection::Builder, Connection, Proxy},
    zvariant::{self, OwnedObjectPath, OwnedValue, Value},
};

const SERVICE: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const CAST: &str = "org.freedesktop.portal.ScreenCast";
const DEVICES: u32 = 1 | 2; // keyboard and pointer
const MONITOR: u32 = 1;
type Results = HashMap<String, OwnedValue>;
type Options<'a> = HashMap<&'static str, Value<'a>>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Clone, Default)]
pub struct Stream {
    pub node: u32,
    pub serial: Option<u64>,
    pub size: Option<(i32, i32)>,
    pub mapping: Option<String>,
    pub position: Option<(i32, i32)>,
    pub separate_position: Option<(i32, i32)>,
}

const NO_SCREEN: &str = "Keyboard and mouse access was granted, but the desktop returned no screen. If you selected a display, try KALINO_WAYLAND_SEPARATE=1 to request screen and input separately.";
const NO_INPUT: &str = "Kalino needs both keyboard and mouse access. Enable remote interaction.";

fn require_input(start: &Results) -> Result<()> {
    let devices = start.get("devices").map(u32::try_from).transpose()?.unwrap_or(0);
    if devices & DEVICES != DEVICES {
        return Err(tr(NO_INPUT, &[]).into());
    }
    Ok(())
}

fn monitors(mut start: Results, separate: bool, multiple: bool) -> Result<Vec<Stream>> {
    if !separate {
        require_input(&start)?;
    }
    // A successful RemoteDesktop.Start may grant input alone. GNOME enables
    // Share with remote interaction on even if no monitor is selected.
    let streams = start.remove("streams").map(Vec::<(u32, Results)>::try_from).transpose()?.unwrap_or_default();
    if streams.is_empty() {
        return Err(if separate { "ScreenCast did not return a monitor".into() } else { tr(NO_SCREEN, &[]).into() });
    }
    if !multiple && streams.len() != 1 {
        return Err("share a single screen".into());
    }
    let mut monitors: Vec<Stream> = Vec::new();
    for (node, props) in streams {
        let stream = monitor(node, props, separate)?;
        if monitors.iter().any(|s| s.node == node || (s.serial.is_some() && s.serial == stream.serial)) {
            return Err("portal returned a duplicate monitor stream".into());
        }
        monitors.push(stream);
    }
    Ok(monitors)
}

fn monitor(node: u32, mut props: Results, separate: bool) -> Result<Stream> {
    if let Some(kind) = props.remove("source_type") {
        if u32::try_from(kind)? != MONITOR {
            return Err("share a monitor, not an individual window".into());
        }
    }
    let size = props.remove("size").map(<(i32, i32)>::try_from).transpose()?;
    if size.is_some_and(|(w, h)| w <= 0 || h <= 0) {
        return Err("invalid screen size".into());
    }
    let position = props.remove("position").map(<(i32, i32)>::try_from).transpose()?;
    let separate_position = if separate {
        if position.is_none() || size.is_none() {
            return Err("separate screen and input sessions require the monitor position and logical size".into());
        }
        position
    } else {
        None
    };
    Ok(Stream {
        node,
        position,
        separate_position,
        size,
        serial: props.remove("pipewire-serial").map(u64::try_from).transpose()?,
        mapping: props.remove("mapping_id").map(String::try_from).transpose()?.filter(|id| !id.is_empty()),
    })
}

/// Subscribe before calling: non-interactive requests can finish before the method
/// returns. Each method is called once on a dedicated connection.
fn request(
    bus: &Connection,
    method: &'static str,
    mut options: Options,
    call: impl FnOnce(&Options) -> zbus::Result<OwnedObjectPath>,
) -> Result<Results> {
    let name = bus.unique_name().ok_or("no session bus name")?.as_str().trim_start_matches(':').replace('.', "_");
    let path = format!("{PATH}/request/{name}/{method}");
    let proxy = Proxy::new(bus, SERVICE, path.as_str(), "org.freedesktop.portal.Request")?;
    let mut responses = future::block_on(proxy.inner().receive_signal("Response"))?;
    options.insert("handle_token", method.into());
    let handle = call(&options)?;
    if handle.as_str() != path {
        return Err(format!("unexpected {method} request handle").into());
    }
    let timeout = Duration::from_secs(if matches!(method, "Start" | "BindShortcuts") { 110 } else { 5 });
    let msg = future::block_on(future::or(responses.next(), async {
        Timer::after(timeout).await;
        None
    }))
    .ok_or_else(|| format!("portal closed or timed out during {method}"))?;
    let (status, data): (u32, Results) = msg.body().deserialize()?;
    match status {
        0 => Ok(data),
        1 => Err("desktop sharing cancelled".into()),
        _ => Err(format!("desktop denied or failed {method}").into()),
    }
}

fn create(bus: &Connection, remote: &Proxy) -> Result<OwnedObjectPath> {
    let mut created =
        request(bus, "CreateSession", Options::from([("session_handle_token", "kalino".into())]), |opts| {
            remote.call("CreateSession", &(opts,))
        })?;
    // The portal historically returns this object path as a string.
    let id = created.remove("session_handle").ok_or("portal did not create a session")?;
    Ok(match &*id {
        Value::Str(s) => OwnedObjectPath::try_from(s.as_str())?,
        _ => OwnedObjectPath::try_from(id)?,
    })
}

/// Optional: unlike monitoring physical keys, a single shortcut can be registered
/// through the desktop. It has its own grant and never blocks the agent startup.
pub fn shortcut(agent: &Arc<kalino_agent_core::agent::Agent>) {
    let Ok(trigger) = std::env::var("KALINO_STOP_SHORTCUT") else { return };
    if trigger.is_empty() {
        return;
    }
    let weak = Arc::downgrade(agent);
    std::thread::spawn(move || {
        let listen = || -> Result<()> {
            let bus = Builder::session()?.method_timeout(Duration::from_secs(5)).build()?;
            bind_stop(&bus, &trigger, || {
                let Some(agent) = weak.upgrade() else { return false };
                agent.stop_action();
                true
            })
        };
        if let Err(e) = listen() {
            eprintln!("Wayland stop shortcut unavailable: {e}");
        }
    });
}

fn bind_stop(bus: &Connection, trigger: &str, stop: impl Fn() -> bool) -> Result<()> {
    let shortcuts = Proxy::new(bus, SERVICE, PATH, "org.freedesktop.portal.GlobalShortcuts")?;
    let path = create(bus, &shortcuts)?;
    let mut activated = shortcuts.receive_signal("Activated")?;
    let binding = Options::from([("description", "Stop Kalino".into()), ("preferred_trigger", trigger.into())]);
    let mut bound = request(bus, "BindShortcuts", Options::new(), |opts| {
        shortcuts.call("BindShortcuts", &(&path, vec![("stop", binding)], "", opts))
    })?;
    let keys = Vec::<(String, Results)>::try_from(bound.remove("shortcuts").ok_or("no shortcuts returned")?)?;
    let (_, props) = keys.iter().find(|(id, _)| id == "stop").ok_or("shortcut not granted")?;
    if let Some(name) = props.get("trigger_description") {
        eprintln!("Stop Kalino: {}", <&str>::try_from(name)?);
    }
    for signal in &mut activated {
        let (session, id, _, _): (OwnedObjectPath, String, u64, Results) = signal.body().deserialize()?;
        if session == path && id == "stop" && !stop() {
            break;
        }
    }
    Ok(())
}

/// One portal session on a dedicated connection. Closing the connection also
/// releases requests and wakes the signal listener if setup fails midway.
struct Session {
    proxy: Proxy<'static>,
    closed: Arc<AtomicBool>,
}

impl Session {
    fn new(service: &Proxy<'static>) -> Result<Self> {
        let bus = service.connection();
        let path = create(bus, service)?;
        let proxy = Proxy::new(bus, SERVICE, path, "org.freedesktop.portal.Session")?;
        let mut ended = future::block_on(proxy.inner().receive_signal("Closed"))?;
        let mut owners = future::block_on(service.inner().receive_owner_changed())?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        std::thread::spawn(move || {
            future::block_on(future::or(
                async {
                    ended.next().await;
                },
                async {
                    owners.next().await;
                },
            ));
            flag.store(true, SeqCst);
        });
        Ok(Self { proxy, closed })
    }

    fn select_monitors(&self, cast: &Proxy, multiple: bool) -> Result<()> {
        let mut sources = Options::from([("types", MONITOR.into()), ("multiple", multiple.into())]);
        if cast.get_property::<u32>("AvailableCursorModes").unwrap_or(0) & 2 != 0 {
            sources.insert("cursor_mode", 2u32.into()); // embedded
        }
        request(cast.connection(), "SelectSources", sources, |opts| {
            cast.call("SelectSources", &(self.proxy.path(), opts))
        })?;
        Ok(())
    }

    fn grant(&self, service: &Proxy) -> Result<Results> {
        request(service.connection(), "Start", Options::new(), |opts| {
            service.call("Start", &(self.proxy.path(), "", opts))
        })
    }

    fn pipe(&self, cast: &Proxy) -> Result<OwnedFd> {
        let fd: zvariant::OwnedFd = cast.call("OpenPipeWireRemote", &(self.proxy.path(), Options::new()))?;
        Ok(fd.into())
    }

    fn video(&self, cast: &Proxy, start: Results, separate: bool, multiple: bool) -> Result<Video> {
        let streams = monitors(start, separate, multiple)?;
        let layout = (streams.len() > 1).then(|| Layout::new(&streams)).transpose()?;
        // Each GStreamer source opens its own PipeWire connection. Duplicating one
        // socket would let independent clients consume one another's protocol data.
        let pipes = streams.iter().map(|_| self.pipe(cast)).collect::<Result<_>>()?;
        if self.closed() {
            return Err("screen sharing ended".into());
        }
        Ok(Video { streams, layout, pipes })
    }

    fn closed(&self) -> bool {
        self.closed.load(SeqCst)
    }

    fn close(&self) {
        if !self.closed.swap(true, SeqCst) {
            let _ = self.proxy.call_noreply("Close", &());
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
        let _ = self.proxy.connection().clone().close();
    }
}

struct Video {
    streams: Vec<Stream>,
    layout: Option<Layout>,
    pipes: Vec<OwnedFd>,
}

pub struct Portal {
    remote: Proxy<'static>,
    input: Session,
    screen: Option<Session>,
    pub streams: Vec<Stream>,
    pub layout: Option<Layout>,
}

type Opened = (Portal, Vec<OwnedFd>, Option<OwnedFd>);

impl Portal {
    pub fn open() -> Result<Opened> {
        let connect = || Builder::session()?.method_timeout(Duration::from_secs(5)).build();
        let screen = kalino_agent_core::wire::separate_wayland_grants().then(connect).transpose()?;
        Self::begin(&connect()?, screen.as_ref(), kalino_agent_core::wire::wayland_multi_monitor())
    }

    fn begin(bus: &Connection, screen_bus: Option<&Connection>, multiple: bool) -> Result<Opened> {
        let remote = Proxy::new(bus, SERVICE, PATH, REMOTE)?;
        let cast = Proxy::new(screen_bus.unwrap_or(bus), SERVICE, PATH, CAST)?;
        if remote.get_property::<u32>("AvailableDeviceTypes")? & DEVICES != DEVICES
            || cast.get_property::<u32>("AvailableSourceTypes")? & MONITOR == 0
        {
            return Err(
                "this desktop needs a RemoteDesktop and ScreenCast portal with monitor, mouse and keyboard support"
                    .into(),
            );
        }
        let version = remote.get_property::<u32>("version")?;
        let separate = if screen_bus.is_some() {
            // NotifyPointerMotionAbsolute accepts only streams belonging to its
            // own RemoteDesktop session. Never mix grants with that interface.
            if version < 2 {
                return Err("separate screen and input sessions require EIS".into());
            }
            let screen = Session::new(&cast)?;
            screen.select_monitors(&cast, multiple)?;
            let video = screen.video(&cast, screen.grant(&cast)?, true, multiple)?;
            Some((screen, video))
        } else {
            None
        };
        let input = Session::new(&remote)?;
        let path = input.proxy.path();
        request(bus, "SelectDevices", Options::from([("types", DEVICES.into())]), |opts| {
            remote.call("SelectDevices", &(path, opts))
        })?;
        let (screen, video) = if let Some((screen, video)) = separate {
            require_input(&input.grant(&remote)?)?;
            if screen.closed() {
                return Err("screen sharing ended".into());
            }
            (Some(screen), video)
        } else {
            input.select_monitors(&cast, multiple)?;
            (None, input.video(&cast, input.grant(&remote)?, false, multiple)?)
        };
        let Video { streams, layout, pipes } = video;
        let ei = if version >= 2 {
            let fd: zbus::Result<zvariant::OwnedFd> = remote.call("ConnectToEIS", &(path, Options::new()));
            match fd {
                Ok(fd) => Some(fd.into()),
                Err(zbus::Error::MethodError(name, _, _))
                    if screen.is_none() && (name.ends_with(".UnknownMethod") || name.ends_with(".NotSupported")) =>
                {
                    None
                }
                Err(e) => return Err(e.into()),
            }
        } else {
            None
        };
        if ei.is_none() && streams.iter().any(|s| s.size.is_none()) {
            return Err("no logical screen size for absolute pointer input".into());
        }
        Ok((Self { remote, input, screen, streams, layout }, pipes, ei))
    }

    pub fn closed(&self) -> bool {
        self.input.closed() || self.screen.as_ref().is_some_and(Session::closed)
    }

    /// Used only on older portals where no EIS connection has been established.
    pub fn notify(&self, event: Event) -> zbus::Result<()> {
        let path = self.input.proxy.path();
        let opts = Options::new();
        let sent = match event {
            Event::Motion(x, y) => {
                let (i, x, y) = match &self.layout {
                    Some(layout) => layout
                        .locate(x, y)
                        .ok_or_else(|| zbus::Error::Failure("point outside shared monitors".into()))?,
                    None => (0, x, y),
                };
                let stream = &self.streams[i];
                let (w, h) = stream.size.expect("Notify requires logical dimensions");
                self.remote.call("NotifyPointerMotionAbsolute", &(path, opts, stream.node, x * w as f64, y * h as f64))
            }
            Event::Button(b, down) => self.remote.call("NotifyPointerButton", &(path, opts, b, u32::from(down))),
            Event::Key(sym, down) => {
                self.remote.call("NotifyKeyboardKeysym", &(path, opts, sym as i32, u32::from(down)))
            }
            Event::Scroll(h, n) => self.remote.call("NotifyPointerAxisDiscrete", &(path, opts, u32::from(h), n)),
        };
        // A timeout can mean the compositor received a press but no reply came
        // back. Close the session instead of risking a key held indefinitely.
        if sent.is_err() {
            self.input.close();
        }
        sent
    }
}

#[cfg(test)]
mod tests;
