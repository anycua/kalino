//! Hosted models behind an OpenAI-style Chat Completions API (DeepSeek, Gemini, OpenAI with an API key, and a server
//! of the user's own: vLLM, llama-server, Ollama), spoken to the way the Responses API is spoken to: ChatClient::send
//! takes and gives the Responses API's items, so the one planner written for them drives these too.
//!
//! Items go out as chat messages: a user message's words and pictures as text and image_url parts, each call's output
//! as a tool message, and a reply as the assistant message it came as, kept whole (DeepSeek's reasoning_content,
//! Gemini's thought signatures in extra_content go back with it, as both ask). A reply comes back as that message and,
//! read from it, the items the planner reads: its words as a message, its reasoning as a reasoning summary, each tool
//! call as a function_call. An effort level a model turns down gives way to the nearest one its refusal names; a
//! request field a provider turns down (reasoning_effort) is left out after the first refusal. An API that switches
//! thinking on and off with a field of its own (SWITCHED: DeepSeek's thinking) is told which, the least effort (LEAST)
//! being off. These APIs summarize nothing themselves: compact() asks the model for a summary of the conversation,
//! which then goes first in the requests after it as a user message.
//!
//! The thinking cap. DeepSeek's API has no way to bound how long the model thinks: its thinking field takes a type
//! alone (api-docs.deepseek.com/api/create-chat-completion: "type ... Possible values: enabled, disabled"), its
//! Anthropic-format API ignores budget_tokens (api-docs.deepseek.com/guides/anthropic_api: "budget_tokens is ignored"),
//! and max_tokens bounds the whole completion. So a reply asked for with thinking under a cap (think_cap) comes in
//! pieces, its thinking counted as it comes; once that reaches the cap before the reply's words or calls begin, the
//! rest is not read and the connection is let go (the server stops writing it), and the same request is asked again
//! with thinking off, the thinking it gave told after the rest of its last user message (draft_of), as s1's budget
//! forcing ends a model's thinking at its budget for it to answer from what it has (arXiv 2501.19393): the reply cut
//! off is overthought. Or, with Reask::Bare, asked again without the newest screenshot, the draft in its place, and
//! with the screenshot only when the reply then names no clear target (sure). DeepSeek's request without thinking
//! reads nothing of what its requests with thinking put in the prompt cache, so the request asked again reads its
//! prompt anew, but for what one asked again earlier in the conversation left there. What it cost is estimated
//! (once).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use kalino_base::json::{dumps_lent, Lent, PLAIN};
use kalino_base::py::truthy;
use serde_json::{json, Map, Value};

use crate::api::{self, lock, Header, Stop};
use crate::reply::{as_account, effort_instead, Asked, Client, Error, Grew, Piece, Reply, CUT_SHORT, LEAST, OVERTHOUGHT,
                   UNSURE};
use crate::spend::{counted, Ledger};
use crate::values::{self, count, or};

/// Each OpenAI-style API: its name, its address and the model to start with ("" when the user picks one from the
/// list it serves).
pub const APIS: [(&str, &str, &str); 3] = [
    ("deepseek", "https://api.deepseek.com", "deepseek-flash"),
    ("gemini", "https://generativelanguage.googleapis.com/v1beta/openai/", "gemini-3.8-flash"),
    ("openai", "https://api.openai.com/v1", ""),
];

/// The APIs that switch thinking on and off with a field of their own, as DeepSeek's documents it (api-docs.deepseek.com,
/// create-chat-completion): "thinking": {"type": "enabled"} or {"type": "disabled"}, which goes before reasoning_effort.
/// Without it, DeepSeek reads the least effort a planner asks for as low, and thinks.
pub const SWITCHED: [&str; 1] = ["deepseek"];

/// A field's value where it lies, "" when there is none.
fn or_empty(v: Option<&Value>) -> Lent<'_> {
    v.map_or(Lent::Str(""), Lent::Value)
}

/// A message's part that is text.
fn text_part(text: Lent<'_>) -> Lent<'_> {
    Lent::Object(vec![("type", Lent::Str("text")), ("text", text)])
}

fn part(c: &Value) -> Lent<'_> {
    if c.get("type").and_then(Value::as_str) == Some("input_image") {
        return Lent::Object(vec![("type", Lent::Str("image_url")),
                                 ("image_url", Lent::Object(vec![("url", or_empty(c.get("image_url")))]))]);
    }
    text_part(or_empty(c.get("text")))
}

