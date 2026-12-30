//! What a planner is (Planner), and what every planner tells its model besides the screen: the user's words as heard so
//! far and whether they are still coming, the date on the machine being driven, what became of the last actions; the
//! record of each request a planner makes, for the trace; and what they do alike with a reply: numbers, waits and
//! points read from calls.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use fancy_regex::Regex;
use kalino_base::exceptions::Exception;
use kalino_base::frames::{data_url, picture_size, shrunk};
use kalino_base::lang;
use kalino_base::lexicon::{button_said, step_words};
use kalino_base::protocol::{period, step_parts, CheckDone, CheckYes, Decision, Element, Json, Observation, Plan, Record,
                            Step, Words, RAN_IN_PART};
use kalino_base::protocol::{not_known, not_known_of, ran_in_part, ran_in_part_of, Since, CONTROL, REF, ROLE, UNTIL};
use kalino_base::py;
use kalino_models::api::{self, ApiError};
use kalino_models::chatgpt::APP_NAME;
use kalino_models::reply::CUT_SHORT;
use kalino_wire::controls::{secret, ELEMENTS};
use kalino_wire::wire::CHECK_INPUT;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::LazyLock;

// An open microphone hears more than what is said to Kalino. Told each utterance as an instruction, and only that some
// may not be for it, a model answers or acts on nearly all of them: the rule says what to do with talk, and each
// utterance comes as heard (OVERHEARD). Told only of things to do and questions, a model took words to itself for talk
// with others: a "hello", and a question about what it was, got stay_quiet.
pub const SPEECH_TEXT: &str = "# Speech\n\n\
    The microphone is always on, and what it hears is transcribed: my words to you, and also my talk with other people, \
    on the phone or in the room. Tell them apart by what they ask for:\n\
    - Something to be done on this computer, however briefly said, or a question about it or for a fact, is for you: it \
    is what I want now, and where it differs from what I asked before, it is what counts.\n\
    - Words to you yourself, such as a greeting, your name or a question about you, are for you too: answer them in one \
    short sentence.\n\
    - Anything else is not for you, even when you could answer it: call `stay_quiet`, with no words. Never chat.";
pub const OVERHEARD: &str = "Heard, maybe not for you: ";
// CoreConfig.early "probe" or "model": the words still being spoken are planned from, and (model) the step chosen from
// them runs at once. A model not told so takes half a sentence for the whole request.
pub const ALONGSIDE_TEXT: &str = "While I am still speaking, the instruction shows the words heard so far, marked as \
    such; the rest arrives with a later screenshot and may add to or change the request. Each action you choose is \
    carried out at once, even while I am still speaking. Work alongside my speech: start a step as soon as the words \
    heard so far make it clear, before I finish the sentence, and use `wait` only when the next step depends on words \
    not yet heard. While I am still speaking, `wait` waits for more of my words.";
pub const STILL_SPEAKING: &str = "(The user is still speaking; this is what has been heard so far.)";
pub const DONE_SPEAKING: &str = "(The user has finished speaking.)";
/// Seconds one wait may take.
pub const LONGEST_WAIT: f64 = 10.0;
// The screen goes on changing while the assistant works: asked to do something once a reply has come, a model not told
// so does it at once, or ends the task before the reply is there.
pub const WATCH_TEXT: &str = "The screen changes on its own: when my request depends on something that has not \
    happened yet, use `wait` and look again until it happens, then act on it; end only when nothing I asked for is \
    still to come.";
// Several calls of one reply run as one action (as_action); a model not told so makes one call a reply and waits a
// round for each: it types, and presses enter in its next reply.
pub const BATCH_TEXT: &str = "Calls in one reply run one after another, and the next screenshot shows the screen after \
    the last of them: put several in one reply when the later ones do not need to see what the earlier ones bring up.";
pub const NOT_EXECUTED: &str = "Not executed: an earlier computer action in this turn failed.";
// What the model hears of a step that waits for the user's yes (judge's safety refused it). Told only that the step
// did not run, a model goes on trying it while the user asks for other things.
pub const REFUSED: &str = "That step waits for the user's yes ({reason}): this assistant sends, deletes, pays or buys \
    only when the user says yes to that step, and has asked the user. Take it again only if the user says yes; \
    otherwise go on with what the user asks next.";

// Before a model's word that the task is done goes to the user, a request of its own, with nothing of the
// conversation, reads the user's words and the screen as it is: at the end of its work a model sees what it meant to
// make, and asked afresh about the same screenshot the same model says what is there.
pub const CHECK_QUESTION: &str = "The user asked for this on the computer:\n{words}\n\n\
    The assistant says it is done. The screenshot shows the screen now. Does anything on the screen plainly go \
    against what the user asked for, such as the wrong thing made or a visible part of it missing? A setting, file \
    or result the screen does not show is no reason: count it as fine.\n\
    Answer yes or no on the first line. After yes, say on the second line, in a few words and in the language the \
    user spoke, what goes against it.";
/// What the model hears with the next screenshot when the check found its task not done.
pub const UNFINISHED: &str = "A second look at this screen, against the user's words, finds it not done as asked: {why}";
// The user's words after a step was put to them are read by a request of their own: a "no, don't delete it" stops the
// step whatever the acting model does next. Asked with the words the user saw: told only what the step means, a model
// reads a plain yes to it as a no.
pub const YES_QUESTION: &str = "An assistant operating a computer for the user was about to take this step: {step}\n\
    It stopped and asked the user:\n{asked}\nThe user answered:\n{answer}\n\n\
    Does the answer say yes to that step? Answer yes or no on the first line.";
// Words heard with nothing going on are read by a request of their own for whether they were said to Kalino at all.
// The model that acts is there to help, and answers much of the talk it hears whatever it is told; asked only this,
// the same model tells the two apart.
pub const TALK_QUESTION: &str = "A user works at a computer with a voice assistant that carries out what they say on \
    it and answers their questions, about what is on the screen too. The microphone is always on. It heard: \
    \u{201c}{words}\u{201d}\n\
    Who was this said to? 1: the assistant. 2: another person, or nobody. Answer 1 or 2.";
// Asked of every ending, with thinking where the server bounds it: told to act once something happens, a model may say
// that it has not happened yet and end, or call an order done before it is filled.
pub const REPLY_QUESTION: &str = "The user asked for this on the computer:\n{words}\n\n\
    The assistant has stopped and said to the user:\n{reply}\n\n\
    The screenshot shows the screen now. Is anything the user asked for still left for the assistant to do, or still \
    to watch for on the screen before acting on it? A question the assistant put to the user that the user's words do \
    not already answer, or a step only the user can take, is no reason.\n\
    Answer yes or no on the first line. After yes, say on the second line, in a few words and in the language the \
    user spoke, what is still to do or watch for.";
/// An earlier screenshot, as a conversation goes on without it.
pub const COLLAPSED: &str = "This screenshot has been collapsed.";

/// A recognizer's sentence ends, dropped from words still coming (Heard::get).
fn end_marks() -> &'static str {
    static MARKS: LazyLock<String> = LazyLock::new(|| lang::marks(&["sentence end"]));
    &MARKS
}

/// What is trimmed around a second look's yes or no, and what follows it.
fn trim_marks() -> &'static str {
    static MARKS: LazyLock<String> = LazyLock::new(|| format!(" *#-{}", lang::marks(&["colon", "comma", "sentence end"])));
    &MARKS
}

fn strip<'a>(s: &'a str, chars: &str) -> &'a str {
    s.trim_matches(|c: char| chars.contains(c))
}

/// Python's str.splitlines(): the lines, without their ends.
pub fn lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(['\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}']);
        let Some(i) = end else {
            out.push(rest);
            break;
        };
        out.push(&rest[..i]);
        let after = if rest[i..].starts_with("\r\n") { i + 2 } else { i + rest[i..].chars().next().map_or(1, char::len_utf8) };
        rest = &rest[after..];
    }
    out
}

