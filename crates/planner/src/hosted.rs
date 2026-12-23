//! A planner on a hosted model: all that Claude's (claude) and the others' (chatgpt) have alike, the port of Python's
//! kalino/planner/hosted.py.
//!
//! The conversation only grows: a request carries the steps before it as they went and came, so the API's prompt cache
//! reads them back, then the screenshot with what became of the last action and the words heard since. A reply the
//! core acts on joins it, one it gives up leaves no trace. Once it is long, its older steps are summarized in the
//! background (compact), and after max_calls steps on one request the planner asks whether to go on. A closer look
//! (zoom) is answered here, before any action runs. A spending cap reached, or an account or a plan turned down, ends
//! the session with a line that says so.
//!
//! A planner for one API gives its message format and nothing else (Format): how a request is put, how a reply's calls
//! are read and answered, how a reply goes back and how the trace shows it, and how a question of its own is asked.

use crate::brief::{as_action, check_answer, done_question, laid_out, not_carried_out, only_waits, picture, reply_text,
                   round_and_round, screen_date, spend_of, stays_quiet, to_type, url_size, yes_answer, yes_question,
                   Call, Failed, GivenUp, Heard, Machine, Planner, Writing, NOT_EXECUTED, UNFINISHED, ZOOMS};
use crate::compact::{starts_over, Compaction, Kept, Steps, MAX_STEPS};
use kalino_base::json::{self as pyjson, PLAIN};
use kalino_base::lang::tr;
use kalino_base::lexicon::{key_refused_line, no_credit_line, plan_limit_line, plan_refused_line, refused_line,
                           spend_limit_line, steps_line, unpriced_line};
use kalino_base::protocol::{CheckDone, CheckYes, Decision, Json, Observation, Plan, Record, Step};
use kalino_models::api::{self, Stop};
use kalino_models::chatgpt::LIMIT;
use kalino_models::reply::{Asked, Client, Error, Reply, CUT_SHORT};
use kalino_models::spend::{priced_like, Refused};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

/// One call of a reply, read out of its API's form.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub args: Json,
    /// as it came, for its answer to name
    pub raw: Json,
    /// why it cannot run, as its answer says; "" when it can
    pub fault: String,
}

/// One step of the conversation: a request, and the reply the core acted on.
#[derive(Clone, Debug, Default)]
pub struct Exchange {
    /// the messages that asked for the reply ([] once a summary holds them)
    pub user: Vec<Value>,
    /// the reply's blocks or items as they came
    pub reply: Vec<Value>,
    /// history records there were when it was asked for
    pub seen: usize,
    /// the words it was asked with
    pub heard: Heard,
    /// the prompt it was asked with, in tokens
    pub tokens: i64,
    /// the summary in front of it when it was asked for
    pub gen: u64,
    /// closer looks before the reply: each reply and its answers
    pub between: Vec<Value>,
    /// its screenshots have gone for good, a line of text in their place
    pub collapsed: bool,
}

impl Kept for Exchange {
    fn tokens(&self) -> i64 {
        self.tokens
    }
    fn gen(&self) -> u64 {
        self.gen
    }
    fn first(&self) -> i64 {
        self.heard.first
    }
    fn without_user(&self) -> Exchange {
        Exchange { user: vec![], ..self.clone() }
    }
}

/// How a hosted planner asks (Python's HostedPlanner and ChatGPTPlanner fields, their defaults the same).
#[derive(Clone, Debug)]
pub struct Settings {
    /// "off" asks for the least thinking the model takes; "on", "auto" leave it to the model
    pub think: String,
    /// how much of it: low, medium, high, xhigh or max
    pub effort: String,
    /// a screenshot wider than this is shrunk to it
    pub width: usize,
    /// steps on one request before it asks to go on
    pub max_calls: usize,
    pub spoken: bool,
    pub alongside: bool,
    pub machine: Machine,
    /// the model it runs on as the system prompt names it, such as "deepseek-flash from DeepSeek"; "" names none
    pub runs_on: String,
    /// screenshots kept as pictures, for a format that collapses older ones (chatgpt)
    pub image_max: usize,
    /// how many collapse at once
    pub fold: usize,
    /// the screen's actions go as one function, act, with a list of them (chatgpt's ACT); false: each a function of
    /// its own. The kalino crate sets it for every provider in the chat dialect.
    pub act: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { think: "on".into(), effort: "low".into(), width: 1280, max_calls: MAX_STEPS, spoken: false,
                   alongside: false, machine: Machine::default(), runs_on: String::new(), image_max: 6, fold: 3,
                   act: false }
    }
}

