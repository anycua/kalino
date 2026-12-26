//! The user's language, and what everything is called in it. The code is written in English; every word in another
//! language is in the core's languages file (crates/languages.json, built in from where it lies, never copied),
//! under that language: the lines Kalino shows (each keyed by its English, put into words by the agent crate's
//! lang, which reads the same file), what a computer set to that language calls things (an app, a folder), the
//! words people say for a concept (stop, resume), the patterns that find words, punctuation.
//!
//! The language is picked once per process: the one its command line names (kalino --lang zh, which is kept for the
//! next ones), else KALINO_LANG, else "lang" in the settings file, else English, whatever the system is set to. What
//! users say is understood in every language, whatever the one shown.

use crate::{places, py};
use fancy_regex::Regex;
use kalino_agent_core::lang as agent;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

pub use agent::SOURCE;

/// The command line's option: the program takes it, and this reads it before the program can.
pub const OPTION: &str = "--lang";

/// The languages file as it is written.
pub const TEXT: &str = include_str!("../../languages.json");

/// Where the language picked is kept for the next processes.
pub fn settings() -> PathBuf {
    places::config().join("settings.json")
}

/// The file, each language's sections in the file's order.
fn file() -> &'static Map<String, Value> {
    static FILE: OnceLock<Map<String, Value>> = OnceLock::new();
    FILE.get_or_init(|| serde_json::from_str(TEXT).unwrap_or_default())
}

/// The languages Kalino speaks: English, then the file's others in its order.
pub fn languages() -> Vec<&'static str> {
    std::iter::once(SOURCE).chain(file().keys().map(String::as_str).filter(|c| *c != SOURCE)).collect()
}

/// The language a setting names: "zh" of "zh_CN.UTF-8", "zh-Hant" or "zh".
pub fn code_of(setting: &str) -> String {
    setting.to_lowercase().split(['_', '.', '-', '@']).next().unwrap_or("").to_string()
}

/// The language this command line names, if it does (the words after the program's name).
pub fn named(args: &[String]) -> String {
    for (i, word) in args.iter().enumerate() {
        if word == OPTION {
            return args.get(i + 1).cloned().unwrap_or_default();
        }
        if let Some(code) = word.strip_prefix(OPTION).and_then(|rest| rest.strip_prefix('=')) {
            return code.to_string();
        }
    }
    String::new()
}

/// The language the settings file keeps; none when it has none, or was written by hand, and wrongly.
fn kept() -> String {
    match places::read_private(&settings()) {
        Ok(Value::Object(m)) => match m.get("lang") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        },
        _ => String::new(),
    }
}

static CURRENT: RwLock<Option<&'static str>> = RwLock::new(None);

/// What use_language picked, standing for KALINO_LANG in this process from then on. Python's use() sets the variable
/// itself; set while other threads may read the environment, a variable is undefined behaviour on POSIX (Rust's
/// std::env::set_var), so the pick is kept here, read where the variable is.
static PICKED: RwLock<Option<String>> = RwLock::new(None);

