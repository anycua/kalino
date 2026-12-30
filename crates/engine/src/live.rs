//! Live runtime: the same core on a real clock, a real screen and a real model.
//!
//! An offline replay puts the core, a simulated Mac and a stand-in model on one virtual clock. Here the core's effects
//! go to a desktop and a planner that run on worker threads; their answers come back as events on one queue, and the
//! core's timers run on the wall clock. The executor checks the gate right before an action touches the screen, in
//! the executor's own thread, as the Mac side does. Esc on the desktop (when the desktop hears keys) and Ctrl-C here
//! both shut the gate at once and then tell the core: Esc stops the request under way (the run goes on listening when
//! it is a session), Esc twice pauses the whole session, Ctrl-C ends the run.
//!
//! Everything that happens is in the run's trace. The terminal shows it through a view (terminal): every line of the
//! trace, or only what the user needs.
//!
//! Threads, as in Python: the main thread alone hands events to the core (Machine) and carries out what it says; every
//! worker (a look at the screen, a plan, a step, a watcher) runs on a thread of its own and answers on the queue. What
//! the workers share with the main thread is in Shared, each part behind its own lock; what they read of the core is
//! the state the main thread last saw (CoreState), never the core itself.
//!
//! The time a run goes by, its threads and its queue are a clock's (Setup's clock): the machine's, or in the tests one
//! on which the threads take turns, so that a run goes the same each time. A run waits only there (a sleep, a take,
//! a join, a bell), and never holding one of its own locks.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use kalino_base::exceptions::Exception;
use kalino_base::hosts::nearby;
use kalino_base::json;
use kalino_base::lang::{self, tr};
use kalino_base::lexicon::{self as lx, Trouble, Who};
use kalino_base::protocol::{
    in_place, step_parts, Action, CancelPlan, Record, Words, CheckDone, CheckTalk, CheckYes, Control, Decision, DoneChecked, Effect,
    Element, Event, Executed, Json, Num, Observation, Observed, Overlay, Plan, Planned, Screen, Settled, Show, Start, Step,
    TalkChecked, Timer, Typed, YesChecked, CHANGED_UNDER, NAMED_GONE, NAMED_NOWHERE, NAMED_UNREAD, OFF_SCREEN, RAN_IN_PART,
};
use kalino_base::protocol::{named_as, not_known, waited, window_at, Began, Window, NAMED_COVERED, NO_TARGET};
use kalino_base::protocol::{APP_CHANGED, CAME, CONTROL, NOT_COME, NO_CONTROL, REF, ROLE, UNTIL};
use kalino_desktop::drive::{Desktop, INPUT_UNCERTAIN, STALE};
use kalino_judge::aim::{aim, found, found_in_window, other_than, reads_as, Found, Reading, REACH, REACH_BUDGET,
                        WINDOW_BUDGET};
use kalino_judge::gate::{admit, GateState};
use kalino_judge::safety::{delete_key, edits_entry, for_deleting_alone, framed, lands_on, refuse, same_act, same_doing,
                            KEYPAD_REACH, SAME_POINT};
use kalino_judge::watch;
use kalino_models::systemone::SystemOne;
use kalino_planner::brief::{role_words, Failed, Planner};
use kalino_wire::action::PRESSES;
use kalino_wire::wire::CHECK_INPUT;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::clock::{Bell, Clock, Queue, Real, Thread};
use crate::machine::{Core, CoreConfig, Streamed, OVER};
use crate::terminal::{Quiet, View};

pub const LIVE_SESSION: &str = "live";
pub const HAND_REST: f64 = 0.5;      // seconds the user's pointer must have been still before an action goes out
pub const HEARD_FOR: f64 = 3.0;      // seconds after a finished sentence, with no new words, the Mac stops hearing
pub const WRITING_EVERY: f64 = 0.5;  // seconds at least between two showings of how far a long reply has come
pub const KEY_PACE: f64 = 0.1;       // seconds between two keys of a batch that need no rest between them (in_place)
/// Blind pacing (Setup.blind): a named click whose name is not found at once, the step before it having gone without
/// the screen coming to rest, is looked for again every BLIND_LOOK seconds until it is, at most BLIND_REST seconds (the
/// agent's own wait for the screen to come to rest gives up as late), then checked as before. One where nothing near
/// its point is read (a game, a picture) goes at once: no name there can be waited for.
pub const BLIND_LOOK: f64 = 0.15;
pub const BLIND_REST: f64 = 1.5;
/// Looks in a row (BLIND_LOOK apart) that read the same under a click's point, its name not found there: what is under
/// it holds still, and the click goes to its point (the name is other words than the label there).
pub const HELD_STILL: usize = 2;
/// Seconds a later step of a batch that presses keys waits at most for the window its keys go to to come in front
/// (held_from), asking every FOCUS_LOOK seconds: a window comes forward a moment after the click or key that brings it.
pub const FOCUS_LAG: f64 = 0.3;
pub const FOCUS_LOOK: f64 = 0.05;
pub const WAIT_PIECE: f64 = 0.5;     // seconds of a wait between two looks at the gate
pub const LOOK_AGAIN: f64 = 1.0;     // seconds after a look that failed before the core hears of it, and looks again
pub const COMING_EVERY: f64 = 0.25;  // seconds at least between two words to the core that a reply is still coming
/// A step that holds something down, and what lets it go.
pub const LETS_GO: [(&str, &str); 2] = [("key_down", "key_up"), ("mouse_down", "mouse_up")];
pub const KEYS_ARRIVE: f64 = 0.3;    // seconds after such a step in which its last keys may still come in
pub const COUNTED: f64 = 2.0;        // seconds the user waits before the terminal counts them
pub const SILENT: f64 = 10.0;        // seconds of nothing but zeros from a microphone just opened before the user is told
pub const EAR_EVERY: f64 = 1.0;      // seconds between two looks at whether the desktop passes on what the user says
pub const RATE: f64 = 16000.0;       // the microphone's samples a second (16-bit, the first of its channels)
/// What the user is told when the microphone gave no sound at all: none plugged in, none it may use, a recorder that
/// ended at once.
pub const UNOPENED: &str = "The microphone did not open: see whether one is connected and allowed for this terminal, \
                            then run kalino again.";
/// A live microphone's stream ended while the run goes on: it failed (Python's ConnectionError), so said.
pub fn stream_ended() -> String {
    format!("{}: the microphone's stream ended", Exception::ConnectionError)
}

/// Seconds in all the end of a run waits for the workers of the core's requests still under way (Live::finish). A
/// request the core gave up the planner drops at once where it can (it shuts the reply's stream), so its worker ends
/// soon; one that cannot holds its worker until the reply comes.
pub const WORKERS_GRACE: f64 = 3.0;

/// Real screens and real models are slower than the offline stand-ins: the step timeouts are wider. A model that
/// writes its whole reply before it sends any of it takes over half a minute for a long one, so silence is given 90 s,
/// and the user is told at 30 that it goes on.
pub fn live_core() -> CoreConfig {
    CoreConfig { action_ttl: 10.0.into(), observe_timeout: 15.0.into(), plan_timeout: 90.0.into(), slow_after: 30.0.into(),
                 max_strikes: 3, ..CoreConfig::default() }
}

/// Spoken requests, planned from as they are spoken (commit partial). As made here (early lull) a plan is asked as soon
/// as the user falls silent and acts once they have finished; kalino live and kalino start set early from their
/// options, probe unless told: a step cheap to undo runs before the user has finished speaking.
pub fn live_voice_core() -> CoreConfig {
    CoreConfig { commit: "partial".into(), early: "lull".into(), keep_long: 4.0.into(), with_it: 30.0.into(), ..live_core() }
}

pub const ENDED: [&str; 5] = ["done", "replied", "stopped", "stuck", "cancelled"];
/// Stopped, the user can have it go on: the status, and what the overlay says of it.
pub const STOPPED: [(&str, &str); 3] = [("paused", Overlay::PAUSED), ("halted", Overlay::HALTED), ("stuck", Overlay::STUCK)];
/// Nothing goes on until the user says or does something.
pub const WAITING: [&str; 11] = ["done", "replied", "stopped", "stuck", "cancelled", "paused", "halted", "stuck", "idle",
                                 "listening", "choosing"];
/// The core's states in which the user's click or key takes over from it.
pub const BUSY: [&str; 2] = ["working", "choosing"];
/// Shown in the conversation.
pub const NOTED: [&str; 5] = [Overlay::DONE, Overlay::STUCK, Overlay::PAUSED, Overlay::HALTED, Overlay::STOPPED];

// ------------------------------------------------------------------------------------------ what the runtime is given

/// What the runtime reads of the core between events (the Python runtime reads these off the Core itself).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoreState {
    /// listening working choosing done replied paused stuck offline cancelled stopped halted idle
    pub status: String,
    /// the user is speaking: a step that runs now ran before their final
    pub speaking: bool,
    /// the step that brings the window the user was in back in front ("" for none): not told of
    pub returning: String,
    /// the step under way
    pub acting: Option<Action>,
    /// the request whose plan is awaited
    pub planning: Option<String>,
    /// its reply has only thought so far, as the runtime has told the core (machine's thinking): what the user says now
    /// starts its step again
    pub thinking: bool,
    /// the timer that runs
    pub timer: String,
    /// words read to be talk with somebody else while still being spoken
    pub talk: String,
    /// the words heard last were read to be talk with somebody else
    pub let_go: bool,
    /// a step was put to the user, whose answer is waited for
    pub asked: bool,
    pub paused: bool,
    pub halted: bool,
    /// the core takes request after request
    pub session: bool,
    /// the kinds of act the user is asked about first (judge's safety)
    pub asks: Vec<String>,
    /// what a request read ahead holds: the intent's version, the request's utterances, the utterances before it,
    /// what a second look found against its last word (its steps so far are the core's to give: Machine::history)
    pub version: i64,
    pub segments: Vec<Words>,
    pub before: i64,
    pub unfinished: String,
    /// a step the user's yes to the control under a refused click goes with: its action, the refused one, the act said
    /// yes to (the core's consent); it does that act where its own click lands on that control
    pub consent: (String, String, String),
    /// the streamed action sent last (machine's Streamed): its id, the steps of its reply before it (it runs as the
    /// later steps of a batch do), whether more of the reply may follow it (no look is taken after it then), and the
    /// reply's step after it where that is read already
    pub streaming: (String, usize, bool, Option<(String, Json)>),
}

/// The core as the runtime drives it: an event in, the effects out, and how it stands after.
pub trait Machine {
    fn handle(&mut self, ev: Event) -> Vec<Effect>;
    fn state(&self) -> CoreState;
    /// The steps so far, which a request read ahead alone needs: kept out of CoreState, which is copied at every
    /// event, so that the copy does not grow with the session.
    fn history(&self) -> Vec<Record>;
    /// The address of a model server of the user's own ("" for a hosted model), for what the core says of it.
    fn set_server(&mut self, server: &str);
    /// Whether the runtime reads the controls under each click (its desktop reads them): the core then leaves the
    /// model's words for a click out (CoreConfig.reads_controls). The runtime sets it from its desktop, as Python's
    /// Live does, whatever the core was made with.
    fn set_reads_controls(&mut self, _reads: bool) {}
    /// Seconds the words being spoken hold still before a plan is asked from them (CoreConfig.hold), from now on: the
    /// runtime sets it from how the user is heard (Setup.hold_by_ear).
    fn set_hold(&mut self, _hold: f64) {}
    /// One more action of the reply in flight, read whole (Setup.stream_acts): the effects, as handle gives them. A core
    /// that runs no action before its reply is whole takes none.
    fn stream(&mut self, _ev: Streamed) -> Vec<Effect> {
        Vec::new()
    }
    /// Whether the planner's replies come in pieces, each told when it begins writing (Planner::in_pieces): the runtime
    /// says it from the start, and again with each plan and each model the user picks.
    fn set_pieces(&mut self, _pieces: bool) {}
}

impl Machine for Core {
    fn handle(&mut self, ev: Event) -> Vec<Effect> {
        Core::handle(self, &ev)
    }

    fn state(&self) -> CoreState {
        CoreState {
            status: self.status.to_string(),
            speaking: self.speaking,
            returning: self.returning.clone(),
            acting: self.acting.clone(),
            planning: self.planning.as_ref().map(|p| p.0.clone()),
            thinking: self.thinking(),
            timer: self.timer.clone().unwrap_or_default(),
            talk: self.talk.clone(),
            let_go: !self.let_go.is_empty(),
            asked: self.asked.is_some(),
            paused: self.paused,
            halted: self.halted,
            session: self.cfg.session,
            asks: self.cfg.asks.clone(),
            version: self.version,
            segments: self.segments.clone(),
            before: self.before,
            unfinished: self.unfinished.clone(),
            consent: self.consent.clone(),
            streaming: self.streaming.clone(),
        }
    }

    fn history(&self) -> Vec<Record> {
        self.history.clone()
    }

    fn set_server(&mut self, server: &str) {
        self.server = server.to_string();
    }

    fn set_hold(&mut self, hold: f64) {
        self.cfg.hold = hold.into();
    }

    fn set_reads_controls(&mut self, reads: bool) {
        self.cfg.reads_controls = reads;
    }

    fn stream(&mut self, ev: Streamed) -> Vec<Effect> {
        Core::stream(self, &ev)
    }

    fn set_pieces(&mut self, pieces: bool) {
        Core::set_pieces(self, pieces);
    }
}

/// The address its model is asked at when that is a server of the user's own (on this computer or their network);
/// "" for a hosted one.
pub fn own_server(planner: &dyn Planner) -> String {
    let address = planner.address();
    let host = kalino_models::api::split(&address).hostname().unwrap_or_default();
    if nearby(&host) { address } else { String::new() }
}

/// What kept the model from answering (lexicon's Trouble), by the status its API answered with and whether it timed
/// out or was never reached, as the planner's failure carries them (never read off its words), the same for every
/// provider; the failure itself when it is none of those. `own`: the model is on a server of the user's own;
/// `answered`: it has answered a request already.
pub fn trouble(f: &Failed, own: bool, answered: bool) -> String {
    let status = f.status();
    if status == 401 || status == 403 {
        return Trouble::KEY.into();
    }
    if [429, 503, 529].contains(&status) {          // too many requests; unavailable for now; overloaded (Anthropic's)
        return Trouble::BUSY.into();
    }
    let said = match f.message() {
        m if m.is_empty() => f.to_string(),
        m => m,
    };
    if status >= 400 && !answered && no_pictures(&said) {
        return Trouble::BLIND.into();
    }
    if status >= 500 {
        return Trouble::BROKE.into();
    }
    if f.timed_out() {
        return Trouble::TIMEOUT.into();
    }
    if status == 0 && f.unreached() {               // no connection, or it was cut
        return if own { Trouble::DOWN.into() } else { Trouble::NETWORK.into() };
    }
    format!("{}: {f}", f.kind())
}

/// A long reply's line while it comes (lexicon's writing_line): with nothing of it written while it has only thought
/// (the core's thinking), that what the user says starts its step again.
fn coming_line(text: &str, typing: bool, thinking: bool) -> String {
    if text.is_empty() && thinking { lx::thinking_line() } else { lx::writing_line(text, typing, false, false) }
}

/// That a model takes no pictures has no status or code of its own: a server says it in its own words, with a 400, a
/// 404, a 422 or a 500. All of them name the picture, so that is what is read for.
fn no_pictures(text: &str) -> bool {
    let t = text.to_lowercase();
    ["image", "vision", "multimodal", "multi-modal", "mmproj"].iter().any(|w| t.contains(w))
}

// ------------------------------------------------------------------------------------------------------- the run

/// One pass of observe, plan and act, timed for the report; an action run after the first of a look's reply (run as it
/// was read) is a pass of its own, with no look or plan of its own (0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pass {
    pub observe: f64,
    pub plan: f64,
    pub act: f64,
    pub kind: String,
    pub label: String,
    pub status: String,
}

/// A request the run was asked: when it was made, heard and done, from the start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub asked_at: f64,
    pub first_step: usize,
    pub early: usize,
    pub text: Option<String>,
    pub spoken: bool,
    pub line: String,
    pub opened: Option<f64>,
    pub speech_end: Option<f64>,
    pub closed: Option<f64>,
    /// the turn was closed by the endpointer (its speaker fell silent), not cut off
    pub endpointed: Option<bool>,
    pub final_at: Option<f64>,
    pub done_at: Option<f64>,
    pub replied_at: Option<f64>,
    pub stopped_at: Option<f64>,
}

impl Request {
    /// When its turn ended, however it did.
    pub fn ended_at(&self) -> Option<f64> {
        self.done_at.or(self.replied_at).or(self.stopped_at)
    }

    /// The request as Python's runtime keeps it (a dict of its requests, the first a spoken one's in result.json as
    /// its speech): what it has, its keys in the order Python's come.
    pub fn record(&self) -> Value {
        let mut m = Map::new();
        m.insert("asked_at".into(), json!(self.asked_at));
        m.insert("first_step".into(), json!(self.first_step));
        m.insert("early".into(), json!(self.early));
        if self.spoken {
            m.insert("spoken".into(), json!(true));
            if !self.line.is_empty() {
                m.insert("line".into(), json!(self.line));
            }
            if let Some(t) = self.final_at {
                m.insert("final_at".into(), json!(t));
            }
        }
        if let Some(text) = &self.text {
            m.insert("text".into(), json!(text));
        }
        // how it went, once that came (endpointed or not; None: push to talk): a recording played as the request has
        // its speech's end right after its opening (Python's _listen), a turn of a microphone after the rest (_hear)
        if let Some(opened) = self.opened {
            m.insert("opened".into(), json!(opened));
            let end = |m: &mut Map<String, Value>| {
                if let Some(e) = self.speech_end {
                    m.insert("speech_end".into(), json!(e));
                }
            };
            if self.line.is_empty() {
                end(&mut m);
            }
            if let Some(c) = self.closed {
                m.insert("closed".into(), json!(c));
            }
            m.insert("endpointed".into(), json!(self.endpointed));
            if !self.line.is_empty() {
                end(&mut m);
            }
        }
        for (k, v) in [("done_at", self.done_at), ("replied_at", self.replied_at), ("stopped_at", self.stopped_at)] {
            if let Some(v) = v {
                m.insert(k.into(), json!(v));
            }
        }
        Value::Object(m)
    }

    /// Its turn ended so, now.
    fn end(&mut self, status: &str, t: f64) {
        match status {
            "done" => self.done_at = Some(t),
            "replied" => self.replied_at = Some(t),
            "stopped" => self.stopped_at = Some(t),
            _ => {}
        }
    }
}

/// How things stand with a run, in a few words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Standing {
    pub text: String,
    pub under_way: bool,       // something goes on: the seconds it has taken are counted
    pub unsaid: bool,          // it stopped, and nobody has said so in words
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunResult {
    pub status: String,
    pub seconds: f64,
    pub steps: Vec<Pass>,
    pub says: Vec<String>,
    pub acted_while_speaking: usize,
    pub hand: usize,
    pub requests: Vec<Request>,
}

/// round(x, 3), as Python rounds.
pub fn r3(x: f64) -> f64 {
    format!("{x:.3}").parse().unwrap_or(x)
}