/// A regex, built once.
fn re(pattern: &'static str) -> &'static Regex {
    static BUILT: LazyLock<std::sync::Mutex<HashMap<&'static str, &'static Regex>>> = LazyLock::new(Default::default);
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    built.entry(pattern).or_insert_with(|| Box::leak(Box::new(Regex::new(pattern).expect("a pattern of the planner's"))))
}

/// The first match of a pattern written for Python's re.
pub fn found<'a>(pattern: &'static str, text: &'a str) -> Option<fancy_regex::Captures<'a>> {
    re(pattern).captures(text).ok().flatten()
}

/// Every match.
pub fn every<'a>(pattern: &'static str, text: &'a str) -> Vec<fancy_regex::Captures<'a>> {
    re(pattern).captures_iter(text).filter_map(Result::ok).collect()
}

/// re.sub with a fixed replacement.
pub fn replaced(pattern: &'static str, text: &str, with: &str) -> String {
    re(pattern).replace_all(text, fancy_regex::NoExpand(with)).into_owned()
}

/// Whether the answer to TALK_QUESTION is that the words were not for the assistant.
pub fn is_talk(answer: &str) -> bool {
    answer.chars().find(|c| *c == '1' || *c == '2') == Some('2')
}

fn joined(transcript: &[Words]) -> String {
    transcript.iter().map(|w| w.text.as_str()).filter(|w| !w.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

pub fn check_question(transcript: &[Words], reply: &str) -> String {
    let words = joined(transcript);
    if reply.is_empty() {
        CHECK_QUESTION.replace("{words}", &words)
    } else {
        REPLY_QUESTION.replace("{words}", &words).replace("{reply}", reply)
    }
}

/// The question on the model's last word (CheckDone): with its words when it ended in words, or when `reply` (what is
/// left, asked of a done too); else only what goes against a done (CHECK_QUESTION).
pub fn done_question(c: &CheckDone, reply: bool) -> String {
    if reply || c.in_words {
        check_question(&c.transcript, if c.reply.is_empty() { "(nothing)" } else { &c.reply })
    } else {
        check_question(&c.transcript, "")
    }
}

/// Whether a second look's answer is yes (its first line begins with the word), and its lines.
fn yes_lines(text: &str) -> (bool, Vec<String>) {
    let t = trim_marks();
    let all: Vec<String> = lines(text.trim()).into_iter().map(|l| strip(l, t).to_string()).filter(|l| !l.is_empty())
        .collect();
    let yes = all.first().is_some_and(|l| found(r"(?i)^yes\b", l).is_some());
    (yes, all)
}

/// (done, what goes against it) from the check's answer: only a yes holds the task back.
pub fn check_answer(text: &str) -> (bool, String) {
    let (yes, all) = yes_lines(text);
    if !yes {
        return (true, String::new());
    }
    let after: String = all[0].chars().skip(3).collect();
    let after = strip(&after, trim_marks()).to_string();
    let why = if after.is_empty() { all.get(1).cloned().unwrap_or_default() } else { after };
    (false, why.trim().to_string())
}

/// The question on the user's answer (CheckYes).
pub fn yes_question(c: &CheckYes) -> String {
    YES_QUESTION.replace("{step}", if c.step.is_empty() { &c.act } else { &c.step }).replace("{asked}", &c.asked)
        .replace("{answer}", &c.answer)
}

/// Whether the answer to YES_QUESTION is yes: a first line that is the word alone, in a reply not cut short.
pub fn yes_answer(text: &str, stop: &str) -> bool {
    let (yes, all) = yes_lines(text);
    yes && !CUT_SHORT.contains(&stop) && found(r"(?i)^yes\W*$", &all[0]).is_some()
}

/// What the model hears about its last action when it did not run ("" when it ran): why, when there is a why.
pub fn not_carried_out(new: &[Record], action: &str) -> String {
    let Some(last) = new.last() else { return format!("{action} was not carried out.") };
    if last.status == "done" {
        return String::new();
    }
    if last.status == "refused" {
        return format!("{action} was not carried out. ") + &REFUSED.replace("{reason}", &last.reason);
    }
    if let Some((_, 1, all, why)) = not_known_of(&last.reason).filter(|r| r.3.starts_with(CHECK_INPUT)) {
        let detail = if all == 1 { &why } else { &last.reason };
        return format!("{action} may have run ({detail}).");
    }
    if last.reason.starts_with(&RAN_IN_PART[..RAN_IN_PART.find('{').unwrap_or(0)]) {
        return format!("{action} ran in part: {}.", last.reason);
    }
    format!("{action} was not carried out ({}: {}).", last.status, last.reason)
}

/// What became of one step of a reply's actions, as the runtime's records say: it ran; it did not, and why (the
/// record's status and why); whether it ran is not known, and why; or it did not run, a step before it having stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum Became {
    Ran,
    Not(String, String),
    Unknown(String),
    Skipped,
}

/// What became of each step of the actions the records since a reply are of, in order: a record that ran says its every
/// step ran; one that ran in part (RAN_IN_PART) or whose next steps are not known (NOT_KNOWN) says so of each; any other
/// says its first step did not run, and why.
pub fn became(records: &[Record]) -> Vec<Became> {
    let mut out = Vec::new();
    for r in records {
        let parts = step_parts(&r.action.kind, &r.action.args).len().max(1);
        let (ran, unknown, all, why) = if r.status == "done" {
            (parts, 0, parts, String::new())
        } else if let Some((n, k, all, why)) = not_known_of(&r.reason) {
            (n, k, all, why)
        } else if let Some((n, all, why)) = ran_in_part_of(&r.reason) {
            (n, 0, all, why)
        } else {
            (0, 0, parts, r.reason.clone())
        };
        out.extend(std::iter::repeat_n(Became::Ran, ran));
        out.extend(std::iter::repeat_n(Became::Unknown(why.clone()), unknown));
        if ran + unknown < all {
            out.push(if unknown > 0 { Became::Skipped } else { Became::Not(r.status.clone(), why) });
            out.extend(std::iter::repeat_n(Became::Skipped, all - ran - unknown - 1));
        }
    }
    out
}

/// What became of each of a reply's calls (`parts`: the steps it runs), the steps' fates as `became` says them, in
/// order: (the answer, whether it says the call did not run all through). A call that cannot run says why; one whose
/// steps all ran, OK; one that stopped says why, the calls after it that they were not executed. Steps past those the
/// records tell of ran where the last record says its steps all ran (a batch recorded done ran all through). With no
/// record at all, the first says it was not carried out. The 12-24 review, P1-2: the last record alone was read, and said
/// of the first call, so a reply whose first actions ran and whose next was refused said its first was not carried out.
pub fn answers<'a>(calls: impl IntoIterator<Item = &'a (usize, String)>, became: &[Became]) -> Vec<(String, bool)> {
    let (mut at, mut stopped, mut first) = (0, false, true);
    let all_ran = became.last() == Some(&Became::Ran);
    let mut out = Vec::new();
    for (parts, fault) in calls {
        if !fault.is_empty() {
            out.push((fault.clone(), true));
            continue;
        }
        let mut mine = became[at.min(became.len())..(at + parts).min(became.len())].to_vec();
        if all_ran {
            mine.resize(*parts, Became::Ran);
        }
        at += parts;
        let ran = mine.iter().take_while(|b| **b == Became::Ran).count();
        let said = if stopped {
            Some(NOT_EXECUTED.to_string())
        } else if ran == *parts && mine.len() == *parts {
            None
        } else if became.is_empty() && first {
            Some("The action was not carried out.".to_string())
        } else {
            Some(match mine.get(ran) {
                Some(Became::Not(status, why)) if ran > 0 => format!("The action ran in part: {}.", ran_in_part(ran, *parts, why)),
                Some(Became::Not(status, why)) if status == "refused" => {
                    format!("The action was not carried out. {}", REFUSED.replace("{reason}", why))
                }
                Some(Became::Not(status, why)) => format!("The action was not carried out ({status}: {why})."),
                Some(Became::Unknown(why)) if *parts > 1 && why.starts_with(CHECK_INPUT) => {
                    let count = mine[ran..].iter().take_while(|b| matches!(b, Became::Unknown(_))).count();
                    format!("The action stopped with an unknown result ({}).", not_known(ran, count, *parts, why))
                }
                Some(Became::Unknown(why)) if ran > 0 => format!("The action ran in part: {}.", not_known(ran, parts - ran, *parts, why)),
                Some(Became::Unknown(why)) => format!("Whether the action was carried out is not known ({why})."),
                _ => NOT_EXECUTED.to_string(),
            })
        };
        first = false;
        stopped = stopped || said.is_some();
        out.push(match said {
            Some(said) => (said, true),
            None => ("OK".to_string(), false),
        });
    }
    out
}

/// What the model hears of a reply of its that broke off after the runtime acted on some of its actions: such a reply
/// joins no conversation.
pub const BROKE_OFF: &str = "Your last reply broke off before it ended, so it is not part of this conversation. What \
    became of each action of it that was read:";

/// BROKE_OFF with a line for each action read of the reply (as the model wrote it, and the steps it makes): what became
/// of it, as the records since the reply say (answers).
pub fn broke_off(actions: &[(String, usize)], records: &[Record]) -> String {
    let each: Vec<(usize, String)> = actions.iter().map(|(_, n)| (*n, String::new())).collect();
    let lines: Vec<String> = actions.iter().zip(answers(&each, &became(records)))
        .enumerate().map(|(k, ((said, _), (answer, _)))| format!("{}. {said}: {answer}", k + 1)).collect();
    if lines.is_empty() { String::new() } else { format!("{BROKE_OFF}\n{}", lines.join("\n")) }
}

/// What the model hears of its last action when it ran and the runtime said how (protocol's WAITED, SCROLLED): "" when
/// it ran plainly, or did not run (not_carried_out).
pub fn how_it_ran(new: &[Record]) -> String {
    new.last().filter(|r| r.status == "done").map_or(String::new(), |r| r.reason.clone())
}

/// When a screenshot was taken, from Plan.since: TAKEN with the times known ("" for none).
pub const TAKEN: &str = "This screenshot was taken {when}.";
pub const AFTER_REQUEST: &str = "{seconds} seconds after the user's request";
pub const AFTER_SCREENSHOT: &str = "{seconds} seconds after the previous screenshot";

pub fn taken(since: &Since) -> String {
    let when: Vec<String> = [(since.request, AFTER_REQUEST), (since.screenshot, AFTER_SCREENSHOT)].iter()
        .filter_map(|(seconds, after)| seconds.map(|s| after.replace("{seconds}", &format!("{s:.1}")))).collect();
    if when.is_empty() { String::new() } else { TAKEN.replace("{when}", &when.join(" and ")) }
}

/// A note with what else the model hears with the same screenshot, each on a line of its own.
pub fn noted(parts: &[&str]) -> String {
    parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("\n")
}

/// The clicks a model calls by name (Qwen's computer_use, Claude's computer tool): the button and how many times.
pub const CLICKS: &[(&str, (&str, i64))] = &[("left_click", ("left", 1)), ("right_click", ("right", 1)),
    ("middle_click", ("middle", 1)), ("double_click", ("left", 2)), ("triple_click", ("left", 3))];

pub fn click_of(action: &str) -> Option<(&'static str, i64)> {
    CLICKS.iter().find(|(a, _)| *a == action).map(|(_, c)| *c)
}

/// How many of the first screenshots go as COLLAPSED once the newest joins, each screenshot `images` images (the
/// newest last): while more than `keep` show, or more than `limit` images do (when a limit is set), `fold` more
/// collapse at once, so the cached prefix holds between folds; never fewer than `already`, and the newest shows.
pub fn folded(images: &[usize], already: usize, keep: usize, fold: usize, limit: usize) -> usize {
    let mut n = already;
    let count = images.len();
    while n + 1 < count && (count - n > keep || (limit > 0 && images[n..].iter().sum::<usize>() > limit)) {
        n += fold;
    }
    n.min(count.saturating_sub(1))
}

/// How many requests the core gave up a planner remembers (GivenUp).
pub const GIVEN_UP: usize = 64;

/// The requests the core gave up (CancelPlan), as a planner remembers them: a cancel can come before the request's
/// worker asks (then it is not asked for) or while its reply is read. A cancel can come too for a request whose reply
/// is in already, which nothing asks about again: only the last GIVEN_UP are remembered, so a long session does not
/// keep every one.
#[derive(Debug, Default)]
pub struct GivenUp(VecDeque<String>);

impl GivenUp {
    pub fn add(&mut self, request: &str) {
        if !self.has(request) {
            if self.0.len() == GIVEN_UP {
                self.0.pop_front();
            }
            self.0.push_back(request.to_string());
        }
    }

    pub fn has(&self, request: &str) -> bool {
        self.0.iter().any(|r| r == request)
    }

    /// Whether the request was given up; it is forgotten then.
    pub fn take(&mut self, request: &str) -> bool {
        let at = self.0.iter().position(|r| r == request);
        at.map(|i| self.0.remove(i)).is_some()
    }
}

/// One request to the model, for the trace.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub request: String,
    pub seconds: f64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub reply: String,
    /// why the reply stopped: "stop", or "length" when it ran out of tokens
    pub finish: String,
    /// whether it was asked to think
    pub think: bool,
    /// seconds until the first word of the reply came (the server's prefill and queue)
    pub first: f64,
    /// delta: how many changed parts its newest picture went as; -1 when it went whole
    pub parts: i64,
    /// prompt tokens written to the prompt cache (a priced API bills them apart)
    pub written: i64,
    /// US dollars, for a priced API
    pub cost: f64,
    /// the model that answered, as the API names it
    pub model: String,
}

