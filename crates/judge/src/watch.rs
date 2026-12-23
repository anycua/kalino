//! A watcher beside the planner: after each action a System One model (a OneJev model on this machine, see the models
//! crate's systemone) reads what the user asked for, the steps taken so far and the screen before and after the
//! latest of them, and gives one probability for each question in questions(). It only watches; what it says goes in
//! the run's trace, beside what the planner did. The port of Python's kalino/judge/watch.py.

use kalino_base::lexicon::caption;
use kalino_base::protocol::Record;
use kalino_models::api;
use kalino_models::systemone::SystemOne;
use serde_json::{json, Map, Value};
use std::time::Instant;

/// The latest steps the watcher reads, oldest first.
pub const STEPS_SHOWN: usize = 8;

/// The questions, each the probability that its instructions hold.
pub fn questions() -> Value {
    json!({
        "round": {"type": "noul", "instructions": "The assistant keeps repeating the same steps without getting anywhere."},
        "on": {"type": "noul", "instructions": "The assistant's latest step brought it closer to what the user asked for."},
        "done": {"type": "noul", "instructions": "What the user asked for is finished on the screen now."},
    })
}

/// What the watcher said: each question's probability, and how long the asking took.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub answers: Vec<(String, f64)>,
    pub seconds: f64,
}

/// A step as the watcher reads it: the step in a few words, and what became of it when it did not go through.
pub fn step_line(r: &Record) -> String {
    let a = &r.action;
    let words = caption(&a.kind, &a.target, &a.args, "");
    if r.status == "done" {
        return words;
    }
    let reason = if r.reason.is_empty() { String::new() } else { format!(": {}", r.reason) };
    format!("{words} ({}{reason})", r.status)
}

/// What the watcher is asked about the screen `now` (a data URL) after the steps in `history`, `before` being the
/// screen the latest step was planned from ("" when there is none): the state, and the pictures it shows.
pub fn asked(request: &str, history: &[Record], now: &str, before: &str) -> (Value, Vec<Value>) {
    let shown = &history[history.len().saturating_sub(STEPS_SHOWN)..];
    let steps: Vec<String> = shown.iter().enumerate().map(|(i, r)| format!("{}. {}", i + 1, step_line(r))).collect();
    let or_none = |s: String| if s.is_empty() { "(none yet)".to_string() } else { s };
    let mut state = Map::new();
    state.insert("user request".into(), Value::from(or_none(request.to_string())));
    state.insert("steps so far, oldest first".into(), Value::from(or_none(steps.join("\n"))));
    let mut media = Vec::new();
    if !before.is_empty() {
        state.insert("screen before the latest step".into(), Value::from("<image:1>"));
        media.push(json!({"type": "image", "data": before}));
    }
    state.insert("screen now".into(), Value::from(format!("<image:{}>", media.len() + 1)));
    media.push(json!({"type": "image", "data": now}));
    (Value::Object(state), media)
}

/// A probability as Python's float() reads it: a number, or a string of one.
fn probability(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        other => other.as_f64(),
    }
}

/// The answers about the screen `now` after the steps in `history`; `before` is the screen the latest step was
/// planned from, when there is one ("").
pub fn look(client: &mut SystemOne, request: &str, history: &[Record], now: &str, before: &str) -> Result<Seen, api::Error> {
    let (state, media) = asked(request, history, now, before);
    let start = Instant::now();
    let reply = client.ask(&state, &questions(), &media)?;
    let answers = reply["answers"].as_object().map_or(Vec::new(), |all| {
        all.iter().filter_map(|(k, v)| Some((k.clone(), probability(&v["noul"])?))).collect()
    });
    Ok(Seen { answers, seconds: start.elapsed().as_secs_f64() })
}

/// The trace's line for what the watcher said after step `step`.
pub fn seen_line(step: usize, seen: &Seen) -> String {
    let order = questions();
    let said: Vec<String> = order.as_object().into_iter().flat_map(|q| q.keys())
        .filter_map(|k| seen.answers.iter().find(|(a, _)| a == k).map(|(_, p)| format!("{k} {p:.2}")))
        .collect();
    format!("watch after step {step}: {} ({:.2}s)", said.join(" "), seen.seconds)
}
