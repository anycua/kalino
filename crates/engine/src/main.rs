//! kalino-core: the state machine on its own, driven over JSON lines, for the evaluation tools that stay in Python
//! (the replay and the benchmarks) to run the Rust core in place of Python's. One process runs session after
//! session: a driver starts it once and keeps it.
//!
//! A line that names a session starts a new one, in place of any before it: {"session": "s1", "config": {CoreConfig's
//! fields}, "lang": "zh", "fast_path": true, "by_id": true}, answered {"ok": true} (or {"error": why}). Each line after
//! it is an event as the protocol writes it, and each gets one line back: {"effects": [...], "typed": [[effect,
//! [utterance, ...]], ...], "state": {"status": ..., ...}}: the effects as the protocol writes them, which utterances of
//! an effect's transcript were typed (the wire keeps a typed line as its text alone), and the core's state a driver
//! reads. With a fast path, the core may first ask {"fast_path": words}, to be answered with {"app": "Finder"} or
//! {"app": null}. With by_id, an effect hands back an observation the driver gave the core as {"obs_id": ...} alone:
//! the core keeps them as they were given, and they are most of what would cross.

use kalino_base::json;
use kalino_base::protocol::{Effect, Event, Words};
use kalino_engine::machine::{Core, CoreConfig, FastPath};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::rc::Rc;

/// One line on standard output, flushed: the driver waits for it.
fn say(v: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{}", json::dumps(v, json::WIRE));
    let _ = out.flush();
}

/// Which utterances of each effect's transcript were typed.
fn typed(effects: &[Effect]) -> Value {
    let marked = |words: &[Words]| -> Vec<usize> { words.iter().enumerate().filter(|(_, w)| w.typed).map(|(i, _)| i).collect() };
    let all: Vec<Value> = effects.iter().enumerate().filter_map(|(i, e)| {
        let which = match e {
            Effect::Plan(p) => marked(&p.transcript),
            Effect::Probe(p) => marked(&p.transcript),
            Effect::CheckDone(c) => marked(&c.transcript),
            _ => return None,
        };
        (!which.is_empty()).then(|| json!([i, which]))
    }).collect();
    Value::from(all)
}

type Lines = Rc<RefCell<io::Lines<io::StdinLock<'static>>>>;

/// The next line on standard input, read as JSON; None at its end.
fn next(lines: &Lines) -> Option<Value> {
    loop {
        let line = lines.borrow_mut().next()?.ok()?;
        match serde_json::from_str(&line) {
            Ok(v) => return Some(v),
            Err(e) => say(&json!({"error": format!("not JSON: {e}")})),
        }
    }
}

/// The core a session line names, in its language, with a fast path that asks the driver.
fn session(line: &Value, lines: &Lines) -> Result<Core, String> {
    if let Some(code) = line["lang"].as_str() {
        kalino_base::lang::use_language(code);
    }
    let config: CoreConfig = serde_json::from_value(line["config"].clone()).map_err(|e| format!("the config: {e}"))?;
    let fast_path: Option<FastPath> = line["fast_path"].as_bool().unwrap_or(false).then(|| {
        let lines = lines.clone();
        Box::new(move |words: &str| {
            say(&json!({"fast_path": words}));
            next(&lines).and_then(|answer| answer["app"].as_str().map(str::to_string))
        }) as FastPath
    });
    Ok(Core::new(line["session"].as_str().unwrap_or("s1"), config, fast_path))
}

/// The observations an event gives the core.
fn given(event: &Event) -> Option<&str> {
    match event {
        Event::Observed(o) => o.observation.as_ref().map(|o| o.obs_id.as_str()),
        Event::Executed(e) => e.look.as_ref().map(|o| o.obs_id.as_str()),
        _ => None,
    }
}

/// An effect as the protocol writes it, an observation the driver gave the core written as its obs_id alone.
fn written(effect: &Effect, known: &HashSet<String>) -> Value {
    let mut v = effect.to_wire();
    if let Some(obs) = v.get_mut("observation") {
        if let Some(id) = obs.get("obs_id").and_then(Value::as_str).filter(|id| known.contains(*id)) {
            *obs = json!({"obs_id": id});
        }
    }
    v
}

fn main() {
    let lines: Lines = Rc::new(RefCell::new(io::stdin().lock().lines()));
    let mut core: Option<Core> = None;
    let mut known: HashSet<String> = HashSet::new();    // with by_id, the obs_ids the driver gave the core
    let mut by_id = false;
    while let Some(line) = next(&lines) {
        if line.get("type").is_none() {
            known.clear();
            by_id = line["by_id"].as_bool().unwrap_or(false);
            match session(&line, &lines) {
                Ok(c) => {
                    core = Some(c);
                    say(&json!({"ok": true}));
                }
                Err(why) => {
                    core = None;
                    say(&json!({"error": why}));
                }
            }
            continue;
        }
        let Some(core) = core.as_mut() else {
            say(&json!({"error": "an event before any session"}));
            continue;
        };
        let event = match Event::from_wire(&line) {
            Ok(e) => e,
            Err(why) => {
                say(&json!({"error": why}));
                continue;
            }
        };
        if let Some(id) = given(&event).filter(|_| by_id) {
            known.insert(id.to_string());
        }
        let effects = core.handle(&event);
        let state = json!({"status": core.status, "version": core.version, "paused": core.paused,
                           "cancelled": core.cancelled, "halted": core.halted, "speaking": core.speaking});
        say(&json!({"effects": effects.iter().map(|e| written(e, &known)).collect::<Vec<_>>(), "typed": typed(&effects),
                    "state": state}));
    }
}
