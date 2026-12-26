//! Pure-Rust dual-mode (streaming & offline) Zipformer2 Transducer ASR engine with contextual
//! hotword boosting (modified beam search + potential-based Aho-Corasick hotword trie).
//!
//! Zero extra dependencies: runs directly on `onnx::Net` (`ort`) and `fbank::OnlineFbank` (`rustfft`),
//! supporting both:
//! - chunked streaming Zipformer2 (incremental chunk-by-chunk decoding during speech and snapshot-based
//!   tail flushing on lull/final so subsequent speech continues seamlessly without corrupting states);
//! - non-streaming offline Zipformer2 (full bidirectional utterance context encoded once on final).

use crate::asr::Failed;
use crate::fbank::{FbankBank, OnlineFbank, NUM_MEL_BINS};
use crate::gateway::Take;
use crate::onnx::{floats, i32s, i64s, ElemType, ExecutionBackend, InputSpec, Inputs, Net};
use crate::words::{hotwords, polished};
use ort::session::RunOptions;
use ort::value::TensorRef;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const BEAM_SIZE: usize = 4;
const TOP_K_EXPAND: usize = 8;
/// Default per-token contextual boosting score in modified beam search.
pub const DEFAULT_HOTWORD_SCORE: f32 = 1.6;
/// Cap total hotword boost per phrase so long multi-subword English words do not distort acoustic boundaries.
const HOTWORD_MAX_BONUS_FACTOR: f32 = 2.5;
/// Extra zero-frame margin past the last real audio frame during final/lull flush.
/// A single chunk `[0..T]` already provides `T - decode_chunk_len` frames of right context past
/// `decode_chunk_len`, so a small margin avoids running redundant all-zero tail chunks.
const FLUSH_MARGIN_FRAMES: usize = 0;
/// Minimum feature length for non-streaming Zipformer2 so `(T - 7) / 2 >= 8` and all Conv2d /
/// downsampling layers (factors 1, 2, 4, 8) succeed even on ultra-short audio clips.
const OFFLINE_MIN_FRAMES: usize = 23;
/// Trailing zero-frame margin appended before downsampling alignment on offline Zipformer2 so
/// final syllables near a tight VAD cut receive clean right context.
const OFFLINE_TAIL_PAD_FRAMES: usize = 16;

/// Compute the padded feature length `T >= OFFLINE_MIN_FRAMES` for non-streaming Zipformer2 such
/// that `(T - 7) / 2` is divisible by 8 (matching the official X-ASR `test_onnx.py` alignment rule).
#[inline]
pub fn align_offline_frames(frames: usize) -> usize {
    if frames <= OFFLINE_MIN_FRAMES {
        return OFFLINE_MIN_FRAMES;
    }
    let after_embed = (frames - 7) / 2;
    let rem = after_embed % 8;
    if rem == 0 {
        frames
    } else {
        (after_embed + (8 - rem)) * 2 + 7
    }
}

/// Operating mode of a loaded Zipformer2 Transducer model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipformerMode {
    /// Chunked streaming Zipformer2 with recurrent encoder cache states.
    Streaming,
    /// Full-utterance non-streaming (bidirectional) Zipformer2.
    Offline,
}

/// Discovered ONNX + vocabulary files of a Zipformer2 transducer model directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipformerFiles {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
    pub tokens: PathBuf,
}

impl ZipformerFiles {
    pub fn discover(dir: &Path) -> Result<Self, String> {
        let mut onnx_names: Vec<String> = fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".onnx"))
            .collect();
        onnx_names.sort();

        let find_exact = |names: &[&str]| {
            names
                .iter()
                .map(|name| dir.join(name))
                .find(|p| p.is_file())
        };
        let find_onnx = |exact: &[&str], prefix: &str, prefer_int8: bool| -> Result<PathBuf, String> {
            if let Some(path) = find_exact(exact) {
                return Ok(path);
            }
            let int8 = onnx_names
                .iter()
                .find(|n| n.starts_with(prefix) && n.ends_with(".int8.onnx"));
            let fp = onnx_names
                .iter()
                .find(|n| n.starts_with(prefix) && n.ends_with(".onnx") && !n.ends_with(".int8.onnx"));
            let picked = if prefer_int8 { int8.or(fp) } else { fp.or(int8) };
            picked
                .map(|n| dir.join(n))
                .ok_or_else(|| format!("{}: missing {}", dir.display(), exact.join(" or ")))
        };

        let tokens = find_exact(&["tokens.txt"])
            .ok_or_else(|| format!("{}: missing tokens.txt", dir.display()))?;

        Ok(Self {
            encoder: find_onnx(&["encoder.int8.onnx", "encoder.onnx"], "encoder", true)?,
            decoder: find_onnx(&["decoder.onnx", "decoder.int8.onnx"], "decoder", false)?,
            joiner: find_onnx(&["joiner.int8.onnx", "joiner.onnx"], "joiner", true)?,
            tokens,
        })
    }

    pub fn is_zipformer_dir(dir: &Path) -> bool {
        Self::discover(dir).is_ok()
    }
}

#[derive(Clone)]
enum StateTensor {
    F32 { shape: Vec<usize>, data: Vec<f32> },
    I64 { shape: Vec<usize>, data: Vec<i64> },
    I32 { shape: Vec<usize>, data: Vec<i32> },
}

impl StateTensor {
    fn zeros_for(spec: &InputSpec) -> Result<Self, String> {
        let shape: Vec<usize> = spec.shape.iter().map(|&d| if d <= 0 { 1 } else { d as usize }).collect();
        let elems: usize = shape.iter().try_fold(1usize, |acc, &d| acc.checked_mul(d))
            .ok_or_else(|| format!("state tensor {} shape overflow: {:?}", spec.name, shape))?;
        match spec.elem {
            ElemType::F32 => Ok(Self::F32 { shape, data: vec![0.0; elems] }),
            ElemType::I64 => Ok(Self::I64 { shape, data: vec![0; elems] }),
            ElemType::I32 => Ok(Self::I32 { shape, data: vec![0; elems] }),
            ElemType::Other => Err(format!("unsupported encoder state dtype for {}", spec.name)),
        }
    }
}

/// Potential-based Aho-Corasick prefix trie for contextual hotword boosting (k2/sherpa-onnx style).
///
/// Partial matches accumulate potential (`depth * step_score`); mismatches fall back via failure links
/// and immediately deduct any unearned potential, preventing false boosts on normal speech.
#[derive(Clone, Debug)]
pub struct HotwordTrie {
    nodes: Vec<TrieNode>,
}

#[derive(Clone, Debug)]
struct TrieNode {
    children: Vec<(usize, usize)>,
    fail: usize,
    node_score: f32,
    output_score: f32,
    is_end: bool,
}

impl TrieNode {
    fn new() -> Self {
        Self {
            children: Vec::new(),
            fail: 0,
            node_score: 0.0,
            output_score: 0.0,
            is_end: false,
        }
    }

    #[inline]
    fn child(&self, token: usize) -> Option<usize> {
        self.children.iter().find_map(|&(t, next)| (t == token).then_some(next))
    }
}

impl HotwordTrie {
    /// Build a hotword trie from tokenized hotword sequences with per-token score `hotword_score`.
    /// Returns `None` if no valid non-empty sequences remain.
    pub fn build(sequences: &[Vec<usize>], blank_id: usize, hotword_score: f32) -> Option<Self> {
        let mut nodes = vec![TrieNode::new()];
        let mut inserted = 0usize;

        for seq in sequences {
            if seq.is_empty() || seq.contains(&blank_id) {
                continue;
            }
            // Keep single-token hotwords conservative and cap total boost on long subword chains
            // so partial subword prefixes cannot overpower accurate acoustic emissions.
            let max_word_bonus = hotword_score * HOTWORD_MAX_BONUS_FACTOR;
            let step = if seq.len() == 1 {
                hotword_score * 0.5
            } else {
                hotword_score.min(max_word_bonus / seq.len() as f32)
            };
            let mut cur = 0usize;
            for (depth, &tok) in seq.iter().enumerate() {
                let next = match nodes[cur].child(tok) {
                    Some(n) => n,
                    None => {
                        let id = nodes.len();
                        nodes.push(TrieNode::new());
                        nodes[cur].children.push((tok, id));
                        id
                    }
                };
                let potential = (depth + 1) as f32 * step;
                if potential > nodes[next].node_score {
                    nodes[next].node_score = potential;
                }
                cur = next;
            }
            nodes[cur].is_end = true;
            let total = seq.len() as f32 * step;
            if total > nodes[cur].output_score {
                nodes[cur].output_score = total;
            }
            inserted += 1;
        }

        if inserted == 0 {
            return None;
        }

        // Build Aho-Corasick failure links via BFS.
        let mut q = VecDeque::new();
        for &(_, child) in &nodes[0].children {
            q.push_back(child);
        }
        while let Some(u) = q.pop_front() {
            let edges = nodes[u].children.clone();
            for (tok, v) in edges {
                let mut f = nodes[u].fail;
                while f != 0 && nodes[f].child(tok).is_none() {
                    f = nodes[f].fail;
                }
                let fail_target = nodes[f].child(tok).unwrap_or(0);
                nodes[v].fail = if fail_target == v { 0 } else { fail_target };
                q.push_back(v);
            }
        }

        Some(Self { nodes })
    }

