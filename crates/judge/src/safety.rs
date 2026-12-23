//! Checks on a proposed step before anything is shown or sent. The port of Python's kalino/judge/safety.py.
//!
//! The first release sends, deletes or pays only as a step the user was asked about and answered, the model then
//! taking that very step (see same_act, same_step). For presses and clicks the check reads the control's own label
//! and value; the model's label for the step counts only where nothing reads the control it acts on. Selecting or
//! opening a file is never blocked for what the file is called.

use fancy_regex::Regex;
use kalino_base::lang::{self, tr};
use kalino_base::protocol::{step_parts, Element, Json, Step};
use kalino_base::{keys, py};
use serde_json::Value;
use std::sync::OnceLock;

pub const CONTROL_ROLES: &[&str] = &["AXButton", "AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXLink",
    "AXMenuBarItem",
    // the same controls as AT-SPI names them on Linux
    "push button", "toggle button", "menu item", "check menu item", "radio menu item", "link", "menu"];

/// The kinds of act a step is asked about before it runs (kalino start --dangerously-skip-approvals leaves some or
/// all out, the core's asks), each found by its words in every language: English counts whole, in its forms and with
/// "re" in front (Resend, repay; "Eraser tool", "payload", "sender" and "Deleted Items" name no such act); Chinese
/// wherever it is.
pub const ACT_KINDS: &[&str] = &["send", "delete", "pay"];

fn found(kind: &str) -> &'static Regex {
    static KINDS: OnceLock<Vec<Regex>> = OnceLock::new();
    let all = KINDS.get_or_init(|| ACT_KINDS.iter().map(|k| lang::pattern(k, &[])).collect());
    let i = ACT_KINDS.iter().position(|k| *k == kind).unwrap_or_else(|| panic!("no kind of act {kind:?}"));
    &all[i]
}

/// What a kind of act is called in the user's language.
pub fn kind_name(kind: &str) -> String {
    match kind {
        "send" => tr("sending", &[]),
        "delete" => tr("deleting", &[]),
        "pay" => tr("paying", &[]),
        _ => panic!("no kind of act {kind:?}"),
    }
}

/// A command that takes files or a disk away for good, typed where a shell would run it: at the start of a line, or
/// after sudo, a pipe or another command ("npm run build && rm -rf dist"; "a farm" and "--rm" name none). Python's
/// pattern, written without its verbose layout.
fn erases() -> &'static Regex {
    static ERASES: OnceLock<Regex> = OnceLock::new();
    ERASES.get_or_init(|| {
        let commands = [
            r"(?:rm|rmdir|shred|unlink)[ \t]+[^\s;&|]+(?:[ \t]+[^\s;&|]+)*",
            r"git[ \t]+(?:clean[ \t]+-\w*f|reset[ \t]+--hard)[^\n;&|]*",
            r"find[ \t][^\n;|]*-delete",
            r"dd[ \t][^\n;|]*\bof=\S+",
            r"mkfs\S*[^\n;&|]*",
            r"diskutil[ \t]+erase\w*[^\n;&|]*",
            r"(?:del|erase|rd)[ \t]+[^\n;&|]*",
            r"format[ \t]+[a-z]:",
            r"(?:Remove-Item|ri)[ \t][^\n;|]*",
        ];
        Regex::new(&format!(r"(?mi)(?:^|[;&|(`]|\bsudo\b)[ \t$>#%]*({})", commands.join("|"))).expect("the pattern")
    })
}

/// The command a text would erase with, as the pattern finds it.
pub fn erasing(text: &str) -> Option<String> {
    let caps = erases().captures(text).ok().flatten()?;
    caps.get(1).map(|m| m.as_str().to_string())
}

/// Screen units: a click this close to the one asked about clicks the same thing.
pub const NEAR: f64 = 24.0;

/// The kind of act a shortcut does ("" for none): cmd, which models call super as well, with a delete key deletes in
/// Finder and many apps, and with shift and D sends in Mail; cmd or ctrl with Enter sends in mail and chat apps.
pub fn act_of(combo: &str) -> &'static str {
    let parts: Vec<&str> = combo.split('+').collect();
    let (key, held) = parts.split_last().map_or(("", &[][..]), |(k, h)| (*k, h));
    let cmd = held.iter().any(|h| *h == "cmd" || *h == "super");
    if key == "enter" && (cmd || held.contains(&"ctrl")) || key == "d" && cmd && held.contains(&"shift") {
        return "send";
    }
    if (key == "backspace" || key == "delete") && cmd {
        "delete"
    } else {
        ""
    }
}

