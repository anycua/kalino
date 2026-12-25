//! Claude through Anthropic's Messages API (POST /v1/messages, streamed), every call priced and counted against a
//! ledger.
//!
//! A request is streamed and read to its end, also when the caller no longer wants the reply: it is paid for either
//! way, and the usage at its end is what it cost. The reply is put together from the stream's events as the Messages
//! API defines them: each content block as it started, its deltas added (text, thinking, signature, a tool's input as
//! JSON in pieces), then the stop reason and the usage from message_delta. The prompt cache is on for the whole
//! request (top-level cache_control): each request writes its end to the cache, and the next one, which repeats it and
//! adds a turn, reads it back.
//!
//! compact() asks for a summary of a conversation in place of a reply (compaction on demand): the summary comes back
//! as a compaction block, which then goes first in every request in place of what it summarized. Its requests, and
//! every one that carries the block, name the beta that has it.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use kalino_base::py::truthy;
use serde_json::{json, Map, Value};

use crate::api::{self, Header, Stop};
use crate::reply::{as_account, Asked, Client, Error, Grew, Piece, Reply};
use crate::spend::{counted, Ledger};
use crate::values::{count, or};

pub const URL: &str = "https://api.anthropic.com";
pub const VERSION: &str = "2026-10-21";   // the Messages API version this client speaks (the anthropic-version header)
pub const BETA: &str = "compact-2026-09-04";   // compaction on demand: a summary request, and one carrying its block
pub const SUMMARY_ROOM: i64 = 16_000;     // max_tokens of a summary request: the summary, and any thinking before it

/// A delta's kind and the block field it extends.
const TEXT_DELTAS: [(&str, &str); 2] = [("text_delta", "text"), ("thinking_delta", "thinking")];

fn index(e: &Value) -> Option<i64> {
    e.get("index").and_then(Value::as_i64)
}

/// The message (its id, model, stop_reason, usage) and its content blocks, read from the stream to its end; and the
/// seconds until the first block began. A stream that ends before message_stop is cut off: what came of a reply cut
/// off (half a click's coordinates, a yes with the rest missing) is never taken for the reply. `grew` hears the reply
/// as it comes (reply::Client), `used` the usage each time the stream tells it: the prompt's at its start.
fn blocks(stream: &mut api::Stream, began: Instant, grew: Option<Grew>, used: &mut dyn FnMut(&Value))
          -> Result<(Value, Vec<Value>, f64), api::Error> {
    let mut message = Map::new();
    let mut ended = false;
    let mut blocks: BTreeMap<i64, Map<String, Value>> = BTreeMap::new();
    let mut pieces: HashMap<i64, String> = HashMap::new();       // a tool's input as it comes, JSON in pieces
    let mut tools: HashMap<i64, usize> = HashMap::new();         // each tool block's place among the reply's calls
    let mut first = 0.0;
    while let Some(e) = stream.next()? {
        match e.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => {
                message = or(&e, "message").and_then(Value::as_object).cloned().unwrap_or_default();
                used(&message.get("usage").filter(|u| truthy(u)).cloned().unwrap_or(json!({})));
            }
            "content_block_start" => {
                if first == 0.0 {
                    first = began.elapsed().as_secs_f64();
                }
                let block = or(&e, "content_block").and_then(Value::as_object).cloned().unwrap_or_default();
                let i = index(&e).unwrap_or(blocks.len() as i64);
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let at = tools.len();
                    tools.insert(i, at);
                    if let Some(g) = grew {
                        g(Piece::Tool(at, &block.get("name").map(kalino_base::py::str_of).unwrap_or_default()));
                    }
                }
                blocks.insert(i, block);
            }
            "content_block_delta" => {
                let Some(block) = blocks.get_mut(&index(&e).unwrap_or(-1)) else { continue };
                let delta = or(&e, "delta").cloned().unwrap_or(json!({}));
                let what = delta.get("type").and_then(Value::as_str).unwrap_or("");
                if let Some((_, key)) = TEXT_DELTAS.iter().find(|(k, _)| *k == what) {
                    let piece = delta.get(*key).and_then(Value::as_str).unwrap_or("");
                    let had = block.get(*key).and_then(Value::as_str).unwrap_or("").to_string();
                    block.insert(key.to_string(), json!(had + piece));
                    if let (Some(g), "text") = (grew, *key) {
                        g(Piece::Text(piece));
                    }
                } else if what == "signature_delta" {
                    block.insert("signature".into(), delta.get("signature").cloned().unwrap_or(json!("")));
                } else if what == "input_json_delta" {
                    let piece = delta.get("partial_json").and_then(Value::as_str).unwrap_or("");
                    let i = index(&e).unwrap_or(-1);
                    pieces.entry(i).or_default().push_str(piece);
                    if let (Some(g), Some(at)) = (grew, tools.get(&i)) {
                        g(Piece::Call(*at, piece));
                    }
                } else if what == "citations_delta" {
                    let mut cited = block.get("citations").filter(|c| truthy(c)).and_then(Value::as_array).cloned()
                        .unwrap_or_default();
                    cited.push(delta.get("citation").cloned().unwrap_or(Value::Null));
                    block.insert("citations".into(), Value::Array(cited));
                }
            }
            "content_block_stop" => {
                let i = index(&e).unwrap_or(-1);
                let whole = pieces.remove(&i).unwrap_or_default();  // a tool with no input sends none: {} is its input
                if let (false, Some(block)) = (whole.is_empty(), blocks.get_mut(&i)) {
                    let input: Value = serde_json::from_str(&whole)
                        .map_err(|e| api::Error::Broken(format!("a tool's input is not JSON: {e}")))?;
                    block.insert("input".into(), input);
                }
            }
            "message_delta" => {
                for (k, v) in or(&e, "delta").and_then(Value::as_object).into_iter().flatten() {
                    if !v.is_null() {
                        message.insert(k.clone(), v.clone());
                    }
                }
                let usage = message.entry("usage").or_insert_with(|| json!({}));
                if let Some(u) = usage.as_object_mut() {
                    for (k, v) in or(&e, "usage").and_then(Value::as_object).into_iter().flatten() {
                        if !v.is_null() {
                            u.insert(k.clone(), v.clone());
                        }
                    }
                }
                used(usage);
            }
            "message_stop" => ended = true,
            _ => {}
        }
    }
    if message.is_empty() {
        return Err(api::Error::Broken("the Messages API's stream ended without a message".into()));
    }
    if !ended || !pieces.is_empty() {
        return Err(api::Error::Cut("the Messages API's stream was cut off before the reply ended".into()));
    }
    Ok((Value::Object(message), blocks.into_values().map(Value::Object).collect(), first))
}

