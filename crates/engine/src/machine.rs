//! The task state machine: speech and screen in, checked actions out. With commit partial it plans from the words as
//! they are spoken, and acts before they end: with early probe a step cheap to undo (commit_bar), with early model the
//! step the model chooses. Its actions go to the desktop one at a time, since a desktop has one pointer and one
//! keyboard focus, which two actions at once would each move. It gives the same effects for the same events, byte for
//! byte (recorded sessions say what it gives).
//!
//! Pure: it never reads a clock, never does I/O, never starts a thread. The runtime feeds it events and carries out
//! the effects it returns, so offline replay and the live desktop client drive exactly the same object.
//!
//! What it guarantees:
//!   * New speech, pause, resume and cancel each bump the intent version, and the executor gate refuses actions
//!     stamped with any other version.
//!   * A model reply is used only if it answers the plan in flight, for the current version, made from an observation
//!     no focus change has outdated.
//!   * A stop phrase heard pauses at once, whatever is under way, and nothing is sent after it until the user goes on:
//!     the rest of the utterance it is in starts nothing before its final, which keeps the pause unless words after the
//!     stop ask for something.
//!   * If an action's effect cannot be confirmed twice in a row, the task pauses and says which step it is stuck on.
//!   * A plan may start from a look: the screen as an action left it, before it came to rest. Its action runs only
//!     once the screen has come to rest as the look showed it; if the screen moved on, the plan is void and the screen
//!     is looked at again.
//!   * A reply streamed runs its actions as they are read whole, each checked as a step of a whole reply is (the
//!     version, the user's yes, the words planned from, the screen at rest); they make one batch, recorded once as the
//!     batch would be. One that cannot run ends the batch: the rest of the reply is read and not run. Once one of its
//!     actions has gone, the reply is read to its end, whatever stops the batch, and the next plan waits for it.
//!
//! Its numbers are the protocol's Num: an int or a float as Python had it, so a time the core works out is written as
//! Python's core writes it.

use kalino_base::frames::{glance, same_screen};
use kalino_base::lang::{self, tr};
use kalino_base::lexicon::{self as lx, Trouble};
use kalino_base::protocol::{check_decision, meets, period, switch_step, Accepted, Action, Began, CancelPlan, CheckDone,
    CheckTalk, CheckYes, Choice, Coming, Control, Decision, Dispatch, DoneChecked, Dropped, Effect, Element, Event,
    Executed, FocusChanged, Gate, Link, Long, Num, Observation, Observe, Observed, Overlay, Plan, Planned, Probe, Probed,
    Record, Say, Settled, Show, Speech, Start, StartTimer, Step, TalkChecked, Timer, Typed, Words, YesChecked,
    ELEMENT_BOUND, LONGEST_LOOP};
use kalino_base::protocol::{not_known, not_known_of, ran_in_part, ran_in_part_of, step_parts, Since};
use kalino_judge::safety::{refuse, same_act, same_step, ACT_KINDS};
use kalino_base::protocol::Json;
use kalino_wire::wire::CHECK_INPUT;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};

fn float(x: f64) -> Num {
    Num::Float(x)
}

/// How the core behaves: Python's CoreConfig, its fields in their order and with their defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    /// an action not started by then is void
    #[serde(default = "defaults::action_ttl")]
    pub action_ttl: Num,
    #[serde(default = "defaults::observe_timeout")]
    pub observe_timeout: Num,
    /// a plan with no sign of its reply for this long is given up (Coming: a sign)
    #[serde(default = "defaults::plan_timeout")]
    pub plan_timeout: Num,
    /// how many times in all a model that does not answer is asked
    #[serde(default = "defaults::plan_tries")]
    pub plan_tries: i64,
    /// Seconds a plan may be out with no sign of its reply before the user is told that it takes long; 0: not told.
    /// It goes on being waited for: a model may write its whole reply before it sends any of it.
    #[serde(default)]
    pub slow_after: Num,
    /// Seconds before the model is asked again when its side was too busy, or failed: one for each further try. Asked
    /// at once, it would say the same.
    #[serde(default = "defaults::ask_again")]
    pub ask_again: Vec<Num>,
    /// wait before looking again for an action's effect
    #[serde(default = "defaults::recheck_delay")]
    pub recheck_delay: Num,
    #[serde(default = "defaults::two")]
    pub max_check_failures: i64,
    /// consecutive plan, observe or action failures
    #[serde(default = "defaults::two")]
    pub max_strikes: i64,
    /// steps in a loop (protocol's period) before the core stops as stuck; 0: never
    #[serde(default = "defaults::max_round")]
    pub max_round: i64,
    #[serde(default = "defaults::backoff")]
    pub backoff: Vec<Num>,
    #[serde(default = "defaults::max_offline_tries")]
    pub max_offline_tries: i64,
    /// Whether the words still being spoken drive the core. "final": they are planned from once they are final.
    /// "partial": they are planned from as they come (as `early` says), and an utterance's first words void what the
    /// one before it started.
    #[serde(default = "defaults::commit")]
    pub commit: String,
    /// commit = final: a new utterance's first words void the last one's work, and nothing is planned until its final
    #[serde(default)]
    pub barge_in: bool,
    /// How sure a probe must be before a step planned from unfinished speech runs, by how costly the step is to undo.
    /// Kinds not listed (typing, clicks, set_value) cost more to undo, and wait for the final.
    #[serde(default = "defaults::commit_bar")]
    pub commit_bar: Vec<(String, Num)>,
    #[serde(default = "defaults::probe_timeout")]
    pub probe_timeout: Num,
    /// open microphone: seconds a spoken final stands before a costly step
    #[serde(default)]
    pub settle: Num,
    /// commit = partial: what may come of a plan from words not yet final: "probe" (a judge rates each step the plan
    /// proposes against commit_bar; a step it lets through runs at once), "model" (the planner is told the user is
    /// still speaking, and the step it chooses runs as it is), "lull" (the words are planned from when the user falls
    /// silent, and the reply waits for the final and stands when that has the same words).
    #[serde(default = "defaults::early")]
    pub early: String,
    /// early = model: when the words change while a plan from the words before is out, that plan is cancelled and
    /// asked again at once on the same picture; off, the plan out comes back first and is then asked again.
    #[serde(default)]
    pub ahead: bool,
    /// commit = partial, early probe or model: seconds the words being spoken hold still before a plan is asked from
    /// them; 0 asks at every change. A final is planned at once.
    #[serde(default)]
    pub hold: Num,
    /// A finished request leaves the core listening: the next utterance or typed line is a new request.
    #[serde(default)]
    pub session: bool,
    /// The runtime reads the controls under each click and refuses one named for an act that waits for the user's yes
    /// (judge's safety): the model's words for a click or press then decide nothing. Without it they do.
    #[serde(default)]
    pub reads_controls: bool,
    /// The kinds of act asked about before a step runs (judge's ACT_KINDS); --dangerously-skip-approvals leaves some or
    /// all out.
    #[serde(default = "defaults::asks")]
    pub asks: Vec<String>,
    /// The model's word that the task is done goes to the user only after a second look (CheckDone) finds nothing on
    /// the screen against the user's words, at most this many times sent back; 0: no second look.
    #[serde(default)]
    pub check_done: i64,
    /// a second look that has not answered by then lets the word through
    #[serde(default = "defaults::check_timeout")]
    pub check_timeout: Num,
    /// Seconds after Kalino's last step or words in which the user is taken to be speaking to it (four times as many
    /// after a question); 0: all words are for Kalino.
    #[serde(default)]
    pub with_it: Num,
    #[serde(default = "defaults::talk_timeout")]
    pub talk_timeout: Num,
    /// Seconds a plan from finished words has been out after which its reply is a long one: words heard meanwhile
    /// wait for it and the step it takes. One that has only thought so far, as the runtime tells (Core::thinking),
    /// waits for nothing: words void it as they void a short one, and the step is planned again with them. 0: words
    /// void it at once, as they void a short one.
    #[serde(default)]
    pub keep_long: Num,
    /// early = probe with a hold: words that held still are asked about as finished (the model, told the user was
    /// still speaking, waited for the rest), and a step it chooses not cheap to undo runs once the words end as it read
    /// them. Not one of Python's: off in its recordings, and written only when on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pause_is_done: bool,
}

mod defaults {
    use super::{float, Num, ACT_KINDS};

    pub fn action_ttl() -> Num {
        float(3.0)
    }
    pub fn observe_timeout() -> Num {
        float(2.0)
    }
    pub fn plan_timeout() -> Num {
        float(8.0)
    }
    pub fn plan_tries() -> i64 {
        2
    }
    pub fn ask_again() -> Vec<Num> {
        vec![float(10.0), float(30.0)]
    }
    pub fn recheck_delay() -> Num {
        float(0.5)
    }
    pub fn two() -> i64 {
        2
    }
    pub fn max_round() -> i64 {
        24
    }
    pub fn backoff() -> Vec<Num> {
        vec![float(1.0), float(2.0), float(4.0)]
    }
    pub fn max_offline_tries() -> i64 {
        8
    }
    pub fn commit() -> String {
        "final".into()
    }
    pub fn commit_bar() -> Vec<(String, Num)> {
        [("activate_app", 0.5), ("press", 0.5), ("select", 0.5), ("open_with", 0.8)].iter()
            .map(|(k, p)| (k.to_string(), float(*p))).collect()
    }
    pub fn probe_timeout() -> Num {
        float(1.0)
    }
    pub fn early() -> String {
        "probe".into()
    }
    pub fn asks() -> Vec<String> {
        ACT_KINDS.iter().map(|k| k.to_string()).collect()
    }
    pub fn check_timeout() -> Num {
        float(15.0)
    }
    pub fn talk_timeout() -> Num {
        float(3.0)
    }
}

impl Default for CoreConfig {
    fn default() -> CoreConfig {
        serde_json::from_value(serde_json::json!({})).expect("every field has its default")
    }
}

/// A request whose turn is over: the model finished it (done) or spoke to the user (replied: an answer, a question, or
/// why it could not), or Esc stopped it. In a session the next words are a new request.
pub const OVER: &[&str] = &["done", "replied", "stopped"];
/// Seconds in which words taken for talk and said again are for Kalino after all.
pub const SAID_AGAIN: f64 = 20.0;

/// What the user is told of a step put to them for their yes (Core's left_to_user).
fn asking(why: &str) -> String {
    tr("This step needs your yes: {why}. Say yes and I will do it, or do it yourself and tell me what is next.",
       &[("why", why)])
}

/// What ends a question, in every language.
fn asks_something(text: &str) -> bool {
    let marks = lang::marks(&["question"]);
    text.trim_end().chars().last().is_some_and(|c| marks.contains(c))
}

/// Python's max(a, b): b only when it is greater.
fn later_of(a: Num, b: Num) -> Num {
    if b > a { b } else { a }
}

/// Python's round() of a time, as whole seconds.
fn whole(x: Num) -> i64 {
    match x {
        Num::Int(i) => i,
        Num::Float(f) => f.round_ties_even() as i64,
    }
}

/// A step waiting on a judge, or held for more words: its probe's request, the step, its version, its control.
type Pending = (String, Step, i64, Option<Element>);
/// A refused step put to the user: why, the step, the window it was in, and the action the runtime refused it as for
/// the control under its click ("" where the core refused it, for the model's words or keys).
pub type Asked = (String, Step, String, String);

/// What a long reply set going and is waited for too: its step, a second look, or its actions run as they were read
/// (Stream, by its plan's request).
#[derive(Clone, Debug, PartialEq)]
enum After {
    Acting(String),
    Judging(String),
    Streaming(String),
}

/// One more action of the reply to a plan, read whole while the reply is still being written (the runtime streams
/// replies: --stream-acts), in the reply's order; or, with no step, why the reply's next action could not be read, after
/// which none of its actions comes. The runtime's own input (Core::stream), beside the protocol's events.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Streamed {
    pub t: Num,
    pub request: String,
    pub step: Option<Step>,
    pub error: String,
}

/// A reply whose actions run as they are read (Streamed). They make one batch: an action at a time, in the reply's
/// order, each checked as a step of a whole reply is (send_next), and recorded once, as run_action records a batch
/// (finish_stream).
#[derive(Clone, Debug, Default)]
struct Stream {
    request: String,
    /// actions read whole and not yet sent
    queue: VecDeque<Step>,
    /// every action read whole, in order, sent or not
    read: Vec<Step>,
    /// actions that could not be read, a step each (the reply's actions end at the first), and why
    unread: usize,
    broken: String,
    /// an action of it went, or was put to the user: the reply joins the conversation and is read to its end
    accepted: bool,
    /// the next action sent is the stream's, with this many steps of the reply before it
    next: Option<usize>,
    /// the actions sent, in order, and the steps they make
    sent: Vec<Action>,
    steps: usize,
    /// steps that ran, and what those said of how they ran; actions answered, and those of them done
    ran: usize,
    /// The last answered action stopped at one input step whose effect could not be confirmed.
    uncertain_input: bool,
    told: Vec<String>,
    answered: usize,
    done: usize,
    /// the batch ended before its end: the status and why of what ended it; nothing more of it runs
    over: Option<(String, String)>,
    /// the reply is in: nothing more of it is read
    complete: bool,
    /// the look the last action took, for the plan after the batch
    look: Option<(String, Observation)>,
    /// a refusal recorded the batch already
    recorded: bool,
    /// the reply's words for its actions, once it is in (the batch's label)
    label: String,
}

/// Asked for an app to bring forward from words still being said ("open Finder"), before any planner.
pub type FastPath = Box<dyn FnMut(&str) -> Option<String>>;

