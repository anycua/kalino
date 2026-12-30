//! What the core asks of a desktop it drives: what every desktop does (observe, focused_id, execute), and what one may
//! do besides, each said by serves(its name) (an agent that lists its routes in /health serves only those). A desktop
//! that does not do a thing answers it the way the core takes as "nothing here": no controls, no hand, no inbox.

use crate::link::Fault;
use kalino_base::exceptions::Exception;
use kalino_base::protocol::{Action, Element, Observation, Show};
use kalino_wire::wire::Json;
use serde_json::Value;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

/// What a desktop notes of each action or look for the run's record (Desktop::waits, rests): an object a step for as
/// long as the session lasts, each held as its JSON text. Read back, the objects are the ones noted. A session of
/// thousands of steps holds thousands of them, and as text one takes about a tenth of the memory of the object (a
/// wait's, about 120 bytes to 990; Python's desktops keep the objects).
#[derive(Default)]
pub struct Notes(Mutex<Vec<Box<str>>>);

impl Notes {
    pub fn note(&self, what: &Json) {
        let text = serde_json::to_string(what).unwrap_or_else(|_| "{}".into());     // a map of JSON values: always text
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(text.into_boxed_str());
    }

    /// Every object noted, in order.
    pub fn all(&self) -> Vec<Json> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|t| serde_json::from_str(t).unwrap_or_default())
            .collect()
    }
}

/// What went wrong with a desktop.
#[derive(Debug)]
pub enum Trouble {
    /// The link to it: down, too slow, refused or garbled.
    Link(Fault),
    /// A picture of the screen that cannot be read or put back together.
    Picture(String),
    /// An answer without something it must carry.
    Missing(String),
    /// An answer with a value that cannot be read (a number that is none).
    Value(String),
    /// An answer that does not say what it should.
    Answer(String),
}

impl Trouble {
    /// The name of the exception Python's core raises for the same trouble (its type's __name__), as the runtime
    /// writes it before the words: the link's own (Fault::kind), ValueError for a picture or a value that cannot be
    /// read, KeyError for something an answer lacks, RuntimeError for an answer that says the wrong thing.
    pub fn kind(&self) -> &'static str {
        match self {
            Trouble::Link(f) => f.kind(),
            Trouble::Picture(_) | Trouble::Value(_) => Exception::ValueError.name(),
            Trouble::Missing(_) => Exception::KeyError.name(),
            Trouble::Answer(_) => Exception::RuntimeError.name(),
        }
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Trouble::Link(e) => write!(f, "{e}"),
            Trouble::Picture(why) | Trouble::Missing(why) | Trouble::Value(why) | Trouble::Answer(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Trouble {}

impl From<Fault> for Trouble {
    fn from(e: Fault) -> Trouble {
        Trouble::Link(e)
    }
}

impl From<std::io::Error> for Trouble {
    fn from(e: std::io::Error) -> Trouble {
        Trouble::Link(Fault::Link(e))
    }
}

/// How an action went and why. The executor also recognizes STALE and INPUT_UNCERTAIN below.
pub type Outcome = (String, String);

/// What an action's outcome says when the control its target named is one the agent no longer knows: nothing was done,
/// and the step may go again without the target (the agent's `stale`).
pub use kalino_wire::wire::STALE;

/// An input action may have changed the field. Stop the batch without replaying the input.
pub use kalino_wire::wire::INPUT_UNCERTAIN;

/// The front window's controls as the agent reads them now, with no picture: what it read, whether its cap or its
/// time cut the reading short, and the window and app in front.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Controls {
    pub elements: Vec<Element>,
    pub partial: bool,
    pub focused: String,
    pub frontmost: String,
}

pub fn done() -> Outcome {
    ("done".into(), String::new())
}

/// Failed, with the last 300 characters of why.
pub fn failed(why: &str) -> Outcome {
    let n = why.chars().count();
    ("failed".into(), why.chars().skip(n.saturating_sub(300)).collect())
}

/// The methods a desktop may have beyond observe, focused_id and execute, by name.
pub const EXTRAS: &[&str] = &["execute_look", "settled", "elements_at", "near", "user_hand", "user_escapes", "show",
    "chat", "subtitle", "voice", "listen", "hears", "inbox", "providers", "sign_in", "elements"];

pub trait Desktop: Send + Sync {
    fn observe(&self, obs_id: &str, t: f64) -> Result<Observation, Trouble>;

    /// The focused window's id, "" when none has the focus.
    fn focused_id(&self) -> Result<String, Trouble>;

    /// The focused window's id and the app it is of, "" for an app the desktop does not say: what came up after a
    /// shortcut or Enter is the batch's only where it is of the app the keys went to (live's held_from).
    fn focused(&self) -> Result<(String, String), Trouble> {
        Ok((self.focused_id()?, String::new()))
    }

    /// A launch request can return before the target application has a window.
    /// Such a desktop needs a new observation and plan before the next step.
    fn observe_after_launch(&self) -> bool { false }

    /// Runs one action and, with `rest`, waits for the screen to come to rest.
    fn execute(&self, a: &Action, rest: bool) -> Result<Outcome, Trouble>;

    /// Whether it does `name`, one of EXTRAS.
    fn serves(&self, name: &str) -> bool;

    /// Runs one action and looks at the screen as soon as it has taken effect, before it has come to rest (settled()
    /// then says whether it moved on from that look); a desktop that cannot runs it as execute() does, with no look.
    fn execute_look(&self, a: &Action, _obs_id: &str, _t: f64) -> Result<(Outcome, Option<Observation>), Trouble> {
        Ok((self.execute(a, true)?, None))
    }

