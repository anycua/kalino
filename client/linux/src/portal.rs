//! The desktop's leave to see the screen and to work its pointer and keyboard on Wayland: one session of the
//! RemoteDesktop portal (org.freedesktop.portal.RemoteDesktop) with a ScreenCast stream of a monitor in it and the
//! clipboard, asked for once in the desktop's own dialog and remembered by the token the portal gives back, which is
//! kept in Kalino's folder. Each call the portal answers later (CreateSession, SelectDevices, SelectSources, Start) is
//! answered on a Request object, waited for here; what the session sends on its own (its end, the clipboard's
//! transfers) is heard on threads of its own.
//!
//! NotifyPointerMotionAbsolute takes frame pixels on Mutter. EIS uses absolute logical coordinates in the
//! device region associated with the stream.

use crate::eis::Eis;
use kalino_agent_core::{folder, session};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    mpsc, Arc, Condvar, LazyLock, Mutex,
};
use std::time::{Duration, Instant};
use zbus::{
    blocking::{proxy, Connection, MessageIterator, Proxy},
    proxy::CacheProperties,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

pub const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const CAST: &str = "org.freedesktop.portal.ScreenCast";
const CLIPBOARD: &str = "org.freedesktop.portal.Clipboard";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";

/// The devices a RemoteDesktop session drives, as the portal counts them.
pub const KEYBOARD: u32 = 1;
pub const POINTER: u32 = 2;
/// A ScreenCast source that is a whole monitor.
const MONITOR: u32 = 1;
/// The pointer sent beside the frames (its position and picture), never drawn into them.
const CURSOR_METADATA: u32 = 4;
/// Leave remembered until the user takes it back.
const UNTIL_REVOKED: u32 = 2;
/// Text as the clipboard names it, the plainest first.
const TEXT: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];

/// How long the user has to answer the desktop's dialog.
const ANSWER: Duration = session::ASKED_WITHIN;
/// How long the portal has to answer what shows no dialog.
const QUICK: Duration = Duration::from_secs(15);
/// How long an application has to take the text offered for a paste, and the clipboard to answer a read.
const TAKEN: Duration = Duration::from_secs(2);

/// The file the portal's token is kept in, in Kalino's folder.
const TOKEN: &str = "screen.token";

/// The token kept in Kalino's folder, if any.
pub fn kept_token() -> Option<String> {
    kept_token_in(&folder::kalino())
}

/// Keep the portal's newest token in Kalino's folder (or forget the old where there is none).
pub fn keep_token(token: Option<&str>) {
    keep_token_in(&folder::kalino(), token)
}

fn kept_token_in(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(TOKEN)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// The token in `dir`, readable by the user alone.
fn keep_token_in(dir: &Path, token: Option<&str>) {
    let file = dir.join(TOKEN);
    match token {
        Some(t) => {
            let _ = folder::private_folder(dir);
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            if let Ok(mut f) = options.open(&file) {
                let _ = f.write_all(t.as_bytes());
            }
        }
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
}

/// The monitor's stream: its PipeWire node, and its place and size as the portal says them.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub node: u32,
    pub position: Option<(i32, i32)>,
    pub size: (i32, i32),
    pub mapping_id: Option<String>,
}

/// Why a session could not be had.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// The user said no in the dialog, or closed it.
    No,
    /// No answer in time.
    Late,
    /// The portal or the bus failed, or said something this cannot read.
    Failed(String),
}

impl From<zbus::Error> for Refused {
    fn from(e: zbus::Error) -> Refused {
        Refused::Failed(e.to_string())
    }
}

/// The clipboard as the session sees it: the text Kalino offers (and whether that is the user's own, given back after a
/// paste), how many times it was taken, and what the owner offers now.
#[derive(Default)]
struct Clip {
    offer: Mutex<Option<String>>,
    theirs: AtomicBool,
    taken: AtomicU64,
    owner: Mutex<(Vec<String>, bool)>,          // the owner's types, and whether the owner is this session
    changed: Condvar,
}