/// The core of one session.
pub struct Core {
    pub session: String,
    pub cfg: CoreConfig,
    fast_path: Option<FastPath>,
    pub lease: i64,
    pub version: i64,
    pub controls: i64,
    pub paused: bool,
    pub cancelled: bool,
    /// session: Esc twice paused all of it, until it is resumed
    pub halted: bool,
    /// listening working choosing done replied paused stuck offline cancelled stopped halted
    pub status: &'static str,
    pub segments: Vec<Words>,
    /// session: utterances the requests before this one had (Plan.first)
    pub before: i64,
    /// commit = partial: the utterance being spoken, as far as it is planned from
    pub partial: String,
    /// an utterance is open: partials heard, no final yet
    pub speaking: bool,
    /// session: the utterance open when Esc stopped the request, none of which counts
    pub void: bool,
    pub esc_stopped: bool,
    final_at: Option<Num>,
    settling: Option<(Step, i64, Option<Element>)>,
    speech_paused: bool,
    stopped: Vec<Words>,
    stops_heard: usize,
    switched: HashSet<String>,
    obs: Option<Observation>,
    observing: Option<String>,
    pub(crate) planning: Option<(String, i64, i64)>,
    plan_from: Vec<Words>,
    plan_partial: bool,
    /// early = probe: the words being spoken have held still (hold), and a plan from them is asked as finished
    held_still: bool,
    /// the plan out was asked as finished from words held still, not yet final (held_still)
    plan_at_pause: bool,
    plan_at: Num,
    came_at: Num,
    /// The runtime's replies come in pieces, and it tells when one begins writing (Began): as it says from the start
    /// (set_pieces), or as a Began shows. A reply it has not told of then has only thought so far.
    pieces: bool,
    /// the request whose reply has begun writing, once the plan out's has
    began: String,
    writing: Option<String>,
    after: Option<After>,
    pub later: Vec<Speech>,
    used: bool,
    probing: Option<Pending>,
    held: Option<Pending>,
    bar: Vec<(String, Num)>,
    pub(crate) acting: Option<Action>,
    pub unsettled: Option<String>,
    early_reply: Option<Planned>,
    pub want_cycle: bool,
    pub(crate) timer: Option<String>,
    holding: Option<String>,
    checking: Option<Action>,
    check_failures: i64,
    /// A refused step put to the user, while their answer is awaited.
    pub(crate) asked: Option<Asked>,
    /// When it was put, and whether an utterance was under way then: that one answers nothing (final_words).
    asked_at: Num,
    asked_across: bool,
    yes: Option<Asked>,
    /// The step the user's yes to the control under a click the runtime refused (Asked's fourth) goes with, written
    /// otherwise than that click: its action, the refused one and the act the user said yes to. The runtime lets it do
    /// that act only where its click lands on that control (Action.yes is for the step written the same).
    pub(crate) consent: (String, String, String),
    answering: Option<(String, Asked)>,
    after_answer: Option<(Num, Decision, i64, String)>,
    back_to: String,
    /// The action that brings back the app a step waits for a yes in (the answer was typed elsewhere).
    pub(crate) returning: String,
    pub with_it: Num,
    whose: Vec<(String, String)>,
    ours: String,
    pub let_go: String,
    again_until: Num,
    /// An utterance read to be talk while still being spoken: its final is nothing asked.
    pub(crate) talk: String,
    among: bool,
    judging: Option<(String, Decision, i64)>,
    sent_back: i64,
    pub(crate) unfinished: String,
    request_from: usize,
    let_by: i64,
    kept: bool,
    strikes: i64,
    unanswered: i64,
    slow: bool,
    /// the address of the user's own model server, as the runtime has it; "": hosted
    pub server: String,
    offline_tries: i64,
    link_back: bool,
    focus_epoch: i64,
    bridge_up: bool,
    pub history: Vec<Record>,
    steps_run: Vec<(String, String)>,
    n: i64,
    /// when the latest words the request is planned from were heard (Plan.since)
    words_at: Option<Num>,
    /// the latest plan's request and the time of its screenshot; the time of the screenshot of the plan acted on last
    plan_shot: (String, Num),
    kept_shot: Option<Num>,
    /// the reply whose actions run as they are read
    stream: Option<Stream>,
    /// The streamed action sent last: its id, the steps of its reply before it, whether more of the reply may follow it
    /// (the runtime takes no look after one that may be followed), and the reply's step after it where that is read
    /// already (the runtime goes on to it as a batch goes on to its next step).
    pub(crate) streaming: (String, usize, bool, Option<(String, Json)>),
}

impl Core {
    /// `fast_path` reads an app to bring forward from words still being said ("open Finder"), before any planner;
    /// without one, every step comes from a planner.
    pub fn new(session: &str, config: CoreConfig, fast_path: Option<FastPath>) -> Core {
        let bar = config.commit_bar.iter().fold(Vec::<(String, Num)>::new(), |mut bar, (k, p)| {
            match bar.iter_mut().find(|(b, _)| b == k) {
                Some(b) => b.1 = *p,
                None => bar.push((k.clone(), *p)),
            }
            bar
        });
        Core {
            session: session.into(), cfg: config, fast_path, lease: 0, version: 0, controls: 0, paused: false,
            cancelled: false, halted: false, status: "idle", segments: vec![], before: 0, partial: String::new(),
            speaking: false, void: false, esc_stopped: false, final_at: None, settling: None, speech_paused: false,
            stopped: vec![], stops_heard: 0, switched: HashSet::new(), obs: None, observing: None, planning: None,
            plan_from: vec![], plan_partial: false, held_still: false, plan_at_pause: false, plan_at: Num::Float(0.0), came_at: Num::Float(f64::NEG_INFINITY),
            pieces: false, began: String::new(),
            writing: None, after: None, later: vec![], used: false, probing: None, held: None, bar, acting: None,
            unsettled: None, early_reply: None, want_cycle: false, timer: None, holding: None, checking: None,
            check_failures: 0, asked: None, asked_at: Num::Float(0.0), asked_across: false,
            yes: None, consent: Default::default(), answering: None, after_answer: None,
            back_to: String::new(),
            returning: String::new(), with_it: Num::Float(f64::NEG_INFINITY), whose: vec![], ours: String::new(),
            let_go: String::new(), again_until: Num::Float(0.0), talk: String::new(), among: false, judging: None,
            sent_back: 0, unfinished: String::new(), request_from: 0, let_by: -1, kept: false, strikes: 0,
            unanswered: 0, slow: false, server: String::new(), offline_tries: 0, link_back: false, focus_epoch: 0,
            bridge_up: true, history: vec![], steps_run: vec![], n: 0, words_at: None,
            plan_shot: (String::new(), Num::Float(0.0)), kept_shot: None, stream: None, streaming: Default::default(),
        }
    }

    pub fn handle(&mut self, ev: &Event) -> Vec<Effect> {
        let out = self.handled(time(ev), matches!(ev, Event::Typed(_) | Event::Control(_)), |c| c.dispatch(ev));
        self.timed(time(ev), &out);
        out
    }

    /// One more action of the reply in flight, read whole (Streamed), handled as an event is.
    pub fn stream(&mut self, ev: &Streamed) -> Vec<Effect> {
        let out = self.handled(ev.t, false, |c| c.streamed(ev));
        self.timed(ev.t, &out);
        out
    }

    /// The user is taken to be speaking to Kalino for a while after its step or words (CoreConfig.with_it).
    fn timed(&mut self, t: Num, out: &[Effect]) {
        for e in out {
            let asks = match e {
                Effect::Dispatch(_) => false,
                Effect::Say(s) => asks_something(&s.text),
                _ => continue,
            };
            self.with_it = t + self.cfg.with_it * Num::Int(if asks { 4 } else { 1 });
        }
    }

    /// `typed_or_control`: the event is a typed line or a control, which come after the words heard first. Whatever the
    /// event, a streamed reply's next action then goes if it may, or its batch ends once nothing more of it can run
    /// (pump): every event that ends a batch, or brings in the reply or the answer it waited for, lets go of it so.
    fn handled(&mut self, t: Num, typed_or_control: bool, dispatch: impl FnOnce(&mut Core) -> Vec<Effect>) -> Vec<Effect> {
        if !self.later.is_empty() && typed_or_control {
            let mut out = self.let_in();          // the words heard first, then what came after
            out.extend(dispatch(self));
            out.extend(self.pump(t));
            return out;
        }
        let (acting, judging) = (self.acting_id(), self.judging_id());
        let mut out = dispatch(self);
        out.extend(self.pump(t));
        if self.later.is_empty() {
            return out;
        }
        if self.writing.is_some() {
            if self.planning.is_some() && self.planning.as_ref().map(|p| &p.0) == self.writing.as_ref() {
                return out;                       // still being written
            }
            self.writing = None;
            if let Some(s) = self.stream.as_ref().filter(|s| s.accepted) {
                self.after = Some(After::Streaming(s.request.clone()));
            } else if self.acting.is_some() && self.acting_id() != acting {
                self.after = self.acting_id().map(After::Acting);
            } else if self.judging.is_some() && self.judging_id() != judging {
                self.after = self.judging_id().map(After::Judging);
            }
        }
        let holds = match &self.after {
            Some(After::Acting(id)) => self.acting_id().as_ref() == Some(id),
            Some(After::Judging(id)) => self.judging_id().as_ref() == Some(id),
            Some(After::Streaming(r)) => self.stream.as_ref().is_some_and(|s| s.request == *r),
            None => false,
        };
        if holds {
            return out;
        }
        out.extend(self.let_in());
        out.extend(self.pump(t));
        out
    }

    fn acting_id(&self) -> Option<String> {
        self.acting.as_ref().map(|a| a.action_id.clone())
    }

    fn judging_id(&self) -> Option<String> {
        self.judging.as_ref().map(|j| j.0.clone())
    }

    fn dispatch(&mut self, ev: &Event) -> Vec<Effect> {
        match ev {
            Event::Start(e) => self.start(e),
            Event::Speech(e) => self.speech(e),
            Event::Typed(e) => self.typed(e),
            Event::Control(e) => self.control(e),
            Event::Choice(e) => self.choice(e),
            Event::Observed(e) => self.observed(e),
            Event::Coming(e) => self.coming(e),
            Event::Began(e) => self.began(e),
            Event::Planned(e) => self.planned(e.clone()),
            Event::Probed(e) => self.probed(e),
            Event::Executed(e) => self.executed(e),
            Event::Settled(e) => self.settled(e),
            Event::FocusChanged(e) => self.focus(e),
            Event::Link(e) => self.link(e),
            Event::Timer(e) => self.timer_up(e),
            Event::DoneChecked(e) => self.done_checked(e),
            Event::YesChecked(e) => self.yes_checked(e),
            Event::TalkChecked(e) => self.talk_checked(e),
        }
    }

    /// The words heard while a long reply was written and acted on (keep_long), in the order heard.
    fn let_in(&mut self) -> Vec<Effect> {
        let later = std::mem::take(&mut self.later);
        self.writing = None;
        self.after = None;
        // Said before that reply put its question, they answer it only with what came after it (spoken, final_words).
        let mut out = vec![];
        for ev in later {
            out.extend(self.spoken(&ev));
        }
        out
    }

    // ------------------------------------------------------------ helpers

    fn next(&mut self, prefix: &str) -> String {
        self.n += 1;
        format!("{prefix}{}", self.n)
    }

    fn gate(&self) -> Effect {
        Effect::Gate(Gate { session: self.session.clone(), lease: self.lease, version: self.version,
                            controls: self.controls, paused: self.paused, cancelled: self.cancelled })
    }

    fn idle(&self) -> bool {
        !(self.observing.is_some() || self.planning.is_some() || self.probing.is_some() || self.acting.is_some()
          || self.settling.is_some() || self.judging.is_some() || self.stream.as_ref().is_some_and(|s| s.accepted))
    }

    /// commit = partial: all that is in flight reads words still being spoken (an observation, a plan from a partial,
    /// or a probe of what it proposed).
    fn speculating(&self) -> bool {
        self.cfg.commit == "partial" && self.speaking && self.acting.is_none() && self.checking.is_none()
            && (self.planning.is_none() || self.plan_partial)
    }

    /// What to plan from, and whether its last entry is still being spoken: the user's words so far; none while they
    /// speak, which may change what to do, but those of them planned from (commit = partial: as they come, or at a
    /// lull, when what they said may be all of it).
    fn plan_input(&self) -> (Vec<Words>, bool) {
        if self.cfg.commit == "partial" && !self.partial.is_empty() && !lx::after_last_stop(&self.partial).is_empty() {
            let mut all = self.segments.clone();
            all.push(Words::from(self.partial.as_str()));
            return (all, true);
        }
        if self.speaking && (self.cfg.commit == "partial" || self.cfg.barge_in) {
            return (vec![], false);
        }
        (self.segments.clone(), false)
    }

    /// What to plan from (plan_input).
    pub fn said(&self) -> Vec<Words> {
        self.plan_input().0
    }

    /// commit = partial, early = probe: a judge decides whether a step planned from unfinished speech runs.
    fn probes(&self) -> bool {
        self.cfg.commit == "partial" && self.cfg.early == "probe"
    }

    /// early = lull: the plan out was asked for while the user may be done speaking; it acts once they are.
    fn at_lull(&self) -> bool {
        self.plan_partial && self.cfg.early == "lull"
    }

    /// Whether the words the latest plan read are those heard now, punctuation and spacing aside.
    fn fresh(&self) -> bool {
        lx::bare(&joined(&self.plan_from)) == lx::bare(&joined(&self.said()))
    }

    /// A new intent version: whatever was planned or sent before it is void.
    fn bump(&mut self, paused: Option<bool>, cancelled: bool) -> Vec<Effect> {
        self.version += 1;
        if let Some(p) = paused {
            self.paused = p;
        }
        if cancelled {
            self.cancelled = true;
        }
        let mut out = vec![self.gate()];
        // as the gate says it of what it holds back now
        let why = if self.cancelled { "cancelled" } else if self.paused { "paused" } else { "stale_version" };
        if let Some(p) = self.planning.take() {
            if !self.stream_ends(&p.0, why) {
                out.push(Effect::CancelPlan(CancelPlan { request: p.0 }));
            }
        } else if let Some(r) = self.stream.as_ref().map(|s| s.request.clone()) {
            self.stream_ends(&r, why);
        }
        self.probing = None;
        self.held = None;
        self.settling = None;
        self.judging = None;
        self.unsettled = None;
        self.early_reply = None;
        self.timer = None;
        self.unanswered = 0;
        self.sent_back = 0;
        self.unfinished = String::new();
        out
    }

