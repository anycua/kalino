//! The words a context names to the recognizer: a context
//! of the form HOTWORDS + "Preview, Downloads", the label and the marks between the words taken from the core's
//! crates/languages.json; where a transcript recites that list back; and two measures of a transcript, its
//! syllables and its letters.

use crate::classes::{has, SPACES};
use serde_json::Value;
use std::sync::OnceLock;
use unicode_categories::UnicodeCategories;

pub const ECHO: usize = 4;          // this many hotwords in a row, in the context's order, are the context recited
pub const HOT_LIMIT: usize = 32;    // a context names at most this many words
const CONTEXT_LANGUAGE: &str = "zh"; // the context the recognizer was measured with is written in it
const LANGUAGES: &str = include_str!("../../languages.json");

struct Marks {
    label: String,      // HOTWORDS: what a context that names words starts with
    commas: String,
    colons: String,
}

fn marks() -> &'static Marks {
    static MARKS: OnceLock<Marks> = OnceLock::new();
    MARKS.get_or_init(|| {
        let all: Value = serde_json::from_str(LANGUAGES).expect("languages.json");
        let by = all.as_object().expect("languages.json");
        let codes: Vec<&String> = by.keys().filter(|c| *c == "en").chain(by.keys().filter(|c| *c != "en")).collect();
        let marks = |kinds: &[&str]| {
            let mut out = String::new();
            for kind in kinds {
                for code in &codes {
                    for m in by[*code]["marks"][*kind].as_array().into_iter().flatten() {
                        let m = m.as_str().unwrap_or("");
                        if !out.contains(m) {
                            out.push_str(m);
                        }
                    }
                }
            }
            out
        };
        let label = by[CONTEXT_LANGUAGE]["names"]["Hotwords: "][0].as_str().unwrap_or("Hotwords: ").to_string();
        Marks { label, commas: marks(&["comma", "list comma"]), colons: marks(&["colon"]) }
    })
}

/// How many bytes of the text's start are spaces (\s, as the tokenizer's) or the marks.
fn spaced(text: &str, marks: &str) -> usize {
    text.len() - text.trim_start_matches(|c| has(SPACES, c) || marks.contains(c)).len()
}

/// The context that names these words to the recognizer, the first HOT_LIMIT of them; empty for none.
pub fn context<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for w in words.into_iter().flat_map(|s| s.split(|c| marks().commas.contains(c)))
        .map(str::trim).filter(|w| !w.is_empty()) {
        if !kept.iter().any(|s| s.eq_ignore_ascii_case(w)) {
            kept.push(w);
            if kept.len() == HOT_LIMIT { break; }
        }
    }
    if kept.is_empty() { String::new() } else { format!("{}{}", marks().label, kept.join(", ")) }
}

/// The words a context of `context`'s form names; none for any other context.
pub fn hotwords(context: &str) -> Vec<String> {
    let Some(rest) = context.strip_prefix(marks().label.as_str()) else { return Vec::new() };
    rest.split(|c| marks().commas.contains(c)).map(str::trim).filter(|w| !w.is_empty())
        .take(HOT_LIMIT).map(String::from).collect()
}

/// Where the text recites its context, as (start, end) byte spans to cut: runs of ECHO or more of the hotwords back
/// to back in the context's order. A run's first word stays; a run behind the HOTWORDS label goes whole, label and
/// all. The words are found left to right, at each place the longest that is there (the first of those as long).
pub fn recited(text: &str, words: &[String]) -> Vec<(usize, usize)> {
    if words.len() < ECHO {
        return Vec::new();
    }
    let m = marks();
    let mut longest: Vec<&String> = words.iter().filter(|w| !w.is_empty()).collect();
    longest.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    let index = |w: &str| words.iter().rposition(|x| x == w).unwrap();
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        match longest.iter().find(|w| text[at..].starts_with(w.as_str())) {
            Some(w) => {
                found.push((at, at + w.len(), index(w)));
                at += w.len();
            }
            None => at += c.len_utf8(),
        }
    }
    let separated = |a: usize, b: usize| spaced(&text[a..b], &m.commas) == b - a;
    let label = m.label.trim_end_matches(|c| m.colons.contains(c));
    let mut spans = Vec::new();
    let mut i = 0;
    while i < found.len() {
        let mut j = i;
        while j + 1 < found.len() && found[j + 1].2 == found[j].2 + 1 && separated(found[j].1, found[j + 1].0) {
            j += 1;
        }
        if j - i + 1 >= ECHO {
            let head = text[..found[i].0].rfind(label);
            let between = |h: usize| &text[h + label.len()..found[i].0];
            let whole = head.filter(|&h| spaced(between(h), &m.colons) == between(h).len());
            let end = found[j].1 + spaced(&text[found[j].1..], &m.commas);
            spans.push((whole.unwrap_or(found[i].1), end));
        }
        i = j + 1;
    }
    spans
}

/// The text without its recitations of the context.
pub fn unrecited(text: &str, words: &[String]) -> String {
    let mut text = text.to_string();
    for (a, b) in recited(&text, words).into_iter().rev() {
        text.replace_range(a..b, "");
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c == ' ' && out.ends_with(' ')) {   // a run of spaces as one
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// About how many syllables the text is said in: one for each Han character or digit, one for each vowel group of
/// a word in Latin letters (a short all-capital word is said letter by letter).
pub fn sounds(text: &str) -> usize {
    let mut total = 0;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let word = &rest[..rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_alphabetic()).len()];
        if word.is_empty() {
            total += usize::from(c.is_ascii_digit() || ('\u{3400}'..='\u{9fff}').contains(&c));
            rest = &rest[c.len_utf8()..];
            continue;
        }
        total += if word.bytes().all(|b| b.is_ascii_uppercase()) && word.len() <= 5 {
            word.len()
        } else {
            let vowel = |k: usize| b"aeiouy".contains(&word.as_bytes()[k].to_ascii_lowercase());
            (0..word.len()).filter(|&k| vowel(k) && (k == 0 || !vowel(k - 1))).count().max(1)
        };
        rest = &rest[word.len()..];
    }
    total
}

/// The letters and digits of the text, lower-cased: what two transcripts that differ in spacing and punctuation
/// alone have in common.
pub fn letters(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| c.is_letter() || c.is_number()).collect()
}

/// Speech only. Never drop short commands, numbers, or a filler followed by a request.
pub fn filler(text: &str) -> bool {
    let s = letters(text);
    let mut rest = s.as_str();
    while !rest.is_empty() {
        let Some(next) = ["嗯","啊","呃","哦","噢","唔","额","那个","呐","uhm","uh","umm","um","hmm","hm","erm"]
            .iter().find_map(|w| rest.strip_prefix(w)) else { return false };
        rest = next;
    }
    true
}

/// Keep punctuation in paths, numbers and Latin names intact.
pub fn polished(text: &str, words: &[String]) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_alphanumeric() {
            let mut token = c.to_string();
            while chars.peek().is_some_and(char::is_ascii_alphanumeric) {
                token.push(chars.next().unwrap());
            }
            let named = words.iter().find(|w| w.len() >= 3 && w.eq_ignore_ascii_case(&token)
                && w.bytes().any(|b| b.is_ascii_uppercase()));
            out.push_str(named.map_or(&token, |w| w));
        } else if out.ends_with(|x| ('\u{3400}'..='\u{9fff}').contains(&x)) {
            out.push(match c { ',' => '，', '?' => '？', '!' => '！', '.' if chars.peek().is_none() => '。', _ => c });
        } else { out.push(c); }
    }
    out
}