/// The chat messages for a request: the instructions, then the items in order; each lent where it lies (a picture's
/// data URL, a reply's message), never copied, for the request's body to be written from (request_body).
pub fn messages<'a>(instructions: &'a str, items: &'a [Value]) -> Vec<Lent<'a>> {
    let mut out = vec![Lent::Object(vec![("role", Lent::Str("system")), ("content", Lent::Str(instructions))])];
    for i in items {
        let kind = i.get("type").and_then(Value::as_str);
        if kind == Some("chat") {
            out.push(Lent::Value(i.get("message").unwrap_or(&Value::Null)));
        } else if i.get("derived").is_some_and(truthy) {
            continue;                                   // read from a chat item: it went back whole
        } else if kind == Some("function_call_output") {
            out.push(Lent::Object(vec![("role", Lent::Str("tool")), ("tool_call_id", or_empty(i.get("call_id"))),
                                       ("content", or_empty(i.get("output")))]));
        } else if i.get("role").and_then(Value::as_str) == Some("user") {
            let content = match i.get("content") {
                Some(s @ Value::String(_)) => Lent::Value(s),
                Some(Value::Array(parts)) => Lent::Array(parts.iter().map(part).collect()),
                _ => Lent::Array(vec![]),
            };
            out.push(Lent::Object(vec![("role", Lent::Str("user")), ("content", content)]));
        }
    }
    out
}

/// What a request asked for again without thinking is told of the thinking its reply gave before it was cut off at
/// the cap: a fact, in the words the model reads it in.
pub fn draft_of(cap: i64, thinking: &str) -> String {
    format!("Your thinking so far, cut off at {cap} tokens:\n{}", thinking.trim())
}

/// A request's messages with `draft` told after the rest of its last user message, as a text part (the prompt before
/// it as it was, for the prompt cache); in a user message of its own when the request ends with another kind (a
/// function's output). With `bare`, the pictures of that last user message (the newest screenshot, or a closer look)
/// are left out. An empty draft leaves them as they are.
pub fn drafted<'a>(mut messages: Vec<Lent<'a>>, draft: &'a str, bare: bool) -> Vec<Lent<'a>> {
    if draft.is_empty() {
        return messages;
    }
    let told = text_part(Lent::Str(draft));
    let picture = |p: &Lent| matches!(p, Lent::Object(f) if matches!(f.first(), Some(("type", Lent::Str("image_url")))));
    let content = match messages.last_mut() {
        Some(Lent::Object(fields)) if matches!(fields.first(), Some(("role", Lent::Str("user")))) => {
            fields.iter_mut().find(|(k, _)| *k == "content").map(|(_, c)| c)
        }
        _ => None,
    };
    match content {
        Some(Lent::Array(parts)) => {
            if bare {
                parts.retain(|p| !picture(p));
            }
            parts.push(told);
        }
        Some(c) if matches!(c, Lent::Value(Value::String(_))) => {
            if let Lent::Value(said) = c {
                let said: &'a Value = said;
                *c = Lent::Array(vec![text_part(Lent::Value(said)), told]);
            }
        }
        _ => messages.push(Lent::Object(vec![("role", Lent::Str("user")), ("content", Lent::Array(vec![told]))])),
    }
    messages
}

pub const SUMMARIZE: &str = "Summarize the conversation so far for whoever carries on with it: every request the user \
made, in their words; what has been done and what is left to do; what the screen showed last; anything the user asked \
to keep in mind. Write only the summary, without calling a function.";
pub const SUMMARY_LEAD: &str = "Summary of the conversation before the steps that follow:\n";

/// The Responses API's function tools as chat tools, lent where they lie.
pub fn chat_tools(tools: &[Value]) -> Vec<Lent<'_>> {
    tools.iter().filter(|t| t.get("type").and_then(Value::as_str) == Some("function")).map(|t| {
        Lent::Object(vec![("type", Lent::Str("function")), ("function", Lent::Object(vec![
            ("name", Lent::Value(t.get("name").unwrap_or(&Value::Null))),
            ("description", or_empty(t.get("description"))),
            ("parameters", t.get("parameters").map_or(Lent::Object(vec![]), Lent::Value))]))])
    }).collect()
}

