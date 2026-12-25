//! Words: what users say to stop or go on, and the lines the core shows about steps and runs.
//!
//! Stopping cannot wait for a planner: a stop phrase is heard in the words while they are being said, and the core
//! pauses at once. The phrases are in the language file (lang), each language's own; users are understood in every
//! language the file has, and the lines the core shows are in the user's language (lang's tr).

use crate::lang::{self, in_language, tr};
use crate::protocol::{step_parts, Json};
use crate::{places, py};
use fancy_regex::{Captures, Regex};
use serde_json::Value;
use std::sync::OnceLock;

/// Alternatives for a regex, the longest first, so a phrase wins over a shorter one inside it; a phrase in letters
/// matches whole words only ("wait" stops, "waiting" does not).
fn phrases(words: &[String]) -> String {
    let mut sorted: Vec<&String> = words.iter().collect();
    sorted.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    let each = sorted.iter().map(|w| {
        let w = fancy_regex::escape(w);
        if w.is_ascii() { format!(r"\b{w}\b") } else { w.into_owned() }
    });
    each.collect::<Vec<_>>().join("|")
}

/// The patterns the words are read with, made once.
struct Heard {
    /// Heard mid-sentence, these stop whatever is under way; words after them go on as a corrected request. A
    /// correction ("that's wrong") stops too. Each takes along the words that only close it and ask nothing (a particle
    /// that ends a Chinese sentence, "wait a sec", "stop it"), and sounds ("stop, um"): left after it, they read as
    /// words said after the stop, a request.
    stop: Regex,
    /// A stop said on its own, a clause by itself, once or over and over ("stop stop stop"), with the words that close
    /// it: inside other words it stops nothing ("stop the music" is a request).
    lone_stop: Regex,
    /// Words that hold a stop phrase and stop nothing: "don't stop", and Chinese questions that ask "right?" (which has
    /// "wrong" in it) or "should it click?". Taken for a stop, a request that ends on one would wait for "continue".
    no_stop: Regex,
    filler: Regex,
    /// Sounds that are no words: interjections a recogniser writes down, and a cough or a breath it heard as a stop.
    sounds: Regex,
    middle: Regex,
    right: Regex,
    clicked: Regex,
}

fn heard() -> &'static Heard {
    static HEARD: OnceLock<Heard> = OnceLock::new();
    HEARD.get_or_init(|| {
        let marks = lang::marks(&["comma", "list comma", "semicolon", "colon", "sentence end", "ellipsis"]);
        let punct = format!(r"\s{}", fancy_regex::escape(&marks));
        let compile = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
        let closing = format!("(?:[{punct}]*(?:{}|{}))*", lang::pattern("after stop", &[]).as_str(),
                              lang::pattern("sound", &[]).as_str());
        Heard {
            stop: compile(&format!("(?:{}){closing}", phrases(&lang::words("stop")))),
            lone_stop: compile(&format!(r"(?:^|(?<=[{punct}]))(?:{})+{closing}(?=$|[{punct}])",
                                        phrases(&lang::words("lone stop")))),
            no_stop: lang::pattern("no stop", &[]),
            filler: compile(&format!("[{punct}]+")),
            sounds: lang::pattern("sound", &[]),
            middle: lang::pattern("middle-click", &[]),
            right: lang::pattern("right-click", &[]),
            clicked: lang::pattern("click on", &[]),
        }
    })
}

/// The words users say to go on.
pub fn resume_phrases() -> Vec<String> {
    lang::words("resume")
}

/// The folders users name: the recognizer is told their names.
pub const FOLDERS: &[&str] = &["~/Downloads", "~/Desktop", "~/Documents"];

pub fn norm(text: &str) -> String {
    text.to_lowercase()
}

/// Where each match of a pattern ends, as Python's finditer finds them (a pattern that cannot be run on the text
/// finds no more).
fn ends(r: &Regex, text: &str) -> Vec<usize> {
    r.find_iter(text).map_while(Result::ok).map(|m| m.end()).collect()
}

/// The words alone: lower case, without punctuation and spacing, which a recognizer changes as it goes.
pub fn bare(text: &str) -> String {
    heard().filler.replace_all(&norm(text), "").into_owned()
}

/// The text in lower case, the words that hold a stop phrase and stop nothing blanked out.
fn heard_for_stops(text: &str) -> String {
    heard().no_stop.replace_all(&norm(text), |c: &Captures| " ".repeat(c[0].chars().count())).into_owned()
}