    /// Advance the trie by one emitted non-blank token; returns `(score_delta, next_state)`.
    #[inline]
    pub fn forward_one_step(&self, state: usize, token: usize) -> (f32, usize) {
        let mut cur = state;
        while cur != 0 && self.nodes[cur].child(token).is_none() {
            cur = self.nodes[cur].fail;
        }
        let next = self.nodes[cur].child(token).unwrap_or(0);
        let prev_potential = self.nodes[state].node_score;
        if self.nodes[next].is_end {
            let restart = self.nodes[next].fail;
            let restart = if self.nodes[restart].is_end { 0 } else { restart };
            let delta = self.nodes[next].output_score - prev_potential + self.nodes[restart].node_score;
            (delta, restart)
        } else {
            let delta = self.nodes[next].node_score - prev_potential;
            (delta, next)
        }
    }

    /// Penalty to subtract any unfinished prefix potential when finalizing a hypothesis.
    #[inline]
    pub fn finalize_penalty(&self, state: usize) -> f32 {
        self.nodes[state].node_score
    }
}

/// Vocabulary table with SentencePiece reconstruction and hotword greedy tokenization.
#[derive(Clone, Debug)]
pub struct Vocab {
    pub id2token: Vec<String>,
    pub token2id: HashMap<String, usize>,
    pub blank_id: usize,
    max_token_bytes: usize,
}

impl Vocab {
    pub fn load(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&content)
    }

    pub fn parse(content: &str) -> Result<Self, String> {
        let mut pairs: Vec<(usize, String)> = Vec::new();
        let mut max_id = 0usize;
        for (line_no, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let tok = parts
                .next()
                .ok_or_else(|| format!("tokens.txt line {}: missing token", line_no + 1))?;
            let id_str = parts
                .next()
                .ok_or_else(|| format!("tokens.txt line {}: missing id", line_no + 1))?;
            let id: usize = id_str
                .parse()
                .map_err(|_| format!("tokens.txt line {}: invalid id {id_str:?}", line_no + 1))?;
            max_id = max_id.max(id);
            pairs.push((id, tok.to_string()));
        }
        if pairs.is_empty() {
            return Err("tokens.txt is empty".into());
        }
        let mut id2token = vec![String::new(); max_id + 1];
        let mut token2id = HashMap::with_capacity(pairs.len());
        let mut max_token_bytes = 0usize;
        let mut blank_id = 0usize;
        for (id, tok) in pairs {
            max_token_bytes = max_token_bytes.max(tok.len());
            if tok == "<blk>" {
                blank_id = id;
            }
            token2id.insert(tok.clone(), id);
            id2token[id] = tok;
        }
        Ok(Self {
            id2token,
            token2id,
            blank_id,
            max_token_bytes,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.id2token.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.id2token.is_empty()
    }

    /// Reconstruct natural UTF-8 text from emitted SentencePiece token IDs:
    /// - strips `<blk>` and `<...>` special symbols,
    /// - converts `▁` word-boundary prefixes cleanly (handling standalone `▁` tokens),
    /// - removes redundant spaces between CJK characters and before/after CJK punctuation,
    /// - preserves natural spacing between Latin words and at CJK/Latin boundaries.
    pub fn decode_tokens(&self, ids: &[i64]) -> String {
        let mut out = String::new();
        let mut pending_space = false;

        for &raw_id in ids {
            if raw_id < 0 {
                continue;
            }
            let id = raw_id as usize;
            if id == self.blank_id {
                continue;
            }
            let Some(raw) = self.id2token.get(id) else {
                continue;
            };
            if raw.is_empty() || (raw.starts_with('<') && raw.ends_with('>')) {
                continue;
            }
            let (has_sp, piece) = match raw.strip_prefix('▁') {
                Some(rest) => (true, rest),
                None => (false, raw.as_str()),
            };
            if piece.is_empty() {
                if has_sp {
                    pending_space = true;
                }
                continue;
            }

            let word_start = has_sp || pending_space;
            pending_space = false;

            if word_start && out.chars().next_back().zip(piece.chars().next())
                .is_some_and(|(prev, next)| should_insert_space(prev, next)) {
                out.push(' ');
            }
            out.push_str(piece);
        }

        out
    }

    /// Greedily longest-match tokenize a SentencePiece surface string (using `▁` word boundaries).
    fn greedy_tokenize(&self, surface: &str) -> Option<Vec<usize>> {
        let mut ids = Vec::new();
        let mut pos = 0usize;
        let bytes = surface.as_bytes();
        while pos < bytes.len() {
            let max_end = (pos + self.max_token_bytes).min(bytes.len());
            let mut end = max_end;
            while end > pos && !surface.is_char_boundary(end) {
                end -= 1;
            }
            let mut matched = None;
            while end > pos {
                let candidate = &surface[pos..end];
                if let Some(&id) = self.token2id.get(candidate) {
                    matched = Some((id, end));
                    break;
                }
                // Step back one UTF-8 char.
                end -= 1;
                while end > pos && !surface.is_char_boundary(end) {
                    end -= 1;
                }
            }
            if let Some((id, next_pos)) = matched {
                ids.push(id);
                pos = next_pos;
            } else {
                return None;
            }
        }
        if ids.is_empty() { None } else { Some(ids) }
    }

    /// Encode a hotword into one or more plausible SentencePiece token ID sequences
    /// (covering original case, lowercase, title case, split acronyms, and CJK-digit readings).
    pub fn encode_hotword(&self, word: &str) -> Vec<Vec<usize>> {
        let trimmed = word.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let mut surfaces: Vec<String> = Vec::new();
        let mut push_surface = |s: String| {
            if !s.is_empty() && !surfaces.contains(&s) {
                surfaces.push(s);
            }
        };

        push_surface(to_sp_surface(trimmed, false, false));

        let lower = trimmed.to_lowercase();
        if lower != trimmed {
            push_surface(to_sp_surface(&lower, false, false));
        }

        // Only add Title-Case fallback for all-lowercase words; avoid mangling camelCase like `PowerShell`.
        if trimmed == lower && trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
            let mut chars = lower.chars();
            if let Some(first) = chars.next() {
                let titled: String = first.to_uppercase().chain(chars).collect();
                push_surface(to_sp_surface(&titled, false, false));
            }
        }

        // Acronym / spaced uppercase variant (e.g. `PR` -> `▁P▁R`, `VS Code` -> `▁V▁S▁Code`).
        if has_consecutive_upper(trimmed) {
            push_surface(to_sp_surface(trimmed, true, false));
        }

        // Digit-to-Chinese variant when the vocabulary omits Arabic digits (e.g. `T3` -> `▁T▁三`).
        if trimmed.bytes().any(|b| b.is_ascii_digit()) {
            push_surface(to_sp_surface(trimmed, false, true));
            push_surface(to_sp_surface(&lower, false, true));
        }

        let mut out: Vec<Vec<usize>> = Vec::new();
        for s in surfaces {
            if let Some(seq) = self.greedy_tokenize(&s) {
                if !out.contains(&seq) {
                    out.push(seq);
                }
            }
        }
        out
    }

    /// Build a `HotwordTrie` for a list of hotwords.
    pub fn build_hotword_trie(&self, words: &[String], hotword_score: f32) -> Option<HotwordTrie> {
        let mut seqs: Vec<Vec<usize>> = Vec::new();
        for w in words {
            for seq in self.encode_hotword(w) {
                if !seqs.contains(&seq) {
                    seqs.push(seq);
                }
            }
        }
        HotwordTrie::build(&seqs, self.blank_id, hotword_score)
    }
}

