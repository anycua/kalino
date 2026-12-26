//! Pure-logic reply bubble HUD state: line wrapping/truncation (up to 3 lines), adaptive hold duration
//! (4.0..=8.0s), smooth fade-out over the final 0.35s, and chat-line filtering.

use crate::wire::Json;
use serde_json::Value;

pub const MAX_LINES: usize = 3;
pub const DEFAULT_LINE_UNITS: usize = 36;
pub const MIN_HOLD: f64 = 4.0;
pub const MAX_HOLD: f64 = 8.0;
pub const FADE_DURATION: f64 = 0.35;
/// Switch to the 33ms fade timer slightly before fade begins so a 250ms idle timer does not miss the start.
pub const FAST_TIMER_LEAD: f64 = 0.30;

/// Extracts bubble text from a `{"chat": line}` payload when it should pop a reply HUD.
/// Accepts `kind == "reply"`, with a gentle fallback for legacy assistant lines that have no `kind` and no `key`.
pub fn reply_text(line: &Json) -> Option<String> {
    let text = line
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if let Some(kind) = line.get("kind").and_then(Value::as_str) {
        return (kind == "reply").then(|| text.to_string());
    }
    let who = line.get("who").and_then(Value::as_str).unwrap_or("");
    let has_key = line
        .get("key")
        .and_then(Value::as_str)
        .map_or(false, |k| !k.is_empty());
    if who == "assistant" && !has_key {
        Some(text.to_string())
    } else {
        None
    }
}

/// Approximate display width units for wrapping/truncation (CJK/full-width/emoji = 2, narrow/ASCII = 1).
pub fn char_units(ch: char) -> usize {
    let c = ch as u32;
    if matches!(
        c,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

pub fn text_units(text: &str) -> usize {
    text.chars().filter(|&c| c != '\n' && c != '\r').map(char_units).sum()
}

/// Adaptive hold duration clamped to `4.0..=8.0` seconds (the last `0.35s` fades out).
pub fn hold_duration(text: &str) -> f64 {
    let units = text_units(text);
    (3.4 + units as f64 * 0.045).clamp(MIN_HOLD, MAX_HOLD)
}

/// Wraps `text` into at most `max_lines` lines of at most `max_units` display units each,
/// appending `"…"` when content is truncated.
pub fn format_lines(text: &str, max_units: usize, max_lines: usize) -> Vec<String> {
    if max_lines == 0 || max_units == 0 {
        return Vec::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut wrapped: Vec<String> = Vec::new();

    for raw_para in normalized.split('\n') {
        let para = raw_para.trim();
        if para.is_empty() {
            continue;
        }
        wrap_paragraph(para, max_units, &mut wrapped);
    }

    if wrapped.len() <= max_lines {
        return wrapped;
    }

    wrapped.truncate(max_lines);
    if let Some(last) = wrapped.last_mut() {
        *last = append_ellipsis(last, max_units);
    }
    wrapped
}

fn wrap_paragraph(para: &str, max_units: usize, out: &mut Vec<String>) {
    let mut current = String::new();
    let mut current_units = 0usize;
    let chars: Vec<char> = para.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            if !current.is_empty() && !current.ends_with(' ') {
                if current_units + 1 <= max_units {
                    current.push(' ');
                    current_units += 1;
                } else {
                    out.push(current.trim_end().to_string());
                    current.clear();
                    current_units = 0;
                }
            }
            i += 1;
            continue;
        }

        // Collect a contiguous ASCII non-whitespace word so English words wrap cleanly at spaces.
        if ch.is_ascii() {
            let start = i;
            let mut word_units = 0usize;
            while i < chars.len() && chars[i].is_ascii() && !chars[i].is_whitespace() {
                word_units += char_units(chars[i]);
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if current_units + word_units <= max_units {
                current.push_str(&word);
                current_units += word_units;
            } else if !current.is_empty() && word_units <= max_units {
                out.push(current.trim_end().to_string());
                current = word;
                current_units = word_units;
            } else {
                // Word itself exceeds a full line: break by characters.
                for wc in word.chars() {
                    let u = char_units(wc);
                    if !current.is_empty() && current_units + u > max_units {
                        out.push(current.trim_end().to_string());
                        current.clear();
                        current_units = 0;
                    }
                    current.push(wc);
                    current_units += u;
                }
            }
            continue;
        }

        // Non-ASCII (CJK, punctuation, etc.): wrap character by character.
        let u = char_units(ch);
        if !current.is_empty() && current_units + u > max_units {
            out.push(current.trim_end().to_string());
            current.clear();
            current_units = 0;
        }
        current.push(ch);
        current_units += u;
        i += 1;
    }

    let tail = current.trim_end();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
}

fn append_ellipsis(line: &str, max_units: usize) -> String {
    let trimmed = line.trim_end();
    let ellipsis = '…';
    let ellipsis_units = 1usize; // U+2026 fits cleanly within 1-2 units; reserve 1 unit budget
    let budget = max_units.saturating_sub(ellipsis_units);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in trimmed.chars() {
        let u = char_units(ch);
        if used + u > budget {
            break;
        }
        out.push(ch);
        used += u;
    }
    let clean = out.trim_end();
    let mut result = clean.to_string();
    if !result.ends_with(ellipsis) {
        result.push(ellipsis);
    }
    result
}

#[derive(Clone, Debug, PartialEq)]
pub struct BubbleFrame {
    pub text: String,
    pub alpha: f64,
    pub fading: bool,
}

#[derive(Clone, Debug, Default)]
pub struct BubbleState {
    text: String,
    shown_at: f64,
    until: f64,
    active: bool,
}

impl BubbleState {
    pub fn show(&mut self, text: &str, now: f64) {
        self.show_with_limits(text, now, DEFAULT_LINE_UNITS, MAX_LINES);
    }

    pub fn show_with_limits(&mut self, text: &str, now: f64, max_units: usize, max_lines: usize) {
        let lines = format_lines(text, max_units, max_lines);
        if lines.is_empty() {
            self.clear();
            return;
        }
        let formatted = lines.join("\n");
        let hold = hold_duration(&formatted);
        self.text = formatted;
        self.shown_at = now;
        self.until = now + hold;
        self.active = true;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.active = false;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn until(&self) -> Option<f64> {
        self.active.then_some(self.until)
    }

    /// Samples current bubble frame at monotonic timestamp `now`. Clears automatically once expired.
    pub fn sample(&mut self, now: f64) -> Option<BubbleFrame> {
        if !self.active {
            return None;
        }
        let remaining = self.until - now;
        if remaining <= 0.0 {
            self.clear();
            return None;
        }
        if remaining < FADE_DURATION {
            let alpha = (remaining / FADE_DURATION).clamp(0.0, 1.0);
            Some(BubbleFrame {
                text: self.text.clone(),
                alpha,
                fading: true,
            })
        } else {
            Some(BubbleFrame {
                text: self.text.clone(),
                alpha: 1.0,
                fading: false,
            })
        }
    }

    /// True while fading or about to begin fading, signaling the overlay to run at 33ms cadence.
    pub fn needs_fast_timer(&self, now: f64) -> bool {
        if !self.active {
            return false;
        }
        let remaining = self.until - now;
        remaining > 0.0 && remaining <= FADE_DURATION + FAST_TIMER_LEAD
    }
}