/// How many stop phrases the text contains: a phrase that is also a stop said on its own counts once.
pub fn count_stops(text: &str) -> usize {
    let t = heard_for_stops(text);
    let mut at = ends(&heard().stop, &t);
    at.extend(ends(&heard().lone_stop, &t));
    at.sort_unstable();
    at.dedup();
    at.len()
}

/// The text with stop phrases and punctuation removed.
pub fn strip_stops(text: &str) -> String {
    let t = heard_for_stops(text);
    let unstopped = heard().stop.replace_all(&t, "").into_owned();
    bare(&heard().lone_stop.replace_all(&unstopped, ""))
}

/// What was said after the last stop phrase, punctuation removed; all of it if there is none.
pub fn after_last_stop(text: &str) -> String {
    let t = heard_for_stops(text);
    let cut = ends(&heard().stop, &t).into_iter().chain(ends(&heard().lone_stop, &t)).max().unwrap_or(0);
    bare(&t[cut..])
}

/// The speaker's last words were a stop phrase, so whatever came before them waits.
pub fn ends_on_stop(text: &str) -> bool {
    count_stops(text) > 0 && after_last_stop(text).is_empty()
}

/// No words to act on: nothing, or only sounds (um, a cough) and punctuation.
pub fn says_nothing(text: &str) -> bool {
    let lowered = norm(text);
    let spaced = heard().filler.replace_all(&lowered, " ");
    heard().sounds.replace_all(&spaced, "").split_whitespace().next().is_none()
}

/// The whole utterance is a resume word, such as "continue".
pub fn is_resume(text: &str) -> bool {
    let said = bare(text);
    resume_phrases().iter().any(|p| bare(p) == said)
}

/// How the overlay names bringing an app forward.
pub fn switch_label(app: &str) -> String {
    tr("Switch to {app}", &[("app", &lang::called(app, ""))])
}

/// What the planner says after one request's max_calls steps: the user's "continue" goes on with it.
pub fn steps_line(n: usize) -> String {
    tr("That's {n} steps on this; say “continue” to keep going.", &[("n", &n.to_string())])
}

/// How far a long reply (protocol's Long) has come: `text` written so far, the text to type when `typing`, else its
/// words; `done`, all of it; `cut`, stopped before it was done. A step that only took a while to work out, its reply
/// back with nothing written to show, says it is worked out: the line is rewritten where it is, and «working this
/// step out» would otherwise stay there as if it still were (Python's says nothing then).
pub fn writing_line(text: &str, typing: bool, done: bool, cut: bool) -> String {
    let lines = (text.matches('\n').count() + 1).to_string();
    let chars = text.chars().count().to_string();
    if done {
        return if typing {
            tr("Wrote what to type: {lines} lines.", &[("lines", &lines)])
        } else if !text.is_empty() {
            tr("Wrote the reply: {chars} characters.", &[("chars", &chars)])
        } else {
            tr("Worked it out.", &[])
        };
    }
    if cut {
        return if text.is_empty() {
            tr("Stopped partway.", &[])
        } else if typing {
            tr("Stopped partway: {lines} lines written.", &[("lines", &lines)])
        } else {
            tr("Stopped partway: {chars} characters written.", &[("chars", &chars)])
        };
    }
    if text.is_empty() {
        return tr("Working this step out; it takes a while. What you say meanwhile I'll take once it's done.", &[]);
    }
    if typing {
        tr("Writing what to type: {lines} lines so far. What you say meanwhile I'll take once this step is done.",
            &[("lines", &lines)])
    } else {
        tr("Writing the reply: {chars} characters so far. What you say meanwhile I'll take once it's done.",
            &[("chars", &chars)])
    }
}

/// A long reply's line while it has only thought, nothing of it written yet: what the user says starts its step again,
/// with their words (the core's thinking).
pub fn thinking_line() -> String {
    tr("Thinking this step over. Say something and I'll start again with it.", &[])
}

/// A long reply's line once it is given up and its step goes on: the step is planned again (the user's words, another
/// window in front, no answer in time).
pub fn started_again_line() -> String {
    tr("Starting this step again.", &[])
}

