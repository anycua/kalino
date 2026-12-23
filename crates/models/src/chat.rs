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

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use kalino_base::json::{dumps_lent, Lent, PLAIN};
use kalino_base::py::truthy;
use serde_json::{json, Map, Value};

use crate::api::{self, lock, Header, Stop};
use crate::reply::{as_account, effort_instead, Asked, Client, Error, Grew, Reply, CUT_SHORT, LEAST};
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

fn part(c: &Value) -> Lent<'_> {
    if c.get("type").and_then(Value::as_str) == Some("input_image") {
        return Lent::Object(vec![("type", Lent::Str("image_url")),
                                 ("image_url", Lent::Object(vec![("url", or_empty(c.get("image_url")))]))]);
    }
    Lent::Object(vec![("type", Lent::Str("text")), ("text", or_empty(c.get("text")))])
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

/// A reply's assistant message as items: itself, to go back whole, then what the planner reads from it.
pub fn reply_items(message: &Value) -> Vec<Value> {
    let mut items = vec![json!({"type": "chat", "message": message})];
    let thought = or(message, "reasoning_content").or_else(|| or(message, "reasoning"));
    if let Some(Value::String(t)) = thought {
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

/// A piece of a streamed reply put onto the message it is a piece of. A tool call numbered CALLS_MOST or more is a
/// Broken reply.
fn join(message: &mut Map<String, Value>, delta: &Map<String, Value>, grew: Option<Grew>) -> Result<(), api::Error> {
    let tell = |kind: &str, piece: &str| {
        if let Some(g) = grew {
            g(kind, piece);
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
                let f = or(p, "function").cloned().unwrap_or(json!({}));
                let fn_name = f.get("name").filter(|n| truthy(n)).and_then(Value::as_str);
                let slot = call.entry("function").or_insert_with(|| json!({"name": "", "arguments": ""}));
                if let Some(name) = fn_name {
                    if !slot.get("name").is_some_and(truthy) {
                        slot["name"] = json!(name);
                        tell("tool", name);
                    }
                }
                if let Some(args) = f.get("arguments").filter(|a| truthy(a)).and_then(Value::as_str) {
                    let had = slot.get("arguments").and_then(Value::as_str).unwrap_or("").to_string();
                    slot["arguments"] = json!(had + args);
                    tell("call", args);
                }
            }
        } else if let (Value::String(s), false) = (piece, key == "role") {
            let had = message.get(key).and_then(Value::as_str).unwrap_or("").to_string();
            message.insert(key.clone(), Value::String(had + s));
            if key == "content" && !s.is_empty() {
                tell("text", s);
            }
        } else if !piece.is_null() {
            message.insert(key.clone(), piece.clone());
        }
    }
    Ok(())
}

/// A streamed reply as it would come in one piece, and the seconds until its first. One that ends without saying why
/// fails: what came of a reply cut off is never taken for the reply. `grew`: see reply::Client; once `stop` is set
/// the rest is not read (Dropped).
pub fn whole(chunks: impl IntoIterator<Item = Result<Value, api::Error>>, began: Instant, grew: Option<Grew>,
             stop: Option<&Stop>) -> Result<(Value, f64), api::Error> {
    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    let mut finish = Value::Null;
    let mut out = Map::new();
    let mut first = 0.0;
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
            join(&mut message, &delta, grew)?;
        }
    }
    if !truthy(&finish) {
        return Err(api::Error::Cut("the reply was cut off before it ended".into()));
    }
    out.insert("choices".into(), json!([{"message": message, "finish_reason": finish}]));
    Ok((Value::Object(out), first))
}

