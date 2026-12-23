//! A byte-level BPE tokenizer built as the core builds Qwen's (kalino/voice/recognizer.py): the vocabulary and merges
//! of the model's tokenizer folder, a split pattern before the byte-level step, and text read back without the bytes
//! of a character that the ids so far cut in two.
//!
//! It does what the tokenizers crate's BPE model, Split and ByteLevel pre-tokenizers and ByteLevel decoder do with
//! these settings, written out for the one split pattern the recognizer has (SPLIT): that crate brought a regex engine
//! of about a megabyte for it. The tests hold the two to each other, piece for piece and id for id.

use crate::classes::{has, LETTERS, NUMBERS, SPACES};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::io::BufRead;
use std::path::Path;

/// The split pattern the pieces are cut by (models.json's "split" for the recognizer, Qwen's pre-tokenizer).
pub const SPLIT: &str = concat!(r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}",
                                r"| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+");

const CUT: char = '\u{fffd}';

pub struct Bpe {
    vocab: HashMap<String, u32>,
    tokens: HashMap<u32, String>,
    merges: HashMap<(u32, u32), (u32, u32)>,     // a pair of ids: the merge's rank (its line) and the id it makes
    chars: [char; 256],                          // the character a byte is written as
    bytes: HashMap<char, u8>,                    // and back
}

#[derive(Clone, Copy)]
struct Symbol {
    id: u32,
    prev: isize,
    next: isize,
    len: usize,                                  // 0: merged into the one before
}

fn letter(c: char) -> bool {
    has(LETTERS, c)
}

fn number(c: char) -> bool {
    has(NUMBERS, c)
}

fn space(c: char) -> bool {
    has(SPACES, c)
}

fn newline(c: char) -> bool {
    c == '\r' || c == '\n'
}

/// c as (?i) matches the ASCII letter l: either case, and for s the long s.
fn folds(c: char, l: char) -> bool {
    c.eq_ignore_ascii_case(&l) || (l == 's' && c == '\u{17f}')
}

/// Where SPLIT's match at cs[i] ends: the first of its alternatives that matches there, as long as it goes. Every
/// character starts one (a letter the second, a number the third, a space the last, anything else the fourth).
fn matched(cs: &[char], i: usize) -> usize {
    let at = |k: usize, f: &dyn Fn(char) -> bool| cs.get(k).is_some_and(|&c| f(c));
    let run = |mut k: usize, f: &dyn Fn(char) -> bool| {
        while at(k, f) {
            k += 1;
        }
        k
    };
    let c = cs[i];
    // (?i:'s|'t|'re|'ve|'m|'ll|'d)
    if c == '\'' {
        let is = |k: usize, l: char| at(k, &|c| folds(c, l));
        if is(i + 1, 's') || is(i + 1, 't') || is(i + 1, 'm') || is(i + 1, 'd') {
            return i + 2;
        }
        if ((is(i + 1, 'r') || is(i + 1, 'v')) && is(i + 2, 'e')) || (is(i + 1, 'l') && is(i + 2, 'l')) {
            return i + 3;
        }
    }
    // [^\r\n\p{L}\p{N}]?\p{L}+
    if !newline(c) && !letter(c) && !number(c) && at(i + 1, &letter) {
        return run(i + 1, &letter);
    }
    if letter(c) {
        return run(i, &letter);
    }
    // \p{N}
    if number(c) {
        return i + 1;
    }
    // ' '?[^\s\p{L}\p{N}]+[\r\n]*
    let mark = |c: char| !space(c) && !letter(c) && !number(c);
    let from = if c == ' ' && at(i + 1, &mark) { i + 1 } else { i };
    if mark(cs[from]) {
        return run(run(from, &mark), &newline);
    }
    // c is a space: \s*[\r\n]+ to the last line break of the spaces, else \s+(?!\S), else \s+
    let end = run(i, &space);
    if let Some(k) = (i..end).rev().find(|&k| newline(cs[k])) {
        return k + 1;
    }
    if end < cs.len() && end - i >= 2 { end - 1 } else { end }
}

/// The pieces SPLIT cuts the text into.
pub fn pieces(text: &str) -> Vec<&str> {
    let cs: Vec<char> = text.chars().collect();
    let mut starts: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    starts.push(text.len());
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let end = matched(&cs, i);
        out.push(&text[starts[i]..starts[end]]);
        i = end;
    }
    out
}

/// The bytes 0-255 as the byte-level step writes them: a printable one as itself, the others as 256 and on in order.
fn byte_chars() -> [char; 256] {
    let mut chars = ['\0'; 256];
    let mut n = 0;
    for b in 0..=255u8 {
        chars[b as usize] = if matches!(b, b'!'..=b'~' | 0xa1..=0xac | 0xae..=0xff) {
            b as char
        } else {
            n += 1;
            char::from_u32(255 + n).unwrap()
        };
    }
    chars
}