    fn wait(&mut self, at: Num, name: &str) -> Vec<Effect> {
        let timer = self.next(name);
        self.timer = Some(timer.clone());
        vec![start_timer(&timer, at)]
    }

    // ------------------------------------------------------------- speech

    fn start(&mut self, _ev: &Start) -> Vec<Effect> {
        self.status = "listening";
        vec![self.gate(), show(Overlay::LISTENING, "")]
    }

    /// Words heard while a long reply is written wait for it (keep_long; see handle), unless they say stop. One that
    /// has only thought so far (thinking) is no long one: they void it, and the step is planned again with them.
    fn speech(&mut self, ev: &Speech) -> Vec<Effect> {
        if self.writing.is_none() && self.after.is_none() {
            let long = self.cfg.keep_long.f() != 0.0 && self.planning.is_some() && !self.plan_partial && !self.paused
                && !self.cancelled && ev.t - self.plan_at >= self.cfg.keep_long && !self.thinking();
            if !long {
                return self.spoken(ev);
            }
            self.writing = self.planning.as_ref().map(|p| p.0.clone());
        }
        self.later.push(ev.clone());
        if lx::count_stops(&ev.text) > 0 {
            self.writing = None;                  // in now, the words before them first (handle)
            self.after = None;
        }
        vec![]
    }