/// Input, output, cache write and cache read tokens. A summary's are in iterations, the top level at zero.
pub fn tokens(usage: &Value) -> (i64, i64, i64, i64) {
    let whole = [usage.clone()];
    let parts = or(usage, "iterations").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&whole);
    let sum = |k: &str| parts.iter().map(|p| count(or(p, k))).sum();
    (sum("input_tokens"), sum("output_tokens"), sum("cache_creation_input_tokens"), sum("cache_read_input_tokens"))
}

/// Whether a conversation begins with a summary (a compaction block first in its first message).
pub fn summarized(messages: &[Value]) -> bool {
    let first = messages.first().and_then(|m| m.get("content")).and_then(Value::as_array);
    first.and_then(|c| c.first()).and_then(|b| b.get("type")).and_then(Value::as_str) == Some("compaction")
}

pub struct ClaudeClient {
    pub model: String,
    pub ledger: Ledger,
    pub key: String,          // the user's Anthropic API key
    pub url: String,          // a gateway that serves the Messages API (its /v1/messages); "" for ANTHROPIC_BASE_URL or
    pub timeout: f64,         // Anthropic's own
}

/// What one Messages request asks: the system prompt, the conversation, the tools, how to think, how hard, how long
/// the reply may be, and a summary in place of a reply (compaction).
pub struct Ask<'a> {
    pub system: &'a Value,
    pub messages: &'a [Value],
    pub tools: &'a [Value],
    pub thinking: &'a Value,
    pub effort: &'a str,
    pub max_tokens: i64,
    pub compaction: Option<&'a Value>,
}

impl ClaudeClient {
    pub fn new(model: &str, ledger: Ledger, key: &str, url: &str, timeout: f64) -> ClaudeClient {
        ClaudeClient { model: model.into(), ledger, key: key.into(), url: url.into(), timeout }
    }

    fn base(&self) -> String {
        let env = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_default();
        let base = if !self.url.is_empty() { self.url.clone() } else if !env.trim().is_empty() { env.trim().into() } else { URL.into() };
        base.trim_end_matches('/').to_string()
    }