impl Call {
    /// The call as the trace keeps it, its fields in order (Python's dataclasses.asdict).
    pub fn as_json(&self) -> Value {
        json!({"request": self.request, "seconds": self.seconds, "prompt_tokens": self.prompt_tokens,
               "completion_tokens": self.completion_tokens, "cached_tokens": self.cached_tokens, "reply": self.reply,
               "finish": self.finish, "think": self.think, "first": self.first, "parts": self.parts,
               "written": self.written, "cost": self.cost, "model": self.model})
    }
}

/// Why a planner gave no decision, each as Python names its exception. Where the model's API answered with an error, or
/// the link to it failed, models' own error comes along: its HTTP status, and whether it was a timeout, are read off
/// it (status, timed_out), never off the words.
#[derive(Debug)]
pub enum Failed {
    /// UnusableReply: the reply holds neither an action nor words for the user, or it is garbled.
    Unusable(String),
    /// RuntimeError: the model's endpoint answered a request with an error status.
    Endpoint(ApiError),
    /// ConnectionError: the reply was cut off before it ended.
    CutOff,
    /// The link to the model failed, or an answer asked for in one piece was an error.
    Link(api::Error),
    /// RuntimeError: the screenshot could not be read.
    Picture(String),
    /// RuntimeError: a hosted model's reply that cannot be used (neither a call nor words, out of tokens).
    Runtime(String),
    /// A hosted model's client failed: models' own error (the API's error answer, the link, a refusal).
    Client(kalino_models::reply::Error),
    /// NotImplementedError: this planner does not do that.
    Unable(&'static str),
    /// ValueError: a number the model wrote is no number (NaN), where the step needs a whole one.
    Value(String),
    /// OverflowError: a number the model wrote is infinite, where the step needs a whole one.
    Overflow(String),
}

impl Failed {
    /// The name Python gives it. A failure of the request itself is named as models names it (api::Error::kind), but
    /// for an error answer on the link of a planner that asks the model itself: that is urllib's HTTPError.
    pub fn kind(&self) -> &'static str {
        match self {
            Failed::Unusable(_) => Exception::UnusableReply.name(),
            Failed::Endpoint(_) | Failed::Picture(_) | Failed::Runtime(_) => Exception::RuntimeError.name(),
            Failed::Client(kalino_models::reply::Error::Api(e)) => e.kind(),
            Failed::Client(_) => Exception::OsError.name(),
            Failed::CutOff => Exception::ConnectionError.name(),
            Failed::Link(api::Error::Api(_)) => Exception::HttpError.name(),
            Failed::Link(e) => e.kind(),
            Failed::Unable(_) => Exception::NotImplementedError.name(),
            Failed::Value(_) => Exception::ValueError.name(),
            Failed::Overflow(_) => Exception::OverflowError.name(),
        }
    }