    fn spoken(&mut self, ev: &Speech) -> Vec<Effect> {
        if self.cancelled {
            return vec![];
        }
        if !ev.r#final && self.asked.is_some() && ev.t < self.asked_at {
            self.asked_across = true;             // heard before the question (a long reply's, let in after it)
        }
        if self.void {
            // The rest of the utterance starts nothing, and a stop in it stops what is under way all the same (Enter
            // may have set it going again before the user was done speaking).
            let heard = lx::count_stops(&ev.text);
            let stops = heard > self.stops_heard && !self.paused && self.under_way();
            self.stops_heard = self.stops_heard.max(heard);
            if !ev.r#final {
                return if stops { self.pause(true) } else { vec![] };
            }
            self.void = false;
            self.speaking = false;
            self.partial = String::new();
            self.stops_heard = 0;
            let talk = std::mem::take(&mut self.talk);
            if !self.kept || self.halted || lx::says_nothing(&ev.text) || lx::bare(&ev.text) == talk {
                return vec![];
            }
            self.kept = false;
            self.words_at = Some(ev.t);
            self.segments.push(Words::from(ev.text.as_str()));
            if self.paused {
                return vec![];
            }
            // gone on with before they were done speaking, unless their last words stopped it
            return if lx::ends_on_stop(&ev.text) { self.pause(true) } else { self.new_intent(ev.t) };
        }
        if !ev.r#final && !self.speaking && lx::says_nothing(&ev.text) {
            return vec![];                        // a sound, no words yet (um, a cough): nothing to stop or plan for
        }
        if self.halted && !ev.r#final {           // only a final can lift it (see final_words)
            self.speaking = true;
            return vec![];
        }
        let partial_mode = self.cfg.commit == "partial";
        if ev.r#final {
            self.final_at = Some(ev.t);
            let continuing = partial_mode && self.speaking;
            return self.final_words(ev.t, Words::from(ev.text.as_str()), continuing);
        }
        let mut out = vec![];
        if !self.speaking {
            if self.cfg.session && OVER.contains(&self.status) {
                self.next_request_for_words();
            }
            self.speaking = true;
            if partial_mode || (self.cfg.barge_in && !self.segments.is_empty()) {
                // A new utterance is a new intent: what was planned or sent for the previous one is void, as a final
                // makes it when waiting for finals.
                out.extend(self.bump(None, false));
                self.checking = None;
                self.check_failures = 0;
                self.strikes = 0;
            }
        }
        // the same words written anew, a stop or a space aside (the recognizer put a question mark at their end): they
        // still hold
        let restated = partial_mode && !ev.text.is_empty() && lx::bare(&ev.text) == lx::bare(&self.partial);
        if partial_mode && !ev.text.is_empty() {  // an empty partial: speech heard, no word of it yet
            let said = if lx::says_nothing(&ev.text) { String::new() } else { ev.text.clone() };
            // Planned from: every change of the words, or (lull) the words the user fell silent on; not those read
            // to be talk with somebody else (talk_checked).
            if (ev.lull || self.cfg.early != "lull") && (self.talk.is_empty() || lx::bare(&said) != self.talk) {
                if !said.is_empty() {
                    self.words_at = Some(ev.t);
                }
                self.partial = said;
            } else if lx::bare(&said) != lx::bare(&self.partial) {
                self.partial = String::new();     // they speak on: nothing to plan from until they fall silent again
            }
        }
        let heard = lx::count_stops(&ev.text);
        if heard > self.stops_heard {
            self.stops_heard = heard;
            out.extend(self.pause(true));
            return out;
        }
        if self.fast_path.is_some() && self.segments.is_empty() && !self.paused
            && !(partial_mode && self.cfg.early == "lull") && self.bridge_up && (self.idle() || self.speculating()) {
            let app = self.fast_path.as_mut().and_then(|f| f(&ev.text));
            if let Some(app) = app.filter(|a| !a.is_empty() && !self.switched.contains(a)) {
                self.switched.insert(app.clone());
                // Work started from fewer words is out of date: the switch goes first, and its check starts a fresh
                // cycle on what has been heard by then.
                if let Some(p) = &self.planning {
                    out.push(Effect::CancelPlan(CancelPlan { request: p.0.clone() }));
                }
                self.observing = None;
                self.planning = None;
                self.probing = None;
                self.held = None;
                let step = switch_step(&app, &lx::switch_label(&app));
                let version = self.version;
                out.extend(self.send(ev.t, step, version, None));
                return out;
            }
        }
        if !partial_mode {
            return out;
        }
        if self.paused {
            // A stop holds for the rest of the utterance it was heard in, however the words in it are written anew:
            // its final says whether words after the stop ask for something (heard). The next utterance's go on.
            if self.speech_paused && self.stops_heard == 0 && !lx::after_last_stop(&ev.text).is_empty() {
                out.extend(self.resume(ev.t));    // spoke again after "wait": go on with the new words
            }
            return out;
        }
        if !self.said().is_empty() || self.talk.is_empty() {
            self.status = "working";
        }
        if self.cfg.pause_is_done && restated && (self.held_still || self.holding.is_some()) {
            return out;                           // still: the hold goes on, or the words have held already
        }
        self.held_still = false;
        if self.cfg.hold.f() != 0.0 && self.cfg.early != "lull" {
            let holding = self.next("hold");
            self.holding = Some(holding.clone());
            out.push(start_timer(&holding, ev.t + self.cfg.hold));
            return out;
        }
        out.extend(self.heard_more(ev.t));
        out
    }

    /// The words being spoken changed (and held still, see hold): ask from them. A plan out from words the user fell
    /// silent on can act on nothing once they speak on (early = lull): it is void at once.
    fn heard_more(&mut self, t: Num) -> Vec<Effect> {
        // a plan from words the user fell silent on (lull, or a pause asked about as finished) acts on nothing once
        // they spoke on: void, so that the words they hold still on now are asked about at once
        let spoken_on = (self.at_lull() || self.plan_at_pause) && self.planning.is_some() && !self.fresh();
        let mut out = if spoken_on { self.void_plan("the user spoke on") } else { vec![] };
        if self.idle() && !self.fresh() {
            out.extend(self.cycle(t, "speech", None));
            return out;
        }
        out.extend(self.overtake(t));
        out
    }

    fn typed(&mut self, ev: &Typed) -> Vec<Effect> {
        if self.cancelled {
            return vec![];
        }
        self.final_at = None;
        self.back_to = match (&self.asked, &self.obs) {
            (Some(_), Some(o)) => o.frontmost.clone(),
            _ => String::new(),
        };
        let out = self.final_words(ev.t, Words::typed(&ev.text), false);
        self.back_to = String::new();             // nothing was asked after all
        out
    }

    /// `continuing`: the end of an utterance whose words were planned from as they came (commit = partial).
    fn final_words(&mut self, t: Num, text: Words, continuing: bool) -> Vec<Effect> {
        if lx::says_nothing(&text.text) {
            return self.no_words(t);
        }
        self.words_at = Some(t);
        if self.cfg.session && OVER.contains(&self.status) {
            self.next_request_for_words();
        }
        // Words after a refused step answer it: a request of its own reads whether they say yes (CheckYes), and the
        // model may take that very step once only on a yes (blocked); later words take the answer back. An utterance
        // the user began before the question was put answers nothing, however it goes on: what they said before it
        // was not said to it, and no part of their words stands for the whole ("no" heard by then and "no, you may
        // not" in the end is no "you may"). The question waits for words begun after it.
        let asked = self.asked.take();
        let across = std::mem::take(&mut self.asked_across);
        self.yes = None;
        self.answering = None;
        self.after_answer = None;
        let mut out = vec![];
        if let Some(asked) = asked {
            let answer = (!across && t >= self.asked_at && !lx::says_nothing(&text.text)).then(|| text.text.clone());
            match answer {
                None => self.asked = Some(asked),
                Some(answer) => {
                    let rid = self.next("y");
                    self.answering = Some((rid.clone(), asked.clone()));
                    out = vec![Effect::CheckYes(CheckYes { request: rid.clone(), act: asked.0.clone(),
                                                           step: asked.1.label.clone(), asked: asking(&asked.0), answer }),
                               start_timer(&format!("yes:{rid}"), t + self.cfg.check_timeout)];
                }
            }
        }
        out.extend(self.heard(t, text, continuing));
        out
    }

    /// The user's finished words, once any answer in them is out to be read (final_words).
    fn heard(&mut self, t: Num, text: Words, continuing: bool) -> Vec<Effect> {
        self.stops_heard = 0;
        self.held_still = false;
        self.speaking = false;
        self.partial = String::new();
        self.holding = None;
        let talk = std::mem::take(&mut self.talk);
        if self.halted {
            return if lx::is_resume(&text.text) { self.unhalt() } else { vec![] };
        }
        if !talk.is_empty() && lx::bare(&text.text) == talk {
            return self.as_before(t);
        }
        if lx::is_resume(&text.text) && self.paused {
            return self.resume(t);
        }
        if lx::is_resume(&text.text) && !self.stopped.is_empty() && self.segments.is_empty() {
            // "continue" once the request the user stopped has ended (it said it stopped, or Esc ended it): it goes on
            self.segments = std::mem::take(&mut self.stopped);
            return self.new_intent(t);
        }
        if lx::ends_on_stop(&text.text) {
            // "... wait": keep what was asked, and hold it until "continue" or new words.
            if !lx::strip_stops(&text.text).is_empty() {
                self.segments.push(text);
            }
            return self.pause(true);
        }
        self.segments.push(text);
        if !continuing || self.paused {
            return self.new_intent(t);
        }
        self.status = "working";
        let mut out = vec![];
        let settled = self.fresh();               // the latest plan read these words
        let waiting = self.probing.clone().or_else(|| self.held.clone());
        if self.planning.is_some() && self.plan_partial {
            if self.cfg.early == "model" {
                // The model planned while told the user was still speaking. From these words, an action it chose runs,
                // and anything else is planned again from the finished words (see tentative); from other words it acts
                // on nothing, and is asked again now with ahead, or once it is back.
                return self.overtake(t);
            }
            if settled {                          // the plan out read these very words: it is one from the final
                self.plan_partial = false;
                let mut out = self.long_after(t);
                out.extend(self.reply_stands());
                return out;
            }
            out = self.void_plan("the final has other words");   // it read half a sentence; the whole one is here now
        } else if settled && waiting.as_ref().is_some_and(|w| w.2 == self.version) {
            // The step waiting on the judge was planned from these very words: it needs no judge now. One a plan at a
            // pause chose (held under its plan's request) is that plan's reply taken, as the user ended as it read.
            let (id, step, version, el) = waiting.expect("checked");
            self.probing = None;
            self.held = None;
            let mut out: Vec<Effect> = if id.starts_with('p') {
                vec![Effect::Accepted(Accepted { request: id })]
            } else {
                vec![]
            };
            out.extend(self.commit(t, step, version, el));
            return out;
        }
        out.extend(self.cycle(t, "final", None));
        out
    }

    /// session: the request before is done, and its words are no longer what to do.
    /// The next request, for words the user began once the last one was over (typed, or spoken: as they begin to be
    /// heard, or with their final). A step put to the user whose request ended with the model speaking to them (its own
    /// "send it?") still waits for their answer: the words they say to that are its answer too. Not one of Python's,
    /// which dropped the question with the request, so that a "send" said then was no yes, and the step was put to the
    /// user again.
    fn next_request_for_words(&mut self) {
        let carried = if self.status == "replied" { self.asked.take() } else { None };
        self.next_request();
        self.asked = carried;
    }

    fn next_request(&mut self) {
        self.before += self.segments.len() as i64;
        self.request_from = self.history.len();
        self.kept = false;
        self.segments = vec![];
        self.switched = HashSet::new();
        self.plan_from = vec![];
        self.asked = None;                        // asked in the request before
        self.asked_across = false;
        self.yes = None;
        self.answering = None;
        self.after_answer = None;
    }

    fn choice(&mut self, ev: &Choice) -> Vec<Effect> {
        if self.cancelled || self.halted {
            return vec![];
        }
        self.words_at = Some(ev.t);
        self.segments.push(Words::typed(&tr("Pick number {n}", &[("n", &ev.index.to_string())])));
        self.final_at = None;
        self.new_intent(ev.t)
    }

    /// An utterance ended with no words in it (um, a cough): nothing was asked. If words heard on the way started
    /// anything (or the utterance's start voided what was under way), that is undone: the request before it goes on,
    /// or with none the core listens.
    fn no_words(&mut self, t: Num) -> Vec<Effect> {
        let was = self.speaking;
        self.speaking = false;
        self.partial = String::new();
        self.stops_heard = 0;
        if !was {
            return vec![];
        }
        self.as_before(t)
    }

    /// An utterance that asked nothing is over: the request before it goes on, or with none the core listens.
    fn as_before(&mut self, t: Num) -> Vec<Effect> {
        if !self.segments.is_empty() && !self.paused && !self.halted && self.under_way() {
            return self.new_intent(t);
        }
        self.nothing_asked()
    }

    /// Whatever the words heard started is undone, and the core listens.
    fn nothing_asked(&mut self) -> Vec<Effect> {
        let out = self.bump(None, false);
        self.want_cycle = false;
        self.plan_from = vec![];
        if self.status == "working" || self.status == "offline" {
            self.status = "listening";
        }
        out
    }

    fn new_intent(&mut self, t: Num) -> Vec<Effect> {
        let mut out = self.bump(Some(false), false);
        self.status = "working";
        self.checking = None;
        self.check_failures = 0;
        self.strikes = 0;
        out.extend(self.cycle(t, "intent", None));
        out
    }

    // ----------------------------------------------------------- controls

    fn control(&mut self, ev: &Control) -> Vec<Effect> {
        self.controls = self.controls.max(ev.seq);
        if self.cancelled {
            return vec![self.gate()];
        }
        let kind = ev.kind.as_str();
        if kind == "cancel" || (kind == "stop" || kind == "halt") && !self.cfg.session {
            let mut out = self.bump(None, true);
            self.status = "cancelled";
            self.want_cycle = false;
            self.checking = None;
            out.extend([show(Overlay::STOPPED, ""), say(&stopped_line())]);
            return out;
        }
        if self.halted {
            return if kind == "resume" { self.unhalt() } else { vec![self.gate()] };
        }
        match kind {
            "stop" => self.stop(),
            "halt" => self.halt(),
            "pause" => {
                // The user's hand (or the pause control) while they speak: the rest of that utterance starts nothing.
                // Its words are kept for when they go on.
                self.kept = self.kept || (self.speaking && !self.void);
                self.void = self.void || self.speaking;
                if !self.paused { self.pause(false) } else { vec![self.gate()] }
            }
            "resume" => self.resume(ev.t),
            _ => vec![self.gate()],
        }
    }

    fn pause(&mut self, by_speech: bool) -> Vec<Effect> {
        if self.paused {
            return vec![];
        }
        let mut out = self.bump(Some(true), false);
        self.speech_paused = by_speech;
        if !self.segments.is_empty() {
            self.stopped = self.segments.clone();
        }
        self.status = "paused";
        out.push(show(Overlay::PAUSED, ""));
        out
    }

    fn resume(&mut self, t: Num) -> Vec<Effect> {
        if !self.paused || self.cancelled {
            return vec![self.gate()];
        }
        let mut out = self.bump(Some(false), false);
        self.speech_paused = false;
        self.checking = None;
        self.check_failures = 0;
        self.strikes = 0;
        if self.said().is_empty() {
            self.status = "listening";
            return out;
        }
        self.status = "working";
        out.push(show(Overlay::RESUMED, ""));
        out.extend(self.cycle(t, "resume", None));
        out
    }

    /// Esc in a session: the request under way stops. Whatever was planned or sent for it is void, its words (the
    /// utterance still being spoken too) are no longer what to do, and the core listens for the next request. With
    /// none under way there is nothing to say: Esc was for some app's own sake.
    fn stop(&mut self) -> Vec<Effect> {
        let busy = self.under_way();
        self.esc_stopped = busy;
        let mut out = self.bump(Some(false), false);
        if busy && !self.segments.is_empty() {
            self.stopped = self.segments.clone();
        }
        self.next_request();
        self.void = busy && self.speaking;
        if busy {
            self.partial = String::new();
        }
        self.speech_paused = false;
        self.checking = None;
        self.check_failures = 0;
        self.strikes = 0;
        self.steps_run = vec![];
        self.want_cycle = false;
        if !busy {
            return out;
        }
        self.status = "stopped";
        out.extend([show(Overlay::STOPPED, ""), say(&stopped_line())]);
        out
    }

    /// Esc twice in a session: the request under way stops and the whole session pauses, until it is resumed. If its
    /// first press stopped nothing, and nothing is under way now, it was for some app's own sake.
    fn halt(&mut self) -> Vec<Effect> {
        if !self.under_way() && !self.esc_stopped {
            return self.stop();
        }
        let mut out = self.stop();
        out.extend(self.bump(Some(true), false));
        self.halted = true;
        self.status = "halted";
        out.extend([show(Overlay::HALTED, ""), say(&tr("All paused. Say “continue” to go on.", &[]))]);
        out
    }

    fn under_way(&self) -> bool {
        !["idle", "listening"].contains(&self.status) && !OVER.contains(&self.status)
    }

    fn unhalt(&mut self) -> Vec<Effect> {
        let mut out = self.bump(Some(false), false);
        self.halted = false;
        self.status = "listening";
        out.extend([show(Overlay::LISTENING, ""), say(&tr("Okay, listening again.", &[]))]);
        out
    }

    fn stuck(&mut self, why: &str, said: &str) -> Vec<Effect> {
        if self.halted || self.status == "stopped" {    // what was under way is gone: nothing to be stuck on
            return vec![];
        }
        let mut out = if !self.paused { self.pause(false) } else { vec![] };
        self.status = "stuck";
        let said = if said.is_empty() {
            tr("Stuck on this step: {why}. I have stopped; say it another way, or tell me to go on.", &[("why", why)])
        } else {
            said.to_string()
        };
        out.extend([show(Overlay::STUCK, why), say(&said)]);
        out
    }

    /// A step the model chose that waits for the user's yes (judge's safety): the history records it as refused, so the
    /// model hears why and goes on with what the user asks next.
    fn refuse_step(&mut self, t: Num, step: Step, version: i64, el: Option<Element>, why: &str) -> Vec<Effect> {
        let a = self.action(t, &step, version, el.as_ref());
        let window = a.window.clone();
        self.history.push(Record { action: a, status: "refused".into(), reason: why.into() });
        self.used = true;
        self.left_to_user(t, why, step, &window, "")
    }

    /// The user is asked about a refused step (`on`: the action the runtime refused it as, for the control under its
    /// click): once they answer, the model may take it once, in the window it was in; else the user does it or says
    /// what is next. Words they are saying as it is put answer nothing: their next utterance does (final_words).
    fn left_to_user(&mut self, t: Num, why: &str, step: Step, window: &str, on: &str) -> Vec<Effect> {
        self.asked_at = t;
        self.asked_across = self.speaking;
        self.asked = Some((why.into(), step, window.into(), on.into()));
        self.stuck(&tr("Needs your yes: {why}", &[("why", why)]), &asking(why))
    }

    /// Why the step may not run (judge's safety), or "": the step the user was asked about and said yes to may.
    fn blocked(&self, step: &Step, el: Option<&Element>) -> String {
        let asks: Vec<&str> = self.cfg.asks.iter().map(String::as_str).collect();
        let why = refuse(step, el, !self.cfg.reads_controls, &asks);
        if self.answered(&why, step) { String::new() } else { why }
    }

    fn answered(&self, why: &str, step: &Step) -> bool {
        self.yes_for(step) && same_act(why, &self.yes.as_ref().expect("checked").0)
    }

    /// Whether the user said yes to this step, in the window in front now.
    fn yes_for(&self, step: &Step) -> bool {
        self.yes.as_ref().is_some_and(|y| same_step(step, &y.1) && y.2 == self.obs.as_ref().map_or("", |o| o.focused.as_str()))
    }

    /// Whether the step put to the user was a click the runtime refused for the control under it, and this step clicks
    /// in the window in front now: a yes to that one goes with it, for the runtime to let it run only where its click
    /// lands on that control (consent), however it is written.
    fn on_control(&self, asked: &Asked, step: &Step) -> bool {
        let front = self.obs.as_ref().map_or("", |o| o.focused.as_str());
        self.cfg.reads_controls && !asked.3.is_empty() && asked.2 == front
            && step_parts(&step.kind, &step.args).iter().any(|(kind, _)| kind == "click")
    }

    fn yes_on_control(&self, step: &Step) -> bool {
        self.yes.as_ref().is_some_and(|y| self.on_control(y, step))
    }

    /// Whether the step may be the one whose answer is being read: it waits for the reading (yes_checked).
    fn answering_for(&self, step: &Step) -> bool {
        self.answering.as_ref().is_some_and(|a| same_step(step, &(a.1).1) || self.on_control(&a.1, step))
    }

    fn yes_checked(&mut self, ev: &YesChecked) -> Vec<Effect> {
        let Some(a) = self.answering.clone().filter(|a| a.0 == ev.request) else { return vec![] };   // taken back
        self.answering = None;
        self.yes = if ev.yes && ev.error.is_empty() { Some(a.1) } else { None };
        let held = self.after_answer.take();
        let Some(held) = held.filter(|h| h.2 == self.version) else { return vec![] };
        self.used = false;
        let out = self.decide(ev.t, held.1, held.2, &held.3);
        self.taken(&held.3, out)
    }

    // -------------------------------------------------------------- cycle

    /// Observe, then plan for the current version, once nothing is in flight. With a look (the action it followed,
    /// and the screen as that action left it), plan from the look at once (see settled).
    fn cycle(&mut self, t: Num, reason: &str, look: Option<(String, Observation)>) -> Vec<Effect> {
        if self.cancelled || self.paused || self.said().is_empty() {
            self.want_cycle = false;
            return vec![];
        }
        if !self.idle() || !self.bridge_up {
            self.want_cycle = true;
            return vec![];
        }
        self.want_cycle = false;
        self.timer = None;
        self.unsettled = None;
        self.early_reply = None;
        self.stream = None;                       // none of it went (else the core would not be idle): void with its plan
        if !self.back_to.is_empty() {
            let app = std::mem::take(&mut self.back_to);
            let mut args = kalino_base::protocol::Json::new();
            args.insert("app".into(), app.into());
            let version = self.version;
            let a = self.stamped(t, &Step { kind: "activate_app".into(), args, ..Step::default() }, version, None, "");
            self.returning = a.action_id.clone();
            self.acting = Some(a.clone());
            return vec![Effect::Dispatch(Dispatch { action: a })];
        }
        let mut reading = self.whose_words(t);
        if self.among && self.unread(&self.said()) {
            return reading;
        }
        if let Some((action, seen)) = look {
            self.unsettled = Some(action);
            reading.extend(self.seen(t, seen));
            return reading;
        }
        let observing = self.next("o");
        self.observing = Some(observing.clone());
        reading.extend([Effect::Observe(Observe { request: observing.clone(), reason: reason.into() }),
                        start_timer(&format!("obs:{observing}"), t + self.cfg.observe_timeout)]);
        reading
    }

    fn observed(&mut self, ev: &Observed) -> Vec<Effect> {
        if Some(&ev.request) != self.observing.as_ref() {
            return vec![];
        }
        self.observing = None;
        match &ev.observation {
            None => self.strike(ev.t, &unread_line()),
            Some(o) => self.seen(ev.t, o.clone()),
        }
    }

    /// A new picture of the screen: check the last action's effect on it, then plan.
    fn seen(&mut self, t: Num, observation: Observation) -> Vec<Effect> {
        self.obs = Some(observation);
        self.want_cycle = false;
        if self.cancelled || self.paused || self.said().is_empty() {
            return vec![];
        }
        if let Some(a) = self.checking.clone() {
            if !meets(self.obs.as_ref().expect("just kept"), &a.expect).unwrap_or(false) {
                self.check_failures += 1;
                if self.check_failures >= self.cfg.max_check_failures {
                    self.checking = None;
                    return self.stuck(&tr("“{label}” did not take effect", &[("label", &a.label)]), "");
                }
                return self.wait(t + self.cfg.recheck_delay, "recheck");
            }
            self.checking = None;
            self.check_failures = 0;
            self.strikes = 0;
        }
        self.plan(t)
    }

    /// Ask the model. A plan at a lull tells it the words are finished, as they may be (at_lull).
    fn plan(&mut self, t: Num) -> Vec<Effect> {
        let rid = self.next("p");
        self.held = None;
        if self.stream.as_ref().is_some_and(|s| !s.accepted) {
            self.stream = None;
        }
        let (transcript, partial) = self.plan_input();
        self.planning = Some((rid.clone(), self.version, self.focus_epoch));
        self.plan_from = transcript.clone();
        self.plan_partial = partial;
        self.plan_at_pause = partial && self.held_still && !self.at_lull();
        self.plan_at = t;
        let observation = self.obs.clone().expect("a plan follows a look");
        let after = |then: Option<Num>| then.map(|then| (observation.t - then).f()).filter(|s| *s >= 0.0);
        let since = Since { request: after(self.words_at), screenshot: after(self.kept_shot) };
        self.plan_shot = (rid.clone(), observation.t);
        let mut out = vec![
            Effect::Plan(Plan { request: rid.clone(), version: self.version, transcript, observation,
                                history: self.history.clone(), partial: partial && !self.at_lull(),
                                held: self.plan_at_pause, first: self.before,
                                unfinished: self.unfinished.clone(), since }),
            start_timer(&format!("plan:{rid}"), t + self.cfg.plan_timeout),
        ];
        if !partial {
            out.extend(self.long_after(t));
        }
        if self.cfg.slow_after.f() != 0.0 {
            out.push(start_timer(&format!("slow:{rid}"), t + self.cfg.slow_after));
        }
        out
    }

    /// early = model with ahead: the words changed while a plan from the words before is out. That plan can act on
    /// nothing now (see tentative): it is cancelled, and asked again at once on the same picture, once the words are
    /// read where they must be (whose_words).
    fn overtake(&mut self, t: Num) -> Vec<Effect> {
        if !(self.cfg.ahead && self.cfg.early == "model" && self.planning.is_some() && self.obs.is_some()
             && !self.said().is_empty() && !self.fresh() && !self.paused
             && !(self.observing.is_some() || self.probing.is_some() || self.acting.is_some() || self.settling.is_some()
                  || self.unsettled.is_some())) {
            return vec![];
        }
        let p = self.planning.take().expect("checked");
        let mut out = vec![Effect::CancelPlan(CancelPlan { request: p.0 })];
        out.extend(self.whose_words(t));
        if self.among && self.unread(&self.said()) {
            return out;
        }
        out.extend(self.plan(t));
        out
    }

    /// Whether one of these utterances is being read for whether it was said to Kalino.
    fn unread(&self, words: &[Words]) -> bool {
        words.iter().any(|w| { let b = lx::bare(&w.text); self.whose.iter().any(|(_, v)| *v == b) })
    }

    /// The utterances to plan from are read for whether they were said to Kalino (CoreConfig.with_it), each once:
    /// those of a request nothing has been done for yet, when none is known to be for it.
    fn whose_words(&mut self, t: Num) -> Vec<Effect> {
        let mut said: Vec<(String, Words)> = vec![];
        for w in self.said() {
            let b = lx::bare(&w.text);
            match said.iter_mut().find(|(k, _)| *k == b) {
                Some(s) => s.1 = w,
                None => said.push((b, w)),
            }
        }
        if self.cfg.with_it.f() == 0.0 || t < self.with_it || self.history.len() > self.request_from
            || said.iter().any(|(_, w)| w.typed) || said.iter().any(|(b, _)| *b == self.ours)
            || t < self.again_until && said.iter().any(|(b, _)| *b == self.let_go) {
            return vec![];
        }
        let mut out = vec![];
        for (bare, words) in said {
            if !self.whose.iter().any(|(_, v)| *v == bare) {
                let rid = self.next("w");
                self.whose.push((rid.clone(), bare));
                out.extend([Effect::CheckTalk(CheckTalk { request: rid.clone(), words: words.text }),
                            start_timer(&format!("whose:{rid}"), t + self.cfg.talk_timeout)]);
            }
        }
        out
    }

    /// An utterance has been read: one for Kalino is planned from, or the reply that waited for the reading stands;
    /// talk is dropped, and with it a request made of nothing else.
    fn talk_checked(&mut self, ev: &TalkChecked) -> Vec<Effect> {
        let said = match self.whose.iter().position(|(r, _)| *r == ev.request) {
            Some(i) => self.whose.remove(i).1,
            None => String::new(),
        };
        let waited = self.among && self.idle() && self.timer.is_none();   // nothing has been planned from it yet
        if !said.is_empty() {
            self.among = ev.talk;
        }
        if !said.is_empty() && !ev.talk {
            self.ours = said.clone();
            if waited {
                return self.cycle(ev.t, "said to it", None);
            }
        }
        let still = !self.partial.is_empty() && lx::bare(&self.partial) == said;   // it is still being spoken
        let rest: Vec<Words> = self.segments.iter().filter(|w| lx::bare(&w.text) != said).cloned().collect();
        if !(!said.is_empty() && ev.talk) || !still && rest.len() == self.segments.len() {
            return self.reply_stands();   // for Kalino, or an utterance since gone on with, or of a request that is over
        }
        self.let_go = said.clone();
        self.again_until = ev.t + Num::Float(SAID_AGAIN);
        self.segments = rest;
        if still {
            self.talk = said;
            self.partial = String::new();
        }
        if !self.segments.is_empty() || self.speaking && !still {
            let mut out = self.bump(None, false);
            out.extend(self.cycle(ev.t, "talk", None));
            return out;
        }
        let mut out = self.nothing_asked();
        out.push(show(Overlay::LISTENING, ""));
        out
    }

    /// The plan out is from finished words: its reply may prove a long one (keep_long).
    fn long_after(&self, t: Num) -> Vec<Effect> {
        if self.cfg.keep_long.f() == 0.0 {
            return vec![];
        }
        let at = self.plan_at + self.cfg.keep_long;
        let rid = &self.planning.as_ref().expect("a plan is out").0;
        vec![start_timer(&format!("long:{rid}"), later_of(t, at))]
    }

    /// The plan out can act on nothing any more: it is dropped, its reply too if that is back; one whose actions ran as
    /// they were read is read to its end, and nothing more of it runs.
    fn void_plan(&mut self, why: &str) -> Vec<Effect> {
        let rid = self.planning.take().expect("a plan is out").0;
        if self.stream_ends(&rid, why) {
            return vec![];
        }
        match self.early_reply.take() {
            Some(_) => vec![Effect::Drop(Dropped { request: rid, reason: why.into() })],
            None => vec![Effect::CancelPlan(CancelPlan { request: rid })],
        }
    }

    /// What the plan's reply was waiting for has come: it is handled now, if it is back; else the actions read of it so
    /// far may go (pump, after the event).
    fn reply_stands(&mut self) -> Vec<Effect> {
        match self.early_reply.take() {
            Some(reply) => self.planned(reply),
            None => vec![],
        }
    }

    fn coming(&mut self, ev: &Coming) -> Vec<Effect> {
        if self.planning.as_ref().is_some_and(|p| p.0 == ev.request) || self.reading() == Some(&ev.request) {
            self.came_at = ev.t;
        }
        vec![]
    }

    /// The reply to a plan has begun writing its words or a call: once the plan out's has, a long one holds the words
    /// heard meanwhile (speech). The runtime that tells this tells it of each reply that comes in pieces (thinking).
    fn began(&mut self, ev: &Began) -> Vec<Effect> {
        self.pieces = true;
        if self.planning.as_ref().is_some_and(|p| p.0 == ev.request) {
            self.began = ev.request.clone();
        }
        vec![]
    }

    /// Whether the plan out has only thought so far: the runtime's replies come in pieces, and it has told nothing of
    /// this one beginning to write (Began). Where they may come whole, the core cannot tell whether one has only
    /// thought.
    pub fn thinking(&self) -> bool {
        self.pieces && self.planning.as_ref().is_some_and(|p| p.0 != self.began)
    }

    /// Whether the runtime's replies come in pieces, each told when it begins writing (Began), as it knows from its
    /// planner: from the first reply of the session on. The 12-24 review, P1-4 (b): the core learned it from the first Began
    /// alone, so the first long reply of a session held the user's words though it had only thought.
    pub fn set_pieces(&mut self, pieces: bool) {
        self.pieces = pieces;
    }

    fn planned(&mut self, ev: Planned) -> Vec<Effect> {
        if self.stream.as_ref().is_some_and(|s| s.request == ev.request) {
            if self.stream.as_ref().is_some_and(|s| s.accepted) {
                return self.stream_in(ev);
            }
            self.stream = None;                   // none of its actions went: the reply is taken whole, as before
        }
        let p = self.planning.clone();
        let current = p.as_ref().is_some_and(|p| ev.request == p.0 && p.1 == self.version && p.2 == self.focus_epoch)
            && !self.paused && !self.cancelled;
        if current && (self.unsettled.is_some() || self.at_lull() || self.unread(&self.plan_from)) && ev.error.is_empty() {
            self.early_reply = Some(ev);          // it stands once the screen has come to rest as the look it read
            return vec![];                        // showed it, and the user is done having said what it read, to Kalino
        }
        if !current {
            return vec![Effect::Drop(Dropped { request: ev.request, reason: "stale".into() })];
        }
        let p = p.expect("current");
        self.planning = None;
        if !ev.error.is_empty() {
            return self.plan_error(ev.t, &ev.error);
        }
        self.unanswered = 0;
        if ev.t - self.plan_at < self.cfg.slow_after {
            self.slow = false;
        }
        let Some(d) = ev.decision.filter(|d| check_decision(d).is_empty()) else {
            return self.strike(ev.t, &tr("The model gave an action that does not work", &[]));
        };
        self.used = false;
        let out = if self.plan_partial || !self.fresh() {
            self.tentative(ev.t, d, p.1, &ev.request)
        } else {
            self.decide(ev.t, d, p.1, &ev.request)
        };
        self.taken(&ev.request, out)
    }

    /// The plan's reply is acted on (used): the planner keeps it, and what it was told is told.
    fn taken(&mut self, request: &str, out: Vec<Effect>) -> Vec<Effect> {
        if !self.used {
            return out;
        }
        self.unfinished = String::new();
        if self.plan_shot.0 == request {
            self.kept_shot = Some(self.plan_shot.1);
        }
        let mut all = vec![Effect::Accepted(Accepted { request: request.into() })];
        all.extend(out);
        all
    }

    /// The control a step aims at in the screen last seen, for the kinds aimed at one.
    fn element_of(&self, step: &Step) -> Option<Element> {
        if !ELEMENT_BOUND.contains(&step.kind.as_str()) {
            return None;
        }
        self.obs.as_ref().and_then(|o| o.element(&step.target)).cloned()
    }

    /// A plan made before the user finished, or from words heard before the ones heard now: only an action may go
    /// ahead, and only from the words heard now (probe: once a probe rates it likely to survive the rest of the
    /// utterance; model: as the model chose it; lull: none).
    fn tentative(&mut self, t: Num, d: Decision, version: i64, request: &str) -> Vec<Effect> {
        if self.status == "offline" {
            self.status = "working";
        }
        self.offline_tries = 0;
        let step = if d.kind == "act" { d.step } else { None };
        let el = step.as_ref().and_then(|s| self.element_of(s));
        if self.cfg.early == "model" {
            // Waiting while the user speaks is waiting for their words; words to them wait for the words to end. A
            // plan from words the recognizer has since revised or added to acts on nothing.
            let Some(step) = step else { return self.hold(t) };
            if step.kind == "wait" || !self.fresh() || (ELEMENT_BOUND.contains(&step.kind.as_str()) && el.is_none()) {
                return self.hold(t);
            }
            if self.answering_for(&step) {
                return self.hold(t);
            }
            let why = self.blocked(&step, el.as_ref());
            if !why.is_empty() {                  // asked about it: the answer is in the words still coming
                return if self.asked.is_some() || self.answering.is_some() {
                    self.hold(t)
                } else {
                    self.refuse_step(t, step, version, el, &why)
                };
            }
            return self.send(t, step, version, el);
        }
        let Some(step) = step else { return self.hold(t) };
        let undone = self.bar.iter().any(|(k, _)| *k == step.kind);           // a kind cheap to undo
        let unaimed = ELEMENT_BOUND.contains(&step.kind.as_str()) && el.is_none();
        let blocked = !self.blocked(&step, el.as_ref()).is_empty();
        if self.plan_at_pause && !undone && !unaimed && !blocked && self.fresh() {
            // Asked at a pause, it chose a step not cheap to undo: it runs once the words end as it read them (heard),
            // with no plan again; else it is let go. One the user would be asked about waits for the plan from their
            // finished words, which asks.
            self.held = Some((request.to_string(), step, version, el));
            return vec![];
        }
        if !self.probes() || !undone || unaimed || blocked {
            return self.hold(t);
        }
        let (transcript, partial) = self.plan_input();
        if transcript.is_empty() {
            return vec![];                        // nothing left to act on, e.g. it ended on "wait"
        }
        let pid = self.next("q");
        self.probing = Some((pid.clone(), step.clone(), version, el));
        self.used = true;
        vec![Effect::Probe(Probe { request: pid.clone(), version, transcript, partial,
                                   observation: self.obs.clone().expect("a plan follows a look"),
                                   history: self.history.clone(), step }),
             start_timer(&format!("probe:{pid}"), t + self.cfg.probe_timeout)]
    }

    /// How sure a probe must be for a kind of step.
    fn bar_of(&self, kind: &str) -> Option<Num> {
        self.bar.iter().find(|(k, _)| k == kind).map(|(_, p)| *p)
    }

    fn probed(&mut self, ev: &Probed) -> Vec<Effect> {
        let Some(q) = self.probing.clone().filter(|q| q.0 == ev.request) else { return vec![] };
        self.probing = None;
        let bar = self.bar_of(&q.1.kind).expect("a kind with a bar");
        if !ev.error.is_empty() || ev.p < bar {
            self.held = Some(q);
            return self.hold(ev.t);
        }
        let (_, step, version, el) = q;
        self.send(ev.t, step, version, el)
    }

    /// Wait for more words; plan again at once if they came while this plan was out, or if the user finished
    /// meanwhile.
    fn hold(&mut self, t: Num) -> Vec<Effect> {
        if !self.fresh() {
            return if self.holding.is_some() { vec![] } else { self.cycle(t, "speech", None) };   // asked once they hold
        }
        if self.plan_partial && !self.speaking {
            return self.cycle(t, "final", None);
        }
        vec![]
    }

    /// No answer from the model, and why (lexicon's Trouble): it is asked again where that may help, the user told
    /// what happened and what comes next; else, and after the last try, the request stops there, with what they can do
    /// about it. Before they are done speaking nothing is said of it.
    fn plan_error(&mut self, t: Num, error: &str) -> Vec<Effect> {
        if self.plan_partial {
            return self.hold(t);
        }
        if error == Trouble::NETWORK || error == Trouble::DOWN {
            return self.out_of_reach(t, error);
        }
        if [Trouble::TIMEOUT, Trouble::BUSY, Trouble::BROKE].contains(&error) {
            let waits: Vec<Num> = if error == Trouble::TIMEOUT {
                vec![Num::Float(0.0); (self.cfg.plan_tries - 1).max(0) as usize]
            } else {
                self.cfg.ask_again.clone()
            };
            self.unanswered += 1;
            if self.unanswered as usize <= waits.len() {
                let after = waits[self.unanswered as usize - 1];
                let seconds = if after.f() != 0.0 { after } else { t - self.plan_at };
                let mut out = vec![say(&lx::again_line(error, seconds.f(), "").unwrap_or_default())];
                out.extend(if after.f() != 0.0 { self.wait(t + after, "again") } else { self.cycle(t, "retry", None) });
                return out;
            }
        } else if error != Trouble::KEY && error != Trouble::BLIND {   // an answer that could not be used: another may be
            self.strikes += 1;
            if self.strikes < self.cfg.max_strikes {
                return self.cycle(t, "retry", None);
            }
        }
        let (what, gave_up) = (lx::trouble_line(error, &self.server), lx::gave_up_line(error, &self.server));
        self.stuck(&what, &gave_up)
    }

    /// The model cannot be reached: tried again and again, a little further apart, until it can, or
    /// max_offline_tries is over.
    fn out_of_reach(&mut self, t: Num, error: &str) -> Vec<Effect> {
        self.offline_tries += 1;
        if self.offline_tries > self.cfg.max_offline_tries {
            self.offline_tries = 0;               // told to go on, it is tried as many times again
            let (what, gave_up) = (lx::trouble_line(error, &self.server), lx::gave_up_line(error, &self.server));
            return self.stuck(&what, &gave_up);
        }
        let mut out = vec![];
        if self.status != "offline" {
            self.status = "offline";
            out.extend([show(Overlay::OFFLINE, ""), say(&lx::again_line(error, 0.0, &self.server).unwrap_or_default())]);
        }
        if self.link_back {
            self.link_back = false;
            out.extend(self.cycle(t, "reconnect", None));
            return out;
        }
        let n = self.cfg.backoff.len() as i64;
        let delay = self.cfg.backoff[(self.offline_tries.min(n) - 1) as usize];
        out.extend(self.wait(t + delay, "backoff"));
        out
    }

    /// The plan has been out for slow_after: the user is told, once until a reply comes quicker again. Not when the
    /// reply is on its way (Coming) or back, nor before they are done speaking.
    fn slow_plan(&mut self, t: Num) -> Vec<Effect> {
        if self.slow || self.plan_partial && self.speaking || self.early_reply.is_some() || self.came_at >= self.plan_at {
            return vec![];
        }
        self.slow = true;
        vec![say(&tr("The model has not answered yet; it has been {seconds} seconds.",
                     &[("seconds", &whole(t - self.plan_at).to_string())]))]
    }

    fn strike(&mut self, t: Num, why: &str) -> Vec<Effect> {
        self.strikes += 1;
        if self.strikes >= self.cfg.max_strikes {
            return self.stuck(why, "");
        }
        self.cycle(t, "retry", None)
    }

    fn decide(&mut self, t: Num, d: Decision, version: i64, request: &str) -> Vec<Effect> {
        if self.status == "offline" {
            self.status = "working";
        }
        self.offline_tries = 0;
        if d.kind == "act" {
            let step = d.step.clone().expect("an act has its step");
            let el = self.element_of(&step);
            if ELEMENT_BOUND.contains(&step.kind.as_str()) && el.is_none() {
                return self.strike(t, &not_there_line());
            }
            if self.answering_for(&step) {
                self.after_answer = Some((t, d, version, request.into()));   // the user's answer is being read
                return vec![];
            }
            let why = self.blocked(&step, el.as_ref());
            if !why.is_empty() {
                return self.refuse_step(t, step, version, el, &why);
            }
            if step.kind != "wait" {              // waiting (for more words, for a page) is no going round
                let key = serde_json::json!([step.kind, step.target, step.args]);
                let key = kalino_base::json::dumps(&kalino_models::values::sorted(&key), kalino_base::json::WIRE);
                let image = self.obs.as_ref().map_or(String::new(), |o| o.image.clone());
                self.steps_run.push((key, image));
                let keys: Vec<&String> = self.steps_run.iter().map(|(s, _)| s).collect();
                let (p, n) = period(&keys);
                if self.cfg.max_round != 0 && (n * p) as i64 >= self.cfg.max_round && self.came_back(p) {
                    self.steps_run = vec![];
                    return self.stuck(&lx::round_line(p, n), "");
                }
            }
            return self.commit(t, step, version, el);
        }
        self.steps_run = vec![];
        self.strikes = 0;
        self.used = true;
        if d.kind == "choose" {
            self.status = "choosing";
            let text = if d.text.is_empty() { lx::choose_prompt(d.candidates.len(), "", "") } else { d.text.clone() };
            return vec![Effect::Show(Show { status: Overlay::CHOOSING.into(), label: d.text.clone(), frame: None,
                                            candidates: d.candidates.clone() }),
                        say(&text)];
        }
        if self.let_by_model(&d, version) {
            return self.cycle(t, "not for it", None);
        }
        if (d.kind == "done" || d.kind == "say") && self.to_check(&d) {
            let rid = self.next("k");
            self.judging = Some((rid.clone(), d.clone(), version));
            return vec![Effect::CheckDone(CheckDone { request: rid.clone(), transcript: self.said(),
                                                      observation: self.obs.clone().expect("checked"),
                                                      reply: d.text.clone(), in_words: d.kind == "say" }),
                        start_timer(&format!("judge:{rid}"), t + self.cfg.check_timeout)];
        }
        self.last_word(&d)
    }

    /// Whether the model, in the middle of a request, does nothing and says nothing about words just heard: they were
    /// not for it, and it goes on with what it was doing. The same again with no more words is its last word.
    fn let_by_model(&mut self, d: &Decision, version: i64) -> bool {
        let middle = self.segments.len() > 1 && self.history.len() > self.request_from;
        if d.kind != "say" || !d.text.is_empty() || !middle || self.let_by == version {
            return false;
        }
        self.let_by = version;
        true
    }

    /// The model's last word on the request: it is done, or words to the user (an answer, a question, why not), which
    /// make it their turn, not Done; no words at all when what was heard was not for it.
    fn last_word(&mut self, d: &Decision) -> Vec<Effect> {
        let mut out = if d.kind == "done" {
            self.status = "done";
            vec![show(Overlay::DONE, &lx::closing(&d.text))]
        } else {
            self.status = "replied";
            vec![show(Overlay::LISTENING, "")]
        };
        if !d.text.is_empty() {
            out.push(say(&d.text));
        }
        out
    }

    /// Whether the model's word that it is done takes a second look first: not when a step of the request was left to
    /// the user, nor with no screen or words, nor when it did nothing and says nothing.
    fn to_check(&self, d: &Decision) -> bool {
        let steps = &self.history[self.request_from.min(self.history.len())..];
        self.cfg.check_done != 0 && self.obs.as_ref().is_some_and(|o| !o.image.is_empty()) && !self.said().is_empty()
            && (!d.text.is_empty() || !steps.is_empty()) && !steps.iter().any(|r| r.status == "refused")
    }

    fn done_checked(&mut self, ev: &DoneChecked) -> Vec<Effect> {
        let Some(j) = self.judging.clone().filter(|j| j.0 == ev.request) else { return vec![] };   // since voided
        self.judging = None;
        if ev.done || !ev.error.is_empty() {
            return self.last_word(&j.1);
        }
        if self.sent_back < self.cfg.check_done {
            self.sent_back += 1;
            self.unfinished = if ev.why.is_empty() { "?".into() } else { ev.why.clone() };
            return self.cycle(ev.t, "unfinished", None);
        }
        let text = tr("I could not get it done as asked: {why}", &[("why", &ev.why)]);
        self.last_word(&Decision { kind: "say".into(), text, ..Decision::default() })
    }

    /// Whether the screen is back where it was one round (p steps) ago, or a few rounds: steps that go round while the
    /// screen moves on are no loop. A picture that cannot be read counts as the same.
    fn came_back(&self, p: usize) -> bool {
        let look = |path: &str| -> Result<Option<kalino_base::frames::Grey>, String> {
            if path.is_empty() { Ok(None) } else { glance(path).map(Some) }
        };
        let last = self.steps_run.len() - 1;
        let Ok(now) = look(&self.steps_run[last].1) else { return true };
        let mut k = p;
        while k <= LONGEST_LOOP {
            if self.steps_run.len() > k {
                let Ok(then) = look(&self.steps_run[last - k].1) else { return true };
                if same_screen(now.as_ref(), then.as_ref()) {
                    return true;
                }
            }
            k += p;
        }
        false
    }

    /// Send a step planned from what was finally said. With settle, one costlier to undo than the cheapest kinds first
    /// waits until the last spoken final has stood that long; new speech voids it meanwhile.
    fn commit(&mut self, t: Num, step: Step, version: i64, el: Option<Element>) -> Vec<Effect> {
        let due = self.final_at.map(|f| f + self.cfg.settle);
        let cheapest = self.bar.iter().map(|(_, p)| *p).fold(None, |m: Option<Num>, p| match m {
            Some(m) if !(p < m) => Some(m),
            _ => Some(p),
        });
        let costlier = self.bar_of(&step.kind).unwrap_or(Num::Float(1.0)) > cheapest.unwrap_or(Num::Float(1.0));
        if self.cfg.settle.f() != 0.0 && due.is_some_and(|d| t < d) && costlier {
            self.settling = Some((step, version, el));
            self.used = true;
            return self.wait(due.expect("checked"), "settle");
        }
        self.send(t, step, version, el)
    }

    /// The model's step stamped. An answer goes with the first of them after it if that is the step asked about, and
    /// with no other.
    fn action(&mut self, t: Num, step: &Step, version: i64, el: Option<&Element>) -> Action {
        let yes = if self.yes_for(step) { self.yes.as_ref().expect("checked").0.clone() } else { String::new() };
        let on = if self.yes_for(step) || !self.yes_on_control(step) { None } else {
            self.yes.clone().map(|y| (y.3, y.0))
        };
        self.yes = None;
        if self.answering.as_ref().is_some_and(|a| !same_step(step, &(a.1).1) && !self.on_control(&a.1, step)) {
            self.answering = None;                // another step first: the answer read later lets nothing run
            self.after_answer = None;
        }
        let a = self.stamped(t, step, version, el, &yes);
        self.consent = on.map_or_else(Default::default, |(on, why)| (a.action_id.clone(), on, why));
        a
    }

    fn stamped(&mut self, t: Num, step: &Step, version: i64, el: Option<&Element>, yes: &str) -> Action {
        let action_id = self.next("a");
        let obs = self.obs.as_ref();
        Action {
            action_id, session: self.session.clone(), lease: self.lease, version,
            obs_id: obs.map_or(String::new(), |o| o.obs_id.clone()), window: obs.map_or(String::new(), |o| o.focused.clone()),
            kind: step.kind.clone(), target: step.target.clone(), args: step.args.clone(), expect: step.expect.clone(),
            expires_at: t + self.cfg.action_ttl, label: if step.label.is_empty() { step.kind.clone() } else { step.label.clone() },
            frame: el.and_then(|e| e.frame), yes: yes.into(),
        }
    }

    fn send(&mut self, t: Num, step: Step, version: i64, el: Option<Element>) -> Vec<Effect> {
        let a = self.action(t, &step, version, el.as_ref());
        if let Some(s) = self.stream.as_mut() {
            if let Some(after) = s.next.take() {  // the stream's: the runtime runs it as the batch's later steps
                s.sent.push(a.clone());
                s.steps += step_parts(&a.kind, &a.args).len();
                let more = !(s.complete && s.queue.is_empty());
                let next = s.queue.front().and_then(|q| step_parts(&q.kind, &q.args).into_iter().next());
                self.streaming = (a.action_id.clone(), after, more, next);
            }
        }
        self.acting = Some(a.clone());
        self.used = true;
        self.stopped = vec![];                    // a step for what was asked since the stop: "continue" is for that now
        if a.kind == "activate_app" {
            if let Some(app) = a.args.get("app") {
                self.switched.insert(kalino_base::py::str_of(app));    // the fast path need not bring it forward again
            }
        }
        // No timer: the executor always answers (done, failed on its own timeout, or the link drops), and until it
        // has, the step may still be running, so nothing else is sent (a step sent again would run twice).
        vec![Effect::Show(Show { status: Overlay::ACTING.into(), label: lx::caption(&a.kind, &a.target, &a.args, &a.label),
                                 frame: a.frame, candidates: vec![] }),
             Effect::Dispatch(Dispatch { action: a })]
    }

    fn executed(&mut self, ev: &Executed) -> Vec<Effect> {
        let Some(a) = self.acting.clone().filter(|a| a.action_id == ev.action_id) else { return vec![] };
        self.acting = None;
        if a.action_id == self.returning {        // no step of the model's: it sees what came of it
            let look = ev.look.clone().map(|l| (a.action_id.clone(), l));
            return self.cycle(ev.t, "answered", look);
        }
        if self.stream.as_ref().is_some_and(|s| s.sent.last().is_some_and(|x| x.action_id == a.action_id)) {
            return self.stream_ran(ev, a);
        }
        let (mut status, mut reason) = (ev.status.clone(), ev.reason.clone());
        if status == "refused" && (a.version != self.version || !self.fresh()) {
            // The user has said something new meanwhile, or more of the words the step was planned from: that is what
            // to go on with, no question about this step.
            (status, reason) = ("rejected".into(), "stale_version".into());
        }
        self.history.push(Record { action: a.clone(), status: status.clone(), reason: reason.clone() });
        if self.cancelled {
            return vec![];
        }
        match status.as_str() {
            "done" => {
                self.checking = if a.version == self.version { Some(a.clone()) } else { None };
                self.check_failures = 0;
                // A look comes before the effect has settled, too soon to check an expected change on.
                let look = match &ev.look {
                    Some(l) if a.expect.is_empty() => Some((a.action_id.clone(), l.clone())),
                    _ => None,
                };
                self.cycle(ev.t, "check", look)
            }
            "rejected" => self.cycle(ev.t, "rejected", None),
            "refused" => {
                let step = Step { kind: a.kind.clone(), target: a.target.clone(), args: a.args.clone(),
                                  label: a.label.clone(), ..Step::default() };
                self.left_to_user(ev.t, &reason, step, &a.window, &a.action_id)
            }
            _ if uncertain_input(ev, &a).is_some() => self.check_input_with_user(),
            _ => self.strike(ev.t, &failed_line(&a.label)),
        }
    }

    /// A new plan could repeat the input. Leave the field for the user to check first.
    fn check_input_with_user(&mut self) -> Vec<Effect> {
        let line = tr("I paused because the text may already be there. Check the field before continuing.", &[]);
        self.stuck(&line, &line)
    }

    /// The screen came to rest after the action whose look the current plan reads. As the look showed it: the plan
    /// stands. Moved on: the plan is void, look again.
    fn settled(&mut self, ev: &Settled) -> Vec<Effect> {
        if Some(&ev.action_id) != self.unsettled.as_ref() {
            return vec![];
        }
        self.unsettled = None;
        if !ev.moved {
            return self.reply_stands();
        }
        let mut out = if self.planning.is_some() { self.void_plan("the screen changed again") } else { vec![] };
        out.extend(self.cycle(ev.t, "moved", None));
        out
    }

    // --------------------------------------------------- streamed replies

    /// The plan whose reply's actions run as they are read, while that reply is still coming.
    fn reading(&self) -> Option<&String> {
        self.stream.as_ref().filter(|s| s.accepted && !s.complete).map(|s| &s.request)
    }

    /// The next action of the reply in flight is read whole. It waits its turn (pump); a reply from words still being
    /// spoken, but for one asked at a lull, is taken whole as before (tentative). Nothing of a reply is read after it
    /// is in, or after an action of it could not be read.
    fn streamed(&mut self, ev: &Streamed) -> Vec<Effect> {
        let ours = self.stream.as_ref().is_some_and(|s| s.request == ev.request);
        if !ours {
            let current = self.planning.as_ref().is_some_and(|p| p.0 == ev.request && p.1 == self.version
                                                              && p.2 == self.focus_epoch);
            if !current || self.paused || self.cancelled || self.plan_partial && !self.at_lull() {
                return vec![];
            }
            self.stream = Some(Stream { request: ev.request.clone(), ..Stream::default() });
        }
        let s = self.stream.as_mut().expect("its stream");
        if s.complete || s.unread > 0 {
            return vec![];
        }
        match &ev.step {
            Some(step) => {
                s.read.push(step.clone());
                if s.over.is_none() {
                    s.queue.push_back(step.clone());
                }
            }
            None => {
                s.unread = 1;
                s.broken = ev.error.clone();
            }
        }
        vec![]                                    // it goes when it may (pump)
    }

    /// Whether the stream's actions may go now: as a step of the whole reply would (planned, decide) — the plan the
    /// current one (or its reply in and the batch not ended since), from finished words heard as they are now, read to
    /// be for Kalino, the screen at rest as the plan saw it, no answer to a question being read, the user not stopped.
    fn may_stream(&self) -> bool {
        let Some(s) = &self.stream else { return false };
        let current = match &self.planning {
            Some(p) => p.0 == s.request && p.1 == self.version && p.2 == self.focus_epoch,
            None => s.complete && s.accepted,
        };
        current && s.over.is_none() && !self.paused && !self.cancelled && !self.plan_partial && self.fresh()
            && self.unsettled.is_none() && !self.unread(&self.plan_from) && self.answering.is_none()
            && self.observing.is_none() && self.probing.is_none() && self.judging.is_none()
    }

    /// One action at a time: the stream's next goes once nothing else is under way and it may (may_stream); with none
    /// left to go once the reply is in, the batch ends (finish_stream). Run after every event (handled), the one place a
    /// stream goes on or ends: a next action that cannot go (a control not there, one put to the user) ends the batch
    /// here too.
    fn pump(&mut self, t: Num) -> Vec<Effect> {
        let mut out = vec![];
        while let Some(s) = &self.stream {
            if self.acting.is_some() || self.settling.is_some() {
                break;
            }
            if s.over.is_none() && !s.queue.is_empty() {
                if !self.may_stream() {
                    break;
                }
                out.extend(self.send_next(t));
                continue;
            }
            if s.accepted && s.complete {
                out.extend(self.finish_stream(t));
            }
            break;
        }
        out
    }

    /// The stream's next action, checked as decide checks a step: a control it names that is not there ends the batch;
    /// one that waits for the user's yes ends it too, and is put to them; else it goes (commit). The first one to go,
    /// or to be put to the user, makes the reply one the core acts on (Accepted).
    fn send_next(&mut self, t: Num) -> Vec<Effect> {
        let s = self.stream.as_mut().expect("a stream");
        let step = s.queue.pop_front().expect("one to send");
        let (first, request, after) = (!s.accepted, s.request.clone(), s.steps);
        s.accepted = true;
        let mut out = if first {
            self.unfinished = String::new();
            if self.plan_shot.0 == request {
                self.kept_shot = Some(self.plan_shot.1);
            }
            vec![Effect::Accepted(Accepted { request: request.clone() })]
        } else {
            vec![]
        };
        if self.status == "offline" {
            self.status = "working";
        }
        self.offline_tries = 0;
        let version = self.version;
        let el = self.element_of(&step);
        if ELEMENT_BOUND.contains(&step.kind.as_str()) && el.is_none() {
            self.stream_over("failed", &not_there_line());
            return out;
        }
        let why = self.blocked(&step, el.as_ref());
        if !why.is_empty() {
            self.stream_over("refused", &why);
            out.extend(self.record_ran());
            out.extend(self.refuse_step(t, step, version, el, &why));
            return out;
        }
        self.stream.as_mut().expect("a stream").next = Some(after);
        out.extend(self.commit(t, step, version, el));
        out
    }

    /// The batch ends here: nothing more of it runs, the rest of its reply is read and not run.
    fn stream_over(&mut self, status: &str, why: &str) {
        if let Some(s) = self.stream.as_mut() {
            if s.over.is_none() {
                s.over = Some((status.into(), why.into()));
            }
            s.queue.clear();
            s.next = None;
        }
    }

    /// Whatever voids the plan `request` ends its stream: nothing more of it runs, `why` the batch's word for it. True
    /// where the stream had begun (an action of it went, or was put to the user): its reply is read to its end, for the
    /// conversation, so the plan is not given up; else the stream goes with the plan.
    fn stream_ends(&mut self, request: &str, why: &str) -> bool {
        let Some(s) = self.stream.as_ref().filter(|s| s.request == request) else { return false };
        if !s.accepted {
            self.stream = None;
            return false;
        }
        self.stream_over("rejected", why);
        true
    }

    /// A streamed action is back: what of it ran counts for the batch, and the next one goes; one that did not run all
    /// through ends the batch, and one the runtime refused for the control under its click is put to the user (the
    /// batch recorded before it, as what ran).
    fn stream_ran(&mut self, ev: &Executed, a: Action) -> Vec<Effect> {
        let (mut status, mut reason) = (ev.status.clone(), ev.reason.clone());
        if status == "refused" && (a.version != self.version || !self.fresh()) {
            (status, reason) = ("rejected".into(), "stale_version".into());   // as executed: new words meanwhile
        }
        let parts = step_parts(&a.kind, &a.args).len();
        let s = self.stream.as_mut().expect("its stream");
        s.answered += 1;
        match status.as_str() {
            "done" => {
                s.ran += parts;
                s.done += 1;
                if !reason.is_empty() {
                    s.told.push(reason);
                }
                s.look = ev.look.clone().filter(|_| a.expect.is_empty()).map(|l| (a.action_id.clone(), l));
                self.checking = if a.version == self.version { Some(a.clone()) } else { None };
                self.check_failures = 0;
            }
            "refused" => {
                self.stream_over("refused", &reason);
                let mut out = self.record_ran();
                self.history.push(Record { action: a.clone(), status: status.clone(), reason: reason.clone() });
                if self.cancelled {
                    return out;
                }
                let step = Step { kind: a.kind.clone(), target: a.target.clone(), args: a.args.clone(),
                                  label: a.label.clone(), ..Step::default() };
                out.extend(self.left_to_user(ev.t, &reason, step, &a.window, &a.action_id));
                return out;
            }
            _ => {
                if let Some((n, why)) = uncertain_input(ev, &a) {
                    s.ran += n;
                    s.uncertain_input = true;
                    s.over = Some((status, why));
                    s.queue.clear();
                    return vec![];
                }
                let (n, why) = match ran_in_part_of(&reason) {
                    Some((n, _, why)) => (n, why),
                    None => (0, reason),
                };
                s.ran += n;
                if s.over.is_none() {
                    s.over = Some((status, why));
                }
                s.queue.clear();
            }
        }
        vec![]                                    // the next goes, or the batch ends, as it may (pump)
    }

    /// The reply is in, whole or broken: nothing more of it is read. Steps it has that were not read as it came go
    /// after the others; a reply that broke off ends the batch.
    fn stream_in(&mut self, ev: Planned) -> Vec<Effect> {
        if self.planning.as_ref().is_some_and(|p| p.0 == ev.request) {
            self.planning = None;
        }
        let s = self.stream.as_mut().expect("its stream");
        s.complete = true;
        if !ev.error.is_empty() {
            if s.unread == 0 {
                s.unread = 1;                     // the action it was writing when it broke
                s.broken = ev.error.clone();
            }
            s.queue.clear();
        } else if let Some(step) = ev.decision.as_ref().filter(|d| d.kind == "act").and_then(|d| d.step.as_ref()) {
            s.label = step.label.clone();
            let read: Vec<(String, Json)> = s.read.iter().flat_map(|r| step_parts(&r.kind, &r.args)).collect();
            let whole = step_parts(&step.kind, &step.args);
            if s.unread == 0 && whole.len() > read.len() && whole[..read.len()] == read[..] {
                let rest: Vec<Value> = whole[read.len()..].iter().map(|(k, a)| json!({"kind": k, "args": a})).collect();
                let more = if rest.len() == 1 {
                    let (kind, args) = whole[read.len()].clone();
                    Step { kind, args, label: step.label.clone(), ..Step::default() }
                } else {
                    Step { kind: "seq".into(), args: Json::from_iter([("steps".to_string(), Value::Array(rest))]),
                           label: step.label.clone(), ..Step::default() }
                };
                s.read.push(more.clone());
                if s.over.is_none() {
                    s.queue.push_back(more);
                }
            }
        }
        if ev.error.is_empty() {
            self.unanswered = 0;
        }
        vec![]                                    // what is left goes, or the batch ends, as it may (pump)
    }

    /// What of the batch ran so far, recorded as one action as run_action records a batch that ran all through: before
    /// the step after it is put to the user. The actions that ran alone: the 12-24 review, P1-2, the record held every action
    /// read, the one put to the user and those after it too. Nothing where nothing ran.
    fn record_ran(&mut self) -> Vec<Effect> {
        let Some(s) = self.stream.as_mut() else { return vec![] };
        s.recorded = true;
        if s.done == 0 {
            return vec![];
        }
        let reason = s.told.join(" ");
        let action = ran_action(s);
        self.history.push(Record { action, status: "done".into(), reason });
        vec![]
    }

    /// The batch is over: its reply is in and nothing more of it runs. It is recorded as one action, the status and
    /// why run_action gives a batch (unless a refusal recorded it already), and the step ends as a batch's does: done,
    /// the screen is checked and the next plan asked for; held back by the gate, looked at again; failed, a strike.
    fn finish_stream(&mut self, t: Num) -> Vec<Effect> {
        let s = self.stream.take().expect("a stream");
        if s.recorded || s.sent.is_empty() {
            return self.cycle(t, "streamed", None);    // a want_cycle from what voided it, if any
        }
        let all = s.read.iter().map(|r| step_parts(&r.kind, &r.args).len()).sum::<usize>() + s.unread;
        // Count the uncertain write separately from sent actions whose answers never came.
        let unanswered = &s.sent[s.answered.min(s.sent.len())..];
        let unknown = usize::from(s.uncertain_input)
            + unanswered.iter().map(|a| step_parts(&a.kind, &a.args).len()).sum::<usize>();
        let (status, reason) = match &s.over {
            _ if s.ran >= all => ("done".to_string(), s.told.join(" ")),
            Some((status, why)) if unknown > 0 => (status.clone(), not_known(s.ran, unknown, all, why)),
            None => ("failed".to_string(), ran_in_part(s.ran, all, &s.broken)),
            Some((status, why)) => (status.clone(), if s.ran > 0 { ran_in_part(s.ran, all, why) } else { why.clone() }),
        };
        let action = batch_action(&s);
        let label = action.label.clone();
        self.history.push(Record { action: action.clone(), status: status.clone(), reason });
        if self.cancelled {
            return vec![];
        }
        if s.uncertain_input {
            return self.check_input_with_user();
        }
        if s.over.is_none() || status == "done" {
            if action.kind != "wait" {            // as decide: a batch that goes round stops
                let key = serde_json::json!([action.kind, action.target, action.args]);
                let key = kalino_base::json::dumps(&kalino_models::values::sorted(&key), kalino_base::json::WIRE);
                let image = self.obs.as_ref().map_or(String::new(), |o| o.image.clone());
                self.steps_run.push((key, image));
                let keys: Vec<&String> = self.steps_run.iter().map(|(k, _)| k).collect();
                let (p, n) = period(&keys);
                if self.cfg.max_round != 0 && (n * p) as i64 >= self.cfg.max_round && self.came_back(p) {
                    self.steps_run = vec![];
                    return self.stuck(&lx::round_line(p, n), "");
                }
            }
            let look = if status == "done" && s.ran == s.steps { s.look.clone() } else { None };
            return self.cycle(t, "check", look);
        }
        if status == "rejected" {
            return self.cycle(t, "rejected", None);
        }
        self.strike(t, &failed_line(&label))
    }

    // ------------------------------------------------------------- world

    fn focus(&mut self, ev: &FocusChanged) -> Vec<Effect> {
        self.focus_epoch += 1;
        self.held = None;
        // Whatever we were about to check happened in a window that is no longer in front; look again.
        self.checking = None;
        self.check_failures = 0;
        let mut out = vec![];
        if self.planning.is_some() {
            out.extend(self.void_plan("another window came in front"));
        } else if self.probing.is_some() {
            self.probing = None;
        } else if self.observing.is_some() {
            self.observing = None;
        } else if self.timer.is_some() && self.acting.is_none() {
            self.timer = None;
        } else {
            return vec![];
        }
        out.extend(self.cycle(ev.t, "focus", None));
        out
    }

    fn link(&mut self, ev: &Link) -> Vec<Effect> {
        if ev.name == "model" {
            if ev.up && self.status == "offline" {
                self.timer = None;
                self.link_back = !self.idle();
                let mut out = vec![show(Overlay::ONLINE, "")];
                out.extend(self.cycle(ev.t, "reconnect", None));
                return out;
            }
            return vec![];
        }
        if !ev.up {
            self.bridge_up = false;
            let mut out = vec![];
            if let Some(p) = self.planning.take() {
                if !self.stream_ends(&p.0, "revoked") {
                    out.push(Effect::CancelPlan(CancelPlan { request: p.0 }));
                }
            } else if let Some(r) = self.stream.as_ref().map(|s| s.request.clone()) {
                self.stream_ends(&r, "revoked");
            }
            self.observing = None;
            self.unsettled = None;
            self.early_reply = None;
            self.acting = None;
            self.probing = None;                  // a step waiting to run waits for the next plan
            self.held = None;
            self.settling = None;
            self.want_cycle = !self.said().is_empty() && (self.status == "working" || self.status == "offline");
            return out;
        }
        // The desktop minted a new lease: anything sent under the old one is void.
        self.bridge_up = true;
        self.lease = ev.lease;
        self.observing = None;
        self.acting = None;
        let mut out = vec![self.gate()];
        if self.want_cycle || self.status == "working" || self.status == "offline" {
            out.extend(self.cycle(ev.t, "reconnect", None));
        }
        out
    }

    fn timer_up(&mut self, ev: &Timer) -> Vec<Effect> {
        let name = ev.timer.as_str();
        let plan = self.planning.as_ref().map(|p| p.0.clone());
        if plan.as_ref().is_some_and(|p| name == format!("long:{p}")) && !self.paused {
            return vec![Effect::Long(Long { request: plan.expect("checked") })];
        }
        if Some(name) == self.holding.as_deref() {
            self.holding = None;
            // Asked from words that held still, the model is told they are finished, as they may be: told the user
            // was still speaking, it waited for the rest (12-27, a user's first search: two waits, 4.4 s to act)
            self.held_still = self.cfg.early == "probe" && self.cfg.pause_is_done;
            return self.heard_more(ev.t);
        }
        if Some(name) == self.timer.as_deref() {
            self.timer = None;
            if let Some((step, version, el)) = self.settling.take() {
                return self.send(ev.t, step, version, el);
            }
            return self.cycle(ev.t, "retry", None);
        }
        if self.observing.as_ref().is_some_and(|o| name == format!("obs:{o}")) {
            self.observing = None;
            return self.strike(ev.t, &unread_line());
        }
        if let Some(rid) = self.reading().filter(|r| name == format!("plan:{r}")).cloned() {
            // a reply whose actions run as they are read: given up once it stops coming, what ran of it recorded
            let more = self.cfg.plan_timeout / Num::Int(3);
            if ev.t - self.came_at < more {
                return vec![start_timer(name, ev.t + more)];
            }
            let mut out = vec![Effect::CancelPlan(CancelPlan { request: rid.clone() })];
            out.extend(self.stream_in(Planned { t: ev.t, request: rid, decision: None, error: Trouble::TIMEOUT.into() }));
            return out;
        }
        if let Some(rid) = plan.clone().filter(|p| name == format!("plan:{p}") && self.early_reply.is_none()) {
            let more = self.cfg.plan_timeout / Num::Int(3);
            if ev.t - self.came_at < more {      // still being written
                return vec![start_timer(name, ev.t + more)];
            }
            self.planning = None;
            let mut out = vec![Effect::CancelPlan(CancelPlan { request: rid })];
            out.extend(self.plan_error(ev.t, Trouble::TIMEOUT));
            return out;
        }
        if plan.as_ref().is_some_and(|p| name == format!("slow:{p}")) {
            return self.slow_plan(ev.t);
        }
        if let Some(j) = self.judging.clone().filter(|j| name == format!("judge:{}", j.0)) {
            self.judging = None;
            return self.last_word(&j.1);
        }
        if let Some(a) = self.answering.clone().filter(|a| name == format!("yes:{}", a.0)) {
            return self.yes_checked(&YesChecked { t: ev.t, request: a.0, yes: false, error: "timeout".into() });
        }
        if let Some(rid) = name.strip_prefix("whose:") {
            return self.talk_checked(&TalkChecked { t: ev.t, request: rid.into(), talk: false });
        }
        if let Some(q) = self.probing.clone().filter(|q| name == format!("probe:{}", q.0)) {
            self.held = Some(q);
            self.probing = None;
            return self.hold(ev.t);
        }
        vec![]
    }
}