    /// One request (with `compaction`, a summary in place of a reply). The ledger refuses it before it goes when the
    /// approved sum is spent. A request given up is read to its end all the same, for what it cost. `grew`: see
    /// reply::Client.
    pub fn ask(&self, a: &Ask, grew: Option<Grew>) -> Result<Reply, Error> {
        let mut body = Map::new();
        for (k, v) in [("model", json!(self.model)), ("max_tokens", json!(a.max_tokens)), ("system", a.system.clone()),
                       ("messages", json!(a.messages)), ("tools", json!(a.tools)), ("thinking", a.thinking.clone()),
                       ("output_config", json!({"effort": a.effort})), ("cache_control", json!({"type": "ephemeral"})),
                       ("stream", json!(true))] {
            body.insert(k.into(), v);
        }
        let compaction = a.compaction.filter(|c| truthy(c));
        if let Some(c) = compaction {
            body.insert("compaction".into(), c.clone());
        }
        let mut headers: Vec<Header> = vec![("anthropic-version".into(), VERSION.into())];
        if !self.key.is_empty() {
            headers.push(("x-api-key".into(), self.key.clone()));
        }
        if compaction.is_some() || summarized(a.messages) {
            headers.push(("anthropic-beta".into(), BETA.into()));
        }
        let url = format!("{}/v1/messages", self.base());
        let body = Value::Object(body);
        let paid = counted(Some(&self.ledger), &self.model, |call| -> Result<_, Error> {
            let t0 = Instant::now();
            let mut stream = api::Stream::open(&url, &body, &headers, self.timeout, 2)?;
            let (msg, content, first) = blocks(&mut stream, t0, grew, &mut |u| {
                let (i, o, w, r) = tokens(u);
                call.used(i, o, w, r);
            })?;
            let rid = stream.headers.get("request-id").unwrap_or("").to_string();
            drop(stream);
            Ok((msg, content, first, rid, t0.elapsed().as_secs_f64()))
        });
        let ((msg, content, first, rid, took), cost) = paid.map_err(as_account)?;
        let (fresh, out, written, read) = tokens(&or(&msg, "usage").cloned().unwrap_or(json!({})));
        Ok(Reply {
            content,
            stop: or(&msg, "stop_reason").and_then(Value::as_str).unwrap_or("").into(),
            input_tokens: fresh,
            cache_write: written,
            cache_read: read,
            output_tokens: out,
            cost,
            seconds: took,
            first,
            request_id: rid,
            model: or(&msg, "model").and_then(Value::as_str).unwrap_or("").into(),
            before: None,
        })
    }

    /// A summary of `messages`, a request exactly as it was sent (the same system prompt, tools and thinking): the
    /// reply, and the message that takes the place of `messages` in the requests after it ([] when no summary came:
    /// refused, or cut short).
    pub fn summary(&self, a: &Ask) -> Result<(Reply, Vec<Value>), Error> {
        let compaction = json!({"type": "summarize"});
        let r = self.ask(&Ask { max_tokens: SUMMARY_ROOM, compaction: Some(&compaction), ..*a }, None)?;
        let made = r.stop == "compaction" && r.content.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("compaction"));
        let head = if made { vec![json!({"role": "assistant", "content": r.content})] } else { vec![] };
        Ok((r, head))
    }
}

/// Claude's arguments by name, as a planner gives them.
fn claude_asked<'a>(asked: &'a Asked, empty: &'a Value) -> Ask<'a> {
    let list = |k: &str| asked.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    Ask {
        system: asked.get("system").unwrap_or(empty),
        messages: list("messages"),
        tools: list("tools"),
        thinking: asked.get("thinking").unwrap_or(empty),
        effort: asked.get("effort").and_then(Value::as_str).unwrap_or(""),
        max_tokens: asked.get("max_tokens").and_then(Value::as_i64).unwrap_or(8192),
        compaction: asked.get("compaction"),
    }
}

impl Client for ClaudeClient {
    fn model(&self) -> &str {
        &self.model
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn ledger(&self) -> Option<&Ledger> {
        Some(&self.ledger)
    }

    /// `stop` changes nothing: a request given up is read to its end all the same, for what it cost.
    fn send(&self, asked: &Asked, _stop: Option<&Stop>, grew: Option<Grew>) -> Result<Reply, Error> {
        let empty = json!({});
        self.ask(&claude_asked(asked, &empty), grew)
    }

    fn compact(&self, asked: &Asked) -> Result<(Reply, Vec<Value>), Error> {
        let empty = json!({});
        self.summary(&claude_asked(asked, &empty))
    }

    fn connect(&self) {
        api::connect(&self.base(), 20.0);
    }

    /// Its replies always come as a stream of events.
    fn pieces(&self) -> bool {
        true
    }
}