/// What a request is put together from, beside the conversation.
pub struct Context<'a> {
    pub s: &'a Settings,
    pub today: &'a str,
    /// the first screenshot's size as sent
    pub size: (u32, u32),
    pub model: &'a str,
}

/// The message format, each API's own.
pub trait Format: Send + Sync + 'static {
    /// The model, as an error names it.
    fn who(&self) -> &'static str {
        "the model"
    }

    /// What a request asks for, as the client's send and compact take it: the conversation with the system prompt,
    /// the tools and how to think.
    fn request(&self, c: &Context, conversation: Vec<Value>) -> Asked;

    /// Where in a request the conversation is.
    fn conversation_key(&self) -> &'static str;

    /// Whether the text a call of this tool writes is text it types (to_type reads it as it comes).
    fn types(&self, tool: &str) -> bool {
        tool == "type"
    }

    /// A reply's calls, each with why it cannot run when it cannot.
    fn calls(&self, reply: &[Value]) -> Vec<ToolCall>;

    /// The core's decision for a reply, its points scaled from the screenshot to the screen by (sx, sy).
    fn decide(&self, reply: &[Value], sx: f64, sy: f64, width: f64, height: f64) -> Result<Decision, Failed>;

    /// The messages of the next request: each call of the last reply with its answer (and whether that says it did not
    /// run), the screenshot, a line on it and the words heard since, where there are any.
    fn next(&self, url: &str, answers: &[(ToolCall, String, bool)], note: &str, words: &str) -> Vec<Value>;

    /// The answers to a reply that looks closer: each zoom with the area enlarged, each other call not run.
    fn closer(&self, reply: &[Value], obs: &Observation, sent: (u32, u32), width: usize) -> Result<Vec<Value>, Failed>;

    /// Whether a reply's closer look is answered, and the model asked again.
    fn looks(&self, _r: &Reply, stop: &Stop) -> bool {
        !stop.is_set()
    }

    /// A reply as the messages it goes back as.
    fn said(&self, reply: &[Value]) -> Vec<Value>;

    /// A reply as the trace shows it: its thinking, words and calls, in order.
    fn shown(&self, reply: &[Value]) -> Vec<String>;

    /// The model's answer to a question asked by itself, without thinking, with a picture when there is one.
    fn question(&self, client: &dyn Client, c: &Context, text: &str, url: &str) -> Result<Reply, Error>;

    /// Lets older screenshots go before the next request; a format that keeps them all does nothing.
    fn collapse(&self, _s: &Settings, _turns: &mut [Exchange]) {}
}

/// The core's decision for one reply: its calls as one action, those that cannot run left out; with no call, its words
/// as the last word to the user. `steps`: what one call does on the screen.
pub fn decided(who: &str, words: &str, calls: &[ToolCall], steps: impl Fn(&ToolCall) -> Result<Vec<Step>, Failed>)
               -> Result<Decision, Failed> {
    if calls.is_empty() {
        if words.is_empty() {
            return Err(Failed::Runtime(format!("{who}'s reply holds neither a call nor words")));
        }
        return Ok(Decision { kind: "say".into(), text: words.into(), ..Decision::default() });
    }
    if stays_quiet(&calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()) {
        return Ok(Decision { kind: "say".into(), ..Decision::default() });
    }
    let each: Vec<Vec<Step>> = calls.iter().filter(|c| c.fault.is_empty()).map(&steps).collect::<Result<_, _>>()?;
    Ok(as_action(each.into_iter().flatten().collect(), words))
}

