//! What every other part leans on: the agent's errors, plain JSON values as the host sends them, the clocks, and what
//! the HTTP between the two is held to (the agent's port, the most a head takes, the bodies that are not JSON).

use serde_json::{Map, Value};
use std::fmt;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub type Json = Map<String, Value>;

#[derive(Debug, Clone)]
pub enum Error {
    /// The request is wrong: 400.
    Bad(String),
    /// This desktop cannot do it now (a window gone, no microphone): 200 with "ok": false.
    Unable(String),
    /// An action's target names no control the last readings of the list gave (the agent's controls::Refs): 200 with
    /// "ok": false and "stale": true, by which the host knows to do the step again without the ref.
    Stale(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Bad(why) | Error::Unable(why) | Error::Stale(why) => f.write_str(why),
        }
    }
}

pub fn bad<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Bad(why.into()))
}

pub fn unable<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Unable(why.into()))
}

/// The key of an answer to an action whose target the last readings of the list did not give (Error::Stale):
/// "stale": true.
pub const STALE: &str = "stale";

/// Relative budget for a Wayland /run request, including time spent waiting
/// for earlier requests. Bound even a client that requests an excessive wait.
pub const INPUT_BUDGET_MS: &str = "input_budget_ms";
pub const MAX_INPUT_MS: u64 = 300_000;

/// An input action may have changed the field. Stop the batch without replaying the input.
pub const INPUT_UNCERTAIN: &str = "input_uncertain";
/// Distinguish a possibly applied write from other reasons for an unknown action result.
pub const CHECK_INPUT: &str = "Do not repeat the input. Check the field before continuing.";

pub fn input_uncertain(why: impl fmt::Display) -> Error {
    Error::Unable(format!("{INPUT_UNCERTAIN}: {why}"))
}

/// A ref the last readings of the list did not give (Error::Stale).
pub fn stale<T>(r: &str) -> Result<T, Error> {
    Err(Error::Stale(format!("no element {r} in the last readings")))
}

/// A number, or a string that reads as one.
pub fn number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// true, a number other than 0, or "1", "true", "yes".
pub fn flag(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map_or(false, |x| x != 0.0),
        Some(Value::String(s)) => text_flag(s),
        _ => false,
    }
}

/// A query's value as a flag.
pub fn text_flag(s: &str) -> bool {
    matches!(s.to_lowercase().as_str(), "1" | "true" | "yes")
}

/// A string, or any other value written out (a number given for a text).
pub fn string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Linux session choice shared by the launcher and agent. XWayland sets DISPLAY too.
/// An explicit X11 session wins over a leftover WAYLAND_DISPLAY.
pub fn wayland(session: &str, display: &str) -> bool {
    session.eq_ignore_ascii_case("wayland") || (!session.eq_ignore_ascii_case("x11") && !display.is_empty())
}

pub fn wayland_here() -> bool {
    let var = |name| std::env::var(name).unwrap_or_default();
    cfg!(target_os = "linux") && wayland(&var("XDG_SESSION_TYPE"), &var("WAYLAND_DISPLAY"))
}

/// Use two independent grants only when explicitly requested.
pub fn separate_wayland_grants() -> bool {
    std::env::var("KALINO_WAYLAND_SEPARATE").as_deref() == Ok("1")
}

/// Offer multiple monitors by default. Only the portal decides which are shared.
pub fn wayland_multi_monitor() -> bool {
    allow_multiple_monitors(std::env::var_os("KALINO_WAYLAND_MULTI").as_deref())
}

fn allow_multiple_monitors(setting: Option<&std::ffi::OsStr>) -> bool {
    // Preserve explicit 0 and the previous single-stream behavior for unrecognized values.
    setting.is_none_or(|value| value == "1")
}

#[test]
fn wayland_offers_multiple_monitors_unless_restricted() {
    use std::ffi::OsStr;
    assert!(allow_multiple_monitors(None));
    assert!(allow_multiple_monitors(Some(OsStr::new("1"))));
    for value in ["0", "", "invalid"] {
        assert!(!allow_multiple_monitors(Some(OsStr::new(value))));
    }
}