/// Whether a refusal is for the act the user answered about: the answer lets that act through, once.
pub fn same_act(why: &str, yes: &str) -> bool {
    !why.is_empty() && py::casefold(why) == py::casefold(yes)
}

/// A number as Python's math.dist takes it: an int, a float or a bool.
fn coordinate(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        other => other.as_f64(),
    }
}

/// Whether two steps do the same: the same kinds on the same target with the same keys and text, each click within
/// NEAR of the other's (a model asked again aims at the same control a few points off).
pub fn same_step(a: &Step, b: &Step) -> bool {
    let (pa, pb) = (step_parts(&a.kind, &a.args), step_parts(&b.kind, &b.args));
    if a.kind != b.kind || a.target != b.target || pa.len() != pb.len() {
        return false;
    }
    let rest = |x: &Json| Value::Object(x.iter().filter(|(k, _)| *k != "x" && *k != "y").map(|(k, v)| (k.clone(), v.clone())).collect());
    for ((ka, xa), (kb, xb)) in pa.iter().zip(&pb) {
        if ka != kb || !py::same(&rest(xa), &rest(xb)) || xa.contains_key("x") != xb.contains_key("x") {
            return false;
        }
        if let (Some(x1), Some(x2)) = (xa.get("x"), xb.get("x")) {
            let zero = Value::from(0);
            let point = |x: &Value, p: &Json| Some((coordinate(x)?, coordinate(p.get("y").unwrap_or(&zero))?));
            let (Some((ax, ay)), Some((bx, by))) = (point(x1, xa), point(x2, xb)) else { return false };
            if (ax - bx).hypot(ay - by) > NEAR {
                return false;
            }
        }
    }
    true
}

/// Why this step may not run in this release, or "" if it may. Steps run together are refused if any is. `words`:
/// whether the model's own words for the step count (its label, the name it gives what it clicks), as they must where
/// nothing reads the control under a click. Where the desktop reads it, the control decides: a click that selects a
/// chart to delete it next ("Let me first delete the old chart by clicking on it") deletes nothing, and the button or
/// menu item that deletes is checked when it is clicked. `asks`: the kinds of act asked about (ACT_KINDS).
pub fn refuse(step: &Step, element: Option<&Element>, words: bool, asks: &[&str]) -> String {
    match step.kind.as_str() {
        "seq" => {                      // each act in it is named: a yes to the batch is a yes to them all
            let whys: Vec<String> = step_parts(&step.kind, &step.args).into_iter()
                .map(|(kind, args)| refuse(&Step { kind, args, label: step.label.clone(), ..Step::default() }, element, words, asks))
                .filter(|w| !w.is_empty()).collect();
            whys.join(&tr(", ", &[]))
        }
        "keys" => {
            let combo = keys::combo(&step.args.get("combo").map_or(String::new(), py::str_of));
            let act = act_of(&combo);
            if asks.contains(&act) { tr("the keys {combo}", &[("combo", &combo)]) } else { String::new() }
        }
        "type" => {
            let text = step.args.get("text").map_or(String::new(), py::str_of);
            let erased = if asks.contains(&"delete") { erasing(&text) } else { None };
            erased.map_or(String::new(), |m| tr("“{text}”", &[("text", m.trim())]))
        }
        "press" | "click" => {
            let mut texts = Vec::new();
            if words {
                texts.push(step.label.clone());
                texts.push(step.args.get("name").filter(|v| py::truthy(v)).map_or(String::new(), py::str_of));
            }
            if let Some(e) = element.filter(|e| CONTROL_ROLES.contains(&e.role.as_str())) {
                texts.push(e.label.clone());
                texts.push(e.value.clone());
            }
            for text in &texts {
                for kind in asks {
                    if let Ok(Some(m)) = found(kind).find(text) {
                        return tr("“{text}”", &[("text", m.as_str())]);
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}