fn r2(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

fn median(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    r3(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

impl RunResult {
    /// The spoken request the run began with, as Python's Result.speech has it: when speech ended, the turn closed,
    /// the final came; nothing for a typed one.
    pub fn speech(&self) -> Value {
        self.requests.first().filter(|r| r.spoken).map_or_else(|| json!({}), Request::record)
    }

    /// The run in a few numbers, as Python's Result.summary gives them.
    pub fn summary(&self) -> Value {
        let acted: Vec<&Pass> = self.steps.iter().filter(|s| !s.kind.is_empty()).collect();
        let mut out = Map::new();
        out.insert("status".into(), json!(self.status));
        out.insert("seconds".into(), json!(r2(self.seconds)));
        out.insert("actions".into(), json!(acted.len()));
        let first = self.requests.first().filter(|r| r.spoken);
        if let Some(end) = first.and_then(|r| r.speech_end) {
            let r = first.unwrap_or_else(|| unreachable!());
            out.insert("speech_end".into(), json!(end));
            out.insert("final_at".into(), json!(r.final_at));
            out.insert("closed_after_speech".into(), json!(r.closed.map(|c| r3(c - end))));
            out.insert("after_speech".into(), json!(r2(self.seconds - end)));
            out.insert("acted_while_speaking".into(), json!(self.acted_while_speaking));
        }
        let of = |f: fn(&Pass) -> f64, from: &[&Pass]| median(&from.iter().map(|s| f(s)).filter(|x| *x != 0.0).collect::<Vec<_>>());
        let all: Vec<&Pass> = self.steps.iter().collect();
        out.insert("median_observe".into(), json!(of(|s| s.observe, &all)));
        out.insert("median_plan".into(), json!(of(|s| s.plan, &all)));
        out.insert("median_act".into(), json!(of(|s| s.act, &acted)));
        if self.hand > 0 {
            out.insert("hand".into(), json!(self.hand));
        }
        if self.requests.len() > 1 {
            out.insert("requests".into(), Value::Array(self.each()));
        }
        Value::Object(out)
    }

    /// Several requests in one run: each one's timing and steps.
    fn each(&self) -> Vec<Value> {
        self.requests.iter().enumerate().map(|(i, r)| {
            let last = self.requests.get(i + 1).map_or(self.steps.len(), |n| n.first_step).min(self.steps.len());
            let done = r.ended_at();
            let mut m = Map::new();
            m.insert("text".into(), json!(r.text));
            m.insert("asked_at".into(), json!(r.asked_at));
            m.insert("opened".into(), json!(r.opened));
            m.insert("speech_end".into(), json!(r.speech_end));
            m.insert("final_at".into(), json!(r.final_at));
            for (k, v) in [("done_at", r.done_at), ("replied_at", r.replied_at), ("stopped_at", r.stopped_at)] {
                if let Some(v) = v {
                    m.insert(k.into(), json!(v));
                }
            }
            let first = r.first_step.min(last);
            m.insert("actions".into(), json!(self.steps[first..last].iter().filter(|s| !s.kind.is_empty()).count()));
            m.insert("seconds".into(), json!(done.map(|d| r2(d - r.asked_at))));
            m.insert("after_speech".into(), json!(match (done, r.speech_end) {
                (Some(d), Some(e)) => Some(r2(d - e)),
                _ => None,
            }));
            m.insert("acted_while_speaking".into(), json!(r.early));
            Value::Object(m)
        }).collect()
    }
}

/// How an utterance went, as the ears tell it at its end: when it opened, and in seconds from then when the last
/// window of speech ended, when it was closed and when its final came; an error when it was not recognized.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timing {
    /// on the run's clock (Clock::now)
    pub started: Option<f64>,
    pub speech_end: Option<f64>,
    pub closed: f64,
    /// the endpointer closed the turn (else it was cut off); None for a recording played by push to talk
    pub endpointed: Option<bool>,
    pub final_at: Option<f64>,
    pub ended: bool,
    pub error: String,
    /// the windows the gateway's judge judged the turn by (its "over"), for the record's "endpoint"
    pub windows: Option<Value>,
}

/// A spoken request: its recording played into the recognizer as it would be heard, each partial and the final handed
/// to the given words' way as they come (all of them so far, final, lull), and how it went (Python's speak, bound to
/// its clip; see ears::speak).
pub type Speak = Box<dyn FnOnce(&mut dyn FnMut(&str, bool, bool)) -> Result<Timing, String> + Send>;

/// A request the run makes: typed at once, or spoken.
pub enum Ask {
    Typed(String),
    Spoken(Speak),
}

/// Where one utterance's words go (its partials, then its final, a lull marked so) and what is told its end.
pub struct Utterance {
    pub heard: Box<dyn FnMut(&str, bool, bool) + Send>,
    pub done: Box<dyn FnOnce(Timing) + Send>,
}

/// A new utterance begins: where it goes.
pub type Utterances<'a> = &'a (dyn Fn() -> Utterance + Sync);

/// A live microphone, listened to until it ends: each utterance it hears is begun with the given function. An error
/// says why it stopped.
pub type Listen = Box<dyn FnOnce(Utterances) -> Result<(), String> + Send>;

/// What a worker puts on the queue: an event for the core, or a spoken request begun (1) or ended (-1), which the
/// main thread alone counts, in order with the events.
pub enum Ev {
    Event(Event),
    /// one more action of a plan's reply, read whole as the reply comes (Setup.stream_acts)
    Streamed(Streamed),
    Talked(i32),
    /// A worker broke off before it answered: what it was to answer is awaited no more.
    Gone(String),
}

/// An utterance of the live microphone, counted as spoken until this goes: once it is done, or once whoever heard it
/// let it go without saying how it went (a turn begun over it, a panic in the listening). The run never waits on one
/// that will not end.
/// A click of an action that made it a step the user is asked about: where it was made, the control under it that made
/// it one (none where it was asked about for its words, on no control read), and its args (what it does there).
#[derive(Clone, Debug)]
struct AskedClick {
    at: Option<(f64, f64)>,
    control: Option<Element>,
    args: Json,
}

struct Talking(Arc<Shared>);

impl Drop for Talking {
    fn drop(&mut self) {
        self.0.events.put(Ev::Talked(-1));
    }
}

/// A long reply being written: which plan's, how far each plan's reply has come, and when it was last shown.
#[derive(Default)]
struct Telling {
    long: Option<String>,
    /// plans whose reply is in and not yet taken by the core: the core may still call one long (its timer went off
    /// first), and the line it would show then would say the reply is being written, with nothing left to end it
    back: std::collections::HashSet<String>,
    wrote: HashMap<String, (String, bool)>,
    shown_at: f64,
    told_coming: f64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The kind Python's workers give a panic in a call they guard (`except Exception`): an exception of no kind of its
/// own, a RuntimeError.
const PANIC: &str = Exception::RuntimeError.name();

/// Runs `f`, a call Python's workers guard: a panic in it comes back as its words, and the worker goes on with it as
/// the call's failure.
fn caught<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|e| {
        e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default()
    })
}

/// What went wrong in a call into the desktop, as Python's workers hold the exception they caught: its kind (the
/// name Python gives the same trouble, Trouble::kind; a panic is a RuntimeError) and its words.
struct Fell {
    kind: &'static str,
    words: String,
}

impl std::fmt::Display for Fell {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.words)
    }
}

/// A call into the desktop, a panic in it its failure.
fn desk<T>(f: impl FnOnce() -> Result<T, kalino_desktop::drive::Trouble>) -> Result<T, Fell> {
    match caught(f) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(ex)) => Err(Fell { kind: ex.kind(), words: ex.to_string() }),
        Err(words) => Err(Fell { kind: PANIC, words }),
    }
}

/// A call into the model, a panic in it its failure.
fn model<T>(f: impl FnOnce() -> Result<T, Failed>) -> Result<T, Failed> {
    caught(f).unwrap_or_else(|words| Err(Failed::Runtime(words)))
}

/// What the main thread and the workers share.
pub struct Shared {
    clock: Arc<dyn Clock>,
    t0: f64,                           // the clock's reading at the run's start
    trace: Mutex<Option<File>>,
    trace_lost: Mutex<Option<String>>, // why a line could not be written to the trace, the first time one could not
    pub view: Arc<dyn View>,
    pub desktop: Arc<dyn Desktop>,
    planner: Mutex<Arc<dyn Planner>>,
    swap: Mutex<Option<(Arc<dyn Planner>, String)>>,  // a model the user picked, to take over once nothing is under way
    events: Queue<Ev>,
    gate: Mutex<GateState>,
    steps: Mutex<Vec<Pass>>,
    screen: Mutex<Option<Screen>>,
    /// the windows of the last look, front to back: where a click lands (the gate's lands_as_shown, held_from)
    shown: Mutex<Vec<Window>>,
    requests: Mutex<Vec<Request>>,
    telling: Mutex<Telling>,
    core: Mutex<CoreState>,
    placed: Mutex<Option<(Num, Num)>>,
    /// the action last refused for the controls under its clicks, and those controls with their clicks' points
    refusal: Mutex<Option<(String, Vec<AskedClick>)>>,
    /// for the action under way, the points whose surroundings were read for a number pad, and what was read (on_keypad)
    pads: Mutex<Vec<((f64, f64), Vec<Element>)>>,
    pressing: Mutex<f64>,              // until when (seconds of the run) a step's own keys may come in as typed
    hand_at: Mutex<f64>,               // when the user's pointer last moved
    /// the presses of Esc the run counts on from (escapes_from), where it is given them as it begins
    escapes_from: Mutex<Option<(i64, i64)>>,
    words_at: Mutex<f64>,              // when words of the user's last came
    over: AtomicBool,
    interrupted: AtomicBool,           // Ctrl-C: the run ends as Esc ends a request, at the next tick
    listening: AtomicBool,
    typing: AtomicBool,
    deaf: AtomicBool,                  // the desktop passes on nothing the user says: not told to, or told not to
    always: AtomicBool,                // it hears the user all the time, not because they asked (a desktop with no
                                       // switch for it always does)
    silent: AtomicBool,                // that microphone gives nothing but zeros
    sounded: AtomicBool,               // a sound has come from it
    unheard: AtomicBool,               // the last utterance was lost (the user has been told)
    unhear: Mutex<Option<Arc<Unhear>>>,  // the hearing stopped HEARD_FOR after a finished sentence, unless more come
    answered: AtomicBool,              // the model has answered a request, each of which carries a picture
    early: AtomicUsize,
    hand: AtomicUsize,
    look: bool,
    enter: bool,
    window: bool,
    /// a reply's actions run as they are read (Setup.stream_acts), and a batch goes blind where it may (Setup.blind)
    stream_acts: bool,
    blind: bool,
    /// the last step went blind (the screen not let come to rest after it), for the streamed action after it
    unrested: AtomicBool,
    /// the window a streamed batch's keys go to, more of its reply to follow, as its last action left it (held_from),
    /// and whether a wait for a control found that control there (its later clicks go there too: run_action)
    front: Mutex<Option<(String, bool)>>,
    /// when the last step of a streamed batch went out, more of its reply to follow: a wait right after it counts from
    /// then (sit_out)
    sent: Mutex<Option<f64>>,
    mark: String,
    watcher: Option<Mutex<SystemOne>>,  // a System One model asked after each step how it goes (the trace's only)
    workers: Mutex<Vec<Box<dyn Thread>>>,     // those of the core's requests, waited for at the end
    controlled: Mutex<Vec<(f64, String)>>, // each local control of the gate, when it was applied (Clock::now)
    shows: Mutex<Option<Arc<Queue<Option<Show>>>>>,   // the overlay's, sent in order by a thread of their own
    done_checks: Mutex<Vec<Value>>,    // each second look at a task the model called done (CheckDone), for the record
    windows: Mutex<Vec<Value>>,        // each turn's windows as the microphone's gateway judged them, for the record
    hand_rest: Mutex<f64>,             // HAND_REST, but where a stand-in hand moves faster
    watched: AtomicUsize,              // steps the watcher has looked after
    before: Mutex<String>,             // the screen it saw last, as a data URL
    acts: Mutex<Acts>,                 // the actions of one kind in a row, one line in the conversation (act)
    chatted: Mutex<String>,            // the key of the conversation's last line ("" for one with none)
}

/// Actions of one kind in a row, as the conversation shows them: one line under `key`, `said` and how many.
#[derive(Default)]
struct Acts {
    key: String,
    said: String,
    count: usize,
    serial: u64,
}

impl Shared {
    /// Seconds of the run.
    pub fn now(&self) -> f64 {
        self.clock.now() - self.t0
    }

    /// A worker for one of the core's requests (a look, a plan, a step and its coming to rest, a second look): the
    /// run waits for it at its end (Live::finish). Its calls into the desktop and the model fail as Python's workers
    /// let them, a panic in one as an exception there; one that panics anywhere else has a line in the trace, and what
    /// it was to answer (`awaited`, a key of the run's pending) is awaited no more, so the run does not wait on it to
    /// its end: the core's own timers see to the request, as to any whose answer does not come.
    fn work(self: &Arc<Self>, name: String, awaited: Option<String>, f: impl FnOnce(Arc<Shared>) + Send + 'static) {
        let (me, named) = (self.clone(), name.clone());
        let Ok(w) = self.clock.spawn(&name, Box::new(move || {
            let s = me.clone();
            if let Err(words) = caught(move || f(s)) {
                me.log(Who::RUNTIME, &format!("{named} failed: {PANIC}: {words}"), false, &[]);
                if let Some(key) = awaited {
                    me.events.put(Ev::Gone(key));
                }
            }
        })) else { return };
        let mut workers = lock(&self.workers);
        workers.retain(|w| !w.finished());
        workers.push(w);
    }

    /// Whether the run is over: a microphone listened to stops then.
    pub fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    /// The run ends, however it ended (Python's finally in run): the watchers stop at their next look, the overlay's
    /// thread once it has sent what it was given, the workers are waited for (finish); the request under way is said
    /// to end so, and the run's last line written.
    fn end(&self) {
        self.over.store(true, Ordering::SeqCst);
        let shows = lock(&self.shows).clone();
        if let Some(shows) = shows {
            shows.put(None);
        }
        self.finish();
        let status = lock(&self.core).status.clone();
        if OVER.contains(&status.as_str()) {
            let now = r3(self.now());
            if let Some(r) = lock(&self.requests).last_mut().filter(|r| r.ended_at().is_none()) {
                r.end(&status, now);
            }
        }
        self.log(Who::RUNTIME, &format!("end: {status}"), false, &[]);
        self.view.close();
    }

    /// The run is over: the workers of the requests still under way are waited for, WORKERS_GRACE seconds in all, so
    /// none goes on past the run writing a reply nobody reads. What the core gave up it has told the planner to drop
    /// (CancelPlan). One still running after that is left to end on its own, and said in the trace.
    fn finish(&self) {
        let deadline = self.clock.now() + WORKERS_GRACE;
        let workers = std::mem::take(&mut *lock(&self.workers));
        for w in &workers {
            w.join((deadline - self.clock.now()).max(0.0));
        }
        let left: Vec<String> = workers.iter().filter(|w| !w.finished()).map(|w| w.name()).collect();
        if !left.is_empty() {
            self.log(Who::RUNTIME, &format!("still under way after the run: {}", left.join(", ")), false, &[]);
        }
    }

    /// A local control of the gate (Esc, the hand, Enter, a stop): applied here at once, its number for the core.
    fn control(&self, kind: &str) -> i64 {
        let seq = lock(&self.gate).control(kind);
        lock(&self.controlled).push((self.clock.now(), kind.to_string()));
        seq
    }

    /// Each local control of the gate so far, and when it was applied.
    pub fn controlled(&self) -> Vec<(f64, String)> {
        lock(&self.controlled).clone()
    }

    /// Each second look at a task the model called done: its request, seconds, verdict, why and any error.
    pub fn done_checks(&self) -> Vec<Value> {
        lock(&self.done_checks).clone()
    }

    /// Each turn of the microphone listened to, the windows its gateway's judge judged it by, in the order heard
    /// (Python's session keeps them as its "endpoint").
    pub fn windows(&self) -> Vec<Value> {
        lock(&self.windows).clone()
    }

    /// How the core stood when the main thread last handed it an event.
    pub fn core_state(&self) -> CoreState {
        lock(&self.core).clone()
    }

    /// The core's status when the main thread last handed it an event: what most looks at it read, without a copy of
    /// all the rest.
    pub fn status(&self) -> String {
        lock(&self.core).status.clone()
    }

    /// Seconds the user's pointer must have been still before an action goes out (HAND_REST unless set).
    pub fn set_hand_rest(&self, seconds: f64) {
        *lock(&self.hand_rest) = seconds;
    }

    /// Plan with `planner` from now on (a model the user picked): it takes over once nothing is under way, so a
    /// request is planned by one model from its start to its end, the step in hand done first; any thread, the run
    /// going or not. One picked again before it took over takes its place.
    pub fn use_planner(&self, planner: Arc<dyn Planner>, name: &str) {
        *lock(&self.swap) = Some((planner, name.to_string()));
        if !name.is_empty() {
            self.view.note(&lx::model_now_line(name));
        }
    }

    /// Ctrl-C: the gate shuts at once, and the run ends at its next tick. For the app's handler of the signal, which
    /// puts the terminal back first (close or restore).
    pub fn interrupt(&self) {
        self.control("cancel");
        self.interrupted.store(true, Ordering::SeqCst);
    }

    fn put(&self, ev: impl Into<Event>) {
        self.events.put(Ev::Event(ev.into()));
    }

    /// `e` on the overlay of a desktop that has one: sent by a thread of its own (a send is a round trip, which the
    /// main loop does not wait for), one after another in the order given, so the overlay ends on the last; one that
    /// fails holds back none after it. The thread is started with the first, and ends once the run puts None.
    fn show(self: &Arc<Self>, e: Show) {
        let mut shows = lock(&self.shows);
        let queue = shows.get_or_insert_with(|| {
            let queue: Arc<Queue<Option<Show>>> = Arc::new(Queue::new(self.clock.clone()));
            let (sent, desktop) = (queue.clone(), self.desktop.clone());
            let _ = self.clock.spawn("overlay", Box::new(move || {
                while let Some(Some(e)) = sent.take(f64::INFINITY) {
                    let _ = caught(|| desktop.show(&e));
                }
            }));
            queue
        }).clone();
        drop(shows);
        queue.put(Some(e));
    }

    fn planner(&self) -> Arc<dyn Planner> {
        lock(&self.planner).clone()
    }

    fn serves(&self, name: &str) -> bool {
        self.desktop.serves(name)
    }

    /// A line of the run, in its trace and in the view: on a line of its own, or, `passing` (words still being
    /// heard, a plan asked for and dropped, a look), on the bottom line in place of the last that passed.
    pub fn log(&self, who: &str, what: &str, passing: bool, extra: &[(&str, Value)]) {
        let now = self.now();
        let mut m = Map::new();
        m.insert("t".into(), json!(r3(now)));
        m.insert("who".into(), json!(who));
        m.insert("what".into(), json!(what));
        for (k, v) in extra {
            m.insert(k.to_string(), v.clone());
        }
        let line = json::dumps(&Value::Object(m), json::WIRE) + "\n";
        if let Some(f) = lock(&self.trace).as_mut() {
            if let Err(e) = f.write_all(line.as_bytes()).and_then(|_| f.flush()) {
                lock(&self.trace_lost).get_or_insert_with(|| e.to_string());
            }
        }
        self.view.traced(&format!("{now:7.2}s  {who}  {what}"), passing);
    }