pub fn wayland_prompt() -> &'static str {
    // A portal can return an entire workspace as one stream, even when
    // SelectSources.multiple is false and no monitor picker is shown.
    match (separate_wayland_grants(), wayland_multi_monitor()) {
        (true, true) => "All monitors may be shared. Check the selection, then allow remote interaction in the second dialog",
        (false, true) => "All monitors may be shared. Check the selection before allowing remote interaction",
        (true, false) => "All monitors may be shared. Select one if offered, then allow remote interaction in the second dialog",
        (false, false) => "All monitors may be shared. Select one if offered and allow remote interaction",
    }
}

/// kalino-agent's port unless started with --port (the core's AGENT_PORT is this one).
pub const PORT: u16 = 28765;

/// The key the user taps to be heard unless they chose another (the setting listen_key): right Control, as Windows'
/// virtual-key code, which the Linux and Windows agents' trigger reads; on a Mac right Command, as its virtual key code.
pub const RIGHT_CTRL: u16 = 0xA3;
pub const RIGHT_COMMAND: u16 = 54;

/// A Mac's function keys F1 to F20, by their virtual key codes.
const MAC_F_KEYS: [u16; 20] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71,
                               0x6A, 0x40, 0x4F, 0x50, 0x5A];

/// A key the user may tap to be heard, by the English name its agent's menu gives it, for whoever shows it to say in
/// the user's language ("Key code {code}" for a key with no name, its {code} to fill in); a function key's name, such
/// as F5, is the same in every language. `mac`: the code is a Mac's virtual key code (the Mac app names them so too,
/// in KalinoCore's TriggerKey), else Windows' virtual-key code, which the Linux agent reads as well.
pub fn key_name(mac: bool, code: u16) -> std::borrow::Cow<'static, str> {
    let named = if mac {
        match code {
            0x3D => "Right Option",
            0x3A => "Left Option",
            RIGHT_COMMAND => "Right Command",
            0x37 => "Left Command",
            0x3C => "Right Shift",
            0x38 => "Left Shift",
            0x3E => "Right Control",
            0x3B => "Left Control",
            0x3F => "Fn",
            0x6E => "Menu key",
            _ => match MAC_F_KEYS.iter().position(|&f| f == code) {
                Some(i) => return format!("F{}", i + 1).into(),
                None => "Key code {code}",
            },
        }
    } else {
        match code {
            RIGHT_CTRL => "Right Ctrl",
            0xA2 => "Left Ctrl",
            0xA5 => "Right Alt",
            0xA4 => "Left Alt",
            0xA1 => "Right Shift",
            0xA0 => "Left Shift",
            0x5C => "Right Win",
            0x5B => "Left Win",
            0x5D => "Menu key",
            0x70..=0x87 => return format!("F{}", code - 0x6F).into(),
            _ => "Key code {code}",
        }
    };
    named.into()
}

/// The most bytes a request's line and its headers may take, and an answer's (the host's link reads no more either).
pub const HEAD_MOST: usize = 64 * 1024;

/// The bodies that are not JSON: the squares that changed since a picture (GET /observe?tiles=1: the JSON, a newline,
/// then the squares as one PNG), and the pictures as they change (GET /watch).
pub const SQUARES: &str = "application/x-kalino-squares";
pub const PICTURES: &str = "application/x-kalino-pictures";

pub fn encode(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_else(|_| br#"{"ok": false, "error": "an answer that is not JSON"}"#.to_vec())
}

/// A request's body: an object, or nothing at all.
pub fn decode(bytes: &[u8]) -> Result<Json, Error> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Json::new());
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(m)) => Ok(m),
        _ => bad("the body is not a JSON object"),
    }
}

/// Bytes as standard base64 with padding, as a picture goes inside the JSON.
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Seconds on a clock that only goes forward, from the first time it is asked.
pub fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Seconds since 1970, as the agent says when the user's hand last moved.
pub fn epoch() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Seconds to the millisecond, as the agent reports them.
pub fn rounded(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

/// Seconds as milliseconds to a tenth, as the agent reports how long its parts took.
pub fn millis(seconds: f64) -> f64 {
    (seconds * 10000.0).round() / 10.0
}

/// The wall clock, ISO 8601 with the offset, to the second.
pub fn wall_clock() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The time zone's IANA name.
pub fn time_zone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into())
}