/// One session, until it is dropped (closed) or the user ends it (the top bar's stop, the screen locked).
pub struct Session {
    conn: Connection,
    handle: OwnedObjectPath,
    pub stream: Stream,
    /// The devices the user let it drive (KEYBOARD, POINTER): none where "Allow Remote Interaction" was left off.
    pub devices: u32,
    /// Whether the user let it use the clipboard.
    pub clipboard: bool,
    eis: Option<Eis>,
    closed: Arc<AtomicBool>,
    clip: Arc<Clip>,
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

impl Session {
    /// A session on `conn`: one monitor seen with the pointer beside it, the keyboard and pointer driven, the
    /// clipboard asked for; restored without a dialog by `token` where it still holds. `asking` is told before a
    /// call that may show the dialog. The session, the PipeWire connection of its stream, and the token to keep.
    pub fn open(conn: Connection, token: Option<&str>, asking: &dyn Fn()) -> Result<(Session, OwnedFd, Option<String>), Refused> {
        let (mut session, pipe, new) = Self::start(conn.clone(), token, asking)?;
        let input = session.connect_eis();
        if session.closed() {
            return Err(Refused::Failed("desktop sharing ended during setup".into()));
        }
        session.eis = match input {
            Ok(eis) => eis,
            Err(_) => {
                // Once the portal may have handed out an EIS socket, Notify* is forbidden on this
                // session. Retry setup once on a fresh session, before any user input.
                drop(pipe);
                drop(session);
                return Self::start(conn, new.as_deref().or(token), asking);
            }
        };
        Ok((session, pipe, new))
    }

    // Ok(None) means this session can still use Notify*. A lost or malformed reply cannot establish that.
    fn connect_eis(&self) -> Result<Option<Eis>, String> {
        let stream = &self.stream;
        if !self.drives() || self.closed() || (stream.mapping_id.is_none() &&
            (stream.position.is_none() || stream.size.0 <= 0 || stream.size.1 <= 0)) {
            return Ok(None);
        }
        let Ok(remote) = plain(&self.conn, PATH, REMOTE) else { return Ok(None) };
        if remote.get_property::<u32>("version").unwrap_or(0) < 2 {
            return Ok(None);
        }
        let reply = remote.call("ConnectToEIS", &(self.path(), Options::new()));
        eis_socket(reply)?.map(|fd| Eis::connect(fd, stream, self.closed.clone())).transpose()
    }

    fn start(conn: Connection, token: Option<&str>, asking: &dyn Fn()) -> Result<(Session, OwnedFd, Option<String>), Refused> {
        let portal = Portal { conn: conn.clone() };
        let created = portal.request(REMOTE, "CreateSession", QUICK, |o| {
            o.insert("session_handle_token", Value::from(portal_token()));
            Body::Options
        })?;
        let handle = session_handle(&created)?;
        // heard from now on: the desktop tells a session the clipboard's owner as it starts
        let (closed, clip) = (Arc::<AtomicBool>::default(), Arc::<Clip>::default());
        listen(&conn, &handle, &closed, &clip);
        let started = (|| {
            portal.request(REMOTE, "SelectDevices", QUICK, |o| {
                o.insert("types", Value::from(KEYBOARD | POINTER));
                o.insert("persist_mode", Value::from(UNTIL_REVOKED));
                if let Some(t) = token {
                    o.insert("restore_token", Value::from(t.to_string()));
                }
                Body::Session(handle.clone())
            })?;
            portal.request(CAST, "SelectSources", QUICK, |o| {
                o.insert("types", Value::from(MONITOR));
                o.insert("multiple", Value::from(false));
                o.insert("cursor_mode", Value::from(CURSOR_METADATA));
                Body::Session(handle.clone())
            })?;
            // the clipboard is asked for before the start, and its switch is in the same dialog
            let _ = conn.call_method(Some(DESKTOP), PATH, Some(CLIPBOARD), "RequestClipboard",
                                     &(ObjectPath::from(&handle), Options::new()));
            asking();
            portal.request(REMOTE, "Start", ANSWER, |_| Body::Start(handle.clone()))
        })();
        let results = match started {
            Ok(r) => r,
            Err(e) => {
                close(&conn, &handle);
                return Err(e);
            }
        };
        let streams = results.get("streams").map(streams).unwrap_or_default();
        let Some(stream) = streams.into_iter().next() else {
            close(&conn, &handle);
            return Err(Refused::Failed("the portal started no stream".into()));
        };
        let devices = results.get("devices").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let clipboard = results.get("clipboard_enabled").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
        let new_token = results.get("restore_token").and_then(|v| <&str>::try_from(v).ok()).map(str::to_string);
        let fd: zbus::zvariant::OwnedFd = conn
            .call_method(Some(DESKTOP), PATH, Some(CAST), "OpenPipeWireRemote",
                         &(ObjectPath::from(&handle), Options::new()))
            .and_then(|m| m.body().deserialize().map_err(Into::into))
            .inspect_err(|_| close(&conn, &handle))?;
        Ok((Session { conn, handle, stream, devices, clipboard, closed, clip, eis: None }, fd.into(), new_token))
    }