/// The batch a stream made, as one action stamped as its first was: every action its reply gave that was read whole, in
/// order (a seq of their steps where there are several), labelled with the reply's words for them.
fn batch_action(s: &Stream) -> Action {
    let first = s.sent.first().cloned().unwrap_or_default();
    if s.read.len() == 1 && s.sent.len() == 1 {
        return first;
    }
    let parts: Vec<Value> = s.read.iter().flat_map(|r| step_parts(&r.kind, &r.args))
        .map(|(kind, args)| json!({"kind": kind, "args": args})).collect();
    let label = if s.label.is_empty() { first.label.clone() } else { s.label.clone() };
    Action { kind: "seq".into(), target: String::new(), args: Json::from_iter([("steps".to_string(), Value::Array(parts))]),
             expect: Json::new(), label, frame: None, ..first }
}

/// The actions of a stream that ran (the first `done` sent), as one action stamped as its first was: a seq of their
/// steps where there are several, labelled as the batch is.
fn ran_action(s: &Stream) -> Action {
    let ran = &s.sent[..s.done.min(s.sent.len())];
    let first = ran.first().cloned().unwrap_or_default();
    if ran.len() == 1 {
        return first;
    }
    let parts: Vec<Value> = ran.iter().flat_map(|a| step_parts(&a.kind, &a.args))
        .map(|(kind, args)| json!({"kind": kind, "args": args})).collect();
    let label = if s.label.is_empty() { first.label.clone() } else { s.label.clone() };
    Action { kind: "seq".into(), target: String::new(), args: Json::from_iter([("steps".to_string(), Value::Array(parts))]),
             expect: Json::new(), label, frame: None, ..first }
}