#[inline]
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

#[inline]
fn is_cjk_punct(c: char) -> bool {
    matches!(c, '，' | '。' | '！' | '？' | '：' | '；' | '、' | '（' | '）' | '【' | '】' | '《' | '》' | '“' | '”' | '‘' | '’')
}

#[inline]
fn is_ascii_punct(c: char) -> bool {
    matches!(c, ',' | '.' | '!' | '?' | ':' | ';' | ')' | ']' | '}')
}

#[inline]
fn should_insert_space(prev: char, next: char) -> bool {
    if is_cjk_punct(next) || is_ascii_punct(next) {
        return false;
    }
    if is_cjk_punct(prev) {
        return false;
    }
    if is_cjk(prev) && is_cjk(next) {
        return false;
    }
    true
}

fn has_consecutive_upper(s: &str) -> bool {
    let mut prev = false;
    for b in s.bytes() {
        let cur = b.is_ascii_uppercase();
        if cur && prev {
            return true;
        }
        prev = cur;
    }
    false
}

fn digit_to_zh(c: char) -> Option<char> {
    match c {
        '0' => Some('零'),
        '1' => Some('一'),
        '2' => Some('二'),
        '3' => Some('三'),
        '4' => Some('四'),
        '5' => Some('五'),
        '6' => Some('六'),
        '7' => Some('七'),
        '8' => Some('八'),
        '9' => Some('九'),
        _ => None,
    }
}

fn to_sp_surface(s: &str, split_upper: bool, digits_to_zh: bool) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    let mut at_boundary = true;
    let mut prev_was_upper = false;
    let mut prev_was_cjk = false;

    for c in s.chars() {
        if c.is_whitespace() {
            at_boundary = true;
            prev_was_upper = false;
            prev_was_cjk = false;
            continue;
        }
        if digits_to_zh {
            if let Some(zh) = digit_to_zh(c) {
                out.push('▁');
                out.push(zh);
                at_boundary = false;
                prev_was_upper = false;
                prev_was_cjk = true;
                continue;
            }
        }
        if is_cjk(c) {
            out.push('▁');
            out.push(c);
            at_boundary = false;
            prev_was_upper = false;
            prev_was_cjk = true;
            continue;
        }
        let is_upper = c.is_ascii_uppercase();
        if at_boundary || prev_was_cjk || (split_upper && is_upper && prev_was_upper) {
            out.push('▁');
        }
        out.push(c);
        at_boundary = false;
        prev_was_upper = is_upper;
        prev_was_cjk = false;
    }
    out
}

/// Polish final transcript using the active hotwords:
/// - applies `words::polished` (case restoration for >= 3-char Latin names and CJK punctuation),
/// - restores spaced acronyms (e.g. `V S Code` -> `VS Code`, `P R` -> `PR`) and CJK-digit forms
///   (e.g. `T 三` / `T三` -> `T3`) strictly when those exact hotwords are active in the context.
pub fn polish_with_hotwords(text: &str, words: &[String]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = polished(text, words);
    for w in words {
        let w = w.trim();
        if w.is_empty() || !w.is_ascii() {
            continue;
        }
        // 1. Fold spaced single letters in acronyms or multi-word names (e.g. "V S Code" -> "VS Code").
        if has_consecutive_upper(w) {
            let spaced = expand_acronym_spaces(w);
            if spaced != w {
                out = replace_ascii_bounded(&out, &spaced, w);
            }
        }
        // 2. Restore alphanumeric hotwords whose digits were decoded as Chinese numerals (e.g. "T 三" / "T三" -> "T3").
        if w.bytes().any(|b| b.is_ascii_digit()) && w.bytes().any(|b| b.is_ascii_alphabetic()) {
            for spoken in digit_spoken_variants(w) {
                out = replace_word_bounded(&out, &spoken, w);
            }
        }
        // 3. Restore exact casing for short 2-char uppercase hotwords (e.g. "pr" -> "PR").
        if w.len() == 2 && w.bytes().all(|b| b.is_ascii_uppercase()) {
            out = replace_ascii_bounded(&out, &w.to_lowercase(), w);
        }
    }
    out
}

fn expand_acronym_spaces(w: &str) -> String {
    let mut out = String::with_capacity(w.len() * 2);
    let mut prev_upper = false;
    for c in w.chars() {
        let cur_upper = c.is_ascii_uppercase();
        if cur_upper && prev_upper {
            out.push(' ');
        }
        out.push(c);
        prev_upper = cur_upper;
    }
    out
}