    /// Whether the user ended the session (or it closed for another reason).
    pub fn closed(&self) -> bool {
        self.closed.load(SeqCst) || self.eis.as_ref().is_some_and(Eis::closed)
    }

    /// Whether it may drive the pointer and the keyboard both.
    pub fn drives(&self) -> bool {
        self.devices & (KEYBOARD | POINTER) == KEYBOARD | POINTER
    }

    pub fn input(&self) -> &'static str {
        if self.eis.is_some() { "eis" } else { "portal" }
    }

    pub fn preflight(&self, text: &str) -> Result<(), String> {
        self.eis.as_ref().map_or(Ok(()), |eis| eis.preflight(text))
    }

    pub fn check_paste(&self, combo: &[u32]) -> Result<(), String> {
        self.eis.as_ref().map_or(Ok(()), |eis| eis.check_paste(combo))
    }

    fn call<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.conn.call_method(Some(DESKTOP), PATH, Some(REMOTE), method, body).map(|_| ()).map_err(|e| e.to_string())
    }

    /// The pointer to (x, y) of the stream's frames.
    pub fn pointer(&self, x: f64, y: f64, frame: (f64, f64)) -> Result<(), String> {
        if let Some(eis) = &self.eis {
            return eis.motion(x / frame.0, y / frame.1);
        }
        self.call("NotifyPointerMotionAbsolute", &(self.path(), Options::new(), self.stream.node, x, y))
    }

    /// A button (evdev's code: 272 left, 273 right, 274 middle) down or up.
    pub fn button(&self, code: i32, down: bool) -> Result<(), String> {
        if let Some(eis) = &self.eis {
            return eis.button(code, down);
        }
        self.call("NotifyPointerButton", &(self.path(), Options::new(), code, u32::from(down)))
    }

    /// The wheel turned `steps` notches (down or right where more than none), on `axis` (0 up and down, 1 across).
    pub fn scroll(&self, axis: u32, steps: i32) -> Result<(), String> {
        if let Some(eis) = &self.eis {
            return eis.scroll(axis, steps);
        }
        self.call("NotifyPointerAxisDiscrete", &(self.path(), Options::new(), axis, steps))
    }

    /// A key by its keysym, down or up.
    pub fn key(&self, keysym: u32, down: bool) -> Result<(), String> {
        if let Some(eis) = &self.eis {
            return eis.key(keysym, down);
        }
        self.call("NotifyKeyboardKeysym", &(self.path(), Options::new(), keysym as i32, u32::from(down)))
    }

    fn path(&self) -> ObjectPath<'_> {
        ObjectPath::from(&self.handle)
    }

    /// The user's text on the clipboard now: what another application owns and offers as text, or what Kalino gave
    /// back (give_back) and still owns; None otherwise (nothing on it, a picture, or Kalino's own text, which is never
    /// read back: a read of the session's own offer hangs the portal, trials of 12-28).
    pub fn clipboard_text(&self) -> Option<String> {
        let (types, ours) = self.clip.owner.lock().unwrap().clone();
        if ours {
            return self.clip.theirs.load(SeqCst).then(|| self.clip.offer.lock().unwrap().clone()).flatten();
        }
        let mime = TEXT.iter().find(|t| types.iter().any(|o| o == *t))?;
        if !self.clipboard {
            return None;
        }
        let fd: zbus::zvariant::OwnedFd = self.conn
            .call_method(Some(DESKTOP), PATH, Some(CLIPBOARD), "SelectionRead", &(self.path(), *mime)).ok()?
            .body().deserialize().ok()?;
        read_within(fd.into(), TAKEN).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// Offer the user's own text again (after a paste), Kalino holding it for them.
    pub fn give_back(&self, text: &str) -> Result<(), String> {
        self.offer(text)?;
        self.clip.theirs.store(true, SeqCst);
        Ok(())
    }

    /// Offer `text` on the clipboard, and wait until the desktop has it as the owner's.
    pub fn offer(&self, text: &str) -> Result<(), String> {
        if !self.clipboard {
            return Err("the clipboard was not allowed for Kalino".into());
        }
        self.clip.theirs.store(false, SeqCst);
        *self.clip.offer.lock().unwrap() = Some(text.to_string());
        let mut options = Options::new();
        options.insert("mime_types", Value::from(TEXT.to_vec()));
        self.conn.call_method(Some(DESKTOP), PATH, Some(CLIPBOARD), "SetSelection", &(self.path(), options))
            .map_err(|e| e.to_string())?;
        let end = Instant::now() + TAKEN;
        let mut owner = self.clip.owner.lock().unwrap();
        while !owner.1 {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the desktop did not take the text for the clipboard".into());
            }
            owner = self.clip.changed.wait_timeout(owner, left).unwrap().0;
        }
        Ok(())
    }

    /// How many times an application has taken the text offered.
    pub fn taken(&self) -> u64 {
        self.clip.taken.load(SeqCst)
    }

    /// Wait until an application takes the text offered after `before` takings, for a while; whether it did.
    pub fn taken_after(&self, before: u64) -> bool {
        let end = Instant::now() + TAKEN;
        let mut owner = self.clip.owner.lock().unwrap();
        while self.taken() <= before {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            owner = self.clip.changed.wait_timeout(owner, left).unwrap().0;
        }
        true
    }
}