/// When an event came.
fn time(ev: &Event) -> Num {
    match ev {
        Event::Start(e) => e.t,
        Event::Speech(e) => e.t,
        Event::Typed(e) => e.t,
        Event::Control(e) => e.t,
        Event::Choice(e) => e.t,
        Event::Observed(e) => e.t,
        Event::Coming(e) => e.t,
        Event::Began(e) => e.t,
        Event::Planned(e) => e.t,
        Event::Probed(e) => e.t,
        Event::DoneChecked(e) => e.t,
        Event::YesChecked(e) => e.t,
        Event::TalkChecked(e) => e.t,
        Event::Executed(e) => e.t,
        Event::Settled(e) => e.t,
        Event::FocusChanged(e) => e.t,
        Event::Link(e) => e.t,
        Event::Timer(e) => e.t,
    }
}

/// Utterances as one text, as Python's " ".join writes them.
fn joined(words: &[Words]) -> String {
    words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

fn start_timer(name: &str, at: Num) -> Effect {
    Effect::StartTimer(StartTimer { timer: name.into(), at })
}

/// What the user hears once a stop has stopped the work.
fn stopped_line() -> String {
    tr("Okay, stopped.", &[])
}

/// Why the work stops where no picture of the screen came.
fn unread_line() -> String {
    tr("The screen could not be read", &[])
}

/// Why the work stops where a step names a control the screen does not have.
fn not_there_line() -> String {
    tr("The control the model pointed at is not there", &[])
}

/// A failed execution can report exactly one uncertain write, including inside a sequence.
fn uncertain_input(ev: &Executed, a: &Action) -> Option<(usize, String)> {
    if ev.status != "failed" {
        return None;
    }
    let (n, 1, all, why) = not_known_of(&ev.reason)? else { return None };
    if !why.starts_with(CHECK_INPUT) {
        return None;
    }
    let steps = step_parts(&a.kind, &a.args);
    let (kind, args) = steps.get(n)?;
    (steps.len() == all && kalino_wire::action::may_write_text(kind, args)).then_some((n, why))
}

/// Why the work stops where a step did not work.
fn failed_line(label: &str) -> String {
    tr("“{label}” did not work", &[("label", label)])
}

fn show(status: &str, label: &str) -> Effect {
    Effect::Show(Show { status: status.into(), label: label.into(), frame: None, candidates: vec![] })
}

fn say(text: &str) -> Effect {
    Effect::Say(Say { text: text.into() })
}

#[test]
fn an_uncertain_chord_pauses_even_in_a_sequence() {
    for (kind, args) in [("keys", json!({"combo":"a+b"})), ("key_down", json!({"key":"x"})),
                         ("drag", json!({"hold":"x"})), ("keys", json!({"combo":"ctrl+v"}))] {
        let mut core = Core::new("", CoreConfig::default(), None);
        let mut a = Action { action_id: "batch".into(), kind: "seq".into(), ..Action::default() };
        a.args.insert("steps".into(), json!([{"kind":kind,"args":args}, {"kind":"keys","args":{"combo":"return"}}]));
        let ev = Executed { action_id: a.action_id.clone(), status: "failed".into(),
                            reason: not_known(0,1,2,CHECK_INPUT), ..Executed::default() };
        core.acting = Some(a);
        let effects = core.handle(&Event::Executed(ev));
        assert!(core.paused && core.status == "stuck");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Observe(_) | Effect::Plan(_) | Effect::Dispatch(_))));
    }
}