    /// Once the screen has come to rest after the last look: whether it moved on from what the look showed.
    fn settled(&self) -> Result<bool, Trouble> {
        Ok(true)
    }

    /// The controls at a point of the screen, the deepest first, up to their window.
    fn elements_at(&self, _x: f64, _y: f64) -> Result<Vec<Element>, Trouble> {
        Ok(Vec::new())
    }

    /// What says something within `reach` points of a point of the screen, with its frame.
    fn near(&self, _x: f64, _y: f64, _reach: f64) -> Result<Vec<Element>, Trouble> {
        Ok(Vec::new())
    }

    /// The front window's controls as read now, with no picture; None from a desktop that does not read them (it
    /// does not serve "elements"). One that does gives them with every picture too, their refs kept from one reading
    /// to the next while the controls are there.
    fn elements(&self) -> Result<Option<Controls>, Trouble> {
        Ok(None)
    }

    /// What near() reads, read for no longer than `budget` where the desktop can be held to one, and whether the
    /// reading ended before all of the reach was read (the wire's controls::PARTIAL). One that knows no budget reads as
    /// near() does.
    fn near_within(&self, x: f64, y: f64, reach: f64, _budget: Duration) -> Result<(Vec<Element>, bool), Trouble> {
        Ok((self.near(x, y, reach)?, false))
    }

    /// How many times the user's hand moved while the desktop was not acting, and how many of those took over;
    /// answered once the first is more than `after` (at once for -1). None where nothing counts them.
    fn user_hand(&self, _after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        Ok(None)
    }

    /// How many times the user pressed Esc, and how many of those were Esc twice; as user_hand answers. None where
    /// nothing hears keys.
    fn user_escapes(&self, _after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        Ok(None)
    }

    /// The core's overlay content.
    fn show(&self, _e: &Show) -> Result<(), Trouble> {
        Ok(())
    }

    /// A line in the conversation panel on the screen.
    fn chat(&self, _who: &str, _text: &str, _key: &str, _detail: &str, _tone: &str) {}

    /// The subtitle at the bottom of the screen: the words heard so far.
    fn subtitle(&self, _text: &str) {}

    /// Whether the user is speaking.
    fn voice(&self, _speaking: bool) {}

    /// The pictures of a desktop that pushes the screen as it changes (an agent's /watch stream): coming (`on`: the user
    /// has begun to speak, a look will follow, and its picture is there by then) or not (the run waits for the user:
    /// the agent takes no picture meanwhile). A look while they do not come starts them again and waits for the first.
    fn pictures(&self, _on: bool) {}

    /// Start or stop hearing the user; a stop with `unless_within` leaves them heard if they asked to be in the last
    /// that many seconds.
    fn listen(&self, _on: bool, _unless_within: Option<f64>) -> Result<(), Trouble> {
        Ok(())
    }

    /// Whether the user is heard as it stands.
    fn hears(&self) -> Result<bool, Trouble> {
        Ok(true)
    }

    /// Whether the user is heard as it stands, and whether all the time, or because they asked (a tap of the talk key,
    /// whose double tap switches between the two): (hears, always). One with no such switch hears them all the time,
    /// when it hears them at all.
    fn ear(&self) -> Result<(bool, bool), Trouble> {
        Ok((self.hears()?, true))
    }

    /// What the user did in the desktop's menu since event `after`: (the last event's number, the events).
    fn inbox(&self, _after: i64) -> Result<Option<(i64, Vec<Value>)>, Trouble> {
        Ok(None)
    }

    /// The providers the user can pick and the model in use, for the desktop's menu.
    fn providers(&self, _status: &Value) -> Result<(), Trouble> {
        Ok(())
    }

    /// Kalino's settings as the core keeps them (the config message's items), and the language it speaks now (as its
    /// setting lang has it), for the desktop's window and its agent.
    fn config(&self, _items: &Value, _language: &str) -> Result<(), Trouble> {
        Ok(())
    }

    /// Opens a sign-in page in the browser on the desktop's machine.
    fn sign_in(&self, _url: &str, _port: u16, _path: &str) -> Result<(), Trouble> {
        Err(Trouble::Answer("this desktop opens no sign-in page".into()))
    }

    /// What the desktop can and may do, as its agent says.
    fn health(&self) -> Result<Json, Trouble> {
        Ok(Json::new())
    }

    /// Done with it: what runs on its own for it stops.
    fn close(&self) {}

    /// Per action: how long it waited, whether the screen changed, and the like.
    fn waits(&self) -> Vec<Json> {
        Vec::new()
    }

    /// Per look: the answer once the screen had come to rest.
    fn rests(&self) -> Vec<Json> {
        Vec::new()
    }

    /// Per reading of the controls under a click: how long it took (ms), when said.
    fn lookups(&self) -> Vec<Value> {
        Vec::new()
    }
}

/// Bytes from standard base64 (padding optional), as a picture comes inside JSON.
pub fn unbase64(text: &str) -> Result<Vec<u8>, Trouble> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let body = clean.strip_suffix(b"==").or_else(|| clean.strip_suffix(b"=")).unwrap_or(&clean);
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    for group in body.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in group.iter().enumerate() {
            n |= value(c).ok_or_else(|| Trouble::Picture("a picture that is not base64".into()))? << (18 - 6 * i);
        }
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        match group.len() {
            4 => out.extend_from_slice(&bytes),
            3 => out.extend_from_slice(&bytes[..2]),
            2 => out.push(bytes[0]),
            _ => return Err(Trouble::Picture("a picture that is not base64".into())),
        }
    }
    Ok(out)
}