/// The request's body, written as json.dumps writes the request Python's ChatClient sends: the model, the messages
/// and the tools, then whether it thinks (an API in SWITCHED), the effort asked for, then whether the reply comes in
/// pieces.
pub fn request_body(model: &str, messages: &[Lent], tools: &[Lent], thinks: Option<bool>, effort: Option<&str>,
                    streams: bool) -> Vec<u8> {
    let mut body = vec![("model", Lent::Str(model)), ("messages", Lent::Items(messages)), ("tools", Lent::Items(tools))];
    if let Some(on) = thinks {
        body.push(("thinking", Lent::Object(vec![("type", Lent::Str(if on { "enabled" } else { "disabled" }))])));
    }
    if let Some(e) = effort {
        body.push(("reasoning_effort", Lent::Str(e)));
    }
    if streams {
        body.push(("stream", Lent::Value(&Value::Bool(true))));
        body.push(("stream_options", Lent::Object(vec![("include_usage", Lent::Value(&Value::Bool(true)))])));
    }
    dumps_lent(&Lent::Object(body), PLAIN).into_bytes()
}

/// Where a reply holds what the model thought, first found first: DeepSeek's (and llama-server's) reasoning_content,
/// then vLLM's and Ollama's reasoning.
pub const THOUGHT: [&str; 2] = ["reasoning_content", "reasoning"];

/// What a reply's message holds of the model's thinking: the field it is in, and the text.
fn thought_of(message: &Value) -> Option<(&'static str, &Value)> {
    THOUGHT.into_iter().find_map(|k| or(message, k).map(|t| (k, t)))
}

/// A reply's assistant message as items: itself, to go back whole, then what the planner reads from it.
pub fn reply_items(message: &Value) -> Vec<Value> {
    let mut items = vec![json!({"type": "chat", "message": message})];
    if let Some((_, Value::String(t))) = thought_of(message) {
        items.push(json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": t}], "derived": true}));
    }
    let words = match or(message, "content") {
        Some(Value::Array(parts)) => Value::String(parts.iter().filter(|c| c.is_object())
            .map(|c| c.get("text").and_then(Value::as_str).unwrap_or("")).collect()),
        Some(w) => w.clone(),
        None => json!(""),
    };
    if truthy(&words) {
        items.push(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": words}],
                          "derived": true}));
    }
    for tc in values::list(message, "tool_calls") {
        let f = or(tc, "function").cloned().unwrap_or(json!({}));
        items.push(json!({"type": "function_call", "call_id": tc.get("id").cloned().unwrap_or(json!("")),
                          "name": f.get("name").cloned().unwrap_or(json!("")),
                          "arguments": or(&f, "arguments").cloned().unwrap_or(json!("{}")), "derived": true}));
    }
    items
}

/// The most tool calls a reply is taken to make: a call numbered past them is a broken reply, not that many calls
/// made room for (each number below one is a call of its own, so a number alone could fill the memory).
pub const CALLS_MOST: usize = 1024;

/// `piece` put after the string `slot` holds (or in its place, where it holds none): no copy of what it held.
fn append(slot: &mut Value, piece: &str) {
    match slot {
        Value::String(had) => had.push_str(piece),
        other => *other = Value::String(piece.to_string()),
    }
}

/// A piece of a streamed reply put onto the message it is a piece of, and told: each call's by its number. A tool call
/// numbered CALLS_MOST or more is a Broken reply.
fn join(message: &mut Map<String, Value>, delta: &Map<String, Value>, grew: Option<Grew>) -> Result<(), api::Error> {
    let tell = |piece: Piece| {
        if let Some(g) = grew {
            g(piece);
        }
    };
    for (key, piece) in delta {
        if key == "tool_calls" {
            if !message.contains_key("tool_calls") {
                message.insert("tool_calls".into(), json!([]));
            }
            let Some(Value::Array(calls)) = message.get_mut("tool_calls") else { continue };
            for p in piece.as_array().into_iter().flatten() {
                let i = match p.get("index").and_then(Value::as_u64) {
                    Some(i) => i.min(usize::MAX as u64) as usize,
                    None if p.get("index").is_some_and(|x| !x.is_null()) => continue,
                    None => if or(p, "id").is_some() || calls.is_empty() { calls.len() } else { calls.len() - 1 },
                };   // some give each call whole and leave its place out
                if i >= CALLS_MOST {
                    return Err(api::Error::Broken(format!("a tool call numbered {i}: no reply makes that many")));
                }
                while calls.len() <= i {
                    calls.push(json!({"type": "function", "function": {"name": "", "arguments": ""}}));
                }
                let call = calls[i].as_object_mut().expect("a call is an object");
                for (k, v) in p.as_object().into_iter().flatten() {
                    if k != "index" && k != "function" && truthy(v) {
                        call.insert(k.clone(), v.clone());
                    }
                }
                let f = or(p, "function").unwrap_or(&Value::Null);
                let fn_name = f.get("name").filter(|n| truthy(n)).and_then(Value::as_str);
                let slot = call.entry("function").or_insert_with(|| json!({"name": "", "arguments": ""}));
                if let Some(name) = fn_name {
                    if !slot.get("name").is_some_and(truthy) {
                        slot["name"] = json!(name);
                        tell(Piece::Tool(i, name));
                    }
                }
                if let Some(args) = f.get("arguments").filter(|a| truthy(a)).and_then(Value::as_str) {
                    append(&mut slot["arguments"], args);
                    tell(Piece::Call(i, args));
                }
            }
        } else if let (Value::String(s), false) = (piece, key == "role") {
            append(message.entry(key.clone()).or_insert(Value::Null), s);
            if key == "content" && !s.is_empty() {
                tell(Piece::Text(s));
            }
        } else if !piece.is_null() {
            message.insert(key.clone(), piece.clone());
        }
    }
    Ok(())
}