    /// Why the trace lacks lines (the first that could not be written: a full disk, say); None when it has them all.
    pub fn trace_lost(&self) -> Option<String> {
        lock(&self.trace_lost).clone()
    }

    /// A line in the conversation panel of a desktop that shows one.
    fn chat(&self, who: &str, text: &str, key: &str, detail: &str, tone: &str) {
        if !text.is_empty() && self.serves("chat") {
            *lock(&self.chatted) = key.to_string();
            self.desktop.chat(who, text, key, detail, tone);
        }
    }

    /// An action, in the conversation as the assistant's step: one after another of the same kind (a drawing's clicks)
    /// are one line, rewritten with how many there are and the label of the last under it, until another line of the
    /// conversation comes between.
    fn act(&self, said: &str, label: &str) {
        let (text, key, detail) = {
            let mut a = lock(&self.acts);
            let goes_on = a.count > 0 && a.said == said && *lock(&self.chatted) == a.key;
            if !goes_on {
                let serial = a.serial + 1;
                *a = Acts { key: format!("{}-acts-{serial}", self.mark), said: said.to_string(), serial,
                            ..Acts::default() };
            }
            a.count += 1;
            let text = if a.count == 1 { said.to_string() } else { format!("{said} ×{}", a.count) };
            (text, a.key.clone(), if label == said { String::new() } else { label.to_string() })
        };
        self.chat("assistant", &text, &key, &detail, "");
    }

    /// The user's words, typed, wherever they are shown.
    fn typed_words(&self, text: &str) {
        *lock(&self.words_at) = self.now();
        self.log(Who::USER, &lx::typed_line(text), false, &[]);
        self.chat("user", text, "", "", "");
        self.view.heard(text, true);
    }

    /// Something about hearing the user went wrong: said in the panel and the terminal, with what still works.
    fn tell(&self, what: &str) {
        let what = if self.typing.load(Ordering::SeqCst) {
            tr("{what} Meanwhile you can type in the terminal; Enter sends it.", &[("what", what)])
        } else {
            what.to_string()
        };
        self.chat("note", &what, "", "", "error");
        self.view.note(&what);
    }

    /// How far a long reply has come, in one line of the conversation rewritten as it comes: `line` says it of what the
    /// reply has written so far, and whether that is text to type.
    fn show_written(&self, t: &mut Telling, request: &str, line: impl FnOnce(&str, bool) -> String) {
        let (text, typing) = t.wrote.get(request).cloned().unwrap_or_default();
        t.shown_at = self.now();
        let key = format!("{}-{request}", self.mark);
        self.chat("assistant", &line(&text, typing), &key, &lx::last_lines(&text, 3, 70), "");
    }

    /// A plan's reply as far as it has come: shown in the conversation once it is a long one, WRITING_EVERY apart at
    /// most, and the core told now and then that it is still coming.
    fn written(&self, request: &str, text: &str, typing: bool) {
        let now = self.now();
        let thinking = lock(&self.core).thinking;     // read before telling's lock: never one inside the other
        let mut t = lock(&self.telling);
        if now - t.told_coming >= COMING_EVERY {
            t.told_coming = now;
            self.put(kalino_base::protocol::Coming { t: now.into(), request: request.into() });
        }
        t.wrote.insert(request.into(), (text.into(), typing));
        if t.long.as_deref() == Some(request) && now - t.shown_at >= WRITING_EVERY {
            self.show_written(&mut t, request, |text, typing| coming_line(text, typing, thinking));
        }
    }

    /// A plan's reply has begun writing its words or a call: the core is told (Began), in order with the rest.
    fn began(&self, request: &str) {
        self.put(Began { t: self.now().into(), request: request.into() });
    }

    /// The core has heard that a plan's reply began writing: a long one's line says so (what the user says now waits
    /// for it).
    fn show_begun(&self, request: &str) {
        let thinking = lock(&self.core).thinking;
        let mut t = lock(&self.telling);
        if t.long.as_deref() == Some(request) {
            self.show_written(&mut t, request, |text, typing| coming_line(text, typing, thinking));
        }
    }

    // -------------------------------------------------------------------------------------------- the user's voice

    /// The user's words so far, or as they finished them, wherever they are shown; `key`: the utterance's own, for the
    /// panel to rewrite its line.
    fn heard_words(self: &Arc<Self>, text: &str, last: bool, key: &str) {
        *lock(&self.words_at) = self.now();
        let said = if last { format!("said: {text}") } else { format!("heard: {text}") };
        self.log(Who::USER, &said, !last, &[]);
        if self.serves("subtitle") {
            let (me, text) = (self.clone(), text.to_string());
            let _ = self.clock.spawn("subtitle", Box::new(move || me.desktop.subtitle(&text)));
        }
        self.chat("user", text, key, "", "");
        let talk = lock(&self.core).talk.clone();
        let is_talk = last && !talk.is_empty() && lx::bare(text) == talk;
        self.view.heard(if is_talk { "" } else { text }, last);
    }

    /// Whether the user is speaking, for a desktop whose icon moves with their voice.
    fn voice(&self, speaking: bool) {
        if self.serves("voice") {
            self.desktop.voice(speaking);
        }
    }

    /// A desktop that hears the user only when asked (the Mac: its key, its menu) stops HEARD_FOR seconds after a
    /// finished sentence, unless more words come first: the stop on its way for older words is called off (Python's
    /// threading.Timer, cancelled).
    fn heard_out(self: &Arc<Self>, last: bool) {
        if !self.serves("listen") {
            return;
        }
        let before = lock(&self.unhear).take();
        if let Some(u) = before {
            u.off.store(true, Ordering::SeqCst);
            u.bell.ring();
        }
        if last {
            let u = Arc::new(Unhear { off: AtomicBool::new(false), bell: self.clock.bell() });
            *lock(&self.unhear) = Some(u.clone());
            let me = self.clone();
            let _ = self.clock.spawn("unhear", Box::new(move || {
                let until = me.clock.now() + HEARD_FOR;
                if u.bell.wait(&mut || u.off.load(Ordering::SeqCst), until) {
                    return;                          // more words came: called off
                }
                if let Err(ex) = desk(|| me.desktop.listen(false, Some(HEARD_FOR))) {   // tapped again since: begun anew
                    me.log(Who::RUNTIME, &format!("could not close the microphone: {ex}"), false, &[]);
                }
            }));
        }
    }

    /// The words being spoken came again as they were: a planner that can warms its cache up with them as if said.
    /// `last`: the partial before, kept per utterance.
    fn held_still(&self, text: &str, done: bool, last: &mut String) {
        if !done && text == last.as_str() && self.planner().warm(text) {
            self.log(Who::RUNTIME, "the words held still: warming up as if said", true, &[]);
        }
        *last = if done { String::new() } else { text.to_string() };
    }