/// A session by its connection (its bus's id and its name there) and its handle.
type Key = (String, OwnedObjectPath);
/// The sessions open in this process: whether each has ended, and its clipboard (listen).
static OPEN: LazyLock<Mutex<HashMap<Key, (Arc<AtomicBool>, Arc<Clip>)>>> = LazyLock::new(Mutex::default);
/// The connections whose listeners are started.
static LISTENING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

/// A connection as Key names it.
fn bus_of(conn: &Connection) -> String {
    let name = conn.unique_name().map(|n| n.to_string()).unwrap_or_default();
    format!("{}{name}", conn.server_guid())
}

fn key(conn: &Connection, handle: &OwnedObjectPath) -> Key {
    (bus_of(conn), handle.clone())
}

/// The session of that handle on that connection, where it is open in this process.
fn open_one(conn: &Connection, handle: &OwnedObjectPath) -> Option<(Arc<AtomicBool>, Arc<Clip>)> {
    OPEN.lock().unwrap().get(&key(conn, handle)).cloned()
}

/// Hear a session's end and the clipboard's transfers and owners: the session kept among those open, the listeners
/// (a thread each, for every session on the connection) started with its first.
fn listen(conn: &Connection, handle: &OwnedObjectPath, closed: &Arc<AtomicBool>, clip: &Arc<Clip>) {
    let k = key(conn, handle);
    let first = LISTENING.lock().unwrap().insert(k.0.clone());
    OPEN.lock().unwrap().insert(k, (closed.clone(), clip.clone()));
    if first {
        listeners(conn);
    }
}