/// The thinking a streamed reply has given, in tokens, counted as it comes (its usage comes last): each piece one
/// token at least, and at least what its characters come to at the ratio DeepSeek documents (api-docs.deepseek.com/
/// quick_start/token_usage: "1 English character ≈ 0.3 token. 1 Chinese character ≈ 0.6 token"; any character past
/// ASCII counted as a Chinese one), so a piece that holds several tokens is not counted as one: high rather than low.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thought {
    pub pieces: i64,
    tenths: i64,                // tenths of a token, by the characters
}

impl Thought {
    pub fn add(&mut self, piece: &str) {
        if !piece.is_empty() {
            self.pieces += 1;
            self.tenths += piece.chars().map(|c| if c.is_ascii() { 3 } else { 6 }).sum::<i64>();
        }
    }

    pub fn tokens(&self) -> i64 {
        self.pieces.max((self.tenths + 9) / 10)
    }
}

/// A streamed reply as it would come in one piece, and the seconds until its first. One that ends without saying why
/// fails: what came of a reply cut off is never taken for the reply. `grew`: see reply::Client; once `stop` is set
/// the rest is not read (Dropped).
pub fn whole(chunks: impl IntoIterator<Item = Result<Value, api::Error>>, began: Instant, grew: Option<Grew>,
             stop: Option<&Stop>) -> Result<(Value, f64), api::Error> {
    taken(chunks, began, grew, stop, 0).map(|(resp, first, _)| (resp, first))
}

/// whole, with the thinking the reply gave; and with a `cap` (0: none), a reply whose thinking reaches that many tokens
/// before its words or calls begin is read no further: what came of it is the reply, its finish_reason OVERTHOUGHT,
/// and no usage. Its stream, let go unread to its end, closes its connection, and the server stops writing it.
pub fn taken(chunks: impl IntoIterator<Item = Result<Value, api::Error>>, began: Instant, grew: Option<Grew>,
             stop: Option<&Stop>, cap: i64) -> Result<(Value, f64, Thought), api::Error> {
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    let mut finish = Value::Null;
    let mut out = Map::new();
    let mut first = 0.0;
    let mut thought = Thought::default();
    for chunk in chunks {
        let chunk = chunk?;
        if stop.is_some_and(Stop::is_set) {
            return Err(api::Error::Dropped("given up while its reply was coming".into()));
        }
        if chunk.get("error").is_some_and(truthy) {
            return Err(api::Error::Api(api::ApiError::new(200, &values::dumps(&chunk), "")));
        }
        if first == 0.0 {
            first = began.elapsed().as_secs_f64();
        }
        for k in ["id", "model", "usage"] {
            if let Some(v) = or(&chunk, k) {
                out.insert(k.into(), v.clone());
            }
        }
        if let Some(c) = values::list(&chunk, "choices").first() {
            if let Some(f) = or(c, "finish_reason") {
                finish = f.clone();
            }
            let delta = or(c, "delta").and_then(Value::as_object).cloned().unwrap_or_default();
            for key in THOUGHT {
                thought.add(delta.get(key).and_then(Value::as_str).unwrap_or(""));
            }
            join(&mut message, &delta, grew)?;
        }
        let answering = ["content", "tool_calls"].iter().any(|k| message.get(*k).is_some_and(truthy));
        if cap > 0 && thought.tokens() >= cap && !answering && !truthy(&finish) {
            finish = json!(OVERTHOUGHT);
            break;
        }
    }
    if !truthy(&finish) {
        return Err(api::Error::Cut("the reply was cut off before it ended".into()));
    }
    out.insert("choices".into(), json!([{"message": message, "finish_reason": finish}]));
    Ok((Value::Object(out), first, thought))
}