    /// A new utterance from the live microphone: a request of its own once its first word comes (a sound with no
    /// words in it is nothing).
    fn utterance(self: &Arc<Self>) -> Utterance {
        let started = r3(self.now());
        self.planner().connect();                  // they have begun to speak: a request is about to come
        self.desktop.pictures(true);               // and a look after it: its picture is there by the time it comes
        self.voice(true);
        let line: Arc<Mutex<Option<(usize, String)>>> = Arc::default();     // its request and its line in the panel
        let mut last = String::new();
        let (me, at) = (self.clone(), line.clone());
        let heard = move |text: &str, done: bool, lull: bool| {
            let t = me.now();
            let mut at = lock(&at);
            if at.is_none() {
                if text.is_empty() {
                    return;                        // no word yet (or none at all)
                }
                let mut requests = lock(&me.requests);
                let first_step = lock(&me.steps).len();
                let name = format!("u{}", requests.len() + 1);
                requests.push(Request { asked_at: started, first_step, spoken: true, line: name.clone(), ..Request::default() });
                *at = Some((requests.len() - 1, name));
            }
            let (i, name) = at.clone().unwrap_or_default();
            drop(at);
            if done {
                if let Some(r) = lock(&me.requests).get_mut(i) {
                    (r.final_at, r.text) = (Some(r3(t)), Some(text.to_string()));
                }
            }
            me.heard_words(text, done, &format!("{}-{name}", me.mark));
            me.heard_out(done);
            me.put(kalino_base::protocol::Speech { t: t.into(), text: text.into(), r#final: done, lull });
            me.held_still(text, done, &mut last);
        };
        self.events.put(Ev::Talked(1));
        let talking = Talking(self.clone());
        let me = self.clone();
        let done = move |timing: Timing| {
            if let Some(w) = &timing.windows {
                lock(&me.windows).push(w.clone());
            }
            if !timing.error.is_empty() {          // the recognizer is down or broke: the user is told, once
                me.log(Who::RUNTIME, &format!("this utterance was not recognized: {}", timing.error), false, &[]);
                if !me.unheard.load(Ordering::SeqCst) {
                    me.tell(&tr("I could not make out what you said; say it again. If that does not help, press Ctrl-C \
                                 and run kalino again.", &[]));
                }
            }
            me.unheard.store(!timing.error.is_empty(), Ordering::SeqCst);
            let at = lock(&line).clone();
            if let Some((i, _)) = at {
                let finished = lock(&me.requests).get(i).is_some_and(|r| r.final_at.is_some());
                if !timing.error.is_empty() && !finished {
                    me.view.heard("", true);
                    me.put(kalino_base::protocol::Speech { t: me.now().into(), text: String::new(), r#final: true, lull: false });
                }
                let opened = timing.started.map_or(started, |s| s - me.t0);
                if let Some(r) = lock(&me.requests).get_mut(i) {
                    r.opened = Some(r3(opened));
                    r.closed = Some(r3(opened + timing.closed));
                    r.endpointed = timing.endpointed;
                    if let Some(end) = timing.speech_end {
                        r.speech_end = Some(r3(opened + end));
                    }
                }
            }
            me.voice(false);
            drop(talking);
        };
        Utterance { heard: Box::new(heard), done: Box::new(done) }
    }

    /// A spoken request (request `i`): its recording played into the recognizer, its words as they are heard going
    /// to the core, and when it was heard kept with it. A recognition that fails voids the words so far.
    fn listen(self: &Arc<Self>, speak: Speak, i: usize) {
        self.desktop.pictures(true);               // it begins to be spoken: a look will follow
        let key = format!("{}-clip-{}", self.mark, i + 1);
        let mut last = String::new();                  // the partial before, to see the words stop changing
        let mut heard = |text: &str, done: bool, lull: bool| {
            let t = self.now();
            if done {
                if let Some(r) = lock(&self.requests).get_mut(i) {
                    (r.final_at, r.text) = (Some(r3(t)), Some(text.to_string()));
                }
            }
            self.heard_words(text, done, &key);
            self.put(kalino_base::protocol::Speech { t: t.into(), text: text.into(), r#final: done, lull });
            self.held_still(text, done, &mut last);
        };
        match caught(|| speak(&mut heard)).unwrap_or_else(|words| Err(format!("{PANIC}: {words}"))) {
            Ok(timing) => {
                let opened = timing.started.map_or(0.0, |s| s - self.t0);
                if let Some(r) = lock(&self.requests).get_mut(i) {
                    r.opened = Some(r3(opened));
                    r.speech_end = timing.speech_end.map(|e| r3(opened + e));
                    r.closed = Some(r3(opened + timing.closed));
                    r.endpointed = timing.endpointed;
                }
            }
            Err(ex) => {
                self.log(Who::RUNTIME, &format!("recognition failed: {ex}"), false, &[]);
                if lock(&self.requests).get(i).is_some_and(|r| r.final_at.is_none()) {      // the words so far are void
                    self.view.heard("", true);
                    self.put(kalino_base::protocol::Speech { t: self.now().into(), text: String::new(), r#final: true, lull: false });
                }
            }
        }
        self.events.put(Ev::Talked(-1));
    }

    /// The live microphone: each utterance it hears is spoken words for the core. It ending or failing ends the
    /// listening for the session, and the user is told, whatever they see.
    fn hear(self: &Arc<Self>, listen: Listen) {
        self.voice(false);
        let me = self.clone();
        let begin = move || me.utterance();
        match caught(|| listen(&begin)).unwrap_or_else(|words| Err(format!("{PANIC}: {words}"))) {
            Ok(()) => self.typing.store(false, Ordering::SeqCst),  // recordings in place of a microphone: the run ends
            Err(ex) if !self.over.load(Ordering::SeqCst) => {
                self.log(Who::RUNTIME, &format!("microphone failed: {ex}"), false, &[]);
                self.tell(&if self.sounded.load(Ordering::SeqCst) {
                    tr("The microphone stopped. To speak again, press Ctrl-C and run kalino again.", &[])
                } else {
                    tr(UNOPENED, &[])
                });
            }
            Err(_) => {}                           // the agent closing the stream as the run ends: nothing failed
        }
        self.listening.store(false, Ordering::SeqCst);
    }

    /// Whether the desktop passes on what the user says, and whether all the time: one may wait to be told, the user
    /// can turn it off, and switch between being heard all the time and when they ask.
    fn watch_ear(&self) {
        while !self.over.load(Ordering::SeqCst) {
            if let Ok((hears, always)) = self.desktop.ear() {
                self.deaf.store(!hears, Ordering::SeqCst);
                self.always.store(always, Ordering::SeqCst);
            }
            self.clock.sleep(EAR_EVERY);
        }
    }

    /// A real microphone's pieces as they come (16 kHz, 16-bit; the first of its `channels`), watched for the user,
    /// who is told when nothing but zeros has come for SILENT seconds since it opened. An error from the microphone
    /// goes through and ends it; such a stream has no end of its own while the run goes on: ending, it failed (the
    /// last item says so, as Python's ConnectionError). What ears::hear listens to, as Python's session has it.
    pub fn microphone(self: &Arc<Self>, mic: impl Iterator<Item = Result<Vec<u8>, String>> + Send + 'static, channels: usize)
                      -> impl Iterator<Item = Result<Vec<u8>, String>> + Send + 'static {
        let me = self.clone();
        let mut zeros = 0.0;
        let mut ended = false;
        let mut mic = mic;
        std::iter::from_fn(move || {
            if ended {
                return None;
            }
            let piece = match mic.next() {
                Some(Ok(piece)) => piece,
                Some(Err(e)) => {
                    ended = true;
                    return Some(Err(e));
                }
                None => {
                    ended = true;
                    return (!me.over.load(Ordering::SeqCst)).then(|| Err(stream_ended()));
                }
            };
            let samples: Vec<i16> = piece.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]))
                .step_by(channels.max(1)).collect();
            if samples.iter().any(|s| *s != 0) {
                me.sounded.store(true, Ordering::SeqCst);
                me.silent.store(false, Ordering::SeqCst);
            } else if me.deaf.load(Ordering::SeqCst) {
                zeros = 0.0;                       // zeros in place of what it hears
            } else if !me.sounded.load(Ordering::SeqCst) && !me.silent.load(Ordering::SeqCst) {
                zeros += samples.len() as f64 / RATE;
                if zeros >= SILENT {
                    me.silent.store(true, Ordering::SeqCst);
                    me.log(Who::RUNTIME, &format!("nothing but zeros from the microphone for {zeros:.0} s"), false, &[]);
                    let seconds = (zeros.round_ties_even() as i64).to_string();
                    me.tell(&tr("Not a sound from the microphone in {seconds} seconds: see whether it is muted, or not \
                                 the one you speak into.", &[("seconds", &seconds)]));
                }
            }
            Some(Ok(piece))
        })
    }

    // ------------------------------------------------------------------------------------------------ workers

    fn observe(self: &Arc<Self>, rid: String) {
        let t = self.now();
        match desk(|| self.desktop.observe(&rid, t)) {
            Ok(obs) => {
                lock(&self.steps).push(Pass { observe: self.now() - t, ..Pass::default() });
                *lock(&self.screen) = Some(obs.screen.clone());
                *lock(&self.shown) = obs.windows.clone();
                let front = if obs.frontmost.is_empty() { "no window" } else { &obs.frontmost };
                self.log(Who::SCREEN, &format!("observe {rid}: front {front}, {} windows", obs.windows.len()), true,
                         &[("image", json!(obs.image))]);
                self.put(Observed { t: self.now().into(), request: rid, observation: Some(obs), error: String::new() });
            }
            Err(ex) => {
                self.log(Who::SCREEN, &format!("observing failed: {}", ex.words), false, &[]);
                self.clock.sleep(LOOK_AGAIN);
                self.put(Observed { t: self.now().into(), request: rid, observation: None, error: ex.to_string() });
            }
        }
    }

    fn plan(self: &Arc<Self>, req: Plan, pending: Arc<Mutex<HashMap<String, f64>>>) {
        let t = self.now();
        let planner = self.planner();
        let me = Arc::downgrade(self);
        planner.set_writing(Some(Box::new(move |request: &str, text: &str, typing: bool| {
            if let Some(s) = me.upgrade() {
                s.written(request, text, typing);
            }
        })));
        let me = Arc::downgrade(self);
        planner.set_begins(Some(Box::new(move |request: &str| {
            if let Some(s) = me.upgrade() {
                s.began(request);
            }
        })));
        if self.stream_acts {
            let me = Arc::downgrade(self);
            planner.set_acts(Some(Box::new(move |request: &str, got: Result<Step, String>| {
                if let Some(s) = me.upgrade() {
                    s.read_whole(request, got);
                }
            })));
        }
        let got = model(|| planner.plan(&req));
        let took = self.now() - t;
        {
            let mut tel = lock(&self.telling);
            if tel.long.as_deref() == Some(req.request.as_str()) {
                self.show_written(&mut tel, &req.request, |text, typing| {
                    lx::writing_line(text, typing, got.is_ok(), got.is_err())
                });
                tel.long = None;
            }
            // what it wrote stays until the core has its decision (answered), in the main loop: taken out here, a tick
            // between the two drew "Thinking" while the reply's action was about to run
            tel.back.insert(req.request.clone());
        }
        if let Some(last) = lock(&self.steps).last_mut() {
            last.plan = took;
        }
        let (decision, error, kind) = match got {
            Ok(d) => (Some(d), String::new(), String::new()),
            Err(f) => {
                let own = !lock(&self.core).status.is_empty() && !own_server(planner.as_ref()).is_empty();
                let kind = trouble(&f, own, self.answered.load(Ordering::SeqCst));
                (None, format!("{}: {f}", f.kind()), kind)
            }
        };
        if !lock(&pending).contains_key(&req.request) {        // cancelled meanwhile; the core drops it anyway
            self.put(Planned { t: self.now().into(), request: req.request, decision, error });
            return;
        }
        if error.is_empty() && Arc::ptr_eq(&planner, &self.planner()) {
            self.answered.store(true, Ordering::SeqCst);
        }
        let said = if error.is_empty() { describe(decision.as_ref()) } else { error.clone() };
        self.log(Who::MODEL, &format!("{} took {took:.2}s: {said}", req.request), error.is_empty(), &[]);
        self.put(Planned { t: self.now().into(), request: req.request, decision, error: kind });
    }

    /// One more action of a plan's reply read whole while the reply comes (or why the next cannot be read): to the core,
    /// in order with the rest, and in the trace.
    fn read_whole(&self, request: &str, got: Result<Step, String>) {
        let t = self.now();
        let said = match &got {
            Ok(step) => format!("{} {}", step.kind, json::dumps(&Value::Object(step.args.clone()), json::WIRE)),
            Err(why) => format!("cannot be read: {why}"),
        };
        self.log(Who::MODEL, &format!("{request} read: {said}"), true, &[]);
        let (step, error) = match got {
            Ok(step) => (Some(step), String::new()),
            Err(why) => (None, why),
        };
        self.events.put(Ev::Streamed(Streamed { t: t.into(), request: request.into(), step, error }));
    }

    /// A second look at the task the model called done; one that fails, or that this model cannot take, lets the word
    /// through, recorded as no look (an error).
    fn check_done(self: &Arc<Self>, c: CheckDone) {
        let t = self.now();
        let (done, why, error) = match model(|| self.planner().check_done(&c)) {
            Ok((done, why)) => (done, why, String::new()),
            Err(f) => (true, String::new(), format!("{}: {f}", f.kind())),
        };
        let took = r3(self.now() - t);
        let mut check = Map::new();
        check.insert("request".into(), json!(c.request));
        check.insert("seconds".into(), json!(took));
        check.insert("done".into(), json!(done));
        check.insert("why".into(), json!(why));
        if !error.is_empty() {
            check.insert("error".into(), json!(error));
        }
        lock(&self.done_checks).push(Value::Object(check));
        self.log(Who::JUDGE, &lx::done_check_line(&c.request, took, done, &why, &error), done && error.is_empty(), &[]);
        self.put(DoneChecked { t: self.now().into(), request: c.request, done, why, error });
    }

    /// A request read ahead into the model's cache with the screen as it is now (Live::read_ahead). One that fails
    /// loses nothing: the plan after reads it all.
    fn warm(self: &Arc<Self>, request: String, version: i64, transcript: Vec<Words>, history: Vec<Record>, first: i64,
            unfinished: String) {
        let t = self.now();
        let words = transcript.last().map(|w| w.text.clone()).unwrap_or_default();
        let read = match desk(|| self.desktop.observe(&request, t)) {
            Ok(observation) => {
                let req = Plan { request: request.clone(), version, transcript, observation, history, partial: false, held: false, first,
                                 unfinished, since: Default::default() };
                model(|| self.planner().prefill(&req)).map_err(|f| format!("{}: {f}", f.kind()))
            }
            Err(ex) => Err(ex.to_string()),
        };
        match read {
            Ok(true) => self.log(Who::MODEL, &format!("read ahead {request} in {:.2}s: {words}", self.now() - t), true, &[]),
            Ok(false) => {}
            Err(why) => self.log(Who::MODEL, &format!("reading ahead failed: {why}"), true, &[]),
        }
    }

    /// Whether the user's words say yes to the step put to them; a reading that fails is a no.
    fn check_yes(self: &Arc<Self>, c: CheckYes) {
        let t = self.now();
        let (yes, error) = match model(|| self.planner().check_yes(&c)) {
            Ok(yes) => (yes, String::new()),
            Err(f) => (false, format!("{}: {f}", f.kind())),
        };
        self.log(Who::JUDGE, &lx::yes_check_line(&c.request, self.now() - t, yes, &c.act, &c.answer, &error),
                 error.is_empty(), &[]);
        self.put(YesChecked { t: self.now().into(), request: c.request, yes, error });
    }

    /// Whether words heard with nothing going on were said to somebody else; a reading that fails takes them as said
    /// to Kalino.
    fn check_talk(self: &Arc<Self>, c: CheckTalk) {
        let t = self.now();
        let (talk, error) = match model(|| self.planner().heard_talk(&c.words)) {
            Ok(talk) => (talk, String::new()),
            Err(f) => (false, format!("{}: {f}", f.kind())),
        };
        let said = if !error.is_empty() { error.clone() } else if talk { "talk with somebody else".into() } else {
            "said to Kalino".into()
        };
        self.log(Who::JUDGE, &format!("{} in {:.2}s: {said}", c.request, self.now() - t), error.is_empty(), &[]);
        self.put(TalkChecked { t: self.now().into(), request: c.request, talk });
    }

    /// Wait until the user's pointer has been still for HAND_REST (at once when it is).
    fn rest_hand(&self) {
        let mut told = false;
        loop {
            let left = *lock(&self.hand_at) + *lock(&self.hand_rest) - self.now();
            if self.over.load(Ordering::SeqCst) || left <= 0.0 {
                return;
            }
            if !told {
                self.log(Who::RUNTIME, "the mouse is moving: waiting for the hand to rest", true, &[]);
                told = true;
            }
            self.clock.sleep(left);
        }
    }

    /// `on`: the action refused for the control under its click and the act the user said yes to, where this one goes
    /// with that yes (consent).
    /// `after`: the steps of its batch before it (a streamed action: Streamed), which it runs as the later steps of that
    /// batch; `more`: more of the batch may follow, so no look is taken after it; `next`: the batch's step after it,
    /// where that is read already (its last step goes on as a batch's step does before that one).
    fn execute(self: &Arc<Self>, a: Action, on: Option<(String, String)>, after: usize, more: bool,
               next: Option<(String, Json)>) {
        self.rest_hand();
        self.view.still(true);
        let t = self.now();
        let presses = step_parts(&a.kind, &a.args).iter().any(|(kind, _)| PRESSES.contains(&kind.as_str()));
        if presses {
            *lock(&self.pressing) = f64::INFINITY;
        }
        // always an answer: without one the core waits for good
        let (status, reason, look) = caught(|| self.run_action(&a, on.as_ref(), after, more, next.as_ref()))
            .unwrap_or_else(|words| ("failed".into(), format!("{PANIC}: {words}"), None));
        if presses {
            *lock(&self.pressing) = self.now() + KEYS_ARRIVE;
        }
        {
            // each action its own record: a look's first fills the pass that look began, an action after it of the same
            // reply (run as it was read) one of its own, with no look or plan of its own
            let mut steps = lock(&self.steps);
            if steps.last().is_some_and(|s| !s.kind.is_empty()) {
                steps.push(Pass::default());
            }
            if let Some(s) = steps.last_mut() {
                (s.act, s.kind, s.label, s.status) = (self.now() - t, a.kind.clone(), a.label.clone(), status.clone());
            }
        }
        let why = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
        self.log(Who::EXECUTOR, &format!("{} {status}{why}", a.action_id), status == "done", &[]);
        let returning = lock(&self.core).returning.clone();
        if (status == "done" || status == "failed") && a.kind != "wait" && a.action_id != returning {
            self.view.step(&lx::did_line(&a.kind, &a.target, &a.args, &a.label), status == "done");
        }
        if let Some(look) = &look {
            *lock(&self.screen) = Some(look.screen.clone());
            *lock(&self.shown) = look.windows.clone();
            lock(&self.steps).push(Pass::default());       // the next plan starts from this look
            let front = if look.frontmost.is_empty() { "no window" } else { &look.frontmost };
            self.log(Who::SCREEN, &format!("look first {}: front {front}, {} windows, screen not at rest yet", look.obs_id,
                                           look.windows.len()), true, &[("image", json!(look.image))]);
        }
        let looked = look.is_some();
        self.put(Executed { t: self.now().into(), action_id: a.action_id.clone(), status, reason, look });
        if !looked {
            self.view.still(false);
        } else {                                     // after Executed, so the core knows the look its Settled is about
            self.work(format!("settle {}", a.action_id), Some(format!("{}:rest", a.action_id)), move |s| s.settle(a.action_id));
        }
    }

    /// Why the gate holds the action back now ("" when it may start); `started`: before a later step of a batch under
    /// way, which only for a click asks what is in front.
    fn admitted(&self, a: &Action, started: bool) -> String {
        if started && a.kind != "click" {
            return admit(&lock(&self.gate), a, self.now(), "", true, &[]).to_string();
        }
        match desk(|| self.desktop.focused_id()) {
            Ok(focused) => {
                let shown = lock(&self.shown).clone();
                admit(&lock(&self.gate), a, self.now(), &focused, started, &shown).to_string()
            }
            Err(ex) => format!("focus unknown: {}", ex.words),
        }
    }

    /// Why a later step of a batch that presses keys is held back ("" where it may go): the window in front is not the
    /// batch's (`target`), asked again until FOCUS_LAG has passed (a window comes forward a moment after the click or the
    /// key that brings it). A batch's keys go to the window it was planned on; a click moves them to the window it
    /// lands in, of those the last look showed (window_at: the window beside, in a screen split in two), and a step
    /// that is not in place (in_place) to the window in front once the screen has come to rest after it: an app brought
    /// forward to its window, a shortcut or Enter to a window of the app the keys went to (focused; one of another app
    /// came up on its own while the screen came to rest, a notification, a popup: the review of 12-25, 2). No other
    /// step does: a window that came up during a wait, a copy, typing, or while the model wrote the next action gets
    /// none of them, and the screen is looked at again first. The same for the steps of one action and for a reply's actions run as they are read. The recheck of
    /// 00852f7 (12-24), item 3: 00852f7 took the window in front after each streamed action for the batch's and asked
    /// nothing after a shortcut or Enter; within one action no step was asked. Until 12-24 a click moved nothing, and
    /// typing into the window it went into was held back. While it waits, the gate holding the step back (a stop, a
    /// pause, new words) ends the wait with the gate's why (the review of 12-25: a stop during the wait let the typing
    /// go out once the window came in front).
    fn held_from(&self, r: &Action, at: usize, target: &str) -> Result<Option<(String, String)>, String> {
        if at == 0 || !PRESSES.contains(&r.kind.as_str()) {
            return Ok(None);
        }
        let until = self.now() + FOCUS_LAG;
        loop {
            let gate = self.admitted(r, true);
            if !gate.is_empty() {
                return Err(gate);
            }
            match desk(|| self.desktop.focused()) {
                Ok(front) if front.0 == target => return Ok(Some(front)),
                Ok(_) if self.now() >= until => return Err("window_changed".into()),
                Ok(_) => self.clock.sleep(FOCUS_LOOK),
                Err(ex) => return Err(format!("focus unknown: {}", ex.words)),
            }
        }
    }

    /// The last checks before step `r` of a batch (at `at`) touches the screen, in this order, nothing read after them:
    /// the window its keys go to in front (held_from, waited for a moment), or for a shortcut or Enter that is a
    /// batch's first step, what is in front read; then the gate, asked last (admitted, for `gated`). Ok(the window in
    /// front and its app, as read last, where it was) or Err(why it does not go). The review of 12-25, again: the
    /// window in front was read for a shortcut or Enter after the gate was asked, and a stop or another app's window
    /// that came meanwhile got the key.
    fn last_checks(&self, r: &Action, gated: &Action, at: usize, target: &str) -> Result<Option<(String, String)>, String> {
        let mut front = self.held_from(r, at, target)?;
        if front.is_none() && r.kind == "keys" && !in_place(&r.kind, &r.args) {
            front = Some(desk(|| self.desktop.focused()).map_err(|ex| format!("focus unknown: {}", ex.words))?);
        }
        let why = self.admitted(gated, at > 0);
        if why.is_empty() { Ok(front) } else { Err(why) }
    }

    /// Run the action if it may: (status, why, the look after it); done, the why is what its steps said of how they
    /// ran, for the model (a wait's seconds, a scroll cut short), "" for nothing. The gate is asked again right before
    /// the action touches the screen. A click that names what it clicks and misses it goes to the thing of that name
    /// near it (aim). A batch goes out a step at a time, the gate asked before each, so a stop holds back all that is left;
    /// what it held down is let go. The screen comes to rest between two steps only where the next one needs it. A
    /// later click of a batch ends it there, for the model to look again, when the steps before it changed what it
    /// would do that the user is asked about (CHANGED_UNDER), or left no control of the name it gives where it goes
    /// (named).
    ///
    /// A streamed action (`after` steps of its batch before it) runs as the later steps of that batch do; with `more`
    /// of the batch to follow, no look is taken after it. Blind (Setup.blind), a step goes without the screen coming to
    /// rest before a key, a text typed or a named click (that click's name is checked at its turn: found there or near,
    /// it goes; else it is looked for again until the screen has come to rest, then checked as before); the screen
    /// comes to rest before a click that names nothing, after the last step, and after one that is not in place (an app
    /// brought forward, a shortcut, Enter: what it brought up is where the keys after it go, held_from).
    fn run_action(&self, a: &Action, on: Option<&(String, String)>, after: usize, more: bool,
                  next: Option<&(String, Json)>) -> (String, String, Option<Observation>) {
        lock(&self.pads).clear();
        // the window the batch's keys go to (held_from): a streamed batch's from the action before, the planned one
        // for a batch's first action (not one an earlier batch left)
        // and whether a wait for a control found it there: a later click goes there as well, the dialog that control is
        // in having come up as the batch asked
        let (mut target, mut came) = lock(&self.front).take().filter(|_| after > 0)
            .unwrap_or_else(|| (a.window.clone(), false));
        // when the step before went out, for a wait right after it (sit_out): a streamed batch's from the action before
        let mut sent = lock(&self.sent).take().filter(|_| after > 0);
        let why = self.admitted(a, after > 0);
        if !why.is_empty() {
            return ("rejected".into(), why, None);
        }
        let off = self.off_screen(a);
        if !off.is_empty() {
            return ("failed".into(), off, None);
        }
        let mut seen = self.controls(a);
        let aimed = match self.aimed(a, seen.as_deref(), after) {
            Ok(aimed) => aimed,
            Err(why) => return ("failed".into(), why, None),
        };
        let a = match aimed {
            Some(moved) => {
                seen = self.controls(&moved);
                let mut why = covered(a, &moved, seen.as_deref(), after);
                let mut aimed = Some(moved);
                // what is at the point of the thing of its name may be moving still (a page scrolled or loading, the
                // model having seen it as it was): read again as the screen comes to rest, as a later click's name is
                // looked for (BLIND_LOOK, at most BLIND_REST seconds, until what is read there holds still)
                let (until, mut still) = (self.now() + BLIND_REST, 0);
                while why.is_some() && still < HELD_STILL && self.now() < until {
                    self.clock.sleep(BLIND_LOOK);
                    let gate = self.admitted(a, after > 0);
                    if !gate.is_empty() {
                        return ("rejected".into(), gate, None);
                    }
                    let at = self.controls(a);
                    let Ok(again) = self.aimed(a, at.as_deref(), after) else { break };
                    let read = match &again {
                        Some(moved) => self.controls(moved),
                        None => at,
                    };
                    still = if read == seen { still + 1 } else { 0 };
                    why = again.as_ref().and_then(|moved| covered(a, moved, read.as_deref(), after));
                    (seen, aimed) = (read, again);
                }
                if let Some(why) = why {
                    return ("failed".into(), why, None);
                }
                aimed.unwrap_or_else(|| a.clone())
            }
            None => a.clone(),
        };
        let refused = self.refused(&a, seen.as_deref(), on);
        if !refused.is_empty() {
            let under = self.asked_about(&a, seen.as_deref().unwrap_or_default());
            *lock(&self.refusal) = Some((a.action_id.clone(), under));
            return ("refused".into(), refused, None);
        }
        let parts = step_parts(&a.kind, &a.args);
        let (mut status, mut reason, mut look) = ("done".to_string(), String::new(), None);
        let mut told: Vec<String> = Vec::new();         // what the steps that ran say of how they ran (Outcome)
        let mut held: Vec<Action> = Vec::new();
        // the step before was let come to rest, or there was none (blind, it may not have been: Setup.blind)
        let mut rested = after == 0 || !self.unrested.load(Ordering::SeqCst);
        self.unrested.store(false, Ordering::SeqCst);
        let mut n = 0;
        while n < parts.len() {
            let (kind, args) = &parts[n];
            let mut r = Action { kind: kind.clone(), args: args.clone(), ..a.clone() };
            let at = after + n;                         // its place in the batch
            if came && kind == "click" {
                r.window = target.clone();              // into the window a wait for a control found it in
            }
            if let Some(number) = args.get(CONTROL).filter(|_| kind == "click") {    // one the planner did not find
                (status, reason) = ("failed".into(), NO_CONTROL.replace("{n}", &(at + 1).to_string())
                    .replace("{control}", &number.to_string()));
                break;
            }
            if kind == "click" && point(args).is_none() && named_as(args).is_none() {
                (status, reason) = ("failed".into(), NO_TARGET.replace("{n}", &(at + 1).to_string()));
                break;
            }
            let later = at > 0 && kind == "click";
            let under = |r: &Action| self.controls(r).and_then(|c| c.into_iter().next()).flatten();
            let check = |r: &Action| {
                let read = if later && seen.is_some() { Some(under(r)) } else { None };
                let (named, found) = if later {
                    self.named(r, read.clone().flatten().as_deref().unwrap_or(&[]), at)
                } else {
                    (Ok(None), true)
                };
                (read, named, found)
            };
            let (mut read, mut named, found) = check(&r);
            if !rested && !found {                      // blind: looked for again as the screen comes to rest
                let until = self.now() + BLIND_REST;
                let mut still = 0;                      // looks in a row that read under the point what the one before did
                loop {
                    self.clock.sleep(BLIND_LOOK);
                    let (again, moved, found) = check(&r);
                    still = if again.is_some() && again == read { still + 1 } else { 0 };
                    (read, named) = (again, moved);
                    if found || still >= HELD_STILL || self.now() >= until || !self.admitted(&r, true).is_empty() {
                        break;
                    }
                }
            }
            let now_whys = read.as_ref().map(|found| self.whys(&r, found.as_deref()));
            let moved_at = match (&named, &seen) {
                (Ok(Some(moved)), Some(_)) => Some(under(moved)),
                _ => None,
            };
            if let (Ok(Some(moved)), Some(found)) = (&named, &moved_at) {
                if let Some(why) = covered(&r, moved, Some(&[found.clone()]), at) {
                    named = Err(why);
                }
            }
            let moved_whys = match (&named, &moved_at) {
                (Ok(Some(moved)), Some(found)) => Some(self.whys(moved, found.as_deref())),
                _ => None,
            };
            // last: reading the controls and waiting for the window take a moment, and a stop may come meanwhile
            let keys_from = match self.last_checks(&r, if n > 0 { &r } else { &a }, at, &target) {
                Ok(front) => front,
                Err(why) => {
                    (status, reason) = ("rejected".into(), why);
                    break;
                }
            };
            let changed = |now: &Vec<String>| -> Option<String> {
                let before = self.whys(&r, seen.as_ref()?.get(n).cloned().flatten().as_deref());
                let said = if now.is_empty() { "nothing to ask about".to_string() } else { lang::listed(now) };
                (*now != before).then(|| CHANGED_UNDER.replace("{n}", &(at + 1).to_string()).replace("{why}", &said))
            };
            if let Some(why) = now_whys.as_ref().and_then(changed).or_else(|| named.clone().err())
                .or_else(|| moved_whys.as_ref().and_then(changed)) {
                (status, reason) = ("failed".into(), why);
                break;
            }
            if let Ok(Some(moved)) = named {
                r = moved;
            }
            let then = parts.get(n + 1).or(if n + 1 == parts.len() { next } else { None });
            let launch = kind == "activate_app" && self.desktop.observe_after_launch();
            if PRESSES.contains(&kind.as_str()) {
                r.window = target.clone();              // the agent presses its keys only with that window in front
            }
            let until = args.get(UNTIL).map_or(String::new(), |u| u.as_str().unwrap_or("").trim().to_string());
            let ran = if kind == "wait" && !until.is_empty() && held.is_empty() {
                let (seconds, since) = (wait_of(args), sent.take().unwrap_or_else(|| self.now()));
                let role = args.get(ROLE).and_then(Value::as_str).unwrap_or("").trim().to_string();
                let (status, why, found) = caught(|| self.wait_for(&r, seconds, since, &until, &role))
                    .unwrap_or_else(|words| ("failed".into(), format!("{PANIC}: {words}"), None));
                if let Some(window) = found {
                    (target, came) = (window, true);
                }
                (status, why)
            } else if kind == "wait" {
                let (seconds, since) = (wait_of(args), sent.take().unwrap_or_else(|| self.now()));
                caught(|| if held.is_empty() { self.sit_out(&r, seconds, WAIT_PIECE, since) } else { self.hold(&r, seconds) })
                    .unwrap_or_else(|words| ("failed".into(), format!("{PANIC}: {words}")))
            } else {
                // a control of the list beside the screenshot, by its ref (the planner's found_controls): the agent
                // clicks it where it is now; one the agent no longer knows goes once more without it, by its name at
                // the point the list gave
                let by_ref = r.args.shift_remove(REF).and_then(|v| v.as_str().map(str::to_string))
                    .filter(|t| !t.is_empty());
                if let Some(control) = &by_ref {
                    r.target = control.clone();
                }
                loop {
                    let got = if then.is_none() && self.look && !more && !launch {
                        match desk(|| self.desktop.execute_look(&r, &format!("{}-look", a.action_id), self.now())) {
                            Ok((outcome, seen_look)) => {
                                look = seen_look;
                                outcome
                            }
                            Err(ex) => ("failed".into(), ex.to_string()),
                        }
                    } else {
                        let blind = then.is_some_and(|(next, with)| self.blind && in_place(kind, args)
                                                          && goes_blind(next, with, self.serves("near")));
                        let rest = !blind && (then.is_none() || !in_place(kind, args)
                                              || (then.is_some_and(|t| t.0 == "click") && seen.is_some()));
                        sent = Some(self.now());
                        let got = desk(|| self.desktop.execute(&r, rest))
                            .unwrap_or_else(|ex| ("failed".into(), ex.to_string()));
                        if !rest && then.is_some_and(|t| t.0 == "keys") && kind == "keys" {
                            self.clock.sleep(KEY_PACE);
                        }
                        rested = !blind;
                        self.unrested.store(blind, Ordering::SeqCst);
                        got
                    };
                    if got.0 != STALE {
                        break got;
                    }
                    if by_ref.is_none() || r.target.is_empty() {       // nothing else to go by: it failed
                        break ("failed".into(), got.1);
                    }
                    self.log(Who::RUNTIME, &format!("{}: the agent no longer knows {}, so the click goes by its name",
                                                    a.action_id, r.target), true, &[]);
                    r.target.clear();
                }
            };
            (status, reason) = ran;
            if status != "done" {
                break;
            }
            // A launcher's success says nothing about which window now takes keys.
            // Never promote the old focus to a new target. End streamed replies too,
            // even when their next step has not arrived yet.
            if launch {
                let why = "Launch requested. Check that the target application is in front before continuing.";
                if then.is_some() || more {
                    n += 1; // the launch ran, only the suffix was rejected
                    status = "rejected".into();
                    reason = why.into();
                } else {
                    told.push(why.into());
                }
                break;
            }
            if !in_place(kind, args) {                  // it rested: what it brought up is in front (held_from)
                if let Ok((now, app)) = desk(|| self.desktop.focused()) {
                    // an app brought forward: its window; a shortcut or Enter: a window of the app the keys went to
                    let own = kind != "keys" || keys_from.as_ref()
                        .is_some_and(|(was, from)| now == *was || (!app.is_empty() && app == *from));
                    if own {
                        target = now;
                    }
                }
            } else if kind == "click" {                 // the window it lands in, as the last look showed them
                if let Some(w) = point(&r.args).and_then(|(x, y)| window_at(&lock(&self.shown), x.f(), y.f()).cloned()) {
                    target = w.id;
                }
            }
            if !reason.is_empty() {
                told.push(std::mem::take(&mut reason));
            }
            if let Some(at) = point(&r.args) {
                *lock(&self.placed) = Some(at);
            }
            if let Some((_, up)) = LETS_GO.iter().find(|(d, _)| d == kind) {
                // let go wherever the focus went: a release names no window, and the agent checks none for it; and
                // where the pointer is: a stroke cut short ends there (until 12-28 the button came up at the point it
                // went down, and a drawing got a straight line back to where the stroke began)
                let mut args = r.args.clone();
                args.shift_remove("x");
                args.shift_remove("y");
                held.push(Action { kind: up.to_string(), window: String::new(), args, ..r.clone() });
            } else if !held.is_empty() && LETS_GO.iter().any(|(_, u)| u == kind) {
                held.pop();
            }
            n += 1;
        }
        if status == "done" {
            reason = told.join(" ");
            if more {
                *lock(&self.front) = Some((target, came));
                *lock(&self.sent) = sent;
            }
        } else {
            let uncertain = status == INPUT_UNCERTAIN;
            if uncertain {
                status = "failed".into();
                let why = format!("{CHECK_INPUT} {reason}");
                reason = not_known(n, 1, parts.len(), &why);
            } else if n > 0 {
                reason = RAN_IN_PART.replace("{n}", &n.to_string()).replace("{all}", &parts.len().to_string())
                    .replace("{why}", &reason);
            }
            for up in held.iter().rev() {
                if let Err(ex) = desk(|| self.desktop.execute(up, false)) {
                    if uncertain {
                        continue;  // preserve the uncertain write and still try to release the other keys
                    }
                    return ("failed".into(), ex.to_string(), None);     // as Python's: letting go failed, and that is why
                }
            }
        }
        (status, reason, look)
    }

    /// Let `seconds` pass with a key or button down, or as many of them as the gate stays open for the batch.
    fn hold(&self, r: &Action, seconds: f64) -> (String, String) {
        self.sit_out(r, seconds, 0.05, self.now())
    }

    /// A wait the model asked for: its seconds in full on the run's clock, whatever the screen does meanwhile (a page's
    /// clock ticks on), a `piece` at a time, so that a stop or new words end it; done, with how long it lasted
    /// (waited), "" for one of no seconds. They count from `since`: when the step before it went out, the screen's
    /// coming to rest after that step one with them (a page loading after Enter), or else when the wait began. Until
    /// 12-24 they began once the step before had come to rest: after Enter, a wait of 3 s took up to 4.5 (a run of
    /// 12-24: 36 waits of 15 minutes, 29 s).
    fn sit_out(&self, r: &Action, seconds: f64, piece: f64, since: f64) -> (String, String) {
        let t = since;
        loop {
            let left = t + seconds - self.now();
            if left <= 0.0 || !self.admitted(r, true).is_empty() {
                break;
            }
            self.clock.sleep(left.min(piece));
        }
        ("done".into(), if seconds > 0.0 { waited(self.now() - t) } else { String::new() })
    }

    /// A wait for a control (its UNTIL, of its ROLE where it gives one, in the list's words): the controls the agent
    /// reads in the window in front, every BLIND_LOOK seconds from `since` (the step before it went out), no picture
    /// taken and the model asked nothing, until one is there called what UNTIL reads as (judge's reads_as): done, with
    /// how long that took (CAME), and the window it is in; failed once `seconds` have passed without one (NOT_COME),
    /// and at once when another app comes in front meanwhile (APP_CHANGED). A stop, a pause or new words end it as
    /// they end any wait (sit_out). A desktop that reads no controls waits the seconds.
    fn wait_for(&self, r: &Action, seconds: f64, since: f64, until: &str, role: &str)
                -> (String, String, Option<String>) {
        let name = serde_json::to_string(until).unwrap_or_default();       // in quotes, as the model hears it
        let mut app: Option<String> = None;
        loop {
            if !self.admitted(r, true).is_empty() {
                return ("done".into(), waited(self.now() - since), None);
            }
            let read = match desk(|| self.desktop.elements()) {
                Ok(Some(read)) => read,
                Ok(None) => {
                    let (status, why) = self.sit_out(r, seconds, WAIT_PIECE, since);
                    return (status, why, None);
                }
                Err(ex) => return ("failed".into(), ex.to_string(), None),
            };
            let took = self.now() - since;
            let there = read.elements.iter().any(|e| {
                let called = Element { label: e.called().to_string(), ..Element::default() };
                reads_as(until, &called) && (role.is_empty() || role_words(&e.role).eq_ignore_ascii_case(role))
            });
            if there {
                let said = CAME.replace("{name}", &name).replace("{seconds}", &format!("{took:.1}"));
                return ("done".into(), said, Some(read.focused).filter(|w| !w.is_empty()));
            }
            let front = app.get_or_insert_with(|| read.frontmost.clone());
            if !front.is_empty() && !read.frontmost.is_empty() && read.frontmost != *front {
                return ("failed".into(), APP_CHANGED.replace("{app}", &read.frontmost).replace("{name}", &name), None);
            }
            if took >= seconds {
                let said = NOT_COME.replace("{name}", &name).replace("{seconds}", &format!("{seconds:.1}"));
                return ("failed".into(), said, None);
            }
            self.clock.sleep(BLIND_LOOK.min(since + seconds - self.now()).max(0.0));
        }
    }

    /// Whether a later click of a batch still has the control it names where it goes, once the steps before it ran and
    /// `under` is what is read under its point (resolve): Ok(None) where it does, or where nothing near the point says
    /// what it is (nothing to check), and for a click that names nothing; Ok(the click moved) where that control is
    /// near, or elsewhere in the window in front; Err(why) where the batch ends before the click.
    /// Beside it, whether the control of that name was found there or near (a click that names nothing: yes).
    fn named(&self, r: &Action, under: &[Element], n: usize) -> (Result<Option<Action>, String>, bool) {
        let name = named_as(&r.args).unwrap_or_default();
        let name = name.as_str();
        if name.is_empty() {
            return (Ok(None), true);
        }
        let (got, found) = self.resolved(&r.action_id, &r.args, name, under, n);
        (got.map(|moved| moved.map(|(tx, ty)| {
            let mut args = r.args.clone();
            args.insert("x".into(), json!(tx));
            args.insert("y".into(), json!(ty));
            Action { args, ..r.clone() }
        })), found)
    }

    /// Where click `n` of a batch (from 0) that names what it clicks goes as the screen is now (judge's found), `under`
    /// the controls read under its point: Ok(None) where it stays at its point; Ok(Some(the point)) where it goes onto
    /// the thing of that name near its point (aim), or onto the one thing of that name in the window in front;
    /// Err(why) where it does not run and its batch ends before it. A later click of a batch, the steps before it
    /// having run, is not made where the control it would press is another than the one it names (judge's other_than:
    /// its label could have been the name, in the name's letters, and is not the name exactly), at its point however
    /// it was found, near or not (NAMED_GONE, NAMED_UNSURE, NAMED_SEVERAL), or at the thing it would be moved onto
    /// (NAMED_GONE); a first click is not moved onto such a thing, and goes to its point; one that gives no point does
    /// not run (NAMED_NOWHERE). Otherwise a click that gives a point goes there where its name is not found at or
    /// near it, or not once in the window. Elsewhere a name is what the model
    /// saw drawn there and the label other words for it (a calculator's − reads as Subtract, or as the word for it in
    /// the Mac's language), and neither proves the other wrong. A later one waits for what is under its point to hold
    /// still first (the blind look again). A click that gives no point runs only where the name is found once
    /// (NAMED_NOWHERE, NAMED_SEVERAL_NO_POINT, NAMED_UNREAD, NAMED_UNSURE). Until the recheck of 12-24 (and in 0.2.0) a
    /// later click whose name was not found ended its batch, so on a Mac in Chinese each of the calculator's −, ×, = and
    /// . took a plan of its own; from then until the review of 12-25 none did, and a dialog's Block that became Allow
    /// under the point was clicked.
    fn resolve(&self, id: &str, args: &Json, name: &str, under: &[Element], n: usize) -> Result<Option<(i64, i64)>, String> {
        self.resolved(id, args, name, under, n).0
    }

    /// resolve, and whether there is nothing more to look for: the control of that name found at or near its point, or
    /// nothing near a point read at all (a blind step goes on at once there: names cannot tell when it is there).
    fn resolved(&self, id: &str, args: &Json, name: &str, under: &[Element], n: usize)
                -> (Result<Option<(i64, i64)>, String>, bool) {
        use kalino_base::protocol::{named_several, named_why, NAMED_SEVERAL, NAMED_SEVERAL_NO_POINT, NAMED_UNSURE};
        use kalino_wire::controls::{window_reach, NO_POINT};
        let given = point(args);
        let screen = lock(&self.screen).clone();
        let Some(screen) = screen.filter(|_| self.serves("near")) else {
            return (if given.is_some() { Ok(None) } else { Err(named_why(NAMED_UNREAD, n + 1, name)) }, false);
        };
        let (w, h) = (screen.width.f(), screen.height.f());
        let reach = REACH * w;
        let at = given.or_else(|| *lock(&self.placed)).unwrap_or((Num::Float(w / 2.0), Num::Float(h / 2.0)));
        let from = (at.0.f(), at.1.f());
        let asked = given.map_or((NO_POINT.into(), NO_POINT.into()), |(x, y)| (x.f(), y.f()));
        let read = std::cell::Cell::new((0.0, false));      // the window's reading: its milliseconds, and whether in part
        let window = || {
            let t = self.now();
            match desk(|| self.desktop.near_within(asked.0, asked.1, window_reach(w, h), WINDOW_BUDGET)) {
                Ok((all, partial)) => {
                    read.set(((self.now() - t) * 1000.0, partial));
                    let on = |e: &Element| e.frame.is_some_and(|f| {
                        let (cx, cy) = f.center();
                        (0.0..w).contains(&cx) && (0.0..h).contains(&cy)
                    });
                    Reading { things: all.into_iter().filter(on).collect(), whole: !partial }
                }
                Err(ex) => {
                    self.log(Who::RUNTIME, &format!("cannot read the window in front: {ex}"), false, &[]);
                    Reading::default()
                }
            }
        };
        let found = match given {
            Some((x, y)) => {
                let near = || match desk(|| self.desktop.near_within(x.f(), y.f(), reach, REACH_BUDGET)) {
                    Ok((things, partial)) => Reading { things, whole: !partial },
                    Err(ex) => {
                        self.log(Who::RUNTIME, &format!("cannot read what is near ({x}, {y}): {ex}"), false, &[]);
                        Reading::default()
                    }
                };
                found(x.f(), y.f(), name, under, near, reach, window)
            }
            None => found_in_window(from, name, &window()),
        };
        // where it would land holds another control than the one it names (other_than, the name exactly): the thing it
        // would be moved onto, else what is at its point, whatever is near (nothing read near the point proves nothing
        // against a label read at it)
        let landing = match &found {
            Found::Near(_, _, e) | Found::Window(_, _, e) => std::slice::from_ref(e),
            _ => under,
        };
        let other = other_than(name, landing);
        let moved = matches!(found, Found::Near(..) | Found::Window(..));
        // nothing more to look for: the thing at or near the point, or nothing near the point read (names cannot tell)
        let there = !(other && (n > 0 || moved))
            && (matches!(found, Found::There | Found::Near(..)) || matches!((&found, given), (Found::Unread, Some(_))));
        (match (found, given) {
            (_, None) if other && moved => Err(named_why(NAMED_NOWHERE, n + 1, name)),
            (_, Some(_)) if other && moved && n == 0 => Ok(None),       // a first click goes to its point, not onto it
            (Found::Unsure, Some(_)) if other && n > 0 => Err(named_why(NAMED_UNSURE, n + 1, name)),
            (Found::Several(count), Some(_)) if other && n > 0 => {
                let (ms, partial) = read.get();
                self.window_said(id, name, None, count, ms, partial);
                Err(named_several(NAMED_SEVERAL, n + 1, name, count))
            }
            (_, Some(_)) if other && n > 0 => Err(named_why(NAMED_GONE, n + 1, name)),
            (Found::There, _) | (Found::Unread, Some(_)) => Ok(None),
            (Found::Near(tx, ty, e), Some(given)) => {
                self.aim_said(id, given, (tx, ty), &e);
                Ok(Some((tx, ty)))
            }
            (Found::Window(tx, ty, e), _) => {
                let (ms, partial) = read.get();
                self.window_said(id, name, Some((at, (tx, ty), &e)), 1, ms, partial);
                Ok(Some((tx, ty)))
            }
            (Found::Unsure | Found::Gone, Some(_)) => Ok(None),
            (Found::Unsure, None) => Err(named_why(NAMED_UNSURE, n + 1, name)),
            (Found::Several(count), given) => {
                let (ms, partial) = read.get();
                self.window_said(id, name, None, count, ms, partial);
                match given {
                    Some(_) => Ok(None),
                    None => Err(named_several(NAMED_SEVERAL_NO_POINT, n + 1, name, count)),
                }
            }
            (Found::Gone, None) => Err(named_why(NAMED_NOWHERE, n + 1, name)),
            (Found::Unread | Found::Near(..), None) => Err(named_why(NAMED_UNREAD, n + 1, name)),
        }, there)
    }

    /// What bears a name within `reach` of (x, y), read within REACH_BUDGET; none where the desktop read it in part: with
    /// one of two things of a name missing, the other would look like the one meant (judge's aim).
    fn near(&self, x: f64, y: f64, reach: f64) -> Result<Vec<Element>, Fell> {
        desk(|| self.desktop.near_within(x, y, reach, REACH_BUDGET)).map(|(found, partial)| if partial { Vec::new() } else {
            found })
    }

    /// The trace's line on a click moved onto the thing of its name.
    fn aim_said(&self, id: &str, (x, y): (Num, Num), (tx, ty): (i64, i64), e: &Element) {
        let what = if e.label.is_empty() { kalino_base::py::repr_str(&e.value) } else { kalino_base::py::repr_str(&e.label) };
        self.log(Who::CORE, &format!("aim {id}: ({x}, {y}) -> ({tx}, {ty}), onto {} {what}", e.role), true, &[]);
    }

    /// The trace's line on a click whose name was looked for in the window in front: how long the window took to read
    /// and how many things of that name it holds; and where there is one, where the click went: from `from` (its point,
    /// or where the pointer was) to the thing.
    fn window_said(&self, id: &str, name: &str, moved: Option<((Num, Num), (i64, i64), &Element)>, count: usize,
                   ms: f64, partial: bool) {
        let part = if partial { " (in part)" } else { "" };
        let went = match moved {
            Some(((x, y), (tx, ty), e)) => {
                let what = if e.label.is_empty() { kalino_base::py::repr_str(&e.value) } else {
                    kalino_base::py::repr_str(&e.label)
                };
                format!("({x}, {y}) -> ({tx}, {ty}), onto {} {what}", e.role)
            }
            None => "no telling which: not clicked there".into(),
        };
        self.log(Who::CORE, &format!("window {id}: the window read in {ms:.0} ms{part} has {count} of {}; {went}",
                                     kalino_base::py::repr_str(name)), true, &[]);
    }

    /// The action with each click that names what it clicks, and is not on a thing of that name, moved onto the one
    /// near it; the first click looked for as a later one is once the steps before it ran (resolve), the window in front
    /// too. Ok(None) where none moves; Err(why) where the first click does not run (it gives no point, and its name is
    /// not found).
    /// `after`: the steps of its batch before it (a streamed action), whose first click is then a later one.
    fn aimed(&self, a: &Action, seen: Option<&[Option<Vec<Element>>]>, after: usize) -> Result<Option<Action>, String> {
        let screen = lock(&self.screen).clone();
        let serves = self.serves("near");
        let given = step_parts(&a.kind, &a.args);
        let mut parts: Vec<Json> = Vec::new();
        let mut moved = false;
        for (i, (kind, args)) in given.iter().enumerate() {
            let under = seen.and_then(|s| s.get(i).cloned().flatten()).unwrap_or_default();
            let name = if kind == "click" { named_as(args).unwrap_or_default() } else { String::new() };
            let name = name.trim();
            let mut args = args.clone();
            if after + i == 0 && !name.is_empty() {
                if let Some((tx, ty)) = self.resolve(&a.action_id, &args, name, &under, 0)? {
                    args.insert("x".into(), json!(tx));
                    args.insert("y".into(), json!(ty));
                    moved = true;
                }
            } else if let (false, Some(screen), true, Some((x, y))) = (name.is_empty(), &screen, serves, point(&args)) {
                let reach = REACH * screen.width.f();
                if !under.iter().take(3).any(|e| reads_as(name, e)) {
                    match self.near(x.f(), y.f(), reach) {
                        Ok(near) => {
                            if let Some((tx, ty, e)) = aim(x.f(), y.f(), name, &near, reach) {
                                self.aim_said(&a.action_id, (x, y), (tx, ty), e);
                                args.insert("x".into(), json!(tx));
                                args.insert("y".into(), json!(ty));
                                moved = true;
                            }
                        }
                        Err(ex) => self.log(Who::RUNTIME, &format!("cannot read what is near ({x}, {y}): {ex}"), false, &[]),
                    }
                }
            }
            parts.push(args);
        }
        if !moved {
            return Ok(None);
        }
        if a.kind != "seq" {
            return Ok(Some(Action { args: parts.swap_remove(0), ..a.clone() }));
        }
        let steps: Vec<Value> = a.args.get("steps").and_then(Value::as_array).cloned().unwrap_or_default().into_iter()
            .zip(parts).map(|(mut s, args)| {
                s["args"] = Value::Object(args);
                s
            }).collect();
        let mut args = a.args.clone();
        args.insert("steps".into(), Value::Array(steps));
        Ok(Some(Action { args, ..a.clone() }))
    }

    /// Why an action may not run ("" when it may): a point it goes to lies off the screen last seen.
    fn off_screen(&self, a: &Action) -> String {
        let Some(screen) = lock(&self.screen).clone() else { return String::new() };
        let (w, h) = (screen.width.f(), screen.height.f());
        for (_, args) in step_parts(&a.kind, &a.args) {
            if let (Some(x), Some(y)) = (args.get("x").and_then(Value::as_f64), args.get("y").and_then(Value::as_f64)) {
                if !(0.0 <= x && x < w && 0.0 <= y && y < h) {
                    return OFF_SCREEN.into();
                }
            }
        }
        String::new()
    }

    /// The controls under each step of the action as the desktop reads them now: per step, the elements under its
    /// click ([] where none is read), None for a step that clicks nothing; None for a desktop that reads no controls.
    fn controls(&self, a: &Action) -> Option<Vec<Option<Vec<Element>>>> {
        if !self.serves("elements_at") {
            return None;
        }
        let mut at = *lock(&self.placed);
        let mut out = Vec::new();
        for (kind, args) in step_parts(&a.kind, &a.args) {
            if let Some(p) = point(&args) {
                at = Some(p);
            } else if kind == "click" && named_as(&args).is_some() {
                out.push(Some(Vec::new()));         // its point is found as it runs (resolve): none read before
                at = None;
                continue;
            }
            let Some((x, y)) = at.filter(|_| kind == "click") else {
                out.push(None);
                continue;
            };
            match desk(|| self.desktop.elements_at(x.f(), y.f())) {
                Ok(found) => out.push(Some(found)),
                Err(ex) => {
                    self.log(Who::RUNTIME, &format!("cannot read the control at ({x}, {y}): {ex}"), false, &[]);
                    out.push(Some(Vec::new()));
                }
            }
        }
        Some(out)
    }

    /// What a click would do that the user is asked about first, from the controls under it; where nothing is read at
    /// the point, from the model's words for the step.
    fn whys(&self, a: &Action, found: Option<&[Element]>) -> Vec<String> {
        let Some(found) = found else { return Vec::new() };
        let asks = lock(&self.core).asks.clone();
        let asks: Vec<&str> = asks.iter().map(String::as_str).collect();
        let args = if a.kind != "seq" { step_parts(&a.kind, &a.args).swap_remove(0).1 } else { Json::new() };
        if found.is_empty() {
            let why = refuse(&Step { kind: "click".into(), args, label: a.label.clone(), ..Step::default() }, None, true, &asks);
            return if why.is_empty() { Vec::new() } else { vec![why] };
        }
        let mut out: Vec<String> = Vec::new();
        for (_, why) in self.asked_at(&Step { kind: "click".into(), args, ..Step::default() }, found, &asks) {
            if !out.contains(&why) {
                out.push(why);
            }
        }
        out
    }

    /// The controls `found` under a click that make it a step the user is asked about, each with why (judge's refuse):
    /// all of them but a number pad's key that deletes a digit typed (judge's edits_entry), read with the controls
    /// around the click's own point; one without a point of its own is asked about.
    fn asked_at(&self, click: &Step, found: &[Element], asks: &[&str]) -> Vec<(Element, String)> {
        let at = point(&click.args).map(|(x, y)| (x.f(), y.f()));
        found.iter().filter_map(|el| {
            let why = refuse(click, Some(el), true, asks);
            let entry = !why.is_empty() && for_deleting_alone(click, el, asks) && at.is_some_and(|at| self.on_keypad(at, el));
            (!why.is_empty() && !entry).then(|| (el.clone(), why))
        }).collect()
    }

    /// Whether a key at `at`, whose words name deleting, deletes only what is entered there: a number pad's, as the
    /// controls around it read (judge's edits_entry). Not where they cannot be read. What is around a point is read only
    /// for a key whose words name deleting alone (delete_key), and once for an action (pads): a batch asks of the same
    /// key again as each of its clicks comes.
    fn on_keypad(&self, (x, y): (f64, f64), el: &Element) -> bool {
        let screen = lock(&self.screen).clone();
        let Some(screen) = screen.filter(|_| self.serves("near")) else { return false };
        if !delete_key(el) {
            return false;                       // its words name more than deleting: what is around it is not read
        }
        let read = lock(&self.pads).iter().find(|(at, _)| *at == (x, y)).map(|(_, near)| near.clone());
        let near = read.unwrap_or_else(|| {
            let near = self.near(x, y, KEYPAD_REACH * screen.width.f()).unwrap_or_else(|ex| {
                self.log(Who::RUNTIME, &format!("cannot read what is around ({x}, {y}): {ex}"), false, &[]);
                Vec::new()
            });
            lock(&self.pads).push(((x, y), near.clone()));
            near
        });
        edits_entry(el, &near)
    }

    /// Why a click may not run after all ("" when it may), from the controls under each point it clicks: every act
    /// the action would do is named at once, each once. The acts the user said yes to run: those of a step written as
    /// the one they said yes to (Action.yes), and with `on` (consent), those where each click asked about lands on a
    /// control under a click of the refused action `on`, whatever the model wrote for it.
    fn refused(&self, a: &Action, seen: Option<&[Option<Vec<Element>>]>, on: Option<&(String, String)>) -> String {
        let Some(seen) = seen else { return String::new() };
        let mut whys: Vec<String> = Vec::new();
        for ((kind, args), found) in step_parts(&a.kind, &a.args).into_iter().zip(seen.iter()) {
            for why in self.whys(&Action { kind, args, ..a.clone() }, found.as_deref()) {
                if !whys.contains(&why) {
                    whys.push(why);
                }
            }
        }
        let why = lang::listed(&whys);
        if why.is_empty() || self.yes(a, &why, on, seen) { String::new() } else { why }
    }

    /// Whether the user's yes lets this action through. Written as the step they said yes to (Action.yes, the core's
    /// same_step), or a click on the control they said yes to however it is written (`on`, the refused action and the
    /// act): either way its clicks that are steps asked about have to be the ones they said yes to (yes_for), each
    /// once. The yes is spent on the action it lets through: an action after it is asked about again.
    fn yes(&self, a: &Action, why: &str, on: Option<&(String, String)>, seen: &[Option<Vec<Element>>]) -> bool {
        let asked = self.asked_about(a, seen);
        let mut kept = lock(&self.refusal);
        let record = kept.clone();
        if same_act(why, &a.yes) {
            let refused = record.map(|(_, under)| under).unwrap_or_default();
            let lands = refused.is_empty() || self.yes_for(&asked, &refused);
            if lands {
                *kept = None;
            }
            drop(kept);
            let said = if lands { "runs, the user was asked about it and answered" } else {
                "is asked about again: written as the step the user said yes to, its click is on another control"
            };
            self.log(Who::RUNTIME, &format!("{}: {why} {said}", a.action_id), false, &[]);
            return lands;
        }
        let Some((on, _)) = on.filter(|(_, yes)| same_act(why, yes)) else { return false };
        let refused = record.filter(|(id, _)| id == on).map(|(_, under)| under).unwrap_or_default();
        let lands = !asked.is_empty() && asked.iter().all(|c| c.at.is_some()) && self.yes_for(&asked, &refused);
        if lands {
            *kept = None;
        }
        drop(kept);
        let said = if lands { "runs, its click lands on the control" } else {
            "is asked about again, its clicks are not the ones"
        };
        self.log(Who::RUNTIME, &format!("{}: {why} {said} the user said yes to for {on}", a.action_id), false, &[]);
        lands
    }

    /// Whether a click asked about is a click the user said yes to (`r`, of the refused action): doing the same there (judge's
    /// same_doing), and on the same control, at its point or within its frame as near reads it there now (judge's
    /// lands_on); where no control was read under either, at the same point (SAME_POINT); one asked about for its
    /// words alone, with no point, as such a one.
    fn said_yes_to(&self, c: &AskedClick, r: &AskedClick) -> bool {
        same_doing(&c.args, &r.args) && match (c.at, r.at, &c.control, &r.control) {
            (None, None, None, None) => true,
            (Some(at), Some((x, y)), None, None) => (at.0 - x).hypot(at.1 - y) <= SAME_POINT,
            (Some(at), Some((x, y)), Some(el), Some(rc)) if rc.role == el.role && rc.label == el.label => {
                if at == (x, y) {
                    return true;
                }
                match self.near(x, y, 1.0) {
                    Ok(near) => framed(x, y, rc, &near).is_some_and(|f| lands_on(at.0, at.1, el, &f)),
                    Err(ex) => {
                        self.log(Who::RUNTIME, &format!("cannot read the frame of the control at ({x}, {y}): {ex}"), false,
                                 &[]);
                        false
                    }
                }
            }
            _ => false,
        }
    }

    /// Whether the clicks of an action asked about (`asked`) are clicks the user said yes to (`refused`), each of those
    /// going with one of them alone (said_yes_to): a yes to one Send lets one click on it run, not two. The recheck of
    /// 00852f7 (12-24), item 2: 00852f7 let every click asked about run that was like one said yes to, the same one for
    /// as many as came.
    fn yes_for(&self, asked: &[AskedClick], refused: &[AskedClick]) -> bool {
        let mut left: Vec<&AskedClick> = refused.iter().collect();
        asked.iter().all(|c| match left.iter().position(|r| self.said_yes_to(c, r)) {
            Some(i) => {
                left.remove(i);
                true
            }
            None => false,
        })
    }

    /// The clicks of an action that make it a step the user is asked about (AskedClick).
    fn asked_about(&self, a: &Action, seen: &[Option<Vec<Element>>]) -> Vec<AskedClick> {
        let asks = lock(&self.core).asks.clone();
        let asks: Vec<&str> = asks.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for ((kind, args), found) in step_parts(&a.kind, &a.args).into_iter().zip(seen.iter()) {
            let Some(found) = found.as_deref() else { continue };
            let click = Step { kind, args, ..Step::default() };
            let words = Step { label: a.label.clone(), ..click.clone() };
            let at = point(&click.args).map(|(x, y)| (x.f(), y.f()));
            if found.is_empty() && !refuse(&words, None, true, &asks).is_empty() {
                out.push(AskedClick { at, control: None, args: click.args.clone() });
            }
            out.extend(self.asked_at(&click, found, &asks).into_iter()
                .map(|(el, _)| AskedClick { at, control: Some(el), args: click.args.clone() }));
        }
        out
    }

    /// The watcher on the screen a new plan reads, after the step before it.
    fn watch(&self, e: Plan) {
        let Some(watcher) = &self.watcher else { return };
        let seen = caught(|| {
            let now = kalino_base::frames::data_url(&e.observation).map_err(|ex| format!("{}: {ex}", Exception::OsError))?;
            let before = std::mem::replace(&mut *lock(&self.before), now.clone());
            let words: Vec<&str> = e.transcript.iter().map(|w| w.text.as_str()).collect();
            watch::look(&mut lock(watcher), &words.join(" "), &e.history, &now, &before)
                .map_err(|ex| format!("{}: {ex}", ex.kind()))
        }).unwrap_or_else(|words| Err(format!("{PANIC}: {words}")));
        match seen {
            Ok(seen) => {
                let answers: Map<String, Value> = seen.answers.iter().map(|(k, p)| (k.clone(), json!(p))).collect();
                self.log(Who::JUDGE, &watch::seen_line(e.history.len(), &seen), true,
                         &[("answers", Value::Object(answers)), ("step", json!(e.history.len()))]);
            }
            Err(why) => self.log(Who::JUDGE, &format!("the watcher did not answer: {why}"), false, &[]),
        }
    }

    /// Once the screen has come to rest after an action's look: whether it moved on from the look.
    fn settle(self: &Arc<Self>, action_id: String) {
        let moved = match desk(|| self.desktop.settled()) {
            Ok(moved) => moved,
            Err(ex) => {
                self.log(Who::RUNTIME, &format!("cannot see the screen settle: {ex}"), false, &[]);
                true
            }
        };
        self.view.still(false);
        let said = if moved { "changed again, looking again" } else { "same as the first look" };
        self.log(Who::SCREEN, &format!("settled after {action_id}: {said}"), true, &[]);
        self.put(Settled { t: self.now().into(), action_id, moved });
    }

    // ------------------------------------------------------------------------------------------------ watchers

    /// A long poll of the agent, asked again while the run goes on when it breaks off (a tunnel down for a moment).
    fn poll<T>(&self, ask: impl Fn(i64) -> Result<Option<T>, kalino_desktop::drive::Trouble>, after: i64)
               -> Result<Option<T>, Fell> {
        let mut wait = 0.2;
        loop {
            match desk(|| ask(after)) {
                Ok(got) => return Ok(got),
                Err(ex) => {
                    if self.over.load(Ordering::SeqCst) {
                        return Err(ex);
                    }
                    if wait == 0.2 {
                        self.log(Who::RUNTIME, &format!("the agent does not answer, asking again: {ex}"), false, &[]);
                    }
                    self.clock.sleep(wait);
                    wait = (2.0 * wait).min(2.0);
                }
            }
        }
    }

    /// The user's hand: a click, a scroll or a key press while a request is under way takes over (the gate shuts at
    /// once and the core pauses); the pointer only moving holds the next action until it has been still.
    fn watch_hand(self: &Arc<Self>) {
        let got = caught(|| -> Result<(), Fell> {
            let Some(mut seen) = self.poll(|after| self.desktop.user_hand(after), -1)? else { return Ok(()) };
            while !self.over.load(Ordering::SeqCst) {
                let Some(got) = self.poll(|after| self.desktop.user_hand(after), seen.0)? else { return Ok(()) };
                if self.over.load(Ordering::SeqCst) {
                    return Ok(());
                }
                if got.1 > seen.1 && BUSY.contains(&lock(&self.core).status.as_str()) {
                    self.hand.fetch_add(1, Ordering::SeqCst);
                    let seq = self.control("pause");
                    self.log(Who::USER, "took over (clicked, scrolled or pressed a key)", false, &[]);
                    self.view.note(&tr("You used the mouse or the keyboard, so I stopped.", &[]));
                    self.put(Control { t: self.now().into(), kind: "pause".into(), seq });
                } else if got.0 > seen.0 {
                    *lock(&self.hand_at) = self.now();
                }
                seen = got;
            }
            Ok(())
        }).unwrap_or_else(|words| Err(Fell { kind: PANIC, words }));
        if let Err(ex) = got {
            if !self.over.load(Ordering::SeqCst) {
                self.log(Who::RUNTIME, &format!("cannot see the mouse: {ex}"), false, &[]);
            }
        }
    }

    /// The presses of Esc (and of Esc twice) the run counts on from: those its window's menu counted as the run took
    /// over what was typed before it began (menu's attach), which a stop before the run cancelled. Those after them
    /// are stops the run's own; without them, the run counts on from the first it reads.
    pub fn escapes_from(&self, seen: Option<(i64, i64)>) {
        *lock(&self.escapes_from) = seen;
    }

    /// The user pressed Esc: the gate shuts at once and the request under way stops; twice in quick succession
    /// pauses the whole session.
    fn watch_esc(self: &Arc<Self>) {
        let got = caught(|| -> Result<(), Fell> {
            let given = lock(&self.escapes_from).take();
            let first = match given {
                Some(seen) => Some(seen),
                None => self.poll(|after| self.desktop.user_escapes(after), -1)?,
            };
            let Some(mut got) = first else { return Ok(()) };
            while !self.over.load(Ordering::SeqCst) {
                let (seen, twice) = got;
                let Some(now) = self.poll(|after| self.desktop.user_escapes(after), seen)? else { return Ok(()) };
                if self.over.load(Ordering::SeqCst) {
                    return Ok(());
                }
                let (n, t2) = now;
                for (kind, said, new) in [("stop", "pressed Esc", n - seen > t2 - twice), ("halt", "pressed Esc twice", t2 > twice)] {
                    if new {
                        let seq = self.control(kind);
                        self.log(Who::USER, said, false, &[]);
                        self.put(Control { t: self.now().into(), kind: kind.into(), seq });
                    }
                }
                got = now;
            }
            Ok(())
        }).unwrap_or_else(|words| Err(Fell { kind: PANIC, words }));
        if let Err(ex) = got {
            if !self.over.load(Ordering::SeqCst) {
                self.log(Who::RUNTIME, &format!("cannot hear Esc: {ex}"), false, &[]);
            }
        }
    }

    /// A line the user typed while the run goes on, in the terminal (watch_typed) or in a window (an app's, through its
    /// inbox): words to Kalino; Enter alone resumes what is paused. Nothing once the run is over.
    pub fn typed(&self, line: &str) {
        if self.over.load(Ordering::SeqCst) {
            return;
        }
        let text = line.trim();
        if !text.is_empty() {
            let t = self.now();
            let first_step = lock(&self.steps).len();
            lock(&self.requests).push(Request { asked_at: r3(t), first_step, text: Some(text.into()), ..Request::default() });
            self.typed_words(text);
            self.put(Typed { t: t.into(), text: text.into() });
        } else {
            let stopped = { let c = lock(&self.core); c.halted || c.paused };
            if stopped {
                let seq = self.control("resume");
                self.log(Who::USER, "pressed Enter to go on", false, &[]);
                self.put(Control { t: self.now().into(), kind: "resume".into(), seq });
            }
        }
    }

    /// Whether the user can type to the run: in its terminal, as long as that gives lines, or in a window
    /// (Setup.window).
    fn typed_to(&self) -> bool {
        self.typing.load(Ordering::SeqCst) || self.window
    }

    /// What is typed in the terminal while the run goes on, a line at a time (typed).
    fn watch_typed(self: &Arc<Self>) {
        let me = self.clone();
        let pressing = move || me.now() < *lock(&me.pressing);
        let mut each = |line: String| self.typed(&line);
        if let Err(words) = caught(|| self.view.lines(&pressing, &mut each)) {
            self.log(Who::RUNTIME, &format!("cannot read what is typed: {PANIC}: {words}"), false, &[]);
        }
        self.typing.store(false, Ordering::SeqCst);
    }
}

/// Blind (Setup.blind): whether the step before a `kind` step with `args` goes without the screen coming to rest: before
/// a key, a text typed, or a click that names what it clicks where the desktop reads names (`names`: its name is
/// checked at its turn).
fn goes_blind(kind: &str, args: &Json, names: bool) -> bool {
    kind == "keys" || kind == "type"
        || names && kind == "click" && named_as(args).is_some()
}

/// Why a click that names what it clicks, moved onto the thing of that name (`moved`, from `given`; the clicks of a batch
/// from `after`), does not go there: what the desktop reads at its new point (`seen`, under each click of `moved`, the
/// deepest first) is not that thing (a menu or another window over it: NAMED_COVERED); or, for a later click of a
/// batch, it could not be read (NAMED_UNSURE: the steps before it may have changed what is there). The first click of
/// a batch whose new point cannot be read goes, as in 0.2.0: the model saw the screen as it is. None where each moved
/// click lands on the thing of its name.
fn covered(given: &Action, moved: &Action, seen: Option<&[Option<Vec<Element>>]>, after: usize) -> Option<String> {
    use kalino_base::protocol::{named_why, NAMED_UNSURE};
    let parts = step_parts(&given.kind, &given.args).into_iter().zip(step_parts(&moved.kind, &moved.args));
    for (i, ((kind, was), (_, now))) in parts.enumerate() {
        let Some(name) = named_as(&now).filter(|_| kind == "click" && point(&was) != point(&now)) else { continue };
        // nothing read at all there (not even the window: the read failed) is no reading of what is there
        match seen.and_then(|s| s.get(i).cloned().flatten()).filter(|at| !at.is_empty()) {
            Some(at) if at.iter().take(3).any(|e| reads_as(&name, e)) => {}
            Some(_) => return Some(named_why(NAMED_COVERED, after + i + 1, &name)),
            None if after + i == 0 => {}
            None => return Some(named_why(NAMED_UNSURE, after + i + 1, &name)),
        }
    }
    None
}

/// A wait's seconds, 1 when it names none.
fn wait_of(args: &Json) -> f64 {
    args.get("seconds").and_then(Value::as_f64).unwrap_or(1.0)
}

/// The point a step goes to, its x and y as the model gave them (an int stays an int, 500.0 stays 500.0, as Python
/// prints them); None for a step with no point.
fn point(args: &Json) -> Option<(Num, Num)> {
    let of = |k: &str| args.get(k).and_then(|v| Num::deserialize(v).ok());
    Some((of("x")?, of("y")?))
}

/// A plan's answer in the trace, as Python's _describe writes it (the scripts that read traces know it so): a step as
/// its action, its arguments in JSON and its label, and what is wrong with it, if anything; else the kind and words.
fn describe(d: Option<&Decision>) -> String {
    let Some(d) = d else { return "no reply".into() };
    if let (true, Some(s)) = (d.kind == "act", d.step.as_ref()) {
        let wrong = kalino_base::protocol::check_decision(d);
        return format!("{} {} {}{}", s.kind, json::dumps(&Value::Object(s.args.clone()), json::WIRE),
                       kalino_base::py::repr_str(&s.label), if wrong.is_empty() { String::new() } else { format!(" ({wrong})") });
    }
    if d.text.is_empty() { "nothing to do or to say".into() } else { format!("{} {}", d.kind, kalino_base::py::repr_str(&d.text)) }
}

/// A timer due at `at` (seconds of the run), in the order they were started.
#[derive(PartialEq)]
struct Due {
    at: f64,
    n: u64,
    name: String,
}

impl Eq for Due {}

impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Due) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Due {
    fn cmp(&self, other: &Due) -> std::cmp::Ordering {
        self.at.total_cmp(&other.at).then(self.n.cmp(&other.n))
    }
}

/// How a run is set up: Python's Live keyword arguments.
pub struct Setup {
    pub look: bool,
    pub enter: bool,
    pub view: Arc<dyn View>,
    /// a System One model asked after each step whether the steps go round, get anywhere, or have done what was
    /// asked (judge's watch); what it says goes in the trace only
    pub watcher: Option<SystemOne>,
    /// at each lull, the request the words would make is read ahead into the model's cache (Live::read_ahead)
    pub prefill: bool,
    /// the time the run goes by, and the threads it runs on: the machine's (Real), or a test's
    pub clock: Arc<dyn Clock>,
    /// the run's own mark on its lines in the conversation panel ("": one at random)
    pub mark: String,
    /// The seconds the words being spoken hold still before the model is asked from them while the desktop hears the
    /// user all the time; none while it hears them because they asked (a tap of the talk key on a Mac or Windows,
    /// whose double tap switches between the two). The core's hold is set so as each piece of speech comes (None:
    /// the core's own, as it was made).
    pub hold_by_ear: Option<f64>,
    /// A plan's reply is read as it comes, and each of its actions runs as soon as it is read whole (the core's
    /// Streamed); off, replies are taken whole.
    pub stream_acts: bool,
    /// Within a batch, a step goes without the screen coming to rest before a key, a text typed or a named click whose
    /// name is found (run_action); off, the screen comes to rest as before.
    pub blind: bool,
    /// The user types to the run in a window too (an app's, which started this program; Shared::typed takes each
    /// line), whenever: the run waits for what is typed there, as it does while its terminal can be typed in.
    pub window: bool,
}

/// A run with no look, nothing typed, no watcher, no reading ahead, shown nowhere, on the machine's clock.
impl Default for Setup {
    fn default() -> Setup {
        Setup { look: false, enter: false, view: Arc::new(Quiet), watcher: None, prefill: false, clock: Arc::new(Real),
                mark: String::new(), hold_by_ear: None, stream_acts: false, blind: false, window: false }
    }
}

/// A run under way: its end when this goes, as the run ends or as a panic unwinds it (Shared::end).
struct Ending(Arc<Shared>);

impl Drop for Ending {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// A stop of the hearing on its way (heard_out), and how it is called off.
struct Unhear {
    off: AtomicBool,
    bell: Arc<dyn Bell>,
}

/// The run: the core on the main thread, the workers on theirs.
pub struct Live {
    pub s: Arc<Shared>,
    core: Box<dyn Machine>,
    timers: BinaryHeap<Reverse<Due>>,
    n: u64,
    pending: Arc<Mutex<HashMap<String, f64>>>,
    talking: i32,
    doing: (String, f64),
    pub planners: Vec<Arc<dyn Planner>>,
    pub says: Vec<String>,
    wall: f64,
    prefill: bool,
    hold_by_ear: Option<f64>,
    resting: bool,      // the run waits for the user and the desktop's pictures were stopped for it (rest_pictures)
}

impl Live {
    pub fn new(desktop: Arc<dyn Desktop>, planner: Arc<dyn Planner>, mut core: Box<dyn Machine>, trace: &Path,
               setup: Setup) -> std::io::Result<Live> {
        let file = OpenOptions::new().create(true).append(true).open(trace)?;
        let look = setup.look && desktop.serves("execute_look");
        core.set_server(&own_server(planner.as_ref()));
        core.set_reads_controls(desktop.serves("elements_at"));
        core.set_pieces(planner.in_pieces());
        let mark = if setup.mark.is_empty() {
            let mut mark = [0u8; 3];
            let _ = getrandom::fill(&mut mark);
            mark.iter().map(|b| format!("{b:02x}")).collect()
        } else {
            setup.mark
        };
        let clock = setup.clock;
        let s = Arc::new(Shared {
            t0: clock.now(),
            trace: Mutex::new(Some(file)),
            trace_lost: Mutex::default(),
            view: setup.view,
            desktop,
            planner: Mutex::new(planner.clone()),
            swap: Mutex::default(),
            events: Queue::new(clock.clone()),
            gate: Mutex::new(GateState::default()),
            steps: Mutex::default(),
            screen: Mutex::default(),
            shown: Mutex::default(),
            requests: Mutex::default(),
            telling: Mutex::new(Telling { told_coming: f64::NEG_INFINITY, ..Telling::default() }),
            core: Mutex::new(core.state()),
            placed: Mutex::default(),
            refusal: Mutex::default(),
            pads: Mutex::default(),
            pressing: Mutex::new(0.0),
            hand_at: Mutex::new(f64::NEG_INFINITY),
            escapes_from: Mutex::default(),
            words_at: Mutex::new(0.0),
            over: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            listening: AtomicBool::new(false),
            typing: AtomicBool::new(false),
            deaf: AtomicBool::new(false),
            always: AtomicBool::new(true),
            silent: AtomicBool::new(false),
            sounded: AtomicBool::new(false),
            unheard: AtomicBool::new(false),
            unhear: Mutex::default(),
            answered: AtomicBool::new(false),
            early: AtomicUsize::new(0),
            hand: AtomicUsize::new(0),
            look,
            enter: setup.enter,
            window: setup.window,
            stream_acts: setup.stream_acts,
            blind: setup.blind,
            unrested: AtomicBool::new(false),
            front: Mutex::default(),
            sent: Mutex::default(),
            mark,
            watcher: setup.watcher.map(Mutex::new),
            workers: Mutex::default(),
            controlled: Mutex::default(),
            shows: Mutex::default(),
            done_checks: Mutex::default(),
            windows: Mutex::default(),
            hand_rest: Mutex::new(HAND_REST),
            watched: AtomicUsize::new(0),
            before: Mutex::default(),
            acts: Mutex::default(),
            chatted: Mutex::default(),
            clock: clock.clone(),
        });
        let wall = clock.wall();
        Ok(Live { s, core, timers: BinaryHeap::new(), n: 0, pending: Arc::default(), talking: 0,
                  doing: (String::new(), 0.0), planners: vec![planner], says: Vec::new(), wall,
                  prefill: setup.prefill, hold_by_ear: setup.hold_by_ear, resting: false })
    }

    pub fn now(&self) -> f64 {
        self.s.now()
    }

    /// A thread that ends with the run on its own: a watcher or a listener (they stop once over).
    fn spawn(&self, name: &str, f: impl FnOnce(Arc<Shared>) + Send + 'static) {
        let s = self.s.clone();
        let _ = self.s.clock.spawn(name, Box::new(move || f(s)));
    }

    /// Do what the user asks: `text` typed at once; `then`, more typed requests, each made `gap` seconds after the
    /// one before is done (run the core with session); `listen`, a live microphone listened to until it ends or the
    /// time is up, whatever the user says, whenever, going to the core (run it with session). The run ends when
    /// nothing goes on and nobody can say more, or at `timeout`.
    pub fn run(&mut self, text: &str, timeout: f64, then: &[String], gap: f64, listen: Option<Listen>) -> RunResult {
        let first = (!text.is_empty()).then(|| Ask::Typed(text.into()));
        self.run_asks(first, timeout, then.iter().map(|t| Ask::Typed(t.clone())).collect(), gap, listen)
    }

    /// As run, each request typed or spoken (a recording played into the recognizer as it is heard).
    pub fn run_asks(&mut self, first: Option<Ask>, timeout: f64, then: Vec<Ask>, gap: f64, listen: Option<Listen>) -> RunResult {
        let mic = listen.is_some();
        self.s.log(Who::RUNTIME, "start", false, &[("wall", json!(r3(self.wall)))]);
        let ending = Ending(self.s.clone());         // whatever ends it, from here on, ends it as a run ends
        self.deliver(Event::Start(Start { t: self.now().into() }));
        if self.s.serves("user_hand") {
            self.spawn("hand", |s| s.watch_hand());
        }
        if self.s.serves("user_escapes") {
            self.spawn("esc", |s| s.watch_esc());
        }
        if self.s.enter {
            self.s.typing.store(true, Ordering::SeqCst);
            self.spawn("typed", |s| s.watch_typed());
        }
        if let Some(listen) = listen {
            self.s.listening.store(true, Ordering::SeqCst);
            self.spawn("hear", move |s| s.hear(listen));
            if self.s.serves("hears") {
                self.spawn("ear", |s| s.watch_ear());
            }
        }
        if first.is_some() || !mic && !self.s.typed_to() {    // nothing asked yet: it can be typed
            self.ask(first.unwrap_or(Ask::Typed(String::new())));
        }
        let mut left = then;
        let deadline = timeout;
        let mut was = self.s.status();
        loop {
            if self.s.interrupted.load(Ordering::SeqCst) {
                self.s.log(Who::USER, "pressed Esc (Ctrl-C)", false, &[]);
                self.stop();
                break;
            }
            if !self.goes_on(!left.is_empty(), mic) {
                break;
            }
            let status = self.s.status();
            if OVER.contains(&status.as_str()) && status != was {    // all said so far ended so
                let now = r3(self.now());
                for r in lock(&self.s.requests).iter_mut().filter(|r| r.ended_at().is_none()) {
                    r.end(&status, now);
                }
            }
            was = status.clone();
            if self.now() > deadline {
                self.s.log(Who::RUNTIME, "timed out, stopping", false, &[]);
                self.stop();
                break;
            }
            // Stuck, the core waits for other words; from a live microphone or the keyboard they can still come.
            let typing = self.s.typed_to();
            if (status == "cancelled" || status == "stuck" && !mic && !typing) && lock(&self.pending).is_empty() {
                break;
            }
            if OVER.contains(&status.as_str()) && lock(&self.pending).is_empty() && self.talking == 0 && !left.is_empty() {
                let now = r3(self.now());
                let end = {
                    let mut requests = lock(&self.s.requests);
                    let last = requests.last_mut();
                    last.map(|r| {
                        if r.ended_at().is_none() {
                            r.end(&status, now);
                        }
                        r.ended_at().unwrap_or(now)
                    })
                };
                if end.is_some_and(|e| self.now() >= e + gap) {
                    let next = left.remove(0);
                    self.ask(next);
                }
            }
            self.swap_in();
            self.tick();
            self.rest_pictures();
        }
        drop(ending);
        let status = self.s.status();
        RunResult { status, seconds: self.now(), steps: lock(&self.s.steps).clone(), says: self.says.clone(),
                    acted_while_speaking: self.s.early.load(Ordering::SeqCst), hand: self.s.hand.load(Ordering::SeqCst),
                    requests: lock(&self.s.requests).clone() }
    }

    /// What the run still waits for: requests and actions sent out and not answered.
    pub fn pending(&self) -> Vec<String> {
        lock(&self.pending).keys().cloned().collect()
    }

    /// Whether the run goes on: something is under way, more requests are to be made, or the user can still say
    /// something. With a microphone (`mic`) that has ended and nobody to type, a core that waits for words gets none.
    /// A run for one request (no session) ends with it.
    fn goes_on(&mut self, more: bool, mic: bool) -> bool {
        let (status, session) = { let c = lock(&self.s.core); (c.status.clone(), c.session) };
        let typing = self.s.typed_to();
        let said = self.s.listening.load(Ordering::SeqCst) || typing && (session || !OVER.contains(&status.as_str()));
        let busy = !lock(&self.pending).is_empty() || self.talking != 0 || more || !self.s.events.is_empty();
        let asked = !lock(&self.s.requests).is_empty();
        if mic && !said && (!asked || !busy && WAITING.contains(&status.as_str())) {
            return false;
        }
        said || busy || !ENDED.contains(&status.as_str())
    }

    /// Done with the run: its trace is closed (a worker still under way writes no more lines to it).
    pub fn close(&self) {
        *lock(&self.s.trace) = None;
    }

    /// Nothing goes on until the user says or does something (WAITING), nothing is under way, and the user is not
    /// speaking: the desktop's pictures stop at once, so an agent takes no picture of a screen that goes on changing (a
    /// video, a blinking caret) while nobody needs it. The user beginning to speak starts them again, as does a look.
    fn rest_pictures(&mut self) {
        let waiting = WAITING.contains(&self.s.status().as_str()) && lock(&self.pending).is_empty() && self.talking == 0
            && self.s.events.is_empty();
        if waiting && !self.resting {
            self.s.desktop.pictures(false);
        }
        self.resting = waiting;
    }

    /// The model the user picked (Shared::use_planner) takes over, when one is waiting and nothing is under way.
    fn swap_in(&mut self) {
        let status = self.s.status();
        let busy = BUSY.contains(&status.as_str()) || status == "paused" || status == "halted";
        if lock(&self.s.swap).is_none() || !lock(&self.pending).is_empty() || self.talking != 0 || busy {
            return;
        }
        let Some((planner, name)) = lock(&self.s.swap).take() else { return };
        *lock(&self.s.planner) = planner.clone();
        self.planners.push(planner.clone());
        self.core.set_server(&own_server(planner.as_ref()));
        self.core.set_pieces(planner.in_pieces());
        self.s.answered.store(false, Ordering::SeqCst);
        let said = if name.is_empty() { "model switched".to_string() } else { format!("model switched: {name}") };
        self.s.log(Who::RUNTIME, &said, false, &[]);
    }

    /// Make a request: typed at once, or spoken by a thread of its own.
    fn ask(&mut self, req: Ask) {
        let first_step = lock(&self.s.steps).len();
        match req {
            Ask::Typed(text) => {
                lock(&self.s.requests).push(Request { asked_at: r3(self.now()), first_step, text: Some(text.clone()),
                                                      ..Request::default() });
                self.s.typed_words(&text);
                self.deliver(Event::Typed(Typed { t: self.now().into(), text }));
            }
            Ask::Spoken(speak) => {
                let i = {
                    let mut requests = lock(&self.s.requests);
                    requests.push(Request { asked_at: r3(self.now()), first_step, spoken: true, ..Request::default() });
                    requests.len() - 1
                };
                self.talking += 1;
                self.spawn("listen", move |s| s.listen(speak, i));
            }
        }
    }

    pub fn stop(&mut self) {
        let seq = self.s.control("cancel");                   // the executor side shuts at once
        self.deliver(Event::Control(Control { t: self.now().into(), kind: "cancel".into(), seq }));
        lock(&self.pending).clear();
    }

    fn tick(&mut self) {
        let mut wait = 0.2f64;
        if let Some(Reverse(due)) = self.timers.peek() {
            wait = wait.min((due.at - self.now()).max(0.0));
        }
        match self.s.events.take(wait) {
            Some(Ev::Talked(n)) => self.talking += n,
            Some(Ev::Streamed(ev)) => {
                let effects = self.core.stream(ev);
                *lock(&self.s.core) = self.core.state();
                for e in effects {
                    self.effect(e);
                }
            }
            Some(Ev::Gone(key)) => {
                lock(&self.pending).remove(&key);
            }
            Some(Ev::Event(ev)) => {
                let answers = ev.clone();
                self.deliver(ev);
                self.answered(&answers);
                match answers {
                    Event::Speech(w) if self.prefill && w.lull && !w.r#final && !w.text.is_empty() => self.read_ahead(&w.text),
                    Event::Began(b) => self.s.show_begun(&b.request),
                    _ => {}
                }
            }
            None => {}
        }
        while self.timers.peek().is_some_and(|Reverse(d)| d.at <= self.now()) {
            let Some(Reverse(due)) = self.timers.pop() else { break };
            self.deliver(Event::Timer(Timer { t: self.now().into(), timer: due.name }));
        }
        self.show_standing();
    }

    /// Prefill only (--early prefill): the user fell silent on `words`. The request they would make were they final
    /// is read into the model's cache, the screen as it is now in it, nothing asked of the model (the planner's
    /// prefill): once they are final, the plan from them on the same screen reads only what follows them. What the
    /// core would send then, as it stands now: these words a request of their own once the one before is over, else
    /// after the words it has.
    fn read_ahead(&mut self, words: &str) {
        let c = self.s.core_state();
        let fresh = c.session && OVER.contains(&c.status.as_str());
        self.n += 1;
        let request = format!("w{}", self.n);
        let first = c.before + if fresh { c.segments.len() as i64 } else { 0 };
        let mut transcript = if fresh { Vec::new() } else { c.segments };
        transcript.push(Words { text: words.to_string(), typed: false });
        let (version, history, unfinished) = (c.version, self.core.history(), c.unfinished);
        self.s.work(request.clone(), None, move |s| s.warm(request, version, transcript, history, first, unfinished));
    }

    pub fn deliver(&mut self, ev: Event) {
        if let (Some(hold), Event::Speech(_)) = (self.hold_by_ear, &ev) {
            let always = self.s.always.load(Ordering::SeqCst);
            self.core.set_hold(if always { hold } else { 0.0 });
        }
        let effects = self.core.handle(ev);
        *lock(&self.s.core) = self.core.state();
        for e in effects {
            self.effect(e);
        }
    }

    /// A worker's reply is in: what it answers is no longer pending (an action's look still awaits the screen's rest).
    fn answered(&mut self, ev: &Event) {
        let mut pending = lock(&self.pending);
        match ev {
            Event::Observed(o) => {
                pending.remove(&o.request);
            }
            Event::Planned(p) => {
                pending.remove(&p.request);
                let mut tel = lock(&self.s.telling);
                tel.back.remove(&p.request);
                tel.wrote.remove(&p.request);           // the core has the decision now: the bottom line goes on from it
            }
            Event::Executed(x) => {
                pending.remove(&x.action_id);
                if x.look.is_some() {
                    pending.insert(format!("{}:rest", x.action_id), self.s.now());
                }
            }
            Event::Settled(s) => {
                pending.remove(&format!("{}:rest", s.action_id));
            }
            _ => {}
        }
    }

    fn effect(&mut self, e: Effect) {
        let now = self.now();
        match e {
            Effect::Gate(g) => {
                lock(&self.s.gate).update(&g);
            }
            Effect::Observe(o) => {
                lock(&self.pending).insert(o.request.clone(), now);
                self.s.work(format!("observe {}", o.request), Some(o.request.clone()), move |s| s.observe(o.request));
            }
            Effect::Plan(p) => {
                self.core.set_pieces(self.s.planner().in_pieces());    // as its last reply came (a client may stop streaming)
                lock(&self.pending).insert(p.request.clone(), now);
                self.s.log(Who::CORE, &format!("plan {} (v{})", p.request, p.version), true, &[]);
                let watched = self.s.watched.load(Ordering::SeqCst);
                if self.s.watcher.is_some() && p.history.len() > watched && !p.observation.image.is_empty() {
                    self.s.watched.store(p.history.len(), Ordering::SeqCst);
                    let seen = p.clone();
                    self.s.work(format!("watch {}", p.request), None, move |s| s.watch(seen));
                }
                let pending = self.pending.clone();
                self.s.work(format!("plan {}", p.request), Some(p.request.clone()), move |s| s.plan(p, pending));
            }
            Effect::Probe(p) => {          // no judge here: every step under the bar goes
                self.s.put(kalino_base::protocol::Probed { t: now.into(), request: p.request, p: 1.0.into(),
                                                           error: String::new() });
            }
            Effect::CheckDone(c) => self.s.work(format!("check done {}", c.request), None, move |s| s.check_done(c)),
            Effect::CheckYes(c) => self.s.work(format!("check yes {}", c.request), None, move |s| s.check_yes(c)),
            Effect::CheckTalk(c) => self.s.work(format!("check talk {}", c.request), None, move |s| s.check_talk(c)),
            Effect::CancelPlan(CancelPlan { request }) => {
                lock(&self.pending).remove(&request);
                // a long one's line says it stopped, or, the core going on with the step, that the step starts again
                let goes_on = ["working", "offline"].contains(&lock(&self.s.core).status.as_str());
                {
                    let mut tel = lock(&self.s.telling);
                    if tel.long.as_deref() == Some(request.as_str()) {
                        self.s.show_written(&mut tel, &request, |text, typing| {
                            if goes_on { lx::started_again_line() } else { lx::writing_line(text, typing, false, true) }
                        });
                        tel.long = None;
                    }
                }
                self.s.planner().cancel(&request);
                self.s.log(Who::CORE, &lx::cancel_plan_line(&request), true, &[]);
            }
            Effect::Dispatch(d) => {
                let a = d.action;
                lock(&self.pending).insert(a.action_id.clone(), now);
                let (speaking, returning) = { let c = lock(&self.s.core); (c.speaking, c.returning == a.action_id) };
                if speaking {
                    self.s.early.fetch_add(1, Ordering::SeqCst);
                    if let Some(r) = lock(&self.s.requests).last_mut() {
                        r.early += 1;
                    }
                }
                self.s.log(Who::CORE, &format!("dispatch {} {} {}", a.action_id, a.kind, kalino_base::py::repr_str(&a.label)),
                           a.kind == "wait", &[("args", Value::Object(a.args.clone()))]);
                let said = lx::caption(&a.kind, &a.target, &a.args, "");
                if !returning {
                    self.s.act(&said, &a.label);
                }
                self.show_standing();                  // before the step runs: while it does, the view keeps still
                let (on, after, more, next) = {
                    let c = lock(&self.s.core);
                    let s = &c.streaming;
                    let (after, more, next) = if s.0 == a.action_id { (s.1, s.2, s.3.clone()) } else { (0, false, None) };
                    ((c.consent.0 == a.action_id).then(|| (c.consent.1.clone(), c.consent.2.clone())), after, more, next)
                };
                self.s.work(format!("execute {}", a.action_id), Some(a.action_id.clone()),
                            move |s| s.execute(a, on, after, more, next));
            }
            Effect::Show(show) => {
                if !show.label.is_empty() || !show.candidates.is_empty() {
                    self.s.log(Who::OVERLAY, &format!("{}: {}", show.status, show.label), true, &[]);
                }
                if NOTED.contains(&show.status.as_str()) {
                    self.note(&show);
                }
                if self.s.serves("show") {
                    self.s.show(show);
                }
            }
            Effect::Say(say) => {
                self.says.push(say.text.clone());
                let shown = lx::shown(&say.text);
                self.s.chat("assistant", &shown, "", "", "");
                self.s.view.said(&shown);
                self.s.log(Who::ASSISTANT, &shown, false, &[]);
            }
            Effect::StartTimer(t) => {
                self.n += 1;
                self.timers.push(Reverse(Due { at: t.at.f(), n: self.n, name: t.timer }));
            }
            Effect::Drop(d) => self.s.log(Who::CORE, &lx::drop_line(&d.request, &d.reason), true, &[]),
            Effect::Accepted(a) => self.s.planner().accept(&a.request),
            Effect::Long(l) => {
                self.s.log(Who::CORE, &format!("{} is a long reply", l.request), true, &[]);
                let thinking = lock(&self.s.core).thinking;
                let mut tel = lock(&self.s.telling);
                if !tel.back.contains(&l.request) {
                    tel.long = Some(l.request.clone());
                    self.s.show_written(&mut tel, &l.request, |text, typing| coming_line(text, typing, thinking));
                }
            }
        }
    }

    // ---------------------------------------------------------------------------------------- how things stand

    /// How things stand, on the view's bottom line.
    fn show_standing(&mut self) {
        let now = self.standing();
        if now.text != self.doing.0 {
            self.doing = (now.text.clone(), self.now());
        }
        let since = self.doing.1.max(*lock(&self.s.words_at));    // they wait from their last word on
        let lasted = (self.now() - since) as i64;
        let seconds = if lasted as f64 >= COUNTED { format!("… {lasted} s") } else { "…".into() };
        let text = if now.under_way { format!("{}{seconds}", now.text) } else { now.text.clone() };
        self.s.view.state(&text, now.unsaid);
    }

    pub fn standing(&self) -> Standing {
        let (status, asked, let_go, acting, timer, planning) = {     // what it reads of the core, and only that
            let c = lock(&self.s.core);
            (c.status.clone(), c.asked, c.let_go, c.acting.clone(), c.timer.clone(), c.planning.clone())
        };
        let status = status.as_str();
        let listening = self.s.listening.load(Ordering::SeqCst);
        let typing = self.s.typing.load(Ordering::SeqCst);
        if status == "choosing" || status == "stuck" && asked {
            return Standing { text: tr("Waiting for your answer", &[]), ..Standing::default() };
        }
        if let Some((_, said)) = STOPPED.iter().find(|(s, _)| *s == status) {
            let how = self.how_here();
            let said = tr(said, &[]);
            let text = if how.is_empty() { said } else { tr("{said}: {how}", &[("said", &said), ("how", &how)]) };
            return Standing { text, unsaid: status == "paused", ..Standing::default() };
        }
        if status == "cancelled" {
            return Standing::default();
        }
        if WAITING.contains(&status) {
            let text = if listening && self.s.deaf.load(Ordering::SeqCst) {
                tr("Not listening", &[])
            } else if listening && self.s.silent.load(Ordering::SeqCst) {
                tr("No sound from the microphone", &[])
            } else if status == "listening" && let_go {
                tr("Listening; that seemed to be talk with somebody else", &[])
            } else if listening {
                tr(Overlay::LISTENING, &[])
            } else if typing {
                tr("Type what to do, then press Enter", &[])
            } else {
                String::new()
            };
            return Standing { text, ..Standing::default() };
        }
        if status == "offline" {
            return Standing { text: tr("Waiting for the connection", &[]), under_way: true, ..Standing::default() };
        }
        if let Some(a) = &acting {
            let step = lx::did_line(&a.kind, &a.target, &a.args, &a.label);
            let text = if a.kind == "wait" { step } else { tr("Doing: {step}", &[("step", &step)]) };
            return Standing { text, under_way: true, ..Standing::default() };
        }
        let again = self.timers.iter().map(|Reverse(d)| d)
            .find(|d| d.name == timer && d.name.starts_with("again")).map(|d| d.at);
        if let Some(at) = again {
            let seconds = ((at - self.now()).round_ties_even() as i64).max(1).to_string();    // Python's round
            return Standing { text: tr("Trying again in {seconds} s", &[("seconds", &seconds)]), ..Standing::default() };
        }
        let written = planning.as_ref().and_then(|p| lock(&self.s.telling).wrote.get(p).map(|w| !w.0.is_empty()))
            .unwrap_or(false);
        Standing { text: tr(if written { "Writing" } else { "Thinking" }, &[]), under_way: true, ..Standing::default() }
    }

    /// How the user goes on with what is paused, as said where they type: the terminal.
    fn how_here(&self) -> String {
        let (listening, typing) = (self.s.listening.load(Ordering::SeqCst), self.s.typing.load(Ordering::SeqCst));
        match (listening, typing) {
            (true, true) => tr("say “continue” or press Enter to go on", &[]),
            (true, false) => tr("say “continue” to go on", &[]),
            (false, true) => tr("press Enter to go on", &[]),
            _ => String::new(),
        }
    }

    /// How things stand, in the conversation; paused, with how to go on.
    fn note(&self, e: &Show) {
        let mut said = tr(&e.status, &[]);
        if !e.label.is_empty() {
            said += &lx::about_line(&e.label);
        }
        let how = self.how_on(&e.status);
        let text = if how.is_empty() { said } else { tr("{said}. {how}", &[("said", &said), ("how", &how)]) };
        self.s.chat("note", &text, "", "", if how.is_empty() { "" } else { "tip" });
    }

    /// What the user does next, by what this session takes: its microphone, the terminal's Enter, or neither.
    fn how_on(&self, status: &str) -> String {
        let listening = self.s.listening.load(Ordering::SeqCst);
        if status == Overlay::STOPPED && listening {
            return tr("Ready for your next request.", &[]);
        }
        if status != Overlay::PAUSED && status != Overlay::HALTED {
            return String::new();
        }
        match (listening, self.s.enter) {
            (true, true) => tr("Say “continue” or press Enter in the terminal.", &[]),
            (true, false) => tr("Say “continue” to resume.", &[]),
            (false, true) => tr("Press Enter in the terminal to resume.", &[]),
            _ => tr("No live input. Restart the request in the terminal.", &[]),
        }
    }
}

#[test]
fn uncertain_input_stops_the_batch_before_enter() {
    use kalino_base::protocol::not_known_of;
    use kalino_desktop::drive::{done, Outcome, Trouble as DesktopError};
    use kalino_planner::brief::Call;

    struct Fake(Mutex<Vec<String>>);
    impl Desktop for Fake {
        fn observe(&self, _: &str, _: f64) -> Result<Observation, DesktopError> { unreachable!() }
        fn focused_id(&self) -> Result<String, DesktopError> { Ok("window".into()) }
        fn serves(&self, name: &str) -> bool { name == "execute_look" }
        fn execute(&self, a: &Action, _: bool) -> Result<Outcome, DesktopError> {
            lock(&self.0).push(a.kind.clone());
            Ok(if a.kind == "type" { (INPUT_UNCERTAIN.into(), "Unconfirmed.".into()) } else { done() })
        }
    }
    impl Planner for Fake {
        fn plan(&self, _: &Plan) -> Result<Decision, Failed> { unreachable!() }
        fn calls(&self) -> Vec<Call> { vec![] }
    }

    let fake = Arc::new(Fake(Mutex::default()));
    let core = Core::new("", CoreConfig::default(), None);
    let trace = Path::new(if cfg!(windows) { "NUL" } else { "/dev/null" });
    let setup = Setup { look: true, ..Setup::default() };
    let live = Live::new(fake.clone(), fake.clone(), Box::new(core), trace, setup).unwrap();
    let mut a = Action { kind: "type".into(), window: "window".into(), expires_at: Num::Int(60), version: -1,
                         ..Action::default() };
    let (status, reason, _) = live.s.run_action(&a, None, 0, false, None);
    assert_eq!(status, "failed");
    assert!(matches!(not_known_of(&reason), Some((0, 1, 1, _))));
    assert!(reason.contains("Do not repeat"));
    assert_eq!(*lock(&fake.0), ["type"]);
    lock(&fake.0).clear();
    a.kind = "seq".into();
    a.args.insert("steps".into(), json!([{"kind":"keys","args":{"combo":"home"}}, {"kind":"type"},
                                         {"kind":"keys","args":{"combo":"return"}}]));
    let (status, reason, _) = live.s.run_action(&a, None, 0, false, None);
    assert_eq!(status, "failed");
    assert!(matches!(not_known_of(&reason), Some((1, 1, 3, _))));
    assert_eq!(*lock(&fake.0), ["keys", "type"]);
}

#[test]
fn unconfirmed_launch_ends_the_batch_before_any_input() {
    use kalino_base::protocol::ran_in_part_of;
    use kalino_desktop::drive::{done, Outcome, Trouble as DesktopError};
    use kalino_planner::brief::Call;

    use std::sync::atomic::AtomicUsize;
    struct Launch {
        ran: Mutex<Vec<String>>,
        // Virtual time in milliseconds advances when the desktop settles.
        now: AtomicUsize,
        focused_at: Option<usize>,
        asynchronous: bool,
    }
    impl Desktop for Launch {
        fn observe(&self, _: &str, _: f64) -> Result<Observation, DesktopError> { unreachable!() }
        fn observe_after_launch(&self) -> bool { self.asynchronous }
        fn focused_id(&self) -> Result<String, DesktopError> {
            Ok(if self.focused_at.is_some_and(|t| self.now.load(Ordering::SeqCst) >= t) {
                "editor"
            } else { "chat" }.into())
        }
        fn serves(&self, name: &str) -> bool { name == "execute_look" }
        fn execute(&self, a: &Action, rest: bool) -> Result<Outcome, DesktopError> {
            lock(&self.ran).push(a.kind.clone());
            if a.kind == "activate_app" { assert!(rest); }
            if rest { self.now.fetch_add(400, Ordering::SeqCst); }
            Ok(done())
        }
        fn execute_look(&self, _: &Action, _: &str, _: f64) -> Result<(Outcome, Option<Observation>), DesktopError> {
            panic!("an early look cannot acknowledge a launch")
        }
    }
    impl Planner for Launch {
        fn plan(&self, _: &Plan) -> Result<Decision, Failed> { unreachable!() }
        fn calls(&self) -> Vec<Call> { vec![] }
    }

    for (focused_at, asynchronous) in [(Some(2000),true), (None,true), (Some(100),false)] {
        let fake = Arc::new(Launch { ran: Mutex::default(), now: AtomicUsize::new(0), focused_at, asynchronous });
        let core = Core::new("", CoreConfig::default(), None);
        let trace = Path::new(if cfg!(windows) { "NUL" } else { "/dev/null" });
        let setup = Setup { look: asynchronous, ..Setup::default() };
        let live = Live::new(fake.clone(), fake.clone(), Box::new(core), trace, setup).unwrap();
        let mut a = Action { kind: "seq".into(), window: "chat".into(), expires_at: Num::Int(60), version: -1,
                             ..Action::default() };
        a.args.insert("steps".into(), json!([{"kind":"activate_app","args":{"app":"Editor"}},
                                             {"kind":"type","args":{"text":"Hello"}},
                                             {"kind":"keys","args":{"combo":"return"}}]));
        let (status, reason, look) = live.s.run_action(&a, None, 0, false, None);
        if !asynchronous {
            assert_eq!(status, "done");
            assert_eq!(*lock(&fake.ran), ["activate_app","type","keys"]);
            continue;
        }
        assert_eq!(*lock(&fake.ran), ["activate_app"]);
        assert_eq!(status, "rejected");
        assert!(matches!(ran_in_part_of(&reason), Some((1, 3, _))));
        assert!(look.is_none());
        // Also cover streaming, before the next step is known.
        a.kind = "activate_app".into();
        a.args = json!({"app":"Editor"}).as_object().unwrap().clone();
        for more in [false,true] {
            fake.now.store(0,Ordering::SeqCst);
            let (status, _, look) = live.s.run_action(&a,None,0,more,None);
            assert_eq!(status,if more { "rejected" } else { "done" });
            assert!(look.is_none());
        }
    }
}