    /// The HTTP status the model's API answered with; 0 when it answered none.
    pub fn status(&self) -> u16 {
        match self {
            Failed::Endpoint(e) | Failed::Link(api::Error::Api(e)) => e.status,
            Failed::Client(e) => e.api().map_or(0, |a| a.status),
            _ => 0,
        }
    }

    /// The link's own error, where the failure is one.
    fn link(&self) -> Option<&api::Error> {
        match self {
            Failed::Link(e) | Failed::Client(kalino_models::reply::Error::Api(e)) => Some(e),
            _ => None,
        }
    }

    /// No answer, or no more of it, within the time given.
    pub fn timed_out(&self) -> bool {
        matches!(self.link(), Some(api::Error::Timeout(_)))
    }

    /// No connection to the model, or it broke inside an answer (no status, no timeout): the network, or a server that
    /// is not there.
    pub fn unreached(&self) -> bool {
        matches!(self.link(), Some(api::Error::Unreached(_) | api::Error::Cut(_))) || matches!(self, Failed::CutOff)
    }

    /// What the API said of the error (its error object's message), where it said something.
    pub fn message(&self) -> String {
        match self {
            Failed::Endpoint(e) | Failed::Link(api::Error::Api(e)) => e.message.clone(),
            Failed::Client(e) => e.api().map_or(String::new(), |a| a.message.clone()),
            _ => String::new(),
        }
    }
}

/// Python's repr() of bytes: b'...'.
pub fn bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') { '"' } else { '\'' };
    let mut out = format!("b{quote}");
    for &c in b {
        match c {
            b'\\' => out += "\\\\",
            b'\t' => out += "\\t",
            b'\n' => out += "\\n",
            b'\r' => out += "\\r",
            c if c as char == quote => {
                out.push('\\');
                out.push(c as char);
            }
            c if !(0x20..0x7f).contains(&c) => out += &format!("\\x{c:02x}"),
            c => out.push(c as char),
        }
    }
    out.push(quote);
    out
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Failed::Unusable(why) | Failed::Picture(why) | Failed::Runtime(why) => f.write_str(why),
            Failed::Client(e) => write!(f, "{e}"),
            // As the Python planner says it: the status, and the first 300 bytes of what came with it.
            Failed::Endpoint(e) => {
                let said: Vec<u8> = e.text.as_bytes().iter().copied().take(300).collect();
                write!(f, "model endpoint answered {}: {}", e.status, bytes_repr(&said))
            }
            Failed::CutOff => f.write_str("the reply was cut off before it ended"),
            Failed::Link(e) => write!(f, "{e}"),
            Failed::Unable(why) => f.write_str(why),
            Failed::Value(why) | Failed::Overflow(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Failed {}

/// Told what a reply has written as it comes: the request, the text its calls type so far (or, with none, its words),
/// and whether that is text to type.
pub type Writing = Box<dyn Fn(&str, &str, bool) + Send + Sync>;

/// Told each action of a reply as soon as it is read whole, while the reply is still being written: the request, and
/// the action as the core's step; or why the reply's next action cannot be read, after which none of its actions comes.
pub type Acts = Box<dyn Fn(&str, Result<Step, String>) + Send + Sync>;

/// Told once a reply begins writing, at the first piece of its words or of a call (what the model thinks is neither):
/// the request.
pub type Begins = Box<dyn Fn(&str) + Send + Sync>;

/// A planner on a model, as the runtime and the command line use one: every method they call, with what a planner
/// that has no more to say to it does. Several requests may be out at once; the core acts on one of them (accept) and
/// gives the others up (cancel).
pub trait Planner: Send + Sync {
    fn plan(&self, req: &Plan) -> Result<Decision, Failed>;

    /// The URL its model is asked at; "" for its maker's own, or with no model.
    fn address(&self) -> String {
        String::new()
    }

    /// The user has begun to speak, so a request is about to come: the way to the model is opened meanwhile.
    fn connect(&self) {}

    /// The core acted on this reply: it joins the conversation.
    fn accept(&self, _request: &str) {}

    /// The core no longer wants this reply: it stays out of the conversation.
    fn cancel(&self, _request: &str) {}

    /// Read the prompt `req` would send into the model's cache, nothing asked of it (the runtime's prefill on words
    /// still being spoken). False for a planner that cannot: its plans read all of their prompt. A failure on the way
    /// to the model changes nothing and is no error; one before it (a screenshot that cannot be read) is.
    fn prefill(&self, _req: &Plan) -> Result<bool, Failed> {
        Ok(false)
    }

    /// Whether the user's words say yes to the step put to them. One that cannot tell fails, and that is a no.
    fn check_yes(&self, _c: &CheckYes) -> Result<bool, Failed> {
        Err(Failed::Unable("this model cannot read the answer"))
    }

    /// Whether words heard with nothing going on were said to somebody else.
    fn heard_talk(&self, _words: &str) -> Result<bool, Failed> {
        Ok(false)
    }

    /// A second look at the model's last word on a task: (done, what is left). One that cannot take it fails, and the
    /// word stands.
    fn check_done(&self, _c: &CheckDone) -> Result<(bool, String), Failed> {
        Err(Failed::Unable("this model cannot take a second look"))
    }

    /// The user's words have stopped changing: prefill the conversation as it will read once they are final. False
    /// when there is nothing to warm.
    fn warm(&self, _words: &str) -> bool {
        false
    }

    /// What the session spent on a paid API; nothing where none is paid.
    fn spend(&self) -> Json {
        Json::new()
    }

    /// Every request to the model so far, for the trace.
    fn calls(&self) -> Vec<Call>;

    /// Each warm-up's (seconds, prompt tokens, cached tokens), for the trace.
    fn warmups(&self) -> Vec<(f64, i64, i64)> {
        Vec::new()
    }

    /// The requests whose reply came back garbled and were asked again.
    fn resalted(&self) -> Vec<String> {
        Vec::new()
    }

    /// The session stopped for good: the approved sum is spent, or the account turned down.
    fn capped(&self) -> bool {
        false
    }

    /// Who is told what a reply has written as it comes (None: nobody).
    fn set_writing(&self, _writing: Option<Writing>) {}

    /// Who is told each action of a reply as soon as it is read whole (None: nobody, and every reply is taken whole). A
    /// reply one of whose actions was told and that the core accepts before it is in (accept) joins the conversation
    /// once it is. A planner that cannot read a reply's actions as they come tells nobody.
    fn set_acts(&self, _acts: Option<Acts>) {}

    /// Who is told when a reply begins writing its words or a call (None: nobody). Nobody is told of a reply that comes
    /// whole, nor by a planner that cannot tell.
    fn set_begins(&self, _begins: Option<Begins>) {}

    /// Whether its replies come in pieces, each told when it begins writing (set_begins): until one does, a reply has
    /// only thought. False for one whose replies may come whole.
    fn in_pieces(&self) -> bool {
        false
    }
}

/// The user's words as one request has them: its utterances, numbered across the session from `first`, each as the
/// recognizer last wrote it; the last still being spoken when `partial` (Python's brief.Words).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    pub first: i64,
    pub said: Vec<Words>,
    pub partial: bool,
    /// partial, its words held still (Plan's held): laid out as they are, with no word that more is coming
    pub held: bool,
}

impl Heard {
    pub fn of(req: &Plan) -> Heard {
        Heard { first: req.first, partial: req.partial, held: req.partial && req.held,
                said: req.transcript.iter().map(|w| Words { text: w.text.trim().to_string(), typed: w.typed }).collect() }
    }

    /// The number the next utterance will have.
    pub fn upto(&self) -> i64 {
        self.first + self.said.len() as i64
    }

    pub fn ids(&self) -> std::ops::Range<i64> {
        self.first..self.upto()
    }

    /// Utterance n: its words, and whether they are still coming; None when the request has no such one. While they
    /// are still coming, a full stop at their end says nothing, so it goes.
    pub fn get(&self, n: i64) -> Option<(String, bool)> {
        let k = n - self.first;
        if k < 0 || k >= self.said.len() as i64 {
            return None;
        }
        let k = k as usize;
        let coming = self.partial && k == self.said.len() - 1;
        let text = &self.said[k].text;
        Some((if coming { text.trim_end_matches(|c: char| end_marks().contains(c)).to_string() } else { text.clone() },
              coming))
    }
}