/// What the user hears when no more requests can be made: why, and what to do about it. None for an error that is no
/// such stop.
pub fn stop_line(e: &Error) -> Option<String> {
    Some(match e {
        Error::Plan { code, .. } => if code == LIMIT { plan_limit_line() } else { plan_refused_line() },
        Error::Account(a) => if a.why == "credit" { no_credit_line() } else { key_refused_line() },
        Error::Spend(Refused::Unpriced(model)) => unpriced_line(model, &priced_like(model)),
        Error::Spend(Refused::Uncounted { path, why }) => {
            let file = path.display().to_string();
            tr("Kalino cannot keep count of what this API costs in {file} ({error}), so it makes no paid calls. \
                Stopping here.", &[("file", &file), ("error", why)])
        }
        Error::Spend(Refused::Cap(_)) => spend_limit_line(),
        _ => return None,
    })
}

/// A value with every object's keys in order, as json.dumps(sort_keys=True) writes it.
fn sorted_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, Value> = m.iter().map(|(k, x)| (k, sorted_keys(x))).collect();
            Value::Object(sorted.into_iter().map(|(k, x)| (k.clone(), x)).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}

#[derive(Default)]
struct State {
    turns: Vec<Exchange>,
    pending: HashMap<String, Exchange>,
    stops: HashMap<String, Stop>,
    /// requests the core gave up before their worker asked for them (a cancel can come first)
    cancelled: GivenUp,
    today: String,
    size: (u32, u32),
    summary: Compaction,
    steps: Steps,
    calls: Vec<Call>,
    capped: bool,
}

struct Shared<F: Format> {
    client: Box<dyn Client>,
    format: F,
    s: Settings,
    state: Mutex<State>,
    writing: Mutex<Option<Writing>>,
}

/// A planner on a hosted model, in the message format `F`.
pub struct HostedPlanner<F: Format> {
    shared: Arc<Shared<F>>,
}

impl<F: Format> HostedPlanner<F> {
    pub fn new(client: Box<dyn Client>, format: F, s: Settings) -> HostedPlanner<F> {
        HostedPlanner { shared: Arc::new(Shared { client, format, s, state: Mutex::new(State::default()),
                                                  writing: Mutex::new(None) }) }
    }

    pub fn settings(&self) -> &Settings {
        &self.shared.s
    }

    /// Until the summary under way is back, at most `seconds` (tests).
    pub fn summary_wait(&self, seconds: f64) {
        let job_wait = {
            let st = self.shared.lock();
            st.summary.wait_handle()
        };
        if let Some(wait) = job_wait {
            wait(seconds);
        }
    }
}

impl<F: Format> Shared<F> {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn context<'a>(&'a self, st: &'a State) -> Context<'a> {
        Context { s: &self.s, today: &st.today, size: st.size, model: self.client.model() }
    }

    /// A question of the planner's own (a second look, a yes), asked with the lock let go: the answer can take as long
    /// as the client waits, and the main loop's cancel and accept take the lock meanwhile.
    fn question(&self, said: &str, url: &str) -> Result<Reply, Error> {
        let (today, size) = {
            let st = self.lock();
            (st.today.clone(), st.size)
        };
        let c = Context { s: &self.s, today: &today, size, model: self.client.model() };
        self.format.question(self.client.as_ref(), &c, said, url)
    }

    fn record(&self, st: &mut State, request: &str, r: &Reply, aside: bool) {
        st.calls.push(Call { request: request.into(), seconds: r.seconds, prompt_tokens: r.prompt_tokens(),
                             completion_tokens: r.output_tokens, cached_tokens: r.cache_read,
                             reply: self.format.shown(&r.content).join("\n"), finish: r.stop.clone(),
                             think: self.s.think != "off" && !aside, first: (r.first * 1000.0).round_ties_even() / 1000.0,
                             parts: -1, written: r.cache_write, cost: (r.cost * 1e6).round_ties_even() / 1e6,
                             model: r.model.clone() });
    }