/// Every session open on that connection ended: the portal went (crashed or restarted), and its sessions with it,
/// which it no longer says.
fn all_ended(conn: &Connection) {
    let bus = bus_of(conn);
    let open: Vec<(Arc<AtomicBool>, Arc<Clip>)> = OPEN.lock().unwrap().iter()
        .filter(|(k, _)| k.0 == bus).map(|(_, v)| v.clone()).collect();
    for (closed, clip) in open {
        let _told = clip.owner.lock().unwrap();
        closed.store(true, SeqCst);
        clip.changed.notify_all();
    }
}

fn listeners(conn: &Connection) {
    let gone = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).sender("org.freedesktop.DBus")
        .and_then(|r| r.interface("org.freedesktop.DBus")).and_then(|r| r.member("NameOwnerChanged"))
        .and_then(|r| r.add_arg(DESKTOP)).map(|r| r.build());
    if let Ok(owners) = gone.and_then(|rule| MessageIterator::for_match_rule(rule, conn, None)) {
        let conn = conn.clone();
        std::thread::spawn(move || {
            for m in owners.flatten() {
                // the portal gone or replaced; its coming (no owner before) ends nothing, a session opened since least
                let went = m.body().deserialize::<(String, String, String)>().map_or(true, |(_, old, _)| !old.is_empty());
                if went {
                    all_ended(&conn);
                }
            }
        });
    }
    let ended = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(SESSION)
        .and_then(|r| r.member("Closed")).map(|r| r.build());
    if let Ok(ends) = ended.and_then(|rule| MessageIterator::for_match_rule(rule, conn, None)) {
        let conn = conn.clone();
        std::thread::spawn(move || {
            for m in ends.flatten() {
                let Some(path) = m.header().path().map(|p| OwnedObjectPath::from(p.to_owned())) else { continue };
                if let Some((closed, clip)) = open_one(&conn, &path) {
                    let _told = clip.owner.lock().unwrap();
                    closed.store(true, SeqCst);
                    clip.changed.notify_all();
                }
            }
        });
    }
    let Ok(p) = plain(conn, PATH, CLIPBOARD) else { return };
    if let Ok(transfers) = p.receive_signal("SelectionTransfer") {
        let conn = conn.clone();
        std::thread::spawn(move || {
            for m in transfers {
                let Ok((handle, _mime, serial)) = m.body().deserialize::<(OwnedObjectPath, String, u32)>() else {
                    continue;
                };
                let Some((_, clip)) = open_one(&conn, &handle) else { continue };
                let text = clip.offer.lock().unwrap().clone().unwrap_or_default();
                let wrote = write_to(&conn, &handle, serial, text.as_bytes());
                let _ = conn.call_method(Some(DESKTOP), PATH, Some(CLIPBOARD), "SelectionWriteDone",
                                         &(ObjectPath::from(&handle), serial, wrote));
                let _told = clip.owner.lock().unwrap();     // under the lock its waiters check under
                clip.taken.fetch_add(1, SeqCst);
                clip.changed.notify_all();
            }
        });
    }
    if let Ok(owners) = p.receive_signal("SelectionOwnerChanged") {
        let conn = conn.clone();
        std::thread::spawn(move || {
            for m in owners {
                let Ok((handle, options)) = m.body().deserialize::<(OwnedObjectPath, HashMap<String, OwnedValue>)>()
                else {
                    continue;
                };
                let Some((_, clip)) = open_one(&conn, &handle) else { continue };
                let types = options.get("mime_types").map(texts).unwrap_or_default();
                let ours = options.get("session_is_owner").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
                *clip.owner.lock().unwrap() = (types, ours);
                clip.changed.notify_all();
            }
        });
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        OPEN.lock().unwrap().remove(&key(&self.conn, &self.handle));
        close(&self.conn, &self.handle);
    }
}

/// End a session (the sharing icon goes from the top bar).
fn close(conn: &Connection, handle: &OwnedObjectPath) {
    let _ = conn.call_method(Some(DESKTOP), handle.as_str(), Some(SESSION), "Close", &());
}

/// A proxy that keeps no copy of properties (the portal's objects have none worth asking for).
fn plain<'a>(conn: &Connection, path: &'a str, interface: &'a str) -> zbus::Result<Proxy<'a>> {
    proxy::Builder::new(conn)
        .destination(DESKTOP)?
        .path(path)?
        .interface(interface)?
        .cache_properties(CacheProperties::No)
        .build()
}