fn digit_spoken_variants(w: &str) -> Vec<String> {
    let mut tight = String::new();
    let mut spaced = String::new();
    for c in w.chars() {
        if let Some(zh) = digit_to_zh(c) {
            if !spaced.is_empty() && !spaced.ends_with(' ') {
                spaced.push(' ');
            }
            spaced.push(zh);
            tight.push(zh);
        } else {
            tight.push(c);
            spaced.push(c);
        }
    }
    let mut out = Vec::new();
    if spaced != w {
        out.push(spaced);
    }
    if tight != w && !out.contains(&tight) {
        out.push(tight);
    }
    out
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn replace_ascii_bounded(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let lower_hay = haystack.to_lowercase();
    let lower_needle = needle.to_lowercase();
    if !lower_hay.contains(&lower_needle) {
        return haystack.to_string();
    }
    // Only safe when byte lengths match in ASCII; fallback on character offsets otherwise.
    if lower_hay.len() != haystack.len() {
        return haystack.to_string();
    }
    let mut result = String::with_capacity(haystack.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower_hay[cursor..].find(&lower_needle) {
        let start = cursor + rel;
        let end = start + lower_needle.len();
        let left_ok = haystack[..start].chars().last().is_none_or(|c| !is_ascii_word_char(c));
        let right_ok = haystack[end..].chars().next().is_none_or(|c| !is_ascii_word_char(c));
        if left_ok && right_ok {
            result.push_str(&haystack[cursor..start]);
            result.push_str(replacement);
            cursor = end;
        } else {
            let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
            result.push_str(&haystack[cursor..start + step]);
            cursor = start + step;
        }
    }
    result.push_str(&haystack[cursor..]);
    result
}

fn replace_word_bounded(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || !haystack.contains(needle) {
        return haystack.to_string();
    }
    let mut result = String::with_capacity(haystack.len());
    let mut cursor = 0usize;
    while let Some(rel) = haystack[cursor..].find(needle) {
        let start = cursor + rel;
        let end = start + needle.len();
        let left_ok = haystack[..start].chars().last().is_none_or(|c| !is_ascii_word_char(c));
        let right_ok = haystack[end..].chars().next().is_none_or(|c| !is_ascii_word_char(c));
        if left_ok && right_ok {
            result.push_str(&haystack[cursor..start]);
            result.push_str(replacement);
            cursor = end;
        } else {
            let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
            result.push_str(&haystack[cursor..start + step]);
            cursor = start + step;
        }
    }
    result.push_str(&haystack[cursor..]);
    result
}

enum EncoderKind {
    Streaming {
        input_names: Vec<String>,
        output_specs: Vec<InputSpec>,
        init_states: Vec<StateTensor>,
    },
    Offline {
        x_name: String,
        x_lens_name: String,
        x_lens_elem: ElemType,
        out_name: String,
        out_lens_spec: Option<InputSpec>,
    },
}

/// Loaded Zipformer2 Transducer model (streaming or offline), shared across utterances via `Arc<ZipformerAsr>`.
pub struct ZipformerAsr {
    encoder: Net,
    decoder: Net,
    joiner: Net,
    fbank_bank: Arc<FbankBank>,
    encoder_kind: EncoderKind,
    decoder_input_name: String,
    decoder_input_elem: ElemType,
    decoder_output_name: String,
    joiner_enc_name: String,
    joiner_dec_name: String,
    joiner_output_name: String,
    pub decode_chunk_len: usize,
    pub chunk_frames: usize, // ONNX metadata `T` (0 for offline models)
    pub context_size: usize,
    pub vocab_size: usize,
    pub vocab: Vocab,
    init_decoder_out: Vec<f32>,
    pub hotword_score: f32,
    pub metrics: bool,
}

impl ZipformerAsr {
    pub fn load_from_dir(dir: &Path, threads: usize, metrics: bool) -> Result<Self, String> {
        let files = ZipformerFiles::discover(dir)?;
        Self::open(&files, threads, metrics)
    }

    pub fn open(files: &ZipformerFiles, threads: usize, metrics: bool) -> Result<Self, String> {
        let threads = threads.max(1);
        let encoder = Net::open_with(&files.encoder, threads, ExecutionBackend::Cpu)?;
        // Decoder and joiner are tiny (< 12 MB total, single frame); 1-2 threads avoids spin overhead.
        let small_threads = threads.min(2);
        let decoder = Net::open_with(&files.decoder, small_threads, ExecutionBackend::Cpu)?;
        let joiner = Net::open_with(&files.joiner, small_threads, ExecutionBackend::Cpu)?;

        let req_meta = |net: &Net, label: &str, key: &str| -> Result<String, String> {
            net.meta(key)?
                .ok_or_else(|| format!("{label} ONNX metadata missing required key {key:?}"))
        };
        let opt_usize = |net: &Net, label: &str, key: &str| -> Result<Option<usize>, String> {
            match net.meta(key)? {
                Some(raw) => raw
                    .parse::<usize>()
                    .map(Some)
                    .map_err(|_| format!("{label} metadata {key:?}={raw:?} is not a positive integer")),
                None => Ok(None),
            }
        };

        let model_type = req_meta(&encoder, "encoder", "model_type")?;
        if model_type != "zipformer2" {
            return Err(format!("unsupported Zipformer model_type {model_type:?}, expected \"zipformer2\""));
        }

        let enc_inputs = encoder.input_types();
        let enc_outputs = encoder.output_types();
        let meta_chunk_len = opt_usize(&encoder, "encoder", "decode_chunk_len")?;
        let meta_t = opt_usize(&encoder, "encoder", "T")?;

        let (encoder_kind, decode_chunk_len, chunk_frames) = match (meta_chunk_len, meta_t) {
            (Some(decode_chunk_len), Some(chunk_frames)) => {
                if decode_chunk_len == 0 || chunk_frames < decode_chunk_len {
                    return Err(format!(
                        "invalid streaming Zipformer metadata: decode_chunk_len={decode_chunk_len}, T={chunk_frames}"
                    ));
                }
                if enc_inputs.len() < 2 || enc_outputs.len() != enc_inputs.len() {
                    return Err(format!(
                        "unexpected streaming Zipformer encoder IO count: {} inputs, {} outputs",
                        enc_inputs.len(),
                        enc_outputs.len()
                    ));
                }
                let mut init_states = Vec::with_capacity(enc_inputs.len() - 1);
                for spec in &enc_inputs[1..] {
                    init_states.push(StateTensor::zeros_for(spec)?);
                }
                let input_names = enc_inputs.into_iter().map(|s| s.name).collect();
                (
                    EncoderKind::Streaming {
                        input_names,
                        output_specs: enc_outputs,
                        init_states,
                    },
                    decode_chunk_len,
                    chunk_frames,
                )
            }
            (None, None) => {
                if enc_inputs.len() != 2 || enc_outputs.is_empty() {
                    return Err(format!(
                        "unexpected offline Zipformer encoder IO count: {} inputs, {} outputs \
                         (expected x + x_lens and encoder_out [+ encoder_out_lens])",
                        enc_inputs.len(),
                        enc_outputs.len()
                    ));
                }
                if enc_inputs[0].elem != ElemType::F32 {
                    return Err(format!(
                        "unsupported offline encoder feature dtype {:?} for {}",
                        enc_inputs[0].elem, enc_inputs[0].name
                    ));
                }
                if !matches!(enc_inputs[1].elem, ElemType::I32 | ElemType::I64) {
                    return Err(format!(
                        "unsupported offline encoder length dtype {:?} for {}",
                        enc_inputs[1].elem, enc_inputs[1].name
                    ));
                }
                if enc_outputs[0].elem != ElemType::F32 {
                    return Err(format!(
                        "unsupported offline encoder output dtype {:?} for {}",
                        enc_outputs[0].elem, enc_outputs[0].name
                    ));
                }
                let out_lens_spec = if enc_outputs.len() >= 2 {
                    let spec = enc_outputs[1].clone();
                    if !matches!(spec.elem, ElemType::I32 | ElemType::I64) {
                        return Err(format!(
                            "unsupported offline encoder_out_lens dtype {:?} for {}",
                            spec.elem, spec.name
                        ));
                    }
                    Some(spec)
                } else {
                    None
                };
                (
                    EncoderKind::Offline {
                        x_name: enc_inputs[0].name.clone(),
                        x_lens_name: enc_inputs[1].name.clone(),
                        x_lens_elem: enc_inputs[1].elem,
                        out_name: enc_outputs[0].name.clone(),
                        out_lens_spec,
                    },
                    0,
                    0,
                )
            }
            _ => {
                return Err(format!(
                    "inconsistent Zipformer encoder metadata: decode_chunk_len={meta_chunk_len:?}, T={meta_t:?}"
                ));
            }
        };

        let dec_inputs = decoder.input_types();
        let dec_outputs = decoder.output_types();
        if dec_inputs.is_empty() || dec_outputs.is_empty() {
            return Err("Zipformer decoder has no inputs or outputs".into());
        }
        if !matches!(dec_inputs[0].elem, ElemType::I64 | ElemType::I32) {
            return Err(format!("unsupported Zipformer decoder input dtype {:?}", dec_inputs[0].elem));
        }

        let vocab = Vocab::load(&files.tokens)?;
        let context_size = match opt_usize(&decoder, "decoder", "context_size")? {
            Some(v) => v,
            None => dec_inputs[0]
                .shape
                .get(1)
                .copied()
                .filter(|&d| d > 0)
                .map(|d| d as usize)
                .ok_or_else(|| "decoder missing context_size metadata and static y shape".to_string())?,
        };
        let vocab_size = opt_usize(&decoder, "decoder", "vocab_size")?.unwrap_or(vocab.len());
        if context_size == 0 || vocab_size == 0 {
            return Err(format!(
                "invalid Zipformer metadata: context_size={context_size}, vocab_size={vocab_size}"
            ));
        }
        if vocab.len() != vocab_size {
            return Err(format!("tokens.txt has {} tokens, but decoder metadata vocab_size={vocab_size}", vocab.len()));
        }

        let join_inputs = joiner.input_types();
        let join_outputs = joiner.output_types();
        if join_inputs.len() < 2 || join_outputs.is_empty() {
            return Err("Zipformer joiner expects at least 2 inputs and 1 output".into());
        }

        let env_metrics = std::env::var("SKYVOX_VOICE_METRICS").as_deref() == Ok("1")
            || std::env::var("KALINO_VOICE_METRICS").as_deref() == Ok("1");
        let mut model = Self {
            encoder,
            decoder,
            joiner,
            fbank_bank: Arc::new(FbankBank::new()),
            encoder_kind,
            decoder_input_name: dec_inputs[0].name.clone(),
            decoder_input_elem: dec_inputs[0].elem,
            decoder_output_name: dec_outputs[0].name.clone(),
            joiner_enc_name: join_inputs[0].name.clone(),
            joiner_dec_name: join_inputs[1].name.clone(),
            joiner_output_name: join_outputs[0].name.clone(),
            decode_chunk_len,
            chunk_frames,
            context_size,
            vocab_size,
            vocab,
            init_decoder_out: Vec::new(),
            hotword_score: DEFAULT_HOTWORD_SCORE,
            metrics: metrics || env_metrics,
        };
        let blank_ctx = vec![model.vocab.blank_id as i64; model.context_size];
        model.init_decoder_out = model.run_decoder(&blank_ctx, None)?;
        Ok(model)
    }

    /// Return whether this model uses chunked streaming or full-utterance offline encoding.
    #[inline]
    pub fn mode(&self) -> ZipformerMode {
        match self.encoder_kind {
            EncoderKind::Streaming { .. } => ZipformerMode::Streaming,
            EncoderKind::Offline { .. } => ZipformerMode::Offline,
        }
    }

    #[inline]
    pub fn is_streaming(&self) -> bool {
        self.mode() == ZipformerMode::Streaming
    }

    #[inline]
    pub fn is_offline(&self) -> bool {
        self.mode() == ZipformerMode::Offline
    }

    /// Run one silent pass to warm up ONNX Runtime thread pools and memory pages before the first utterance.
    pub fn warmup(&self) {
        let began = Instant::now();
        match &self.encoder_kind {
            EncoderKind::Streaming { init_states, .. } => {
                let zeros = vec![0.0f32; self.chunk_frames * NUM_MEL_BINS];
                let mut states = init_states.clone();
                if let Ok((enc_out, num_frames, enc_dim)) = self.run_encoder(&zeros, &mut states, None) {
                    if num_frames > 0 && enc_dim > 0 {
                        let _ = self.run_joiner(&enc_out[..enc_dim], &self.init_decoder_out, None, |_| ());
                    }
                }
                if self.metrics {
                    eprintln!("ASR(zipformer) warmup_ms={:.2}", began.elapsed().as_secs_f64() * 1000.0);
                }
            }
            EncoderKind::Offline { .. } => {
                let zeros = vec![0.0f32; OFFLINE_MIN_FRAMES * NUM_MEL_BINS];
                if let Ok((enc_out, num_frames, enc_dim)) =
                    self.run_offline_encoder(&zeros, OFFLINE_MIN_FRAMES, OFFLINE_MIN_FRAMES, None)
                {
                    if num_frames > 0 && enc_dim > 0 {
                        let _ = self.run_joiner(&enc_out[..enc_dim], &self.init_decoder_out, None, |_| ());
                    }
                }
                if self.metrics {
                    eprintln!(
                        "ASR(zipformer-offline) warmup_ms={:.2}",
                        began.elapsed().as_secs_f64() * 1000.0
                    );
                }
            }
        }
    }

    fn run_encoder(
        &self,
        chunk_feats: &[f32],
        states: &mut [StateTensor],
        stop: Option<&Arc<RunOptions>>,
    ) -> Result<(Vec<f32>, usize, usize), String> {
        let EncoderKind::Streaming {
            input_names,
            output_specs,
            ..
        } = &self.encoder_kind
        else {
            return Err("run_encoder called on an offline Zipformer2 model".into());
        };
        let e = |err: ort::Error| err.to_string();
        let mut inputs: Inputs = Vec::with_capacity(1 + states.len());
        let x = TensorRef::from_array_view(([1usize, self.chunk_frames, NUM_MEL_BINS], chunk_feats)).map_err(e)?;
        inputs.push((input_names[0].clone().into(), x.into()));
        for (name, st) in input_names[1..].iter().zip(states.iter()) {
            let val = match st {
                StateTensor::F32 { shape, data } => {
                    TensorRef::from_array_view((shape.as_slice(), data.as_slice())).map_err(e)?.into()
                }
                StateTensor::I64 { shape, data } => {
                    TensorRef::from_array_view((shape.as_slice(), data.as_slice())).map_err(e)?.into()
                }
                StateTensor::I32 { shape, data } => {
                    TensorRef::from_array_view((shape.as_slice(), data.as_slice())).map_err(e)?.into()
                }
            };
            inputs.push((name.clone().into(), val));
        }

        let (enc_out, num_frames, enc_dim, next_states) = self.encoder.run(inputs, stop, |out| {
            let (enc_shape, enc_data) = floats(out, &output_specs[0].name)?;
            if enc_shape.len() != 3 {
                return Err(format!("unexpected encoder_out shape: {:?}", enc_shape));
            }
            let num_frames = enc_shape[1];
            let enc_dim = enc_shape[2];
            let enc_vec = enc_data.to_vec();

            let mut updated = Vec::with_capacity(output_specs.len() - 1);
            for spec in &output_specs[1..] {
                let st = match spec.elem {
                    ElemType::F32 => {
                        let (shape, data) = floats(out, &spec.name)?;
                        StateTensor::F32 { shape, data: data.to_vec() }
                    }
                    ElemType::I64 => {
                        let (shape, data) = i64s(out, &spec.name)?;
                        StateTensor::I64 { shape, data: data.to_vec() }
                    }
                    ElemType::I32 => {
                        let (shape, data) = i32s(out, &spec.name)?;
                        StateTensor::I32 { shape, data: data.to_vec() }
                    }
                    ElemType::Other => return Err(format!("unsupported encoder output dtype for {}", spec.name)),
                };
                updated.push(st);
            }
            Ok((enc_vec, num_frames, enc_dim, updated))
        })?;

        for (slot, next) in states.iter_mut().zip(next_states) {
            *slot = next;
        }
        Ok((enc_out, num_frames, enc_dim))
    }

    fn run_offline_encoder(
        &self,
        feats: &[f32],
        num_frames: usize,
        x_len: usize,
        stop: Option<&Arc<RunOptions>>,
    ) -> Result<(Vec<f32>, usize, usize), String> {
        let EncoderKind::Offline {
            x_name,
            x_lens_name,
            x_lens_elem,
            out_name,
            out_lens_spec,
        } = &self.encoder_kind
        else {
            return Err("run_offline_encoder called on a streaming Zipformer2 model".into());
        };
        let e = |err: ort::Error| err.to_string();
        let x = TensorRef::from_array_view(([1usize, num_frames, NUM_MEL_BINS], feats)).map_err(e)?;
        let len_i32 = [x_len as i32];
        let len_i64 = [x_len as i64];
        let x_lens_val = match x_lens_elem {
            ElemType::I32 => TensorRef::from_array_view(([1usize], len_i32.as_slice())).map_err(e)?.into(),
            ElemType::I64 => TensorRef::from_array_view(([1usize], len_i64.as_slice())).map_err(e)?.into(),
            other => return Err(format!("unsupported offline encoder x_lens dtype {other:?}")),
        };
        let inputs: Inputs = vec![
            (x_name.clone().into(), x.into()),
            (x_lens_name.clone().into(), x_lens_val),
        ];

        self.encoder.run(inputs, stop, |out| {
            let (enc_shape, enc_data) = floats(out, out_name)?;
            if enc_shape.len() != 3 {
                return Err(format!("unexpected offline encoder_out shape: {:?}", enc_shape));
            }
            let total_out_frames = enc_shape[1];
            let enc_dim = enc_shape[2];
            let valid_frames = match out_lens_spec {
                Some(spec) => {
                    let raw_len: i64 = match spec.elem {
                        ElemType::I32 => {
                            let (_, data) = i32s(out, &spec.name)?;
                            *data.first().ok_or("empty encoder_out_lens")? as i64
                        }
                        ElemType::I64 => {
                            let (_, data) = i64s(out, &spec.name)?;
                            *data.first().ok_or("empty encoder_out_lens")?
                        }
                        other => return Err(format!("unsupported encoder_out_lens dtype {other:?}")),
                    };
                    (raw_len.max(0) as usize).min(total_out_frames)
                }
                None => total_out_frames,
            };
            let used_elems = valid_frames * enc_dim;
            let enc_vec = enc_data
                .get(..used_elems)
                .ok_or("short offline encoder_out tensor")?
                .to_vec();
            Ok((enc_vec, valid_frames, enc_dim))
        })
    }

    fn run_decoder(&self, ctx: &[i64], stop: Option<&Arc<RunOptions>>) -> Result<Vec<f32>, String> {
        let e = |err: ort::Error| err.to_string();
        let shape = [1usize, self.context_size];
        let ctx_i32: Vec<i32>;
        let inputs: Inputs = match self.decoder_input_elem {
            ElemType::I64 => {
                let t = TensorRef::from_array_view((shape, ctx)).map_err(e)?;
                vec![(self.decoder_input_name.clone().into(), t.into())]
            }
            ElemType::I32 => {
                ctx_i32 = ctx.iter().map(|&v| v as i32).collect();
                let t = TensorRef::from_array_view((shape, ctx_i32.as_slice())).map_err(e)?;
                vec![(self.decoder_input_name.clone().into(), t.into())]
            }
            other => return Err(format!("unsupported decoder input dtype {other:?}")),
        };
        self.decoder.run(inputs, stop, |out| {
            let (_, data) = floats(out, &self.decoder_output_name)?;
            Ok(data.to_vec())
        })
    }

    fn run_joiner<T>(
        &self,
        enc_frame: &[f32],
        dec_out: &[f32],
        stop: Option<&Arc<RunOptions>>,
        read: impl FnOnce(&[f32]) -> T,
    ) -> Result<T, String> {
        let e = |err: ort::Error| err.to_string();
        let enc_t = TensorRef::from_array_view(([1usize, enc_frame.len()], enc_frame)).map_err(e)?;
        let dec_t = TensorRef::from_array_view(([1usize, dec_out.len()], dec_out)).map_err(e)?;
        let inputs: Inputs = vec![
            (self.joiner_enc_name.clone().into(), enc_t.into()),
            (self.joiner_dec_name.clone().into(), dec_t.into()),
        ];
        self.joiner.run(inputs, stop, |out| {
            let tensor = out.get(self.joiner_output_name.as_str()).ok_or("missing joiner output")?;
            let (_, data) = tensor.try_extract_tensor::<f32>().map_err(e)?;
            if data.is_empty() { return Err("empty joiner output".into()); }
            Ok(read(data))
        })
    }
}

#[derive(Clone)]
struct Hyp {
    ys: Vec<i64>,
    log_prob: f32,
    ctx_state: usize,
    decoder_out: Arc<[f32]>,
}

#[derive(Clone)]
enum DecoderState {
    Greedy {
        ys: Vec<i64>,
        decoder_out: Vec<f32>,
    },
    Beam {
        hyps: Vec<Hyp>,
    },
}

impl DecoderState {
    fn new(model: &ZipformerAsr, use_beam: bool) -> Self {
        let ys = vec![model.vocab.blank_id as i64; model.context_size];
        if use_beam {
            Self::Beam {
                hyps: vec![Hyp {
                    ys,
                    log_prob: 0.0,
                    ctx_state: 0,
                    decoder_out: Arc::from(model.init_decoder_out.as_slice()),
                }],
            }
        } else {
            Self::Greedy {
                ys,
                decoder_out: model.init_decoder_out.clone(),
            }
        }
    }

    fn best_tokens<'a>(&'a self, context_size: usize, trie: Option<&HotwordTrie>, finalize: bool) -> &'a [i64] {
        match self {
            Self::Greedy { ys, .. } => &ys[context_size..],
            Self::Beam { hyps } => {
                let best = hyps
                    .iter()
                    .max_by(|a, b| {
                        let sa = if finalize {
                            a.log_prob - trie.map_or(0.0, |t| t.finalize_penalty(a.ctx_state))
                        } else {
                            a.log_prob
                        };
                        let sb = if finalize {
                            b.log_prob - trie.map_or(0.0, |t| t.finalize_penalty(b.ctx_state))
                        } else {
                            b.log_prob
                        };
                        sa.total_cmp(&sb)
                    })
                    .expect("beam hypotheses cannot be empty");
                &best.ys[context_size..]
            }
        }
    }
}