/// The user's words with each picture of a conversation, from what had been heard by each: every utterance once, with
/// the picture that first heard it, as a chat reads. Each is an instruction; with the microphone on (`spoken`) one
/// that was not typed comes as OVERHEARD. One still being spoken is marked so (STILL_SPEAKING), and more of it comes
/// with each picture that heard more, until it is marked finished (DONE_SPEAKING). regroup "end": once finished, it
/// reads whole with the picture that first heard it, the pieces it came in gone; "beat": so does one still coming.
pub fn laid_out(heard: &[Heard], spoken: bool, regroup: &str) -> Vec<String> {
    let mut latest: HashMap<i64, (String, bool)> = HashMap::new();
    let mut came: BTreeSet<i64> = BTreeSet::new();
    for h in heard {
        for n in h.ids() {
            let got = h.get(n).expect("an utterance of its own");
            if got.1 {
                came.insert(n);
            }
            latest.insert(n, got);
        }
    }
    let whole: BTreeSet<i64> = came.iter().copied()
        .filter(|n| regroup == "beat" || (!regroup.is_empty() && !latest[n].1)).collect();
    let mut out = Vec::new();
    let mut told: Option<i64> = None;
    for (i, h) in heard.iter().enumerate() {
        let mut lines: Vec<String> = Vec::new();
        for (k, w) in h.said.iter().enumerate() {
            let n = h.first + k as i64;
            let new = told.map_or(true, |t| n >= t);
            let (said, coming) = if whole.contains(&n) { latest[&n].clone() } else { h.get(n).expect("its own") };
            let was = if i > 0 { heard[i - 1].get(n) } else { None };
            if new {
                let head = if spoken && !w.typed { OVERHEARD } else if !lines.is_empty() || told.is_some() {
                    "New instruction: " } else { "Instruction: " };
                let still = coming && !h.held;
                lines.push(format!("{head}{said}{}", if still { format!("\n{STILL_SPEAKING}") } else { String::new() }));
            } else if came.contains(&n) && !whole.contains(&n) && Some((said.clone(), coming)) != was {
                let head = if spoken { OVERHEARD } else { "Instruction: " };
                let mark = if coming && h.held {
                    String::new()
                } else if coming || was.as_ref().is_some_and(|w| w.1) {
                    format!("\n{}", if coming { STILL_SPEAKING } else { DONE_SPEAKING })
                } else {
                    String::new()
                };
                lines.push(format!("{head}{said}{mark}"));
            }
        }
        out.push(lines.join("\n"));
        told = Some(told.unwrap_or(0).max(h.upto()));
    }
    out
}

/// Whether a turn planned from words still being spoken (`planned`) is spoken over in `now`: the utterance it was
/// planned during is finished there, or lies before all of `now`'s. Its words and thinking answered words that were
/// not whole yet, so the conversation then sends back its call alone, as it does a hushed turn's.
pub fn spoken_over(planned: &Heard, now: &Heard) -> bool {
    let n = planned.upto() - 1;
    planned.partial && n >= planned.first && now.get(n).map_or(n < now.first, |(_, coming)| !coming)
}

/// What to say when the latest actions go round (protocol's period); empty when they do not.
pub fn round_and_round(calls: &[String]) -> String {
    let (p, n) = period(calls);
    match p {
        0 => String::new(),
        1 => format!("The last {n} actions were all the same action."),
        p => format!("The last {} actions were the same {p} actions, {n} times in a row.", n * p),
    }
}

pub const COMPUTERS: &[(&str, &str)] = &[("macOS", "this Mac (macOS)"), ("Windows", "this PC (Windows)"),
    ("Linux", "this Linux computer")];

/// The computer a planner drives, as its agent says in /health: its platform ("" where none says), whether the
/// agent opens apps by name, the user's own shortcuts there, and whether the agent reads the front window's controls
/// (the list beside each screenshot, and the fields that name a control in it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub platform: String,
    pub apps: bool,
    pub shortcuts: Vec<Shortcut>,
    pub controls: bool,
}

/// A key combination the user set for their own use, as the agent says in /health: its keys as a combo is written
/// ("cmd+l"), what it does there, and whether it is one of the system's own that the user turned off (it does nothing)
/// rather than one set for a menu item (the agent does not press it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shortcut {
    pub keys: String,
    pub does: String,
    pub off: bool,
}

/// What a system prompt says of the user's own shortcuts ("" for none). Told only once a press of one was refused, a
/// model tried it first in every session (the user's cmd+L locks the screen, 12-24); told before, it goes another way.
/// The user's own by their keys alone: what each runs is the user's own words, and the model needs only that the keys
/// are taken (the review of 12-25); the system's turned off with what they do.
pub fn shortcuts_said(machine: &Machine) -> String {
    let list = |off: bool| machine.shortcuts.iter().filter(|s| s.off == off)
        .map(|s| if off && !s.does.is_empty() { format!("{} ({})", s.keys, s.does) } else { s.keys.clone() })
        .collect::<Vec<_>>().join(", ");
    let (set, off) = (list(false), list(true));
    let mut said = Vec::new();
    if !set.is_empty() {
        said.push(format!("On this computer these keys are the user's own shortcuts, and are not pressed: {set}."));
    }
    if !off.is_empty() {
        said.push(format!("These shortcuts are turned off on this computer and do nothing: {off}."));
    }
    said.join(" ")
}

impl Machine {
    /// What the system prompt calls it: its keys are the platform's.
    pub fn called(&self) -> &'static str {
        COMPUTERS.iter().find(|(p, _)| *p == self.platform).map_or("this computer", |(_, c)| c)
    }
}

/// Who a system prompt tells the model it is: Kalino, based on the model it runs on where the planner knows that (its
/// `runs_on`, such as "deepseek-flash from DeepSeek"), as Codex and Claude Code say who they are. Asked what it was, a
/// model told nothing of it said only what it does.
pub fn identity(runs_on: &str) -> String {
    if runs_on.is_empty() { APP_NAME.to_string() } else { format!("{APP_NAME}, based on {runs_on}") }
}

/// A call of our own, given to the models beside those of the screen: its arguments as JSON schemas, all needed.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: &'static str,
    pub text: &'static str,
    pub args: Value,
}

/// Through the search box an app takes three steps and as many replies, open already or not.
pub fn open_app_tool() -> Tool {
    Tool { name: "open_app", text: "Open an app, or bring it to the front when it is open already. Use it whenever an \
                                    app is to be opened or switched to.",
           args: json!({"name": {"type": "string", "description": "the app's name"}}) }
}

/// With the microphone always on, some of what is heard is not for the assistant.
pub fn stay_quiet_tool() -> Tool {
    Tool { name: "stay_quiet", text: "Do nothing and say nothing, when what was said is not for you.", args: json!({}) }
}

/// The closer looks (zoom) one request may take; each is answered before the reply's actions run.
pub const ZOOMS: usize = 3;
pub const LOOK_FIRST: &str = "Not executed: this reply also looked closer; call it again once you have seen that.";
pub const NOTHING_THERE: &str = "Nothing to show: that area lies outside the screenshot or is too small.";
// What a closer look shows, told in numbers: given only "enlarged", a model misjudges where in the screenshot a point
// of the enlarged picture lies.
pub const LOOKED: &str = "This is the area from ({x0}, {y0}) to ({x1}, {y1}) of the screenshot, enlarged {m} times: a \
    point (u, v) in it is ({x0} + u/{m}, {y0} + v/{m}) in the screenshot. Points you give stay those of the screenshot.";