/// A reply's JSON without its null fields, as it goes back in the next request.
fn clean(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().filter(|(_, x)| !x.is_null()).map(|(k, x)| (k.clone(), clean(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(clean).collect()),
        other => other.clone(),
    }
}

/// How a reply cut off at the thinking cap is asked for again: thinking off, its thinking so far told as the draft
/// (draft_of), with the request's newest screenshot (Picture), or without it (Bare: the screenshot less to read anew),
/// and with it after all when the reply names no clear target (ChatClient::sure).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Reask {
    #[default]
    Picture,
    Bare,
}

/// Whether a reply asked for without the newest screenshot names clearly what it acts on, given the draft it was asked
/// with (the planner's format knows its actions: kalino's planner_for gives its own).
pub type Sure = Arc<dyn Fn(&[Value], &str) -> bool + Send + Sync>;

/// A request as ask was given it: the instructions and items its messages are made of, and its functions as chat
/// tools.
struct Request<'a> {
    instructions: &'a str,
    items: &'a [Value],
    tools: Vec<Lent<'a>>,
}

/// The first of the replies a reply was asked for in place of (its before, and theirs): where one before them all goes.
fn first_of(r: &mut Reply) -> &mut Reply {
    match r.before {
        Some(ref mut b) => first_of(b),
        None => r,
    }
}

/// What came of one request (ChatClient::once): the API's answer, the seconds it took and those until it began, its
/// tokens (prompt not read from the cache, prompt read from it, output), and for a reply cut off at the thinking cap,
/// what came of asking for it again without thinking.
struct Came {
    resp: Value,
    took: f64,
    first: f64,
    tokens: (i64, i64, i64),
    again: Option<Result<Reply, Error>>,
}

pub struct ChatClient {
    pub model: String,
    pub key: String,
    pub url: String,
    pub ledger: Option<Ledger>,       // counts each call against the cap; None for a server that is free or bills the user
    pub timeout: f64,
    pub switch: bool,                 // the API switches thinking with a field of its own (an API in SWITCHED)
    /// Tokens a reply may think (0: no cap): one whose thinking reaches them before its words or calls begin is cut
    /// off there and asked for again without thinking. Only an API that switches thinking off (switch) is held to it;
    /// a reply under it comes in pieces, to be counted as it comes.
    pub think_cap: i64,
    /// How a reply cut off at the cap is asked for again; and, without the screenshot, whether its reply is sure of
    /// its target (None: it is).
    pub reask: Reask,
    pub sure: Option<Sure>,
    streams: AtomicBool,              // the reply comes in pieces, told as they come, and given up it is cut off
    without: Mutex<HashSet<String>>,  // request fields the provider turned down once
    efforts: Mutex<HashMap<String, String>>,      // an effort the model turned down -> the one it takes instead
}

impl ChatClient {
    pub fn new(model: &str, key: &str, url: &str, ledger: Option<Ledger>, timeout: f64, streams: bool) -> ChatClient {
        ChatClient { model: model.into(), key: key.into(), url: url.into(), ledger, timeout, switch: false, think_cap: 0,
                     reask: Reask::Picture, sure: None, streams: AtomicBool::new(streams), without: Mutex::default(),
                     efforts: Mutex::default() }
    }

    /// Whether replies are asked for in pieces.
    pub fn streams(&self) -> bool {
        self.streams.load(Ordering::SeqCst)
    }