/// The text written to the clipboard for one transfer: whether all of it went.
fn write_to(conn: &Connection, handle: &OwnedObjectPath, serial: u32, text: &[u8]) -> bool {
    let fd: Result<zbus::zvariant::OwnedFd, _> = conn
        .call_method(Some(DESKTOP), PATH, Some(CLIPBOARD), "SelectionWrite", &(ObjectPath::from(handle), serial))
        .and_then(|m| m.body().deserialize().map_err(Into::into));
    let Ok(fd) = fd else { return false };
    let mut file = std::fs::File::from(OwnedFd::from(fd));
    file.write_all(text).is_ok()
}

/// All a pipe gives until its end, within `limit`; None where it did not end in time.
fn read_within(fd: OwnedFd, limit: Duration) -> Option<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = std::fs::File::from(fd).read_to_end(&mut out);
        let _ = tx.send(read.map(|_| out));
    });
    rx.recv_timeout(limit).ok()?.ok()
}

/// The text types a clipboard owner offers, from its options' value (a list, or a list in a structure).
fn texts(v: &OwnedValue) -> Vec<String> {
    let as_list = |v: &Value| -> Option<Vec<String>> {
        match v {
            Value::Array(a) => Some(a.iter().filter_map(|s| <&str>::try_from(s).ok().map(str::to_string)).collect()),
            _ => None,
        }
    };
    match &**v {
        Value::Structure(s) => s.fields().first().and_then(as_list).unwrap_or_default(),
        other => as_list(other).unwrap_or_default(),
    }
}

// Reuse the session only when the portal explicitly declined the connection. In particular
// a bus timeout is also a MethodError, but the portal might already have switched to EIS.
fn eis_socket(reply: zbus::Result<zbus::zvariant::OwnedFd>) -> Result<Option<OwnedFd>, String> {
    match reply {
        Ok(fd) => Ok(Some(fd.into())),
        Err(zbus::Error::MethodError(name, _, _)) if matches!(name.as_str(),
            "org.freedesktop.DBus.Error.UnknownMethod" | "org.freedesktop.DBus.Error.NotSupported"
            | "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.portal.Error.NotAllowed"
            | "org.freedesktop.portal.Error.NotSupported") => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The streams a Start answer lists: each one's node, logical geometry and optional EIS mapping ID.
fn streams(v: &OwnedValue) -> Vec<Stream> {
    let Value::Array(all) = &**v else { return Vec::new() };
    let pair = |v: Option<&Value>| -> Option<(i32, i32)> {
        let Value::Structure(s) = v? else { return None };
        let [x, y] = s.fields() else { return None };
        Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?))
    };
    all.iter().filter_map(|s| {
        let Value::Structure(s) = s else { return None };
        let fields = s.fields();
        let node = u32::try_from(fields.first()?).ok()?;
        let Value::Dict(props) = fields.get(1)? else { return None };
        // each value of an a{sv} is a variant holding the value
        let get = |k: &str| props.iter().find(|(name, _)| <&str>::try_from(*name).is_ok_and(|n| n == k))
            .map(|(_, v)| match v { Value::Value(inner) => &**inner, other => other });
        let mapping_id = get("mapping_id").and_then(|v| <&str>::try_from(v).ok()).filter(|s| !s.is_empty())
            .map(str::to_string);
        Some(Stream { node, position: pair(get("position")), size: pair(get("size")).unwrap_or_default(), mapping_id })
    }).collect()
}

/// The session's path from CreateSession's answer (a string or a path).
fn session_handle(results: &HashMap<String, OwnedValue>) -> Result<OwnedObjectPath, Refused> {
    let v = results.get("session_handle").ok_or_else(|| Refused::Failed("no session handle".into()))?;
    let text = match &**v {
        Value::Str(s) => s.to_string(),
        Value::ObjectPath(p) => p.to_string(),
        _ => return Err(Refused::Failed("a session handle of another type".into())),
    };
    OwnedObjectPath::try_from(text).map_err(|e| Refused::Failed(e.to_string()))
}