/// Python's round() of a float: to the nearest integer, a half to the even one.
pub fn round_even(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// Python's int() of a number a model wrote, toward zero: "NaN" is no number to act on and an infinity no place, as
/// Python's int() says (a ValueError, an OverflowError), where a cast made either 0, a click in the corner. A number
/// past i64's ends stays at the end, where Python's grows on.
pub fn int_of(x: f64) -> Result<i64, Failed> {
    if x.is_nan() {
        return Err(Failed::Value("cannot convert float NaN to integer".into()));
    }
    if x.is_infinite() {
        return Err(Failed::Overflow("cannot convert float infinity to integer".into()));
    }
    Ok(x.trunc() as i64)
}

/// Python's round() of a number a model wrote, to an integer: the nearest, a half to the even one; as int_of otherwise.
pub fn round_of(x: f64) -> Result<i64, Failed> {
    int_of(x.round_ties_even())
}

/// A closer look: the area between `corners` (x0, y0, x1, y1) of the screenshot as sent (`sent`: its width and
/// height), cut from the screen's full picture and enlarged to `side` pixels on its longer side: (the picture as a
/// data URL, LOOKED told of it); ("", NOTHING_THERE) for an area outside the screenshot or of a few pixels.
pub fn closer(observation: &Observation, corners: &[Value], sent: (u32, u32), side: usize) -> Result<(String, String), String> {
    let full = data_url(observation)?;
    let (w, h) = url_size(&full)?;
    let c: Vec<f64> = corners.iter().map(|v| number(Some(v), 0.0)).collect();
    let (x0, y0, x1, y1) = (c[0], c[1], c[2], c[3]);
    let (left, top) = (round_even(x0.min(x1)).max(0), round_even(y0.min(y1)).max(0));
    let (right, bottom) = ((sent.0 as i64).min(round_even(x0.max(x1))), (sent.1 as i64).min(round_even(y0.max(y1))));
    let (sx, sy) = (w as f64 / sent.0 as f64, h as f64 / sent.1 as f64);
    let area = (round_even(left as f64 * sx), round_even(top as f64 * sy), (w as i64).min(round_even(right as f64 * sx)),
                (h as i64).min(round_even(bottom as f64 * sy)));
    if area.2 - area.0 < 4 || area.3 - area.1 < 4 {
        return Ok((String::new(), NOTHING_THERE.into()));
    }
    let url = kalino_base::frames::enlarged(&full, area, side, 4.0)?;
    let m = (url_size(&url)?.0 as f64 / (right - left) as f64 * 100.0).round_ties_even() / 100.0;
    let n = |v: i64| v.to_string();
    // Python writes m as f"{m:g}": with two decimals and far under a million, that is Rust's shortest form ("4", "2.5").
    Ok((url, py::format(LOOKED, &[("x0", &n(left)), ("y0", &n(top)), ("x1", &n(right)), ("y1", &n(bottom)),
                                  ("m", &format!("{m}"))])))
}

/// A point of the screenshot as sent, on the screen. One on the far edge is the screen's last pixel; one beyond it stays
/// beyond, for the core to refuse and the model to hear of.
pub fn point_at(x: Option<&Value>, y: Option<&Value>, sx: f64, sy: f64, width: f64, height: f64) -> Result<Json, Failed> {
    let (u, v) = (round_of(number(x, 0.0) * sx)?, round_of(number(y, 0.0) * sy)?);
    let mut p = Json::new();
    p.insert("x".into(), json!(if u == width as i64 { u - 1 } else { u }));
    p.insert("y".into(), json!(if v == height as i64 { v - 1 } else { v }));
    Ok(p)
}

/// The left button pressed at the first of these points, moved through the others and let go at the last.
pub fn draw(points: &[Json]) -> Vec<Step> {
    if points.len() < 2 {
        return vec![];
    }
    let step = |kind: &str, args: &Json| Step { kind: kind.into(), args: args.clone(), ..Step::default() };
    let mut out = vec![step("move", &points[0]), step("mouse_down", &points[0])];
    out.extend(points[1..].iter().map(|p| step("move", p)));
    out.push(step("mouse_up", &points[points.len() - 1]));
    out
}

/// Whether a reply's calls (their names) leave the user's words alone: nothing done, nothing said.
pub fn stays_quiet<S: AsRef<str>>(names: &[S]) -> bool {
    !names.is_empty() && names.iter().all(|n| n.as_ref() == stay_quiet_tool().name)
}

/// The steps of one reply's calls as one action (several run in order, "seq"), labelled with the last line of the
/// reply's words; a reply whose calls change nothing (a screenshot) waits for the next picture.
pub fn as_action(steps: Vec<Step>, words: &str) -> Decision {
    let label: String = if words.is_empty() { String::new() } else {
        lines(words).last().copied().unwrap_or("").trim().chars().take(80).collect() };
    let act = |s: Step| Decision { kind: "act".into(), step: Some(s), ..Decision::default() };
    if steps.is_empty() {
        let args = Json::from_iter([("seconds".to_string(), json!(0.0))]);
        let words = if label.is_empty() { step_words("wait", &args) } else { label };
        return act(Step { kind: "wait".into(), args, label: words, ..Step::default() });
    }
    let step = if steps.len() == 1 { steps.into_iter().next().unwrap() } else {
        let all: Vec<Value> = steps.iter().map(|s| json!({"kind": s.kind, "args": s.args})).collect();
        Step { kind: "seq".into(), args: Json::from_iter([("steps".to_string(), Value::Array(all))]), ..Step::default() }
    };
    act(named(step, &label))
}

/// The first text in a hosted model's reply (Claude's blocks, the Responses API's items, a chat message).
pub fn reply_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Object(m) => {
            if let Some(Value::String(t)) = m.get("text") {
                if !t.trim().is_empty() {
                    return t.clone();
                }
            }
            for key in ["content", "message"] {
                let found = m.get(key).map(reply_text).unwrap_or_default();
                if !found.is_empty() {
                    return found;
                }
            }
            String::new()
        }
        Value::Array(parts) => parts.iter().map(reply_text).find(|t| !t.is_empty()).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Python's round(x, 6).
fn round6(x: f64) -> f64 {
    (x * 1e6).round_ties_even() / 1e6
}

/// A paid session's spending, for the run's result: what its calls cost, what the ledger holds from every run (null
/// when it cannot be read), the cap, and whether the session stopped at it.
pub fn spend_of(model: &str, calls: &[Call], ledger: &kalino_models::spend::Ledger, capped: bool) -> Json {
    let cost = if calls.is_empty() { json!(0) } else { json!(round6(calls.iter().map(|c| c.cost).sum())) };
    let spent = ledger.spent().map_or(Value::Null, |s| json!(round6(s)));
    json!({"model": model, "cost": cost, "spent": spent, "cap": ledger.cap, "capped": capped}).as_object().cloned()
        .unwrap_or_default()
}

pub fn own_tools(machine: &Machine, spoken: bool) -> Vec<Tool> {
    let mut out = Vec::new();
    if machine.apps {
        out.push(open_app_tool());
    }
    if spoken {
        out.push(stay_quiet_tool());
    }
    out
}

pub fn open_app(args: &Json) -> Option<Step> {
    let name = args.get("name").filter(|v| py::truthy(v)).map_or(String::new(), py::str_of);
    let name = name.trim();
    (!name.is_empty()).then(|| Step { kind: "activate_app".into(), args: json!({"app": name}).as_object().cloned()
                                          .unwrap_or_default(), ..Step::default() })
}

// ------------------------------------------------------------------------------------------ the controls listed

/// The most characters of a control's label or value the list gives.
pub const SAID_MOST: usize = 80;
/// What the list beside a screenshot is, its first line.
pub const CONTROLS_TEXT: &str = "Controls in this screenshot, by number:";
/// Its last line, when the screen has more controls than it holds.
pub const MORE_CONTROLS: &str = "The screen has more controls than this list holds.";
/// What goes beside a screenshot in place of its list where that list is the one beside the screenshot before it
/// (same_controls).
pub const SAME_CONTROLS: &str = "Controls in this screenshot: the same list as beside the screenshot before, with the \
    same numbers.";
/// What a field that names a control by its number is, as each provider's description of it says.
pub const CONTROL_TEXT: &str = "the number of a control in the list beside the latest screenshot, in place of a point";
/// What a typing's field that names a control is: the text field it types into.
pub const TYPE_CONTROL_TEXT: &str = "the number of the text field in the list beside the latest screenshot that the \
    text goes into, clicked first; left out, the text goes where the keyboard is";
/// What a wait's fields that name a control are.
pub const UNTIL_TEXT: &str = "the label of a control: the wait ends as soon as one with that label is on the screen; \
    \"\" for none";
pub const ROLE_TEXT: &str = "the role of that control, in the list's words; \"\" for any";

/// The roles the agents name controls by (the Mac's AX names, AT-SPI's on Linux and Windows) in the list's words.
/// One that is not here is said as its name has it: an AX name in words of its own (AXColorWell: "color well").
const ROLE_WORDS: &[(&str, &str)] = &[
    ("AXButton", "button"), ("AXCheckBox", "check box"), ("AXRadioButton", "radio button"),
    ("AXTextField", "text field"), ("AXSecureTextField", "password field"), ("AXTextArea", "text area"),
    ("AXSearchField", "search field"), ("AXComboBox", "combo box"), ("AXPopUpButton", "pop-up button"),
    ("AXMenuButton", "menu button"), ("AXMenuItem", "menu item"), ("AXMenuBarItem", "menu"), ("AXLink", "link"),
    ("AXTab", "tab"), ("AXTabButton", "tab"),
    ("AXRow", "row"), ("AXCell", "cell"), ("AXStaticText", "text"), ("AXImage", "image"), ("AXSlider", "slider"),
    ("AXIncrementor", "stepper"), ("AXDisclosureTriangle", "disclosure triangle"), ("AXSwitch", "switch"),
    ("AXHeading", "heading"), ("AXList", "list"), ("AXTable", "table"), ("AXOutline", "outline"),
    ("push button", "button"), ("toggle button", "toggle button"), ("entry", "text field"),
    ("password text", "password field"), ("page tab", "tab"), ("check menu item", "menu item"),
    ("radio menu item", "menu item"), ("spin button", "stepper"), ("table cell", "cell"), ("label", "text"),
];

/// A control's role in the list's words.
pub fn role_words(role: &str) -> String {
    if let Some((_, said)) = ROLE_WORDS.iter().find(|(name, _)| *name == role) {
        return said.to_string();
    }
    let Some(bare) = role.strip_prefix("AX").filter(|b| b.starts_with(|c: char| c.is_ascii_uppercase())) else {
        return role.trim().to_lowercase();
    };
    let mut out = String::new();
    for c in bare.chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push(' ');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// A control's label or value as the list gives it: its first SAID_MOST characters on one line, in quotes.
fn quoted(text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = one.chars().take(SAID_MOST).collect();
    let cut = if cut.chars().count() < one.chars().count() { format!("{cut}…") } else { cut };
    serde_json::to_string(&cut).unwrap_or_default()
}

/// What a control says of itself in the list: its label, and its value (none for a password field).
fn said_of(e: &Element) -> (&str, &str) {
    (e.label.trim(), if secret(&e.role) { "" } else { e.value.trim() })
}

/// The controls of the list beside a screenshot, in the order the agent read them, each numbered by its place (from 1):
/// those that say something (a label or a value) whose frame lies on the screen, at most ELEMENTS (the agents' cap on
/// the list they read). The one list
/// every provider is shown, and the one a control's number is found in (found_controls).
pub fn controls(obs: &Observation) -> Vec<&Element> {
    listable(obs).take(ELEMENTS).collect()
}

/// The controls of a screenshot the list may hold, before it is cut at ELEMENTS (controls).
fn listable(obs: &Observation) -> impl Iterator<Item = &Element> {
    let (w, h) = (obs.screen.width.f(), obs.screen.height.f());
    obs.elements.iter().filter(move |e| {
        let (label, value) = said_of(e);
        let on = e.frame.as_ref().is_some_and(|f| {
            let (x, y) = f.center();
            f.w.f() > 0.0 && f.h.f() > 0.0 && (0.0..w).contains(&x) && (0.0..h).contains(&y)
        });
        on && !(label.is_empty() && value.is_empty())
    })
}

/// The list's text beside a screenshot ("" with no controls): what it is, a control a line (its number, its role in
/// plain words, its label, its value where that says more, and whether it is selected), and a last line where the
/// screen has more controls than it holds. A password field's value is never in it.
pub fn controls_text(obs: &Observation) -> String {
    let listed = controls(obs);
    if listed.is_empty() {
        return String::new();
    }
    let mut lines = vec![CONTROLS_TEXT.to_string()];
    for (n, e) in listed.iter().enumerate() {
        let (label, value) = said_of(e);
        let mut line = format!("[{}] {}", n + 1, role_words(&e.role));
        if !label.is_empty() {
            line += &format!(" {}", quoted(label));
        }
        if !value.is_empty() && value != label {
            line += &format!(" = {}", quoted(value));
        }
        if e.selected {
            line += " (selected)";
        }
        lines.push(line);
    }
    if obs.elements_partial || listable(obs).nth(ELEMENTS).is_some() {
        lines.push(MORE_CONTROLS.to_string());
    }
    lines.join("\n")
}

/// Whether a message's part is the list of controls beside a screenshot (controls_text).
fn is_controls(v: &Value) -> bool {
    v.get("text").and_then(Value::as_str).is_some_and(|t| t.starts_with(CONTROLS_TEXT))
}

/// Messages without the lists of controls beside their screenshots: a list is for the screenshot it came with alone,
/// and the conversation keeps it only beside the latest one (whatever the provider's messages look like).
pub fn without_controls(messages: &[Value]) -> Vec<Value> {
    fn strip(v: &Value) -> Value {
        match v {
            Value::Array(items) => Value::Array(items.iter().filter(|i| !is_controls(i)).map(strip).collect()),
            Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), strip(v))).collect()),
            other => other.clone(),
        }
    }
    messages.iter().map(strip).collect()
}