/// The lines of a text as Python's str.splitlines cuts it: at a new line, a carriage return or both, and at the
/// other characters Python counts as line ends.
fn split_lines(text: &str) -> Vec<&str> {
    const ENDS: &[char] = &['\n', '\r', '\u{0b}', '\u{0c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}'];
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(ENDS) {
        out.push(&rest[..i]);
        let skip = if rest[i..].starts_with("\r\n") { 2 } else { rest[i..].chars().next().map_or(1, char::len_utf8) };
        rest = &rest[i + skip..];
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// The last `n` lines of `text` with words on them, each cut to `width` characters.
pub fn last_lines(text: &str, n: usize, width: usize) -> String {
    let kept: Vec<&str> = split_lines(text).into_iter().filter(|s| !s.trim().is_empty()).map(str::trim_end).collect();
    let cut = |s: &str| {
        if s.chars().count() <= width {
            s.to_string()
        } else {
            s.chars().take(width.saturating_sub(1)).collect::<String>() + "…"
        }
    };
    kept[kept.len().saturating_sub(n)..].iter().map(|s| cut(s)).collect::<Vec<_>>().join("\n")
}

/// Why the core stopped a run that goes round.
pub fn round_line(p: usize, n: usize) -> String {
    if p == 1 {
        tr("Did the same step {n} times in a row", &[("n", &n.to_string())])
    } else {
        tr("Did the same {p} steps {n} times in a row", &[("p", &p.to_string()), ("n", &n.to_string())])
    }
}

// How a planner on a priced API ends a session it may not go on with: the sum approved for paid calls is spent, or
// the model declined the request.

pub fn spend_limit_line() -> String {
    tr("The spending cap for this API is reached; stopping here. To go on, raise the cap (the menu, or kalino login \
        <provider> --cap).", &[])
}

pub fn no_credit_line() -> String {
    tr("The API says this account has no credit left: add credit with the provider, or pick another model in the \
        menu. Stopping here.", &[])
}

pub fn key_refused_line() -> String {
    tr("The API does not take this key. Run kalino login in another terminal to give another, then ask again.", &[])
}

pub fn refused_line() -> String {
    tr("The model refused this request.", &[])
}

pub fn plan_limit_line() -> String {
    tr("The ChatGPT plan's allowance for now is used up; stopping here.", &[])
}

pub fn plan_refused_line() -> String {
    tr("The ChatGPT plan doesn't let this app use it (it takes Plus or Pro, and allowing the plan when signing in); \
        stopping here.", &[])
}

/// What kept a model from answering, as protocol's Planned.error names it to the core. Any other error there is one
/// that says no more to the user than that no usable answer came; as it came, it is in the trace.
pub struct Trouble;

impl Trouble {
    /// no way to a hosted model
    pub const NETWORK: &'static str = "network";
    /// nothing answers where the user's own model server should be
    pub const DOWN: &'static str = "down";
    /// the request went out, and nothing came back
    pub const TIMEOUT: &'static str = "timeout";
    /// turned away for now: too many requests, or overloaded
    pub const BUSY: &'static str = "busy";
    /// it failed on the model's side
    pub const BROKE: &'static str = "broke";
    /// the key is not taken
    pub const KEY: &'static str = "key";
    /// the model takes no pictures, and every request carries the screen
    pub const BLIND: &'static str = "blind";
}

/// What went wrong with the model, in a few words. `server`: the address of the user's own model server, "" for a
/// hosted model.
pub fn trouble_line(trouble: &str, server: &str) -> String {
    match trouble {
        Trouble::NETWORK => tr("The network did not come back", &[]),
        Trouble::DOWN => tr("Nothing answers at {server}", &[("server", server)]),
        Trouble::TIMEOUT => tr("The model did not answer", &[]),
        Trouble::BUSY => tr("The model's side is too busy", &[]),
        Trouble::BROKE => tr("The model's side failed", &[]),
        Trouble::KEY => tr("The key was not taken", &[]),
        Trouble::BLIND => tr("This model cannot see screenshots", &[]),
        _ => tr("The model gave no usable answer", &[]),
    }
}

/// Before the model is asked again: what happened, and what comes next. `seconds`: until then, or for a model that
/// did not answer how long it was waited for. None for a trouble the model is not asked again after.
pub fn again_line(trouble: &str, seconds: f64, server: &str) -> Option<String> {
    let n = (seconds.round_ties_even() as i64).to_string();
    Some(match trouble {
        Trouble::NETWORK => tr("The network is down; I will go on once it is back.", &[]),
        Trouble::DOWN => tr("Nothing answers at {server}. I will go on once your model server is up.", &[("server", server)]),
        Trouble::TIMEOUT => tr("The model has not answered in {seconds} seconds; asking it once more.", &[("seconds", &n)]),
        Trouble::BUSY => tr("The model's side is too busy; trying again in {seconds} seconds.", &[("seconds", &n)]),
        Trouble::BROKE => tr("The model's side failed; trying again in {seconds} seconds.", &[("seconds", &n)]),
        _ => return None,
    })
}

/// Once the model is asked no more: what happened, and what the user can do about it.
pub fn gave_up_line(trouble: &str, server: &str) -> String {
    if trouble == Trouble::KEY {
        return key_refused_line();
    }
    if trouble == Trouble::BLIND {
        return tr("This model cannot see screenshots, so it cannot work here. Run kalino login in another terminal to \
                   pick one that can, then ask again.", &[]);
    }
    let how = match trouble {
        Trouble::NETWORK => tr("Say “continue” once it is back.", &[]),
        Trouble::DOWN => tr("Start your model server, then say “continue”.", &[]),
        Trouble::TIMEOUT if !server.is_empty() => {
            tr("See whether {server} still runs, then say “continue”.", &[("server", server)])
        }
        _ => tr("Say “continue” to try again, or run kalino login in another terminal to pick another model.", &[]),
    };
    tr("{what}, so I stopped. {how}", &[("what", &trouble_line(trouble, server)), ("how", &how)])
}

/// The question that offers candidates.
pub fn choose_prompt(n: usize, what: &str, names: &str) -> String {
    let listed = if names.is_empty() { String::new() } else { tr(": {names}", &[("names", names)]) };
    tr("Found {n} {what}{listed}. Which one?", &[("n", &n.to_string()), ("what", what), ("listed", &listed)])
}

/// Who a line of a run's timeline comes from, as the trace prints it.
pub struct Who;

impl Who {
    pub const USER: &'static str = "user";
    pub const CORE: &'static str = "core";
    pub const MODEL: &'static str = "model";
    pub const EXECUTOR: &'static str = "executor";
    pub const OVERLAY: &'static str = "overlay";
    pub const ASSISTANT: &'static str = "assistant";
    pub const BRIDGE: &'static str = "bridge";
    pub const NETWORK: &'static str = "network";
    pub const JUDGE: &'static str = "judge";
    pub const SCREEN: &'static str = "screen";
    pub const RUNTIME: &'static str = "runtime";
}

/// A paid API's model Kalino has no prices for: it cannot keep its spending under the cap, so it is not used.
pub fn unpriced_line<S: AsRef<str>>(model: &str, like: &[S]) -> String {
    let like = if like.is_empty() {
        String::new()
    } else {
        format!(": {}", like.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(&tr(", ", &[])))
    };
    let file = places::prices_file().display().to_string();
    tr("Kalino has no prices for the model {model}, so it cannot keep its spending under the cap; pick one it has \
        prices for{like}", &[("model", model), ("like", &like)])
        + &tr("; or give the prices of {model} in {file}, input and output in US dollars per million tokens",
              &[("model", model), ("file", &file)])
}

pub fn sign_in_failed_line(why: &str) -> String {
    tr("Not signed in: {why}", &[("why", why)])
}

pub fn typed_line(text: &str) -> String {
    format!("typed: {}", py::repr_str(text))
}

pub fn cancel_plan_line(request: &str) -> String {
    format!("cancel planning {request}")
}

pub fn drop_line(request: &str, reason: &str) -> String {
    format!("drop the reply to {request} ({reason})")
}

/// The trace's line for a second look at a task the model called done (protocol's CheckDone).
pub fn done_check_line(request: &str, seconds: f64, done: bool, why: &str, error: &str) -> String {
    let found = if !error.is_empty() {
        format!("no answer ({error}), let through")
    } else if done {
        "nothing against it".into()
    } else {
        format!("against it: {why}")
    };
    format!("second look {request} in {seconds:.2}s: {found}")
}

/// The trace's line for a reading of the user's answer to a step put to them (protocol's CheckYes).
pub fn yes_check_line(request: &str, seconds: f64, yes: bool, act: &str, answer: &str, error: &str) -> String {
    let error = if error.is_empty() { String::new() } else { format!(", {error}") };
    format!("{request} took {seconds:.2}s: {} to {act} ({}){error}", if yes { "yes" } else { "no" }, py::repr_str(answer))
}

/// A text of at most 16 characters, cut with an ellipsis.
fn short(text: &str) -> String {
    if text.chars().count() <= 16 {
        text.to_string()
    } else {
        text.chars().take(15).collect::<String>() + "…"
    }
}

/// str() of an arg, or of the default when the step has none.
fn arg(args: &Json, key: &str, default: &str) -> String {
    args.get(key).map_or(default.to_string(), py::str_of)
}

/// str() of an arg that may be falsy (None, "", 0), "" then.
fn arg_or_nothing(args: &Json, key: &str) -> String {
    args.get(key).filter(|v| py::truthy(v)).map_or(String::new(), py::str_of)
}

/// What the overlay says about a step: the step's own line when it is in the user's language (the user's words, or a
/// planner that writes that language), else the step in a few words; the overlay's ring shows where it lands.
pub fn caption(kind: &str, _target: &str, args: &Json, label: &str) -> String {
    if !label.is_empty() && in_language(label) {
        return label.to_string();
    }
    match kind {
        "open_with" => tr("Open with {app}", &[("app", &lang::called(&arg(args, "app", ""), ""))]),
        "press" => tr("Press", &[]),
        "select" => tr("Select", &[]),
        "set_value" => tr("Fill in “{value}”", &[("value", &short(&arg(args, "value", "")))]),
        _ => step_words(kind, args),
    }
}

/// What the overlay's status line adds to Done: the planner's last words when they are in the user's language. Words
/// in another language stay in the conversation and the trace; the status line keeps to the user's.
pub fn closing(text: &str) -> String {
    if !text.is_empty() && in_language(text) {
        text.to_string()
    } else {
        String::new()
    }
}

/// The mouse button the words say to click with ("middle" or "right"); "" when they name none, or both.
pub fn button_said(text: &str) -> &'static str {
    let said = |r: &Regex| r.is_match(text).unwrap_or(false);
    match (said(&heard().middle), said(&heard().right)) {
        (true, false) => "middle",
        (false, true) => "right",
        _ => "",
    }
}

/// What the words say is clicked, by its name in quotes (click on "Save"); "" when they give none.
pub fn thing_clicked(text: &str) -> String {
    let Ok(Some(m)) = heard().clicked.captures(text) else { return String::new() };
    (1..m.len()).filter_map(|i| m.get(i)).map(|g| g.as_str()).find(|g| !g.is_empty()).unwrap_or("").trim().to_string()
}

/// A step as the terminal names it: what was done, in a few words; by the model's own line where a click does not say
/// what it is on, when that line is in the user's language.
pub fn did_line(kind: &str, target: &str, args: &Json, label: &str) -> String {
    let unnamed = step_parts(kind, args).iter().any(|(k, a)| k == "click" && arg_or_nothing(a, "name").trim().is_empty());
    if unnamed && !label.is_empty() && in_language(label) {
        label.to_string()
    } else {
        caption(kind, target, args, "")
    }
}

/// float() of an arg as Python reads it: a number, a bool, or a string of one.
fn float_of(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().replace('_', "").parse().ok(),
        _ => None,
    }
}