impl Bpe {
    pub fn open(vocab: &Path, merges: &Path, split: &str) -> Result<Bpe, String> {
        if split != SPLIT {
            return Err(format!("the tokenizer cuts by {SPLIT:?}, not {split:?}"));
        }
        let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
        let Value::Object(listed) = serde_json::from_str(&read(vocab)?).map_err(|e| e.to_string())? else {
            return Err(format!("{}: not a vocabulary", vocab.display()));
        };
        let mut ids = HashMap::new();
        for (token, id) in listed {
            if let Value::Number(id) = id {
                ids.insert(token, id.as_u64().ok_or(format!("{}: not a vocabulary", vocab.display()))? as u32);
            }
        }
        let file = std::fs::File::open(merges).map_err(|e| format!("{}: {e}", merges.display()))?;
        let mut pairs = HashMap::new();
        let lines = std::io::BufReader::new(file).lines().map(|l| l.map_err(|e| e.to_string()));
        for (rank, line) in lines.filter(|l| !l.as_ref().is_ok_and(|l| l.starts_with("#version"))).enumerate() {
            let line = line?;
            let parts: Vec<&str> = line.split(' ').collect();
            let at = merges.display();
            let [a, b] = parts[..] else { return Err(format!("{at}: merge {} is not a pair", rank + 1)) };
            let id = |t: &str| ids.get(t).copied().ok_or(format!("{at}: {t:?} is not in the vocabulary"));
            pairs.insert((id(a)?, id(b)?), (rank as u32, id(&format!("{a}{b}"))?));
        }
        let chars = byte_chars();
        Ok(Bpe {
            tokens: ids.iter().map(|(t, &id)| (id, t.clone())).collect(),
            vocab: ids,
            merges: pairs,
            bytes: chars.iter().enumerate().map(|(b, &c)| (c, b as u8)).collect(),
            chars,
        })
    }

    /// A piece's ids: its bytes, each written as its character and looked up, merged pair by pair, the pair of lowest
    /// rank first and of two the one to the left.
    fn word(&self, piece: &str) -> Vec<u32> {
        let mut symbols: Vec<Symbol> = Vec::new();
        for b in piece.bytes() {
            let c = self.chars[b as usize];
            if let Some(&id) = self.vocab.get(c.encode_utf8(&mut [0; 4]) as &str) {
                let n = symbols.len() as isize;
                if let Some(last) = symbols.last_mut() {
                    last.next = n;
                }
                symbols.push(Symbol { id, prev: n - 1, next: -1, len: c.len_utf8() });
            }
        }
        let mut queue: BinaryHeap<Reverse<(u32, usize, u32)>> = symbols.windows(2).enumerate()
            .filter_map(|(k, w)| self.merges.get(&(w[0].id, w[1].id)).map(|&(rank, id)| Reverse((rank, k, id))))
            .collect();
        while let Some(Reverse((_, pos, id))) = queue.pop() {
            if symbols[pos].len == 0 || symbols[pos].next == -1 {
                continue;
            }
            let next = symbols[pos].next as usize;
            let right = symbols[next];
            if self.merges.get(&(symbols[pos].id, right.id)).is_none_or(|&(_, made)| made != id) {
                continue;                        // an entry of a pair since merged otherwise
            }
            symbols[pos] = Symbol { id, len: symbols[pos].len + right.len, next: right.next, ..symbols[pos] };
            symbols[next].len = 0;
            if right.next > -1 && (right.next as usize) < symbols.len() {
                symbols[right.next as usize].prev = pos as isize;
            }
            let current = symbols[pos];
            if current.prev >= 0 {
                let prev = current.prev as usize;
                if let Some(&(rank, made)) = self.merges.get(&(symbols[prev].id, current.id)) {
                    queue.push(Reverse((rank, prev, made)));
                }
            }
            if current.next >= 0 && (current.next as usize) < symbols.len() {
                if let Some(&(rank, made)) = self.merges.get(&(current.id, symbols[current.next as usize].id)) {
                    queue.push(Reverse((rank, pos, made)));
                }
            }
        }
        symbols.iter().filter(|s| s.len != 0).map(|s| s.id).collect()
    }

    pub fn ids(&self, text: &str) -> Vec<u32> {
        pieces(text).into_iter().flat_map(|p| self.word(p)).collect()
    }

    /// The text of the ids as written: an id outside the vocabulary reads as nothing, a token not of byte characters
    /// as its own text, bytes that make no character as U+FFFD.
    fn decoded(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for token in ids.iter().filter_map(|id| self.tokens.get(id)) {
            match token.chars().map(|c| self.bytes.get(&c).copied()).collect::<Option<Vec<u8>>>() {
                Some(b) => bytes.extend(b),
                None => bytes.extend_from_slice(token.as_bytes()),
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The text of the ids, without a character cut off at the end.
    pub fn text(&self, ids: &[u32]) -> String {
        self.decoded(ids).trim_end_matches(CUT).trim().to_string()
    }

    /// The length of the longest prefix of ids, n tokens at most, that does not end inside a character.
    pub fn whole(&self, ids: &[u32], n: usize) -> usize {
        let mut n = n.min(ids.len());
        while n > 0 && self.decoded(&ids[..n]).ends_with(CUT) {
            n -= 1;
        }
        n
    }
}