/// A token of the agent's own for a request or a session: its process and a count.
fn portal_token() -> String {
    static MADE: AtomicU64 = AtomicU64::new(0);
    format!("kalino{}_{}", std::process::id(), MADE.fetch_add(1, SeqCst))
}

/// What a request call carries besides its options.
enum Body {
    Options,
    Session(OwnedObjectPath),
    Start(OwnedObjectPath),
}

/// Calls the portal answers on a Request object.
struct Portal {
    conn: Connection,
}

impl Portal {
    /// Call `method` with the options `fill` writes (it says what else the call carries), and wait up to `wait` for
    /// the request's answer: its results, or why there are none.
    fn request(&self, iface: &str, method: &str, wait: Duration, fill: impl FnOnce(&mut Options) -> Body)
               -> Result<HashMap<String, OwnedValue>, Refused> {
        let token = portal_token();
        let sender = self.conn.unique_name().ok_or_else(|| Refused::Failed("no name on the bus".into()))?;
        let path = format!("{PATH}/request/{}/{token}", sender.trim_start_matches(':').replace('.', "_"));
        let request = plain(&self.conn, &path, REQUEST)?;
        let mut answers = request.receive_signal("Response")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(answers.next());
        });
        let mut options = Options::new();
        options.insert("handle_token", Value::from(token.clone()));
        let sent = match fill(&mut options) {
            Body::Options => self.conn.call_method(Some(DESKTOP), PATH, Some(iface), method, &(options,)),
            Body::Session(h) => self.conn.call_method(Some(DESKTOP), PATH, Some(iface), method,
                                                      &(ObjectPath::from(&h), options)),
            Body::Start(h) => self.conn.call_method(Some(DESKTOP), PATH, Some(iface), method,
                                                    &(ObjectPath::from(&h), "", options)),
        };
        sent?;
        let answer = match rx.recv_timeout(wait) {
            Ok(Some(m)) => m,
            Ok(None) => return Err(Refused::Failed("the portal's answers ended".into())),
            Err(_) => {
                let _ = self.conn.call_method(Some(DESKTOP), path.as_str(), Some(REQUEST), "Close", &());
                return Err(Refused::Late);
            }
        };
        let (code, results): (u32, HashMap<String, OwnedValue>) = answer.body().deserialize()?;
        match code {
            0 => Ok(results),
            1 => Err(Refused::No),
            _ => Err(Refused::Failed(format!("{method} ended ({code})"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_stream_coordinates_do_not_identify_the_origin() {
        let stream = |props: Options<'_>| {
            let value = OwnedValue::try_from(Value::from(vec![(42u32, props)])).unwrap();
            streams(&value).pop().unwrap()
        };
        let mut props = Options::from([("size", Value::from((1600i32, 900i32)))]);
        assert_eq!(stream(props.clone()).position, None);
        props.insert("position", Value::from((0i32, 0i32)));
        props.insert("mapping_id", Value::from("monitor"));
        let s = stream(props);
        assert_eq!(s.mapping_id.as_deref(), Some("monitor"));
        assert_eq!((s.position, s.size), (Some((0, 0)), (1600, 900)));
    }

    #[test]
    fn only_a_declined_eis_request_allows_notify_on_the_same_session() {
        let call = zbus::Message::method_call(PATH, "ConnectToEIS").unwrap().build(&()).unwrap();
        let reply = |name: &str| {
            let message = zbus::Message::error(&call.header(), name).unwrap().build(&"test").unwrap();
            eis_socket(Err(zbus::Error::from(message)))
        };
        assert!(reply("org.freedesktop.DBus.Error.UnknownMethod").unwrap().is_none());
        assert!(reply("org.freedesktop.portal.Error.NotAllowed").unwrap().is_none());
        assert!(reply("org.freedesktop.DBus.Error.NoReply").is_err());
        assert!(eis_socket(Err(zbus::Error::Failure("invalid reply".into()))).is_err());
    }
}