    /// The actions of the replies since the model last spoke to the user, oldest first, as sorted JSON; a screenshot
    /// asked for is none.
    fn run(&self, st: &State) -> Vec<String> {
        let mut run: Vec<String> = Vec::new();
        for t in st.turns.iter().rev() {
            let calls = self.format.calls(&t.reply);
            if calls.is_empty() || stays_quiet(&calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()) {
                break;
            }
            let these: Vec<String> = calls.iter().filter(|c| !c.fault.is_empty() || c.name != "screenshot")
                .map(|c| pyjson::dumps(&sorted_keys(&json!([c.name, c.args])), PLAIN)).collect();
            run.splice(0..0, these);
        }
        run
    }

    /// The conversation as a request carries it: the summary, then each step's messages and reply; with `cut`, the
    /// request that asked for step `cut` (up to its own messages).
    fn conversation(&self, st: &State, cut: Option<usize>) -> Vec<Value> {
        let mut out = st.summary.head.clone();
        let upto = cut.map_or(st.turns.len(), |c| c + 1);
        for (k, t) in st.turns[..upto.min(st.turns.len())].iter().enumerate() {
            out.extend(t.user.iter().cloned());
            if cut.map_or(true, |c| k < c) {
                out.extend(t.between.iter().cloned());
                out.extend(self.format.said(&t.reply));
            }
        }
        out
    }

    /// The messages after the conversation so far.
    fn user(&self, st: &State, url: &str, said: &Heard, history: &[Record], unfinished: &str) -> Vec<Value> {
        let Some(last) = st.turns.last() else {
            return self.format.next(url, &[], "", &laid_out(&[said.clone()], self.s.spoken, "")[0]);
        };
        let words = laid_out(&[last.heard.clone(), said.clone()], self.s.spoken, "")[1].clone();
        let calls = self.format.calls(&last.reply);
        if calls.is_empty() {
            let note = if unfinished.is_empty() { String::new() } else { UNFINISHED.replace("{why}", unfinished) };
            return self.format.next(url, &[], &note, &words);
        }
        let names: Vec<&str> = calls.iter().map(|c| c.name.as_str()).collect();
        let why = if stays_quiet(&names) { String::new() } else {
            not_carried_out(&history[last.seen.min(history.len())..], "The action") };
        if !why.is_empty() {
            let answers: Vec<(ToolCall, String, bool)> = calls.into_iter().enumerate()
                .map(|(k, c)| (c, if k == 0 { why.clone() } else { NOT_EXECUTED.to_string() }, true)).collect();
            return self.format.next(url, &answers, "", &words);
        }
        let ran: Vec<(ToolCall, String, bool)> = calls.into_iter()
            .map(|c| { let f = c.fault.clone(); (c, if f.is_empty() { "OK".into() } else { f.clone() }, !f.is_empty()) }).collect();
        self.format.next(url, &ran, &round_and_round(&self.run(st)), &words)
    }