/// A reply's JSON without its null fields, as it goes back in the next request.
fn clean(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().filter(|(_, x)| !x.is_null()).map(|(k, x)| (k.clone(), clean(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(clean).collect()),
        other => other.clone(),
    }
}

pub struct ChatClient {
    pub model: String,
    pub key: String,
    pub url: String,
    pub ledger: Option<Ledger>,       // counts each call against the cap; None for a server that is free or bills the user
    pub timeout: f64,
    pub switch: bool,                 // the API switches thinking with a field of its own (an API in SWITCHED)
    streams: AtomicBool,              // the reply comes in pieces, told as they come, and given up it is cut off
    without: Mutex<HashSet<String>>,  // request fields the provider turned down once
    efforts: Mutex<HashMap<String, String>>,      // an effort the model turned down -> the one it takes instead
}

impl ChatClient {
    pub fn new(model: &str, key: &str, url: &str, ledger: Option<Ledger>, timeout: f64, streams: bool) -> ChatClient {
        ChatClient { model: model.into(), key: key.into(), url: url.into(), ledger, timeout, switch: false,
                     streams: AtomicBool::new(streams), without: Mutex::default(), efforts: Mutex::default() }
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
    /// paid for is read to its end all the same: what it cost comes last.
    pub fn ask(&self, instructions: &str, items: &[Value], tools: &[Value], effort: &str, stop: Option<&Stop>,
               grew: Option<Grew>) -> Result<Reply, Error> {
        let (messages, tools) = (messages(instructions, items), chat_tools(tools));
        let free = self.ledger.is_none();
        let paid = counted(self.ledger.as_ref(), &self.model, |call| {
            let (resp, took, first) = self.exchange(&messages, &tools, effort, grew, if free { stop } else { None })?;
            let u = or(&resp, "usage").cloned().unwrap_or(json!({}));
            let mut cached = count(or(&values::object(&u, "prompt_tokens_details").into(), "cached_tokens"));
            if cached == 0 {
                cached = count(or(&u, "prompt_cache_hit_tokens"));          // DeepSeek's own
            }
            let prompt = count(or(&u, "prompt_tokens"));
            // Some count what the model thought in the total alone; it is paid for as output all the same.
            let out = count(or(&u, "completion_tokens")).max(count(or(&u, "total_tokens")) - prompt);
            call.used(prompt - cached, out, 0, cached);
            Ok((resp, took, first, prompt, cached, out))
        });
        let ((resp, took, first, prompt, cached, out), cost) = paid.map_err(as_account)?;
        let choice = values::list(&resp, "choices").first().cloned().unwrap_or(json!({}));
        let ended = or(&choice, "finish_reason").and_then(Value::as_str).unwrap_or("").to_string();
        let message = clean(&or(&choice, "message").cloned().unwrap_or(json!({})));
        Ok(Reply {
            content: reply_items(&message),
            stop: if ended == "length" { "max_output_tokens".into() } else { ended },
            input_tokens: prompt - cached,
            cache_write: 0,
            cache_read: cached,
            output_tokens: out,
            cost,
            seconds: took,
            first,
            request_id: or(&resp, "id").and_then(Value::as_str).unwrap_or("").into(),
            model: or(&resp, "model").and_then(Value::as_str).unwrap_or("").into(),
        })
    }

    /// The API's answer, the seconds it took and those until it began. An effort level the model does not take gives
    /// way to the nearest one it names, and one it names none for is left out from then on; an API that turns down
    /// replies in pieces is asked for them whole. An API that switches thinking (`switch`) is told to think but for the
    /// least effort, and asked for none then.
    fn exchange(&self, messages: &[Lent], tools: &[Lent], effort: &str, grew: Option<Grew>, stop: Option<&Stop>)
                -> Result<(Value, f64, f64), Error> {
        let url = self.endpoint("/chat/completions");
        let thinks = self.switch.then_some(effort != LEAST);
        for left in (0..4).rev() {
            let asked_effort = (!effort.is_empty() && thinks != Some(false)
                                && !lock(&self.without).contains("reasoning_effort"))
                .then(|| lock(&self.efforts).get(effort).cloned().unwrap_or_else(|| effort.into()));
            let t0 = Instant::now();
            let streams = self.streams();
            let body = request_body(&self.model, messages, tools, thinks, asked_effort.as_deref(), streams);
            let got = if streams {
                // Given up (`stop`, a free reply's alone), its connection is shut at once: the server stops writing.
                api::Stream::under_body(&url, &body, &self.headers(), self.timeout, 1, stop).and_then(|mut s| {
                    match s.whole()? {
                        Some(resp) => Ok((resp, 0.0)),          // one that takes no notice of `stream`
                        None => whole(std::iter::from_fn(|| s.next().transpose()), t0, grew, stop),
                    }
                })
            } else {
                api::post_body(&url, &body, &self.headers(), self.timeout, 1).map(|r| (r, 0.0))
            };
            drop(body);                                 // sent: not held while the reply is read
            let e = match got {
                Ok((resp, first)) => {
                    let took = t0.elapsed().as_secs_f64();
                    return Ok((resp, took, if first == 0.0 { took } else { first }));
                }
                Err(api::Error::Api(e)) => e,
                Err(other) => return Err(other.into()),
            };
            if left > 0 && e.status == 400 && streams && e.text.to_lowercase().contains("stream") {
                self.streams.store(false, Ordering::SeqCst);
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
}
