//! One action as the host sends it: {"kind": ..., "target": ..., "args": {...}, "window": ...}, the fields of the core's
//! Action that say what to do, and for one that presses keys the window they are for (none: any). Geometry is in the screen's logical units (what Windows calls device-independent pixels)
//! from the primary screen's top left.

use crate::wire::{self, bad, Error, Json};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Action {
    pub kind: String,
    pub target: String,
    pub args: Json,
    /// the window its keys are for, as /focus names windows: it runs only with that window in front ("" for any)
    pub window: String,
}

/// The kinds of action, every one the agents run. The last five of the first twelve act on what the screen shows, in
/// screen pixels: click (x, y, optional button left|right|middle and count 1 to 3), move (x, y), drag (to x, y from
/// where the pointer is), type (text at the focus), scroll (amount, up is positive; optional axis "h"), and wait
/// (seconds). seq runs several of the others one after another as one action (a reply that made several calls): args
/// {"steps": [{"kind": ..., "args": {...}}, ...]}, read through steps here and the core's step_parts.
pub const KINDS: &[&str] = &["activate_app", "open_with", "press", "select", "set_value", "keys", "click", "move",
    "drag", "type", "scroll", "wait", "key_down", "key_up", "mouse_down", "mouse_up", "seq"];

/// The args each kind needs. A click, mouse_down or mouse_up without x and y happens where the pointer is.
pub fn needs(kind: &str) -> &'static [&'static str] {
    match kind {
        "activate_app" | "open_with" => &["app"],
        "set_value" => &["value"],
        "keys" => &["combo"],
        "move" | "drag" => &["x", "y"],
        "type" => &["text"],
        "scroll" => &["amount"],
        "wait" => &["seconds"],
        "key_down" | "key_up" => &["key"],
        _ => &[],
    }
}

/// Steps whose keys reach whatever window is in front: they go only with the window they are for in front (the core
/// runtime's held_from, and the agent itself right before it presses them, told that window in the action it is sent:
/// Action's window).
pub const PRESSES: [&str; 5] = ["type", "keys", "key_down", "key_up", "set_value"];

/// Actions that can send text. Only the backend knows whether a particular
/// stroke reached the application. This bounds which actions can report it.
pub fn may_write_text(kind: &str, args: &Json) -> bool {
    let key = match kind {
        "type" => return true,
        "keys" => "combo",
        "key_down" => "key",
        "click" | "mouse_down" | "mouse_up" | "move" | "drag" | "scroll" => "hold",
        _ => return false,
    };
    let Some(keys) = wire::string(args.get(key)) else { return false };
    // Match the agent's trimming and aliases. A previous key_down may still
    // supply a modifier for paste or Unicode composition.
    let keys = keys.to_ascii_lowercase();
    let shortcut = keys.split('+').any(|k| matches!(k.trim(),
        "ctrl" | "control" | "cmd" | "command" | "alt" | "opt" | "option" | "altgr"
        | "super" | "meta" | "win" | "windows" | "start"));
    (!shortcut && (keys == "+" || keys.ends_with("++"))) || keys.split('+').any(|part| {
        let k = part.trim();
        matches!(k, "v" | "u" | "ins" | "insert") || (!shortcut &&
            (k.chars().count() == 1 && !k.starts_with(char::is_control)
                || matches!(k, "space" | "spacebar") || (k.is_empty() && part.contains(' '))))
    })
}

/// The most wheel notches one scroll goes, either way: a scroll asked for more goes this far, and the answer to POST
/// /run says how far (SCROLLED).
pub const MOST_NOTCHES: i64 = 50;
/// The key of POST /run's answer that says how many notches a scroll cut short went (signed as asked); left out when it
/// went as far as asked.
pub const SCROLLED: &str = "scrolled";

/// The notches a scroll of `amount` goes: as asked, MOST_NOTCHES at most either way.
pub fn notches(amount: i64) -> i64 {
    amount.clamp(-MOST_NOTCHES, MOST_NOTCHES)
}

/// Whether a kind needs a target: an element ref from the last observation (those aimed at an element, the core's
/// ELEMENT_BOUND), or open_with's file.
pub fn targeted(kind: &str) -> bool {
    matches!(kind, "press" | "select" | "set_value" | "open_with")
}

impl Action {
    pub fn new(kind: &str, target: &str, args: Json) -> Action {
        Action { kind: kind.into(), target: target.into(), args, window: String::new() }
    }

    fn loose(v: &Value) -> Option<Action> {
        let d = v.as_object()?;
        let mut a = Action::new(d.get("kind")?.as_str().unwrap_or(""), d.get("target").and_then(Value::as_str).unwrap_or(""),
            d.get("args").and_then(Value::as_object).cloned().unwrap_or_default());
        a.window = d.get("window").and_then(Value::as_str).unwrap_or("").into();
        Some(a)
    }

    /// An action from its JSON form, checked as the protocol checks a step.
    pub fn from_json(v: &Value) -> Result<Action, Error> {
        let a = match v.as_object().filter(|d| d.get("kind").map_or(false, Value::is_string)) {
            Some(_) => Action::loose(v).unwrap(),
            None => return bad(r#"an action is {"kind": ..., "args": {...}}"#),
        };
        a.check()?;
        Ok(a)
    }

    fn check(&self) -> Result<(), Error> {
        if !KINDS.contains(&self.kind.as_str()) {
            return bad(format!("unknown action {}", self.kind));
        }
        if self.kind == "seq" {
            let parts = self.steps();
            if parts.is_empty() {
                return bad("seq without steps");
            }
            for s in &parts {
                if s.kind == "seq" || targeted(&s.kind) {
                    return bad(format!("{} cannot run in a seq", s.kind));
                }
                s.check()?;
            }
            return Ok(());
        }
        if targeted(&self.kind) && self.target.is_empty() {
            return bad(format!("{} needs a target", self.kind));
        }
        let missing: Vec<&str> = needs(&self.kind).iter().copied().filter(|k| !self.args.contains_key(*k)).collect();
        if !missing.is_empty() {
            return bad(format!("{} needs args {:?}", self.kind, missing));
        }
        Ok(())
    }

    /// What the action runs, in order: the steps of a seq, or the action itself.
    pub fn steps(&self) -> Vec<Action> {
        if self.kind != "seq" {
            return vec![self.clone()];
        }
        self.args.get("steps").and_then(Value::as_array).map_or(Vec::new(), |s| s.iter().filter_map(Action::loose).collect())
    }

    pub fn number(&self, key: &str) -> Option<f64> {
        wire::number(self.args.get(key))
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.number(key).map(|n| n.round() as i64)
    }

    pub fn string(&self, key: &str) -> Option<String> {
        wire::string(self.args.get(key))
    }

    /// How far the last of its scrolls that went less far than asked went (notches); None when every one went as far.
    pub fn cut_short(&self) -> Option<i64> {
        self.steps().iter().filter(|s| s.kind == "scroll").filter_map(|s| s.int("amount"))
            .filter(|n| notches(*n) != *n).last().map(notches)
    }

    /// The point the action aims at, when it names one; None means where the pointer is.
    pub fn point(&self) -> Option<(f64, f64)> {
        Some((self.number("x")?, self.number("y")?))
    }
}