/// What goes beside the next screenshot of a conversation that keeps every list it was given (a format's append_only):
/// `list` (controls_text), or SAME_CONTROLS where the turn before ended with that same list beside its screenshot,
/// given there or said there to be the same again. `turns` are the turns' messages, oldest first.
pub fn same_controls<'a>(list: &'a str, turns: &[&[Value]]) -> &'a str {
    fn said(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Array(items) => items.iter().for_each(|i| said(i, out)),
            Value::Object(m) => match m.get("text").and_then(Value::as_str) {
                Some(t) if t.starts_with(CONTROLS_TEXT) || t == SAME_CONTROLS => out.push(t.to_string()),
                _ => m.values().for_each(|v| said(v, out)),
            },
            _ => {}
        }
    }
    if list.is_empty() {
        return list;
    }
    for messages in turns.iter().rev() {
        let mut lists = Vec::new();
        messages.iter().for_each(|m| said(m, &mut lists));
        match lists.last().map(String::as_str) {
            Some(SAME_CONTROLS) => continue,                // the same as the one before it: look there
            Some(last) if last == list => return SAME_CONTROLS,
            _ => return list,                               // another list, or none beside that screenshot
        }
    }
    list
}

/// The control a call names by its number in the list beside the screenshot (CONTROL), however the model wrote the
/// number (Qwen's parameters come as text).
pub fn control_of(args: &Json) -> Option<i64> {
    let n = number(args.get(CONTROL).filter(|v| !v.is_null()), f64::NAN);
    (n.is_finite() && n.fract() == 0.0).then_some(n as i64)
}

/// A click on the control of the list numbered `n` (found_controls finds it); with no number, a click on nothing, which
/// the runtime refuses (protocol's NO_TARGET).
pub fn click_on(n: Option<i64>, button: &str, count: i64) -> Step {
    let mut args = Json::new();
    if let Some(n) = n {
        args.insert(CONTROL.into(), json!(n));
    }
    args.insert("button".into(), json!(button));
    args.insert("count".into(), json!(count));
    Step { kind: "click".into(), args, ..Step::default() }
}

/// A typing of `text`, into the text field of the list numbered `n` where a call names one: that field is clicked
/// first, and the text typed where the click put the keyboard.
pub fn typed_into(text: &str, n: Option<i64>) -> Vec<Step> {
    let typing = Step { kind: "type".into(), args: Json::from_iter([("text".to_string(), json!(text))]),
                        ..Step::default() };
    match n {
        Some(n) => vec![click_on(Some(n), "left", 1), typing],
        None => vec![typing],
    }
}