    /// Hears one reply as it comes and tells `writing` of it. Only what `type` types is typed (Format::types): another
    /// tool's text is keys to press. An API that does not name the tool gives text to `type` alone.
    fn telling(self: &Arc<Self>, request: &str) -> impl Fn(&str, &str) + Sync + '_ {
        let heard: Mutex<(Vec<String>, Vec<String>, Vec<String>)> = Mutex::new((vec![], vec![], vec![]));
        let request = request.to_string();
        move |kind: &str, piece: &str| {
            let mut h = heard.lock().unwrap_or_else(|e| e.into_inner());
            if kind == "tool" {
                h.2.push(piece.to_string());
                return;
            }
            if kind == "call" && h.2.last().is_some_and(|t| !self.format.types(t)) {
                return;
            }
            if kind == "call" { h.1.push(piece.to_string()) } else { h.0.push(piece.to_string()) }
            let writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = writing.as_ref() {
                let text = to_type(&h.1.concat());
                if text.is_empty() { w(&request, &h.0.concat(), false) } else { w(&request, &text, true) }
            }
        }
    }

    fn plan(self: &Arc<Self>, req: &Plan, stop: &Stop) -> Result<Decision, Failed> {
        let said = Heard::of(req);
        let url = picture(&req.observation, self.s.width).map_err(Failed::Picture)?;
        let sent = url_size(&url).map_err(Failed::Picture)?;
        let (conversation, user, gen) = {
            let mut st = self.lock();
            if st.today.is_empty() {
                st.today = screen_date(&req.observation);
                st.size = sent;
            }
            let turns = std::mem::take(&mut st.turns);
            st.turns = st.summary.swap(turns).0;
            if starts_over(&st.turns, said.first, &st.summary) {
                st.turns.clear();
                st.summary.restart();
            }
            let taken = st.steps.of(said.first);
            if taken >= self.s.max_calls {
                return Ok(Decision { kind: "say".into(), text: steps_line(taken), ..Decision::default() });
            }
            let user = self.user(&st, &url, &said, &req.history, &req.unfinished);
            self.format.collapse(&self.s, &mut st.turns);
            let mut conversation = self.conversation(&st, None);
            conversation.extend(user.iter().cloned());
            (conversation, user, st.summary.gen)
        };
        let mut between: Vec<Value> = Vec::new();
        // The conversation goes into the request as it is, and is taken back out of it for a closer look's request:
        // copied for each request, a long one made a step's work, and its memory, twice what it needed.
        let (asked_with, key) = (conversation.len(), self.format.conversation_key());
        let mut kept = Some(conversation);
        // Each request hears its own reply from the start.
        let mut ask = |between: &[Value]| -> Result<Reply, Error> {
            let mut asked = {
                let st = self.lock();
                let mut all = kept.take().expect("the conversation, taken back after each request");
                all.truncate(asked_with);
                all.extend(between.iter().cloned());
                self.format.request(&self.context(&st), all)
            };
            let grew = self.telling(&req.request);
            let r = self.client.send(&asked, Some(stop), Some(&grew));
            kept = match asked.get_mut(key).map(Value::take) {
                Some(Value::Array(all)) => Some(all),
                _ => None,
            };
            r
        };
        let mut r = match ask(&between) {
            Ok(r) => r,
            Err(e) => return self.stopped(e),
        };
        for _ in 0..ZOOMS {
            if !self.format.looks(&r, stop) || !self.format.calls(&r.content).iter().any(|c| c.name == "zoom") {
                break;
            }
            self.record(&mut self.lock(), &req.request, &r, false);
            between.extend(self.format.said(&r.content));
            between.extend(self.format.closer(&r.content, &req.observation, sent, self.s.width)?);
            r = match ask(&between) {
                Ok(r) => r,
                Err(e) => return self.stopped(e),
            };
        }
        self.record(&mut self.lock(), &req.request, &r, false);
        if r.stop == "refusal" {
            return Ok(Decision { kind: "say".into(), text: refused_line(), ..Decision::default() });
        }
        if CUT_SHORT.contains(&r.stop.as_str()) {
            return Err(Failed::Runtime(format!("{}'s reply ran out of tokens", self.format.who())));
        }
        let s = &req.observation.screen;
        let d = self.format.decide(&r.content, s.width.f() / sent.0 as f64, s.height.f() / sent.1 as f64, s.width.f(),
                                   s.height.f())?;
        if !only_waits(req, &d) && !stop.is_set() {
            let turn = Exchange { user, reply: r.content.clone(), seen: req.history.len(), heard: said, tokens: r.prompt_tokens(),
                                  gen, between, collapsed: false };
            self.lock().pending.insert(req.request.clone(), turn);
        }
        Ok(d)
    }

    /// A request no reply came of: the session stops when it is the spending cap, or the account or the plan turned
    /// down (a line for the user says why); else the failure.
    fn stopped(&self, e: Error) -> Result<Decision, Failed> {
        match stop_line(&e) {
            Some(line) => {
                self.lock().capped = true;
                Ok(Decision { kind: "say".into(), text: line, ..Decision::default() })
            }
            None => Err(Failed::Client(e)),
        }
    }

    /// The summary of a request as it was sent (Compaction runs this in its thread).
    fn compact(self: &Arc<Self>, sent: Vec<Value>) -> Result<Vec<Value>, Failed> {
        let asked = {
            let st = self.lock();
            self.format.request(&self.context(&st), sent)
        };
        let (r, head) = self.client.compact(&asked).map_err(Failed::Client)?;
        self.record(&mut self.lock(), "compaction", &r, false);
        Ok(head)
    }
}