    /// The key, when there is one: a server that asks for none (one of the user's own, an API defined without one) is
    /// sent no key at all.
    fn headers(&self) -> Vec<Header> {
        if self.key.is_empty() { vec![] } else { vec![("Authorization".into(), format!("Bearer {}", self.key))] }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.url.trim_end_matches('/'))
    }

    /// The models the API serves, by name, sorted.
    pub fn models(&self) -> Result<Vec<String>, Error> {
        let got = api::get(&self.endpoint("/models"), &self.headers(), self.timeout, 1)?;
        let mut names: Vec<String> = values::list(&got, "data").iter().filter(|m| or(m, "id").is_some())
            .map(|m| match &m["id"] { Value::String(s) => s.clone(), other => values::dumps(other) })
            .map(|id| id.strip_prefix("models/").map(str::to_string).unwrap_or(id)).collect();
        names.sort();
        Ok(names)
    }

    /// One request; the ledger refuses it before it goes when the cap is spent, or the model has no prices to count
    /// it by. `stop` and `grew`: see reply::Client. They need a reply that comes in pieces (streams), and one that is
    /// paid for is read to its end all the same (what it cost comes last), but for one whose thinking runs to the
    /// thinking cap (think_cap): that is cut off there and asked for again without thinking (once).
    pub fn ask(&self, instructions: &str, items: &[Value], tools: &[Value], effort: &str, stop: Option<&Stop>,
               grew: Option<Grew>) -> Result<Reply, Error> {
        let request = Request { instructions, items, tools: chat_tools(tools) };
        let cap = if self.switch && effort != LEAST { self.think_cap.max(0) } else { 0 };
        self.once(&request, effort, cap, None, stop, grew)
    }

    /// One request, counted on its own, with a draft told after the rest of its last user message and, if bare, its
    /// pictures left out (drafted; None for neither). A reply whose thinking reached `cap` tokens (0: no cap) is asked
    /// for again without thinking within its count, the thinking it gave told as the draft (draft_of), as `reask`
    /// says (again): the reply asked for again, its own count apart, is the request's, with those before it in its
    /// place as its before. What goes back in the next request is the request as it was, and the reply carrying the
    /// thinking the first gave as its own (a request with tools is turned down when an earlier reply in it lacks its
    /// reasoning_content: api-docs.deepseek.com/guides/thinking_mode, "Tool Calls").
    ///
    /// What a reply cut off cost: no usage came with it (that comes last), so it is estimated once the one asked for
    /// again is back, while what was set aside for the first stays set aside: its prompt as the second reports it
    /// (the same messages, and the draft: a little more), every token at the input price, what it read from the cache
    /// being untold (the second, which does not think, reads another cache); its output as the thinking received
    /// (Thought, high rather than low; the few tokens the server writes before it sees the connection go are far fewer
    /// than counting the prompt whole adds). With no reply asked for again with the screenshot (given up meanwhile,
    /// refused at the cap, failed, or bare and sure), nothing tells its whole prompt, and it is counted at what was set
    /// aside for it, as any call that tells no usage.
    fn once(&self, request: &Request, effort: &str, cap: i64, draft: Option<(&str, bool)>, stop: Option<&Stop>,
            grew: Option<Grew>) -> Result<Reply, Error> {
        let (said, bare) = draft.unwrap_or(("", false));
        let messages = drafted(messages(request.instructions, request.items), said, bare);
        let free = self.ledger.is_none();
        let paid = counted(self.ledger.as_ref(), &self.model, |call| {
            let (resp, took, first, thought) = self.exchange(&messages, &request.tools, effort, cap, grew,
                                                             if free { stop } else { None })?;
            let choice = values::list(&resp, "choices").first().cloned().unwrap_or(json!({}));
            if or(&choice, "finish_reason").and_then(Value::as_str) != Some(OVERTHOUGHT) {
                let u = or(&resp, "usage").cloned().unwrap_or(json!({}));
                let mut cached = count(or(&values::object(&u, "prompt_tokens_details").into(), "cached_tokens"));
                if cached == 0 {
                    cached = count(or(&u, "prompt_cache_hit_tokens"));          // DeepSeek's own
                }
                let prompt = count(or(&u, "prompt_tokens"));
                // Some count what the model thought in the total alone; it is paid for as output all the same.
                let out = count(or(&u, "completion_tokens")).max(count(or(&u, "total_tokens")) - prompt);
                call.used(prompt - cached, out, 0, cached);
                return Ok(Came { resp, took, first, tokens: (prompt - cached, cached, out), again: None });
            }
            let thinking = choice.get("message").and_then(thought_of).and_then(|(_, t)| t.as_str()).unwrap_or("");
            let again = self.again(request, &draft_of(cap, thinking), stop, grew);
            // asked for again with the screenshot: what the first's whole prompt came to
            let whole = again.as_ref().ok().filter(|r| self.reask == Reask::Picture || r.before.is_some());
            let prompt = whole.map_or(0, Reply::prompt_tokens);
            if whole.is_some() {
                call.used(prompt, thought.tokens(), 0, 0);
            }
            Ok(Came { resp, took, first, tokens: (prompt, 0, thought.tokens()), again: Some(again) })
        });
        let (came, cost) = paid.map_err(as_account)?;
        let Came { resp, took, first, tokens: (fresh, cached, out), again } = came;
        let choice = values::list(&resp, "choices").first().cloned().unwrap_or(json!({}));
        let ended = or(&choice, "finish_reason").and_then(Value::as_str).unwrap_or("").to_string();
        let message = clean(&or(&choice, "message").cloned().unwrap_or(json!({})));
        let reply = Reply {
            content: reply_items(&message),
            stop: if ended == "length" { "max_output_tokens".into() } else { ended },
            input_tokens: fresh,
            cache_write: 0,
            cache_read: cached,
            output_tokens: out,
            cost,
            seconds: took,
            first,
            request_id: or(&resp, "id").and_then(Value::as_str).unwrap_or("").into(),
            model: or(&resp, "model").and_then(Value::as_str).unwrap_or("").into(),
            before: None,
        };
        let Some(again) = again else { return Ok(reply) };
        let mut r = again?;                             // the reply cut off is counted; no second reply, no reply
        if let (Some((key, thought)), Some(Value::Object(said))) =
            (thought_of(&message), r.content.first_mut().and_then(|chat| chat.get_mut("message"))) {
            if !THOUGHT.iter().any(|k| said.get(*k).is_some_and(truthy)) {
                said.insert(key.into(), thought.clone());
            }
        }
        first_of(&mut r).before = Some(Box::new(reply));
        Ok(r)
    }

    /// A reply cut off at the cap asked for again without thinking, `draft` told, as `reask` says: with the newest
    /// screenshot; or without it, and with it after all when the reply is not sure of its target (sure), the one
    /// without it then before it (stop UNSURE). Not asked for once given up. The one without the screenshot is not
    /// told as it comes (`grew`): what is told of a reply may be acted on as it is read, before it is found unsure.
    fn again(&self, request: &Request, draft: &str, stop: Option<&Stop>, grew: Option<Grew>) -> Result<Reply, Error> {
        let given_up = || Err(Error::Api(api::Error::Dropped("given up while its reply was coming".into())));
        if stop.is_some_and(Stop::is_set) {
            return given_up();
        }
        if self.reask == Reask::Picture {
            return self.once(request, LEAST, 0, Some((draft, false)), stop, grew);
        }
        let mut bare = self.once(request, LEAST, 0, Some((draft, true)), stop, None)?;
        if self.sure.as_ref().is_none_or(|sure| sure(&bare.content, draft)) {
            return Ok(bare);
        }
        if stop.is_some_and(Stop::is_set) {
            return given_up();
        }
        bare.stop = UNSURE.into();
        let mut r = self.once(request, LEAST, 0, Some((draft, false)), stop, grew)?;
        r.before = Some(Box::new(bare));
        Ok(r)
    }

    /// The API's answer, the seconds it took and those until it began, and the thinking it gave as it came (none for
    /// a reply that came whole). An effort level the model does not take gives way to the nearest one it names, and
    /// one it names none for is left out from then on; an API that turns down replies in pieces is asked for them
    /// whole, then even under a cap. An API that switches thinking (`switch`) is told to think but for the least
    /// effort, and asked for none then. Under a `cap` (0: none) the reply comes in pieces, and one whose thinking
    /// reaches the cap is cut off there (taken).
    fn exchange(&self, messages: &[Lent], tools: &[Lent], effort: &str, cap: i64, grew: Option<Grew>,
                stop: Option<&Stop>) -> Result<(Value, f64, f64, Thought), Error> {
        let url = self.endpoint("/chat/completions");
        let thinks = self.switch.then_some(effort != LEAST);
        for left in (0..4).rev() {
            let asked_effort = (!effort.is_empty() && thinks != Some(false)
                                && !lock(&self.without).contains("reasoning_effort"))
                .then(|| lock(&self.efforts).get(effort).cloned().unwrap_or_else(|| effort.into()));
            let t0 = Instant::now();
            let streams = (self.streams() || cap > 0) && !lock(&self.without).contains("stream");
            let body = request_body(&self.model, messages, tools, thinks, asked_effort.as_deref(), streams);
            let got = if streams {
                // Given up (`stop`, a free reply's alone), its connection is shut at once: the server stops writing.
                api::Stream::under_body(&url, &body, &self.headers(), self.timeout, 1, stop).and_then(|mut s| {
                    match s.whole()? {
                        Some(resp) => Ok((resp, 0.0, Thought::default())),    // one that takes no notice of `stream`
                        None => taken(std::iter::from_fn(|| s.next().transpose()), t0, grew, stop, cap),
                    }
                })
            } else {
                api::post_body(&url, &body, &self.headers(), self.timeout, 1).map(|r| (r, 0.0, Thought::default()))
            };
            drop(body);                                 // sent: not held while the reply is read
            let e = match got {
                Ok((resp, first, thought)) => {
                    let took = t0.elapsed().as_secs_f64();
                    return Ok((resp, took, if first == 0.0 { took } else { first }, thought));
                }
                Err(api::Error::Api(e)) => e,
                Err(other) => return Err(other.into()),
            };
            if left > 0 && e.status == 400 && streams && e.text.to_lowercase().contains("stream") {
                self.streams.store(false, Ordering::SeqCst);
                lock(&self.without).insert("stream".into());
                continue;
            }
            let Some(asked_effort) = asked_effort else { return Err(api::Error::Api(e).into()) };
            if left == 0 || e.status != 400 {
                return Err(api::Error::Api(e).into());
            }
            let instead = effort_instead(&e.text, &asked_effort);
            if !instead.is_empty() && instead != asked_effort {
                lock(&self.efforts).insert(effort.into(), instead);
            } else if e.text.to_lowercase().contains("reasoning") {
                lock(&self.without).insert("reasoning_effort".into());
            } else {
                return Err(api::Error::Api(e).into());
            }
        }
        unreachable!("the last try returns")
    }

    /// A summary of a conversation (`items`, as a request carries them), written by the model: the reply, and the user
    /// message that takes the place of `items` in the requests after it ([] when the model wrote none, called a
    /// function instead, or was cut off: half a summary would lose the rest for good).
    pub fn summary(&self, instructions: &str, items: &[Value], tools: &[Value], effort: &str)
                   -> Result<(Reply, Vec<Value>), Error> {
        let mut all = items.to_vec();
        all.push(json!({"role": "user", "content": [{"type": "input_text", "text": SUMMARIZE}]}));
        let r = self.ask(instructions, &all, tools, effort, None, None)?;
        let words: String = r.content.iter().filter(|i| i.get("type").and_then(Value::as_str) == Some("message"))
            .flat_map(|i| values::list(i, "content").iter().map(|c| c.get("text").and_then(Value::as_str).unwrap_or("")))
            .collect::<String>().trim().to_string();
        let called = r.content.iter().any(|i| i.get("type").and_then(Value::as_str) == Some("function_call"));
        if words.is_empty() || CUT_SHORT.contains(&r.stop.as_str()) || called {
            return Ok((r, vec![]));
        }
        let head = json!({"role": "user", "content": [{"type": "input_text", "text": format!("{SUMMARY_LEAD}{words}")}]});
        Ok((r, vec![head]))
    }
}