#[test]
fn uncertain_input_pauses_without_a_retry_and_reports_only_the_affected_step() {
    use kalino_planner::brief::{answers, became, not_carried_out, Became, NOT_EXECUTED};

    let mut core = Core::new("", CoreConfig::default(), None);
    core.acting = Some(Action { action_id: "typing".into(), kind: "type".into(), ..Action::default() });
    let ev = Event::Executed(Executed { action_id: "typing".into(), status: "failed".into(),
                                        reason: not_known(0, 1, 1, CHECK_INPUT), ..Executed::default() });
    let stopped = |core: &Core, effects: &[Effect]| {
        assert!(core.paused && core.status == "stuck");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Observe(_) | Effect::Plan(_) | Effect::Dispatch(_))));
    };
    let effects = core.handle(&ev);
    stopped(&core, &effects);
    assert_eq!(became(&core.history), [Became::Unknown(CHECK_INPUT.into())]);
    assert!(not_carried_out(&core.history, "The previous action").contains("may have run"));

    let mut core = Core::new("", CoreConfig::default(), None);
    let mut seq = Action { action_id: "batch".into(), kind: "seq".into(), ..Action::default() };
    seq.args.insert("steps".into(), json!([{"kind":"click"}, {"kind":"type"}, {"kind":"keys"}]));
    let mut result = Executed { action_id: seq.action_id.clone(), status: "failed".into(),
                                reason: not_known(0, 1, 3, "click"), ..Executed::default() };
    assert_eq!(uncertain_input(&result, &seq), None);
    result.reason = not_known(1, 1, 3, "connection lost");
    assert_eq!(uncertain_input(&result, &seq), None);
    result.reason = not_known(1, 1, 3, CHECK_INPUT);
    core.acting = Some(seq);
    let effects = core.handle(&Event::Executed(result));
    stopped(&core, &effects);
    assert_eq!(became(&core.history), [Became::Ran, Became::Unknown(CHECK_INPUT.into()), Became::Skipped]);

    let mut core = Core::new("", CoreConfig::default(), None);
    let keys = Step { kind: "keys".into(), ..Step::default() };
    let typing = Action { action_id: "typing".into(), kind: "type".into(), ..Action::default() };
    core.acting = Some(typing.clone());
    core.stream = Some(Stream {
        accepted: true, read: vec![keys.clone(), Step { kind: "type".into(), ..Step::default() }, keys.clone()],
        sent: vec![Action { kind: "keys".into(), ..Action::default() }, typing], answered: 1, ran: 1,
        queue: VecDeque::from([keys.clone()]), ..Stream::default()
    });
    assert!(core.handle(&ev).is_empty());
    assert!(core.stream(&Streamed { step: Some(keys), ..Streamed::default() }).is_empty());
    let effects = core.handle(&Event::Planned(Planned::default()));
    stopped(&core, &effects);
    let results = became(&core.history);
    assert_eq!(results, [Became::Ran, Became::Unknown(CHECK_INPUT.into()), Became::Skipped, Became::Skipped]);
    let calls = vec![(1, String::new()); 4];
    let replies = answers(&calls, &results);
    assert_eq!(replies[0].0, "OK");
    assert!(replies[1].0.contains("not known"));
    assert_eq!(replies[2].0, NOT_EXECUTED);
    assert_eq!(replies[3].0, NOT_EXECUTED);
    let grouped = answers(&[(4, String::new())], &results);
    assert!(grouped[0].0.contains(&not_known(1, 1, 4, CHECK_INPUT)));
}