impl<F: Format> Planner for HostedPlanner<F> {
    fn plan(&self, req: &Plan) -> Result<Decision, Failed> {
        let stop = Stop::new();
        {
            let mut st = self.shared.lock();
            if st.cancelled.take(&req.request) {      // given up already: the paid request is not made
                return Err(Failed::Client(Error::Api(api::Error::Dropped(format!("{}: given up", req.request)))));
            }
            st.stops.insert(req.request.clone(), stop.clone());
        }
        let d = self.shared.plan(req, &stop);
        self.shared.lock().stops.remove(&req.request);
        d
    }

    fn address(&self) -> String {
        self.shared.client.url().to_string()
    }

    fn connect(&self) {
        self.shared.client.connect();
    }

    /// The core acted on this reply: it joins the conversation, and replies asked for alongside it are void. A
    /// conversation long enough has its older steps summarized, in the background.
    fn accept(&self, request: &str) {
        let me = &self.shared;
        let mut st = me.lock();
        let Some(turn) = st.pending.remove(request) else {
            st.pending.clear();
            return;
        };
        st.pending.clear();
        let first = turn.heard.first;
        st.turns.push(turn);
        st.steps.add(first);
        let State { summary, turns, .. } = &mut *st;
        let cut = summary.due(turns);
        if cut > 0 {
            let sent = me.conversation(&st, Some(cut));
            let shared = me.clone();
            st.summary.start(cut, move || shared.compact(sent));
        }
    }

    /// The core no longer wants this reply: it stays out of the conversation. One still coming is told so, and one not
    /// yet asked for is not asked for.
    fn cancel(&self, request: &str) {
        let stop = {
            let mut st = self.shared.lock();
            st.pending.remove(request);
            let stop = st.stops.get(request).cloned();
            if stop.is_none() {
                st.cancelled.add(request);
            }
            stop
        };
        if let Some(s) = stop {
            s.set();
        }
    }

    fn check_yes(&self, c: &CheckYes) -> Result<bool, Failed> {
        let me = &self.shared;
        let r = me.question(&yes_question(c), "").map_err(Failed::Client)?;
        me.record(&mut me.lock(), &c.request, &r, true);
        Ok(yes_answer(&reply_text(&Value::Array(r.content.clone())), &r.stop))
    }

    fn check_done(&self, c: &CheckDone) -> Result<(bool, String), Failed> {
        let me = &self.shared;
        let url = picture(&c.observation, me.s.width).map_err(Failed::Picture)?;
        let r = me.question(&done_question(c, false), &url).map_err(Failed::Client)?;
        me.record(&mut me.lock(), &c.request, &r, true);
        Ok(check_answer(&reply_text(&Value::Array(r.content))))
    }

    /// The ledger's file is read with the lock let go: another process may hold the ledger while it counts a call.
    fn spend(&self) -> Json {
        let me = &self.shared;
        let Some(ledger) = me.client.ledger() else { return Json::new() };
        let (calls, capped) = {
            let st = me.lock();
            (st.calls.clone(), st.capped)
        };
        spend_of(me.client.model(), &calls, ledger, capped)
    }

    fn calls(&self) -> Vec<Call> {
        self.shared.lock().calls.clone()
    }

    fn capped(&self) -> bool {
        self.shared.lock().capped
    }

    fn set_writing(&self, writing: Option<Writing>) {
        *self.shared.writing.lock().unwrap_or_else(|e| e.into_inner()) = writing;
    }
}

#[cfg(test)]
#[path = "../../../tests/rust/planner/hosted.rs"]
pub(crate) mod tests;