/// Compute `log_sum_exp` of `logits` and pick the top-K `(token_id, log_prob)` entries (always including `blank_id`).
fn top_k_log_probs(logits: &[f32], blank_id: usize, top: &mut Vec<(usize, f32)>) {
    let k = TOP_K_EXPAND;
    top.clear();
    let mut max_v = f32::NEG_INFINITY;
    for &v in logits {
        if v > max_v {
            max_v = v;
        }
    }
    let mut sum_exp = 0.0f32;
    for &v in logits {
        sum_exp += (v - max_v).exp();
    }
    let lse = max_v + sum_exp.ln();

    // Maintain a tiny sorted buffer of length <= k without sorting the entire 5000-element vocab.
    for (id, &v) in logits.iter().enumerate() {
        if top.len() < k || v > top[k - 1].1 {
            let pos = top.iter().position(|&(_, s)| v > s).unwrap_or(top.len());
            top.insert(pos, (id, v));
            if top.len() > k {
                top.pop();
            }
        }
    }
    for (_, score) in top.iter_mut() { *score -= lse; }
    if !top.iter().any(|&(id, _)| id == blank_id) {
        if let Some(&bv) = logits.get(blank_id) {
            top.push((blank_id, bv - lse));
        }
    }
}

#[inline]
fn log_add(a: f32, b: f32) -> f32 {
    if a == f32::NEG_INFINITY {
        return b;
    }
    if b == f32::NEG_INFINITY {
        return a;
    }
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    hi + (lo - hi).exp().ln_1p()
}