/// A step in a few words, for the overlay and captions when the model gave none of its own.
pub fn step_words(kind: &str, args: &Json) -> String {
    let mut parts = step_parts(kind, args);
    let kinds: Vec<&str> = parts.iter().map(|(k, _)| k.as_str()).collect();
    if let Some(down) = kinds.iter().position(|k| *k == "mouse_down") {
        if let Some(up) = kinds[down..].iter().position(|k| *k == "mouse_up") {      // held and moved: a drag
            parts.splice(down..=down + up, [("drag".to_string(), Json::new())]);
        }
    }
    let out: Vec<String> = parts.iter().map(|(k, a)| match k.as_str() {
        "click" => {
            let count = a.get("count").map_or(Some(1), |v| py::int_of(v).ok());
            let did = match (count, arg(a, "button", "left").as_str()) {
                (Some(2), _) => tr("Double-click", &[]),
                (Some(3), _) => tr("Triple-click", &[]),
                (_, "right") => tr("Right-click", &[]),
                (_, "middle") => tr("Middle-click", &[]),
                _ => tr("Click", &[]),
            };
            let name = arg_or_nothing(a, "name").trim().to_string();
            if name.is_empty() { did } else { tr("{did} “{name}”", &[("did", &did), ("name", &short(&name))]) }
        }
        "type" => tr("Type “{text}”", &[("text", &short(arg(a, "text", "").trim()))]),
        "keys" | "key_down" | "key_up" => {
            let key = a.get("combo").map_or_else(|| arg(a, "key", ""), py::str_of);
            let line = match k.as_str() {
                "keys" => tr("Press {key}", &[]),
                "key_down" => tr("Hold {key}", &[]),
                _ => tr("Release {key}", &[]),
            };
            py::format(&line, &[("key", &key)])
        }
        "activate_app" => switch_label(&arg(a, "app", "")),
        "scroll" => {
            let amount = a.get("amount").map_or(Some(0.0), float_of).unwrap_or(0.0);
            if amount > 0.0 { tr("Scroll up", &[]) } else { tr("Scroll down", &[]) }
        }
        "move" => tr("Move the mouse", &[]),
        "drag" => tr("Drag", &[]),
        "wait" => tr("Wait for the screen", &[]),
        "mouse_down" => tr("Press the mouse button", &[]),
        "mouse_up" => tr("Release the mouse button", &[]),
        other => other.to_string(),
    }).collect();
    out.join(&tr(", ", &[]))
}