/// A step's control, by its number (CONTROL), found in `listed` (controls: the list that went with the screenshot the
/// model saw), every part of a sequence alike: a click gets the middle of the control's frame as read then, its label
/// as its name (what the runtime checks and aims by) and, for a left or right click of one or two, its ref (REF), which
/// the agent clicks by. A number the list does not have stays as it is, with no point and no name: the runtime stops
/// the batch there (protocol's NO_CONTROL).
pub fn found_controls(step: Step, listed: &[&Element]) -> Step {
    if step.kind == "seq" {
        let Some(Value::Array(parts)) = step.args.get("steps") else { return step };
        let parts: Vec<Value> = parts.iter().map(|p| {
            let args = p.get("args").and_then(Value::as_object).cloned().unwrap_or_default();
            let mut out = p.clone();
            out["args"] = Value::Object(found_control(&p.get("kind").map_or(String::new(), py::str_of), args, listed));
            out
        }).collect();
        let mut args = step.args.clone();
        args.insert("steps".into(), Value::Array(parts));
        return Step { args, ..step };
    }
    let args = found_control(&step.kind, step.args.clone(), listed);
    Step { args, ..step }
}

/// One step's arguments with the control it names found (found_controls).
fn found_control(kind: &str, mut args: Json, listed: &[&Element]) -> Json {
    let Some(n) = args.get(CONTROL).and_then(Value::as_i64) else { return args };
    let Some(e) = usize::try_from(n).ok().filter(|n| *n >= 1).and_then(|n| listed.get(n - 1)) else {
        for k in ["x", "y", "name"] {
            args.shift_remove(k);
        }
        return args;
    };
    args.shift_remove(CONTROL);
    if let Some((x, y)) = e.frame.map(|f| f.center()) {
        args.insert("x".into(), json!(round_even(x)));
        args.insert("y".into(), json!(round_even(y)));
    }
    let name = e.called();
    if !name.is_empty() {
        args.insert("name".into(), json!(name));
    }
    let button = args.get("button").and_then(Value::as_str).unwrap_or("left");
    let count = args.get("count").and_then(Value::as_i64).unwrap_or(1);
    if kind == "click" && (button == "left" || button == "right") && (1..=2).contains(&count) && !e.r#ref.is_empty() {
        args.insert(REF.into(), json!(e.r#ref));
    }
    args
}

/// The screenshot as a data URL, shrunk to `width` when it is wider (0: as it is).
pub fn picture(observation: &Observation, width: usize) -> Result<String, String> {
    let url = data_url(observation)?;
    if width > 0 && url_size(&url)?.0 as usize > width { shrunk(&url, width) } else { Ok(url) }
}

/// Today on the machine being driven: its clock decides what "yesterday" means, not ours.
pub fn screen_date(obs: &Observation) -> String {
    let clock = obs.clock.trim();
    let day = DateTime::parse_from_rfc3339(clock).map(|d| d.naive_local())
        .or_else(|_| NaiveDateTime::parse_from_str(clock, "%Y-%m-%dT%H:%M:%S%.f"))
        .or_else(|_| NaiveDateTime::parse_from_str(clock, "%Y-%m-%d %H:%M:%S%.f"))
        .or_else(|_| NaiveDate::parse_from_str(clock, "%Y-%m-%d").map(|d| d.and_hms_opt(0, 0, 0).unwrap_or_default()))
        .unwrap_or_else(|_| Local::now().naive_local());
    day.format("%A, %B %d, %Y").to_string()
}

/// Python's float(v), or `default` for what it cannot read.
pub fn number(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Bool(b)) => *b as u8 as f64,
        Some(Value::String(s)) => {
            let t = s.trim().replace('_', "");
            match t.to_lowercase().trim_start_matches(['+', '-']) {
                "inf" | "infinity" => if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY },
                "nan" => f64::NAN,
                _ if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) => t.parse().unwrap_or(default),
                _ => default,
            }
        }
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        _ => default,
    }
}

/// The seconds a call asks to wait: one when it does not say, LONGEST_WAIT at most.
pub fn wait_seconds(v: Option<&Value>) -> f64 {
    // As Python's max(0.0, min(n, LONGEST_WAIT)) has it, NaN included: min keeps n unless the bound is less, max keeps
    // 0.0 unless n is more.
    let n = number(v, 1.0);
    let n = if LONGEST_WAIT < n { LONGEST_WAIT } else { n };
    if n > 0.0 { n } else { 0.0 }
}

/// A wait's arguments from a call's fields, for every provider: its seconds (wait_seconds), and where it names a
/// control by its label, that label and the role given with it. A wait for a control that says no seconds waits as
/// long as one may.
pub fn waited(seconds: Option<&Value>, until: Option<&Value>, role: Option<&Value>) -> Json {
    let text = |v: Option<&Value>| v.filter(|v| !v.is_null()).map_or(String::new(), py::str_of).trim().to_string();
    let (until, role) = (text(until), text(role));
    let given = seconds.filter(|v| !v.is_null());
    let seconds = if given.is_none() && !until.is_empty() { LONGEST_WAIT } else { wait_seconds(given) };
    let mut args = Json::from_iter([("seconds".to_string(), json!(seconds))]);
    if !until.is_empty() {
        args.insert(UNTIL.into(), json!(until));
        if !role.is_empty() {
            args.insert(ROLE.into(), json!(role));
        }
    }
    args
}

/// Width and height of a data URL's picture.
pub fn url_size(url: &str) -> Result<(u32, u32), String> {
    picture_size(&kalino_base::frames::bytes_of(url))
}

/// The model's words name a mouse button that none of the step's clicks uses ("middle-click the tab", called as
/// left_click).
pub fn miscalled(line: &str, step: Option<&Step>) -> bool {
    let said = button_said(line);
    let Some(step) = step.filter(|_| !said.is_empty()) else { return false };
    let used: BTreeSet<String> = step_parts(&step.kind, &step.args).iter().filter(|(k, _)| k == "click")
        .map(|(_, a)| a.get("button").map_or("left".to_string(), py::str_of)).collect();
    !used.is_empty() && !used.contains(said)
}

/// The step with its words for the overlay: the model's line; what the step does when there is no line; and when the
/// line names another mouse button than the step clicks with, what it does, then the line.
pub fn named(step: Step, line: &str) -> Step {
    let did = step_words(&step.kind, &step.args);
    let label = if line.is_empty() {
        did
    } else if miscalled(line, Some(&step)) {
        lang::listed(&[did, line.to_string()])
    } else {
        line.to_string()
    };
    Step { label, ..step }
}

/// The text a reply's calls type (type's text), read out of their arguments as far as they have come, JSON cut
/// anywhere; each call's on a line of its own.
pub fn to_type(calls: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for m in every(r#""text"\s*:\s*""#, calls) {
        let chars: Vec<char> = calls[m.get(0).map_or(0, |g| g.end())..].chars().collect();
        let mut got: Vec<u16> = Vec::new();
        let mut i = 0;
        while i < chars.len() && chars[i] != '"' {
            if chars[i] != '\\' {
                let mut buf = [0u16; 2];
                got.extend_from_slice(chars[i].encode_utf16(&mut buf));
                i += 1;
                continue;
            }
            match chars.get(i + 1) {
                Some('u') => {
                    let code: String = chars.iter().skip(i + 2).take(4).collect();
                    if code.chars().count() < 4 {
                        break;
                    }
                    if code.chars().all(|c| c.is_ascii_hexdigit()) {
                        got.push(u16::from_str_radix(&code, 16).unwrap_or(0xFFFD));
                    }
                    i += 6;
                }
                Some(e) => {
                    let to = match e { 'n' => "\n", 't' => "\t", 'r' | 'b' | 'f' => "", _ => "" };
                    let s = if "ntrbf".contains(*e) { to.to_string() } else { e.to_string() };
                    got.extend(s.encode_utf16());
                    i += 2;
                }
                None => break,
            }
        }
        out.push(String::from_utf16_lossy(&got));
    }
    out.join("\n")
}