/// Decode encoder output frames `[num_frames, enc_dim]` through the transducer decoder/joiner
/// using greedy search (when `trie` is `None`) or modified beam search with potential-based
/// `HotwordTrie` boosting (when `trie` is `Some`), checking `check_cancel` on every frame and
/// decoder step.
fn decode_encoder_frames(
    m: &ZipformerAsr,
    trie: Option<&HotwordTrie>,
    check_cancel: &impl Fn() -> Result<(), String>,
    enc_out: &[f32],
    num_frames: usize,
    enc_dim: usize,
    dec_state: &mut DecoderState,
    stop: &Arc<RunOptions>,
) -> Result<(), String> {
    let blank_id = m.vocab.blank_id;
    if enc_dim == 0 || num_frames > enc_out.len() / enc_dim {
        return Err("invalid encoder frame dimensions".into());
    }

    match dec_state {
        DecoderState::Greedy { ys, decoder_out } => {
            for k in 0..num_frames {
                check_cancel()?;
                let cur_enc = &enc_out[k * enc_dim..(k + 1) * enc_dim];
                let best_id = m.run_joiner(cur_enc, decoder_out, Some(stop), |logits| {
                    let mut best = (0, f32::NEG_INFINITY);
                    for (id, &v) in logits.iter().enumerate() {
                        if v > best.1 { best = (id, v); }
                    }
                    best.0
                })?;
                if best_id != blank_id {
                    ys.push(best_id as i64);
                    let ctx = &ys[ys.len() - m.context_size..];
                    *decoder_out = m.run_decoder(ctx, Some(stop))?;
                }
            }
        }
        DecoderState::Beam { hyps } => {
            let trie = trie.ok_or("beam state requires hotword trie")?;
            let mut top = Vec::with_capacity(TOP_K_EXPAND + 1);
            let mut merged: HashMap<Vec<i64>, (f32, usize, Option<usize>)> =
                HashMap::with_capacity(BEAM_SIZE * (TOP_K_EXPAND + 1));
            let mut ranked = Vec::with_capacity(merged.capacity());
            let mut next_hyps = Vec::with_capacity(BEAM_SIZE);
            for k in 0..num_frames {
                check_cancel()?;
                let cur_enc = &enc_out[k * enc_dim..(k + 1) * enc_dim];

                // Retain a blank transition's shared decoder output only if it survives pruning.
                for (index, hyp) in hyps.iter().enumerate() {
                    m.run_joiner(cur_enc, &hyp.decoder_out, Some(stop), |logits| {
                        top_k_log_probs(logits, blank_id, &mut top)
                    })?;
                    for &(tok, lp) in &top {
                        if tok == blank_id {
                            let score = hyp.log_prob + lp;
                            merged
                                .entry(hyp.ys.clone())
                                .and_modify(|entry| {
                                    entry.0 = log_add(entry.0, score);
                                    if entry.2.is_none() {
                                        entry.2 = Some(index);
                                    }
                                })
                                .or_insert((score, hyp.ctx_state, Some(index)));
                        } else {
                            let (ctx_delta, next_ctx) = trie.forward_one_step(hyp.ctx_state, tok);
                            let score = hyp.log_prob + lp + ctx_delta;
                            let mut next_ys = Vec::with_capacity(hyp.ys.len() + 1);
                            next_ys.extend_from_slice(&hyp.ys);
                            next_ys.push(tok as i64);
                            merged
                                .entry(next_ys)
                                .and_modify(|entry| {
                                    if score > entry.0 {
                                        entry.1 = next_ctx;
                                    }
                                    entry.0 = log_add(entry.0, score);
                                })
                                .or_insert((score, next_ctx, None));
                        }
                    }
                }

                ranked.extend(merged.drain().map(|(ys, (score, state, dec))| (ys, score, state, dec)));
                ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
                ranked.truncate(BEAM_SIZE);

                for (ys, log_prob, ctx_state, cached_dec) in ranked.drain(..) {
                    let decoder_out = match cached_dec {
                        Some(index) => hyps[index].decoder_out.clone(),
                        None => {
                            check_cancel()?;
                            let ctx = &ys[ys.len() - m.context_size..];
                            Arc::from(m.run_decoder(ctx, Some(stop))?)
                        }
                    };
                    next_hyps.push(Hyp {
                        ys,
                        log_prob,
                        ctx_state,
                        decoder_out,
                    });
                }
                std::mem::swap(hyps, &mut next_hyps);
                next_hyps.clear();
            }
        }
    }
    Ok(())
}

