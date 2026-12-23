//! Compaction: a long conversation's older steps summarized in the background, the latest ones kept word for word.
//!
//! Every request carries the whole conversation, so each step costs more and takes longer than the one before. Once a
//! step's prompt reaches COMPACT_AT tokens, the request that asked for the step KEEP steps back goes to the model's own
//! summarizer, exactly as it was sent: the summary in front of it, if any, the steps before it, and its own user part.
//! The summarizer runs in a thread of its own while the work goes on. When the summary is back it takes the place of
//! all that before the next request, and every step since stays after it as it was. One at a time; one that gives no
//! summary is tried again KEEP steps later, and after FAILS in a row not again in the session (the conversation then
//! starts anew at the next request after FRESH_AT tokens, as it did before there were summaries).

use serde_json::Value;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Steps on one request before the planner asks whether to go on.
pub const MAX_STEPS: usize = 100;
/// Prompt tokens: a step's prompt this long starts a summary of the steps before the latest.
pub const COMPACT_AT: i64 = 40_000;
/// Steps kept word for word after the summary.
pub const KEEP: usize = 6;
/// Summaries in a row that gave none before the session stops asking for them.
pub const FAILS: u32 = 2;
/// With no summaries: a new request after a conversation this long starts a new conversation.
pub const FRESH_AT: i64 = 80_000;

/// A step of a conversation as compaction reads it: the prompt it was asked with, the summary in front of it then,
/// and the first utterance it was asked for.
pub trait Kept: Clone {
    /// Its prompt, in tokens.
    fn tokens(&self) -> i64;
    /// The summary in front of it when it was asked for (Compaction::gen).
    fn gen(&self) -> u64;
    /// The number of the first utterance it was asked with.
    fn first(&self) -> i64;
    /// The step with its user part gone: the summary holds it.
    fn without_user(&self) -> Self;
}

/// The summary under way.
struct Job {
    /// The step whose request was summarized: its reply and the steps after it stay.
    cut: usize,
    /// The new summary, as the API takes it back ([] for none); None until it is back.
    head: Mutex<Option<Vec<Value>>>,
    done: Condvar,
}

impl Job {
    fn finished(&self) -> Option<Vec<Value>> {
        self.head.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A planner's summary of its older steps: `head` goes first in every request, the steps after it. Its methods are
/// called under the planner's lock; the summarizer runs outside it.
#[derive(Default)]
pub struct Compaction {
    /// The summary in front of the steps ([] for none yet).
    pub head: Vec<Value>,
    /// Summaries put in so far; a step remembers the one it saw.
    pub gen: u64,
    /// Summaries in a row that gave none.
    pub failed: u32,
    /// Steps to go before trying again after one that gave none.
    pub wait: usize,
    job: Option<Arc<Job>>,
}

impl Compaction {
    pub fn off(&self) -> bool {
        self.failed >= FAILS
    }

    /// The step to cut at if a summary should start now, after the last step joined (0 for none): its prompt reached
    /// COMPACT_AT tokens, none is under way, more than KEEP steps are there, and the step KEEP back was asked for on
    /// the summary there is now.
    pub fn due<T: Kept>(&mut self, turns: &[T]) -> usize {
        if self.wait > 0 {
            self.wait -= 1;
            return 0;
        }
        if self.job.is_some() || self.off() || turns.last().map_or(true, |t| t.tokens() < COMPACT_AT) {
            return 0;
        }
        let cut = turns.len() as i64 - KEEP as i64;
        if cut >= 1 && turns[cut as usize].gen() == self.gen { cut as usize } else { 0 }
    }

    /// `summarize` (the request as it was sent, to the summarizer: the new head, or [] for none, or an error for
    /// none) in a thread of its own.
    pub fn start(&mut self, cut: usize, summarize: impl FnOnce() -> Result<Vec<Value>, crate::brief::Failed> + Send + 'static) {
        let job = Arc::new(Job { cut, head: Mutex::new(None), done: Condvar::new() });
        self.job = Some(job.clone());
        let started = std::thread::Builder::new().name("compaction".into()).spawn(move || {
            // No network, a refusal, the spending cap, a panic in the summarizer: no summary this time (and the job
            // ends either way, or the session would wait for this one for good and ask for no other).
            let head = std::panic::catch_unwind(std::panic::AssertUnwindSafe(summarize)).ok().and_then(Result::ok)
                .unwrap_or_default();
            *job.head.lock().unwrap_or_else(|e| e.into_inner()) = Some(head);
            job.done.notify_all();
        });
        if started.is_err() {
            self.job = None;
        }
    }

    /// The steps with a finished summary in front of them, and how many steps it took out of the front (0 when none is
    /// finished): the steps up to the cut go, the cut's own user part goes (the summary has it), its reply and every
    /// step after it stay.
    pub fn swap<T: Kept>(&mut self, turns: Vec<T>) -> (Vec<T>, usize) {
        let Some(head) = self.job.as_ref().and_then(|j| j.finished()) else { return (turns, 0) };
        let cut = self.job.take().map_or(0, |j| j.cut);
        if head.is_empty() {
            self.failed += 1;
            self.wait = KEEP;
            return (turns, 0);
        }
        self.head = head;
        self.gen += 1;
        self.failed = 0;
        let mut kept = vec![turns[cut].without_user()];
        kept.extend(turns.into_iter().skip(cut + 1));
        (kept, cut)
    }

    /// The conversation starts anew (starts_over): no summary of the old one goes in front of it, and one still being
    /// written is never put in.
    pub fn restart(&mut self) {
        self.head.clear();
        self.job = None;
    }

    /// What waits for the summary under way, at most a number of seconds, once let go of the planner's lock (the
    /// summarizer takes it to record its call); None when none is under way.
    pub fn wait_handle(&self) -> Option<Box<dyn Fn(f64) + Send>> {
        let job = self.job.clone()?;
        Some(Box::new(move |seconds: f64| {
            let head = job.head.lock().unwrap_or_else(|e| e.into_inner());
            let _ = job.done.wait_timeout_while(head, Duration::from_secs_f64(seconds), |h| h.is_none());
        }))
    }

    /// Until the summary under way is back, at most `seconds` (tests).
    pub fn wait_for(&self, seconds: f64) {
        if let Some(job) = &self.job {
            let head = job.head.lock().unwrap_or_else(|e| e.into_inner());
            let _ = job.done.wait_timeout_while(head, Duration::from_secs_f64(seconds), |h| h.is_none());
        }
    }
}

/// With no summaries to be had (off): whether the conversation starts anew for this request, a new one (its first
/// utterance is not the last step's) after a conversation of FRESH_AT tokens.
pub fn starts_over<T: Kept>(turns: &[T], first: i64, c: &Compaction) -> bool {
    c.off() && turns.last().is_some_and(|t| t.first() != first && t.tokens() >= FRESH_AT)
}

/// The steps one request (its first utterance) has taken, however much of the conversation a summary took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Steps {
    pub first: i64,
    pub n: usize,
}

impl Default for Steps {
    fn default() -> Steps {
        Steps { first: -1, n: 0 }
    }
}

impl Steps {
    pub fn add(&mut self, first: i64) {
        self.n = if first == self.first { self.n + 1 } else { 1 };
        self.first = first;
    }

    pub fn of(&self, first: i64) -> usize {
        if first == self.first { self.n } else { 0 }
    }
}