/// SKYVOX_LANG (falling back to legacy KALINO_LANG) as this process has it: what use_language picked, else the environment's.
fn env_lang() -> String {
    std::env::var("SKYVOX_LANG")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("KALINO_LANG").ok().filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

fn skyvox_lang() -> String {
    let picked = PICKED.read().unwrap_or_else(|e| e.into_inner()).clone();
    picked.unwrap_or_else(env_lang)
}

/// The user's language, picked once.
pub fn current() -> &'static str {
    if let Some(code) = *CURRENT.read().unwrap_or_else(|e| e.into_inner()) {
        return code;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = agent::pick(&[&named(&args), &skyvox_lang(), &kept()]);
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(code);
    code
}

/// Show lines in this language from now on (a run whose cases were recorded in it): as SKYVOX_LANG would, before
/// what the settings file keeps, after what the command line names.
pub fn use_language(code: &str) {
    *PICKED.write().unwrap_or_else(|e| e.into_inner()) = Some(code.to_string());
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Show lines in this language from now on, in this process and the ones after it (the settings file, which holds
/// no more than this today, is made anew when it cannot be read). What SKYVOX_LANG says, when that is another one:
/// it goes before what is kept, in the processes after this.
pub fn remember(code: &str) -> std::io::Result<String> {
    let over = env_lang();     // the environment's: the next processes have it
    let mut had = match places::read_private(&settings()) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    had.insert("lang".into(), Value::String(code.into()));
    places::write_private(&settings(), &Value::Object(had))?;
    use_language(code);
    Ok(if !over.is_empty() && code_of(&over) != code { over } else { String::new() })
}

/// What an agent is started with to speak as the core does: the user's language, and where the languages file is
/// (written out from TEXT by whoever starts an agent that reads it from a file).
pub fn agent_env(texts: &Path) -> Vec<(&'static str, String)> {
    let lang = current().to_string();
    let texts = texts.display().to_string();
    vec![
        ("SKYVOX_LANG", lang.clone()),
        ("KALINO_LANG", lang),
        ("SKYVOX_TEXTS", texts.clone()),
        ("KALINO_TEXTS", texts),
    ]
}

/// A line in the user's language, its {names} filled in as Python's str.format fills them (in one pass, and only when
/// there are values).
pub fn tr(line: &str, values: &[(&str, &str)]) -> String {
    let out = agent::tr_in(current(), line, &[]);
    if values.is_empty() {
        out
    } else {
        py::format(&out, values)
    }
}

/// The key's entry in each language that has one, in the file's order.
fn entry(section: &str, key: &str) -> Vec<(&'static str, &'static Value)> {
    file().iter().filter_map(|(code, by)| Some((code.as_str(), by.get(section)?.get(key)?))).collect()
}

/// The strings of a list, or none.
fn strings(v: Option<&'static Value>) -> impl Iterator<Item = &'static str> {
    v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// Each string once, in the order first met.
fn once<'a>(all: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in all {
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    }
    out
}

/// A key's values in every language, English first; a key no language has is a mistake in the code.
fn every(section: &str, key: &str) -> Vec<String> {
    let found = entry(section, key);
    assert!(!found.is_empty(), "no {section} entry {key:?} in languages.json");
    once(languages().into_iter().flat_map(|code| {
        strings(found.iter().find(|(c, _)| *c == code).map(|(_, v)| *v))
    }))
}

/// What `english` names is called in a language, the user's unless given (""): the first name the file has for it
/// there (as a computer set to that language shows it), else the English.
pub fn called(english: &str, code: &str) -> String {
    let code = if code.is_empty() { current() } else { code };
    let found = entry("names", english);
    strings(found.iter().find(|(c, _)| *c == code).map(|(_, v)| *v)).next().unwrap_or(english).to_string()
}

/// What it is called in the languages other than English.
pub fn translations(english: &str) -> Vec<String> {
    once(entry("names", english).into_iter().flat_map(|(_, v)| strings(Some(v))))
}

/// Everything it is called: the English, then the other languages' names.
pub fn names(english: &str) -> Vec<String> {
    std::iter::once(english.to_string()).chain(translations(english)).collect()
}

/// The words for a concept in every language.
pub fn words(concept: &str) -> Vec<String> {
    every("words", concept)
}

/// The punctuation marks of these kinds in every language, as one string.
pub fn marks(kinds: &[&str]) -> String {
    let all: Vec<String> = kinds.iter().flat_map(|k| every("marks", k)).collect();
    once(all.iter().map(String::as_str)).concat()
}

/// The numbers' names in every language, each with its value.
pub fn numbers() -> Vec<(String, i64)> {
    let mut out: Vec<(String, i64)> = Vec::new();
    for by in file().values() {
        for (value, ns) in by.get("numbers").and_then(Value::as_object).into_iter().flatten() {
            let value: i64 = value.trim().parse().unwrap_or_default();
            for n in strings(Some(ns)) {
                match out.iter_mut().find(|(o, _)| o == n) {
                    Some(o) => o.1 = value,
                    None => out.push((n.to_string(), value)),
                }
            }
        }
    }
    out
}

/// A concept's patterns in every language as one, each {name} in them filled in: a match is any language's, its
/// groups each language's in turn. The patterns are written for Python's re; fancy_regex reads the same syntax,
/// look-behind and look-ahead too.
pub fn pattern(concept: &str, fill: &[(&str, &str)]) -> Regex {
    let filled = |p: &str| fill.iter().fold(p.to_string(), |p, (k, v)| p.replace(&format!("{{{k}}}"), v));
    let all: Vec<String> = every("patterns", concept).iter().map(|p| format!("(?:{})", filled(p))).collect();
    Regex::new(&all.join("|")).unwrap_or_else(|e| panic!("the {concept:?} patterns: {e}"))
}

/// The script each language that names one is written in.
fn scripts() -> &'static Vec<(&'static str, Regex)> {
    static SCRIPTS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    SCRIPTS.get_or_init(|| {
        file().iter().filter_map(|(code, by)| Some((code.as_str(), Regex::new(by.get("script")?.as_str()?).ok()?)))
            .collect()
    })
}

/// The text is written in the user's language (a model's own line that can be shown as it is): in its script, or,
/// for a language written in Latin letters, in no other language's script.
pub fn in_language(text: &str) -> bool {
    written_in(current(), text)
}

/// The text is written in that language.
fn written_in(code: &str, text: &str) -> bool {
    let found = |r: &Regex| r.is_match(text).unwrap_or(false);
    match scripts().iter().find(|(c, _)| *c == code) {
        Some((_, own)) => found(own),
        None => !scripts().iter().any(|(_, r)| found(r)),
    }
}

/// The locales of the languages the file has, as a menu names an app in each (Name[zh_CN]).
pub fn locales() -> Vec<&'static str> {
    agent::locales()
}