struct StreamState {
    chunk_buf: Vec<f32>,
    next_frame: usize,
    encoder_states: Vec<StateTensor>,
    decoder_state: DecoderState,
    chunks_run: usize,
}

struct StreamingZipformerSpoken {
    model: Arc<ZipformerAsr>,
    words: Vec<String>,
    trie: Option<HotwordTrie>,
    fbank: Mutex<OnlineFbank>,
    pcm_bytes: AtomicUsize,
    next_frame: AtomicUsize,
    voided: AtomicU64,
    running: Mutex<Option<(u64, Arc<RunOptions>)>>,
    state: Mutex<StreamState>,
}

impl StreamingZipformerSpoken {
    fn new(model: Arc<ZipformerAsr>, context: &str, _language: &str) -> Result<Self, String> {
        let init_states = match &model.encoder_kind {
            EncoderKind::Streaming { init_states, .. } => init_states.clone(),
            EncoderKind::Offline { .. } => {
                return Err("StreamingZipformerSpoken requires a streaming Zipformer2 model".into());
            }
        };
        let words = hotwords(context);
        let trie = if words.is_empty() {
            None
        } else {
            model.vocab.build_hotword_trie(&words, model.hotword_score)
        };
        let use_beam = trie.is_some();
        let fbank = OnlineFbank::new(model.fbank_bank.clone());
        let state = StreamState {
            chunk_buf: Vec::with_capacity(model.chunk_frames * NUM_MEL_BINS),
            next_frame: 0,
            encoder_states: init_states,
            decoder_state: DecoderState::new(&model, use_beam),
            chunks_run: 0,
        };
        Ok(Self {
            model,
            words,
            trie,
            fbank: Mutex::new(fbank),
            pcm_bytes: AtomicUsize::new(0),
            next_frame: AtomicUsize::new(0),
            voided: AtomicU64::new(0),
            running: Mutex::new(None),
            state: Mutex::new(state),
        })
    }

    fn voided(&self, n: u64) -> bool {
        self.voided.load(Ordering::SeqCst) >= n
    }

    fn check_cancelled(&self, n: u64) -> Result<(), String> {
        if self.voided(n) {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    }

    fn run_chunk(
        &self,
        n: u64,
        chunk_feats: &[f32],
        enc_states: &mut [StateTensor],
        dec_state: &mut DecoderState,
        stop: &Arc<RunOptions>,
    ) -> Result<(), String> {
        self.check_cancelled(n)?;
        let (enc_out, num_frames, enc_dim) = self.model.run_encoder(chunk_feats, enc_states, Some(stop))?;
        decode_encoder_frames(
            &self.model,
            self.trie.as_ref(),
            &|| self.check_cancelled(n),
            &enc_out,
            num_frames,
            enc_dim,
            dec_state,
            stop,
        )
    }

    fn decoding(&self, n: u64, st: &mut StreamState, last: bool, stop: &Arc<RunOptions>) -> Result<String, String> {
        let m = &*self.model;
        let began = Instant::now();
        let mut chunks_this_call = 0usize;

        // Stage A: advance the main streaming state across all newly available complete online chunks.
        let chunk_buf = &mut st.chunk_buf;
        chunk_buf.clear();
        {
            let fb = self.fbank.lock().unwrap_or_else(|p| p.into_inner());
            let ready = fb.num_frames_ready();
            if ready >= st.next_frame + m.chunk_frames {
                let frames = fb.frames_slice(st.next_frame, ready - st.next_frame).ok_or("invalid streaming range")?;
                chunk_buf.extend_from_slice(frames);
            }
        }

        if !chunk_buf.is_empty() {
            let total_local = chunk_buf.len() / NUM_MEL_BINS;
            let mut local = 0usize;
            while local + m.chunk_frames <= total_local {
                let slice = &chunk_buf[local * NUM_MEL_BINS..(local + m.chunk_frames) * NUM_MEL_BINS];
                self.run_chunk(n, slice, &mut st.encoder_states, &mut st.decoder_state, stop)?;
                local += m.decode_chunk_len;
                st.next_frame += m.decode_chunk_len;
                st.chunks_run += 1;
                chunks_this_call += 1;
                self.next_frame.store(st.next_frame, Ordering::SeqCst);
            }
        }

        if !last {
            let ids = st.decoder_state.best_tokens(m.context_size, self.trie.as_ref(), false);
            let text = m.vocab.decode_tokens(ids);
            if m.metrics {
                eprintln!(
                    "ASR(zipformer) last=false chunks={chunks_this_call} total_chunks={} ms={:.2}",
                    st.chunks_run,
                    began.elapsed().as_secs_f64() * 1000.0
                );
            }
            return Ok(text);
        }

        // Stage B (lull/final): flush the tail on a cloned snapshot so the main state stays untouched
        // if the user continues speaking after a lull.
        let (flushed_total, tail_buf) = {
            let fb = self.fbank.lock().unwrap_or_else(|p| p.into_inner());
            let flushed = fb.num_frames_flushed();
            if flushed == 0 {
                (0, Vec::new())
            } else {
                let pad_frames = m.chunk_frames + FLUSH_MARGIN_FRAMES;
                let buf = fb.frames_with_tail_pad(st.next_frame, pad_frames);
                (flushed, buf)
            }
        };

        let mut snap_enc = st.encoder_states.clone();
        let mut snap_dec = st.decoder_state.clone();
        let kept_real = flushed_total.saturating_sub(st.next_frame);
        if kept_real > 0 {
            let total_tail_frames = tail_buf.len() / NUM_MEL_BINS;
            // Cover all remaining real frames plus a small trailing margin for final right-context tokens.
            let stop_start = kept_real + FLUSH_MARGIN_FRAMES;
            let mut local = 0usize;
            while local < stop_start && local + m.chunk_frames <= total_tail_frames {
                let slice = &tail_buf[local * NUM_MEL_BINS..(local + m.chunk_frames) * NUM_MEL_BINS];
                self.run_chunk(n, slice, &mut snap_enc, &mut snap_dec, stop)?;
                local += m.decode_chunk_len;
                chunks_this_call += 1;
            }
        }

        let ids = snap_dec.best_tokens(m.context_size, self.trie.as_ref(), true);
        let raw_text = m.vocab.decode_tokens(ids);
        let final_text = polish_with_hotwords(&raw_text, &self.words);
        if m.metrics {
            eprintln!(
                "ASR(zipformer) last=true chunks={chunks_this_call} total_chunks={} ms={:.2}",
                st.chunks_run + chunks_this_call,
                began.elapsed().as_secs_f64() * 1000.0
            );
        }
        Ok(final_text)
    }

    fn add(&self, pcm: &[u8]) {
        let cur = self.pcm_bytes.load(Ordering::Relaxed);
        let left = crate::gateway::MAX_PCM.saturating_sub(cur);
        if left < 2 {
            return;
        }
        let take = pcm.len().min(left) & !1;
        if take == 0 {
            return;
        }
        self.pcm_bytes.fetch_add(take, Ordering::Relaxed);
        let mut fb = self.fbank.lock().unwrap_or_else(|p| p.into_inner());
        fb.accept_pcm_bytes(&pcm[..take]);
    }

    fn due(&self) -> bool {
        let ready = self.fbank.lock().unwrap_or_else(|p| p.into_inner()).num_frames_ready();
        ready >= self.next_frame.load(Ordering::SeqCst) + self.model.chunk_frames
    }

    fn cancel(&self, n: u64) {
        self.voided.fetch_max(n, Ordering::SeqCst);
        if let Some((_, stop)) = self.running.lock().unwrap_or_else(|p| p.into_inner()).as_ref().filter(|(k, _)| *k <= n) {
            let _ = stop.terminate();
        }
    }

    fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        if self.voided(n) {
            return Err(Failed::Cancelled);
        }
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let stop = Arc::new(RunOptions::new().map_err(|e| e.to_string())?);
        *self.running.lock().unwrap_or_else(|p| p.into_inner()) = Some((n, stop.clone()));
        if self.voided(n) {
            return Err(Failed::Cancelled);
        }
        self.decoding(n, &mut st, last, &stop)
            .map_err(|e| if self.voided(n) { Failed::Cancelled } else { Failed::Error(e) })
    }
}