#[test]
fn a_launch_barrier_skips_streamed_input_and_requests_a_new_observation() {
    use kalino_planner::brief::{became, Became};
    let mut core = Core::new("", CoreConfig::default(), None);
    core.segments.push(Words::from("Open an editor and type Hello"));
    let launch = Action { action_id: "launch".into(), kind: "activate_app".into(), ..Action::default() };
    core.acting = Some(launch.clone());
    core.stream = Some(Stream {
        accepted: true, read: vec![Step { kind: "activate_app".into(), ..Step::default() }],
        sent: vec![launch], ..Stream::default()
    });
    let result = Executed { action_id: "launch".into(), status: "rejected".into(),
                            reason: ran_in_part(1, 1, "Launch requested"), ..Executed::default() };
    assert!(core.handle(&Event::Executed(result)).is_empty());
    for kind in ["type", "keys"] {
        let extra = Step { kind: kind.into(), ..Step::default() };
        assert!(core.stream(&Streamed { step: Some(extra), ..Streamed::default() }).is_empty());
    }
    let effects = core.handle(&Event::Planned(Planned::default()));
    assert!(effects.iter().any(|e| matches!(e, Effect::Observe(_))), "{effects:?}");
    assert!(!effects.iter().any(|e| matches!(e, Effect::Dispatch(_) | Effect::Plan(_))));
    assert!(matches!(became(&core.history).as_slice(), [Became::Ran, Became::Not(_, _), Became::Skipped]));
}