/// The Responses API's arguments by name: instructions, items, tools, effort.
fn items_asked(asked: &Asked) -> (&str, &[Value], &[Value], &str) {
    let list = |k: &str| asked.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    (asked.get("instructions").and_then(Value::as_str).unwrap_or(""), list("items"), list("tools"),
     asked.get("effort").and_then(Value::as_str).unwrap_or(""))
}

impl Client for ChatClient {
    fn model(&self) -> &str {
        &self.model
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn ledger(&self) -> Option<&Ledger> {
        self.ledger.as_ref()
    }

    fn send(&self, asked: &Asked, stop: Option<&Stop>, grew: Option<Grew>) -> Result<Reply, Error> {
        let (instructions, items, tools, effort) = items_asked(asked);
        self.ask(instructions, items, tools, effort, stop, grew)
    }

    fn compact(&self, asked: &Asked) -> Result<(Reply, Vec<Value>), Error> {
        let (instructions, items, tools, effort) = items_asked(asked);
        self.summary(instructions, items, tools, effort)
    }

    fn connect(&self) {
        api::connect(&self.url, 20.0);
    }

    /// Asked for in pieces (streams, or under a thinking cap), until the API turned pieces down.
    fn pieces(&self) -> bool {
        (self.streams() || self.switch && self.think_cap > 0) && !lock(&self.without).contains("stream")
    }
}