/// Offline (full-utterance bidirectional) Zipformer2 recognizer implementing `gateway::Take`.
///
/// - `on_lull()` and `due()` both return `false`: waits until the utterance ends to decode once
///   with complete bidirectional acoustic context.
/// - `add()` incrementally appends PCM and computes online Kaldi Fbank frames without blocking the
///   gateway loop on ONNX inference.
/// - `decode(n, true)` extracts the full Fbank sequence (including right-reflected tail frames and
///   downsampling-aligned zero padding), runs the offline encoder once, then decodes with the
///   shared decoder/joiner and `HotwordTrie` modified beam search + `polish_with_hotwords`.
pub struct OfflineZipformerSpoken {
    model: Arc<ZipformerAsr>,
    words: Vec<String>,
    trie: Option<HotwordTrie>,
    fbank: Mutex<OnlineFbank>,
    pcm_bytes: AtomicUsize,
    voided: AtomicU64,
    running: Mutex<Option<(u64, Arc<RunOptions>)>>,
    decode_lock: Mutex<()>,
}

impl OfflineZipformerSpoken {
    pub fn new(model: Arc<ZipformerAsr>, context: &str, _language: &str) -> Result<Self, String> {
        if !model.is_offline() {
            return Err("OfflineZipformerSpoken requires a non-streaming Zipformer2 model".into());
        }
        let words = hotwords(context);
        let trie = if words.is_empty() {
            None
        } else {
            model.vocab.build_hotword_trie(&words, model.hotword_score)
        };
        let fbank = OnlineFbank::new(model.fbank_bank.clone());
        Ok(Self {
            model,
            words,
            trie,
            fbank: Mutex::new(fbank),
            pcm_bytes: AtomicUsize::new(0),
            voided: AtomicU64::new(0),
            running: Mutex::new(None),
            decode_lock: Mutex::new(()),
        })
    }

    fn voided(&self, n: u64) -> bool {
        self.voided.load(Ordering::SeqCst) >= n
    }

    fn check_cancelled(&self, n: u64) -> Result<(), String> {
        if self.voided(n) {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    }

    fn decoding(&self, n: u64, stop: &Arc<RunOptions>) -> Result<String, String> {
        let m = &*self.model;
        let began = Instant::now();
        self.check_cancelled(n)?;

        let (padded_frames, feats) = {
            let fb = self.fbank.lock().unwrap_or_else(|p| p.into_inner());
            let flushed = fb.num_frames_flushed();
            if flushed == 0 {
                return Ok(String::new());
            }
            let padded = align_offline_frames(flushed + OFFLINE_TAIL_PAD_FRAMES);
            let pad = padded.saturating_sub(flushed);
            (padded, fb.frames_with_tail_pad(0, pad))
        };

        self.check_cancelled(n)?;
        let (enc_out, num_frames, enc_dim) =
            m.run_offline_encoder(&feats, padded_frames, padded_frames, Some(stop))?;
        self.check_cancelled(n)?;

        let mut dec_state = DecoderState::new(m, self.trie.is_some());
        decode_encoder_frames(
            m,
            self.trie.as_ref(),
            &|| self.check_cancelled(n),
            &enc_out,
            num_frames,
            enc_dim,
            &mut dec_state,
            stop,
        )?;
        self.check_cancelled(n)?;

        let ids = dec_state.best_tokens(m.context_size, self.trie.as_ref(), true);
        let raw_text = m.vocab.decode_tokens(ids);
        let final_text = polish_with_hotwords(&raw_text, &self.words);
        if m.metrics {
            eprintln!(
                "ASR(zipformer-offline) frames={padded_frames} ms={:.2}",
                began.elapsed().as_secs_f64() * 1000.0
            );
        }
        Ok(final_text)
    }
}

impl Take for OfflineZipformerSpoken {
    fn on_lull(&self) -> bool {
        false
    }

    fn add(&self, pcm: &[u8]) {
        let cur = self.pcm_bytes.load(Ordering::Relaxed);
        let left = crate::gateway::MAX_PCM.saturating_sub(cur);
        if left < 2 {
            return;
        }
        let take = pcm.len().min(left) & !1;
        if take == 0 {
            return;
        }
        self.pcm_bytes.fetch_add(take, Ordering::Relaxed);
        let mut fb = self.fbank.lock().unwrap_or_else(|p| p.into_inner());
        fb.accept_pcm_bytes(&pcm[..take]);
    }

    fn due(&self) -> bool {
        false
    }

    fn cancel(&self, n: u64) {
        self.voided.fetch_max(n, Ordering::SeqCst);
        if let Some((_, stop)) = self.running.lock().unwrap_or_else(|p| p.into_inner()).as_ref().filter(|(k, _)| *k <= n) {
            let _ = stop.terminate();
        }
    }

    fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        if self.voided(n) {
            return Err(Failed::Cancelled);
        }
        if !last {
            return Ok(String::new());
        }
        let _guard = self.decode_lock.lock().unwrap_or_else(|p| p.into_inner());
        let stop = Arc::new(RunOptions::new().map_err(|e| e.to_string())?);
        *self.running.lock().unwrap_or_else(|p| p.into_inner()) = Some((n, stop.clone()));
        if self.voided(n) {
            return Err(Failed::Cancelled);
        }
        self.decoding(n, &stop)
            .map_err(|e| if self.voided(n) { Failed::Cancelled } else { Failed::Error(e) })
    }
}

enum ZipformerSpokenInner {
    Streaming(StreamingZipformerSpoken),
    Offline(OfflineZipformerSpoken),
}

/// Utterance recognizer backed by `ZipformerAsr`, implementing `gateway::Take`.
///
/// Automatically dispatches to streaming chunked decoding when `model.is_streaming()`, or to
/// `OfflineZipformerSpoken` (full-utterance bidirectional decoding) when `model.is_offline()`.
pub struct ZipformerSpoken(ZipformerSpokenInner);

impl ZipformerSpoken {
    pub fn new(model: Arc<ZipformerAsr>, context: &str, language: &str) -> Result<Self, String> {
        match model.mode() {
            ZipformerMode::Streaming => Ok(Self(ZipformerSpokenInner::Streaming(
                StreamingZipformerSpoken::new(model, context, language)?,
            ))),
            ZipformerMode::Offline => Ok(Self(ZipformerSpokenInner::Offline(
                OfflineZipformerSpoken::new(model, context, language)?,
            ))),
        }
    }
}

impl Take for ZipformerSpoken {
    fn on_lull(&self) -> bool {
        match &self.0 {
            ZipformerSpokenInner::Streaming(_) => true,
            ZipformerSpokenInner::Offline(off) => off.on_lull(),
        }
    }

    fn add(&self, pcm: &[u8]) {
        match &self.0 {
            ZipformerSpokenInner::Streaming(s) => s.add(pcm),
            ZipformerSpokenInner::Offline(off) => off.add(pcm),
        }
    }

    fn due(&self) -> bool {
        match &self.0 {
            ZipformerSpokenInner::Streaming(s) => s.due(),
            ZipformerSpokenInner::Offline(off) => off.due(),
        }
    }

    fn cancel(&self, n: u64) {
        match &self.0 {
            ZipformerSpokenInner::Streaming(s) => s.cancel(n),
            ZipformerSpokenInner::Offline(off) => off.cancel(n),
        }
    }

    fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        match &self.0 {
            ZipformerSpokenInner::Streaming(s) => s.decode(n, last),
            ZipformerSpokenInner::Offline(off) => off.decode(n, last),
        }
    }
}
