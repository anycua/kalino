//! Planner on Claude through Anthropic's API, in Anthropic's own computer-use loop (computer_toolset_20260801).
//!
//! The toolset goes in the request's tools; Claude answers with calls to the toolset's members (left_click, type, key,
//! scroll ...), often several in one reply, which run in order as one action. The next request answers each call with
//! a tool_result, the last one carrying the screenshot after them. A reply with no call is Claude's last word to the
//! user. Replies go back as they came, thinking blocks included: the API checks them against the conversation they
//! were made in. The desktop does not report where the pointer is, so cursor_position is switched off; hold_key runs
//! as key_down, wait, key_up. The rest is every hosted planner's (hosted).

use crate::brief::{click_of, closer, identity, shortcuts_said, int_of, number, open_app, open_app_tool, own_tools, point_at,
                   stay_quiet_tool, wait_seconds, Failed, Machine, ALONGSIDE_TEXT, BATCH_TEXT, LOOK_FIRST, NOTHING_THERE,
                   SPEECH_TEXT, WATCH_TEXT};
use crate::hosted::{decided, Context, Format, ToolCall};
use kalino_base::json::{self as pyjson, WIRE};
use kalino_base::protocol::{Decision, Json, Observation, Step};
use kalino_base::{keys, py};
use kalino_models::api::Stop;
use kalino_models::reply::{Asked, Client, Error, Reply, CUT_SHORT};
use serde_json::{json, Value};

pub fn tools_base() -> Vec<Value> {
    vec![json!({"type": "computer_toolset_20260801", "configs": {"cursor_position": {"enabled": false}}})]
}

/// The toolset's members this planner runs beside the clicks (brief's CLICKS) and its own calls. A model may still
/// call another name (the toolset's own, "computer"): that call runs nothing, and its result says there is no such tool.
const MOVES: [&str; 10] = ["left_click_drag", "mouse_move", "left_mouse_down", "left_mouse_up", "scroll", "type", "key",
                           "hold_key", "wait", "screenshot"];

/// Whether this planner runs a call of this name.
pub fn member(name: &str) -> bool {
    kalino_base::protocol::LOCAL_TOOLS.contains(&name) || click_of(name).is_some() || MOVES.contains(&name) || name == open_app_tool().name || name == stay_quiet_tool().name
}

/// The request's thinking setting. With thinking off: Haiku 5.5 takes it disabled; Sonnet 5.5 refuses that and thinks
/// only between tool calls instead; Opus 5.5 and Fable always think, so they keep adaptive thinking.
pub fn thinking_for(model: &str, think: &str) -> Value {
    let on = json!({"type": "adaptive", "display": "summarized"});
    if think != "off" {
        return on;
    }
    if model.contains("sonnet-5-5") {
        return json!({"type": "between_tools"});
    }
    if model.contains("opus-5-5") || model.contains("fable") || model.contains("mythos") {
        return on;
    }
    json!({"type": "disabled"})
}

/// The system prompt; the API puts its own computer-use instructions ahead of it. The model is told it is Kalino (based
/// on the model it runs on, `runs_on`, when the planner knows that) and the computer it drives.
pub fn claude_system(today: &str, spoken: bool, machine: &Machine, alongside: bool, runs_on: &str) -> String {
    let mut s = format!("You are {}, and you operate {} for the user. What they say is a request to carry out on it: do \
                         it yourself with the computer tool.\nThe current date is {today}.\n{WATCH_TEXT}\n{BATCH_TEXT}\n\
                         When the task is done, or cannot be done, reply in one short sentence without calling a tool.",
                        identity(runs_on), machine.called());
    let said = shortcuts_said(machine);
    if !said.is_empty() {
        s += &format!("\n{said}");
    }
    if spoken {
        s += &format!("\n\n{SPEECH_TEXT}");
        if alongside {
            s += &format!("\n\n{ALONGSIDE_TEXT}");
        }
    }
    s
}

/// A reply's calls; one to a tool Claude was not given says so.
pub fn tool_calls(content: &[Value]) -> Vec<ToolCall> {
    content.iter().filter(|b| b["type"] == "tool_use").map(|b| {
        let named = b.get("name").cloned().unwrap_or(json!(""));
        let name = py::str_of(&named);
        let fault = if member(&name) { String::new() } else {
            format!("There is no tool named {}; nothing was done for this call.", py::repr(&named)) };
        ToolCall { args: b.get("input").and_then(Value::as_object).cloned().unwrap_or_default(),
                   raw: b.as_object().cloned().unwrap_or_default(), name, fault }
    }).collect()
}

/// The core's decision for one reply, points scaled from the screenshot to the screen by (sx, sy).
pub fn claude_decision(content: &[Value], sx: f64, sy: f64, width: f64, height: f64) -> Result<Decision, Failed> {
    let words: Vec<String> = content.iter().filter(|b| b["type"] == "text")
        .map(|b| b.get("text").map_or(String::new(), py::str_of)).collect();
    decided("Claude", words.join("\n").trim(), &tool_calls(content), |c| steps(&c.name, &c.args, sx, sy, width, height))
}

fn step(kind: &str, args: Json) -> Step {
    Step { kind: kind.into(), args, ..Step::default() }
}

/// One call as the steps it runs; none for one that changes nothing on the screen (screenshot).
fn steps(name: &str, inp: &Json, sx: f64, sy: f64, width: f64, height: f64) -> Result<Vec<Step>, Failed> {
    let point = |key: &str| -> Result<Json, Failed> {
        match inp.get(key).and_then(Value::as_array) {
            Some(xy) if xy.len() >= 2 => point_at(xy.first(), xy.get(1), sx, sy, width, height),
            _ => Ok(Json::new()),
        }
    };
    let hold: Json = match inp.get("text").filter(|t| py::truthy(t)) {
        Some(t) if name != "type" => Json::from_iter([("hold".to_string(), json!(keys::combo(&py::str_of(t))))]),
        _ => Json::new(),
    };
    let text = |k: &str, default: &str| inp.get(k).map_or(default.to_string(), py::str_of);
    if let Some((button, count)) = click_of(name) {
        let mut args = point("coordinate")?;
        args.insert("button".into(), json!(button));
        args.insert("count".into(), json!(count));
        args.extend(hold);
        return Ok(vec![step("click", args)]);
    }
    Ok(match name {
        "left_click_drag" => vec![step("move", point("start_coordinate")?), step("drag", point("coordinate")?)],
        "mouse_move" => vec![step("move", point("coordinate")?)],
        "left_mouse_down" => vec![step("mouse_down", point("coordinate")?)],
        "left_mouse_up" => vec![step("mouse_up", point("coordinate")?)],
        "scroll" => {
            let way = text("scroll_direction", "down").to_lowercase();
            let n = int_of(number(inp.get("scroll_amount"), 3.0))?;
            let mut args = Json::new();
            args.insert("amount".into(), json!(if way == "up" || way == "right" { n } else { n.saturating_neg() }));
            args.insert("axis".into(), json!(if way == "left" || way == "right" { "h" } else { "v" }));
            args.extend(point("coordinate")?);
            args.extend(hold);
            vec![step("scroll", args)]
        }
        "type" => vec![step("type", Json::from_iter([("text".to_string(), json!(text("text", "")))]))],
        "key" => {
            let combo = keys::combo(&text("text", ""));
            let times = int_of(number(inp.get("repeat"), 1.0))?.clamp(1, 100) as usize;
            vec![step("keys", Json::from_iter([("combo".to_string(), json!(combo))])); times]
        }
        "hold_key" => {
            let held = keys::names(&text("text", ""));
            let mut out: Vec<Step> = held.iter().map(|k| step("key_down", Json::from_iter([("key".to_string(), json!(k))])))
                .collect();
            out.push(step("wait", Json::from_iter([("seconds".to_string(), json!(wait_seconds(inp.get("duration"))))])));
            out.extend(held.iter().rev().map(|k| step("key_up", Json::from_iter([("key".to_string(), json!(k))]))));
            out
        }
        "wait" => vec![step("wait", Json::from_iter([("seconds".to_string(), json!(wait_seconds(inp.get("duration"))))]))],
        _ if kalino_base::protocol::LOCAL_TOOLS.contains(&name) => vec![step(name,inp.clone())],
        _ if name == open_app_tool().name => open_app(inp).into_iter().collect(),
        _ => vec![],
    })
}

fn text(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

fn image(url: &str) -> Value {
    let (head, data) = url.split_once(',').unwrap_or((url, ""));
    let kind = head.get(5..).unwrap_or("").split(';').next().unwrap_or("");
    json!({"type": "image", "source": {"type": "base64", "media_type": kind, "data": data}})
}

fn user(content: Value) -> Value {
    json!({"role": "user", "content": content})
}

/// The answer to one call. It names the toolset only when the call did.
fn result(call: &ToolCall, content: Value, error: bool) -> Value {
    let mut r = Json::new();
    r.insert("type".into(), json!("tool_result"));
    r.insert("tool_use_id".into(), call.raw.get("id").cloned().unwrap_or(json!("")));
    if let Some(t) = call.raw.get("toolset_name").filter(|t| py::truthy(t)) {
        r.insert("toolset_name".into(), t.clone());
    }
    r.insert("content".into(), match content {
        Value::Array(_) => content,
        Value::String(s) => json!([text(&s)]),
        other => json!([other]),
    });
    if error {
        r.insert("is_error".into(), json!(true));
    }
    Value::Object(r)
}

/// Anthropic's Messages API.
pub struct Claude;

impl Format for Claude {
    fn who(&self) -> &'static str {
        "Claude"
    }

    fn request(&self, c: &Context, conversation: Vec<Value>) -> Asked {
        let mut tools = tools_base();
        tools.extend(own_tools(&c.s.machine, c.s.spoken).into_iter().map(|t| {
            let required: Vec<String> = t.args.as_object().map(|a| a.keys().cloned().collect()).unwrap_or_default();
            json!({"name": t.name, "description": t.text, "input_schema": {"type": "object", "properties": t.args,
                                                                              "required": required}})
        }));
        let mut a = Asked::new();
        a.insert("system".into(), json!(claude_system(c.today, c.s.spoken, &c.s.machine, c.s.alongside, &c.s.runs_on)));
        a.insert("messages".into(), Value::Array(conversation));
        a.insert("tools".into(), Value::Array(tools));
        a.insert("thinking".into(), thinking_for(c.model, &c.s.think));
        a.insert("effort".into(), json!(c.s.effort));
        a
    }

    fn conversation_key(&self) -> &'static str {
        "messages"
    }

    fn calls(&self, reply: &[Value]) -> Vec<ToolCall> {
        tool_calls(reply)
    }

    fn decide(&self, reply: &[Value], sx: f64, sy: f64, width: f64, height: f64) -> Result<Decision, Failed> {
        claude_decision(reply, sx, sy, width, height)
    }

    fn parts(&self, c: &ToolCall) -> usize {
        steps(&c.name, &c.args, 1.0, 1.0, f64::MAX, f64::MAX).map_or(1, |s| s.len())
    }

    fn next(&self, url: &str, answers: &[(ToolCall, String, bool)], note: &str, words: &str) -> Vec<Value> {
        let mut results: Vec<Value> = answers.iter().map(|(c, said, failed)| result(c, json!(said), *failed)).collect();
        let mut shown = vec![image(url)];
        if !note.is_empty() {
            shown.push(text(note));
        }
        let told: Vec<Value> = if words.is_empty() { vec![] } else { vec![text(words)] };
        if let Some((last, said, false)) = answers.last() {
            let mut content: Vec<Value> = if last.name == "screenshot" { vec![] } else { vec![text(said)] };
            content.extend(shown.drain(..));
            let n = results.len();
            results[n - 1] = result(last, Value::Array(content), false);
        }
        results.extend(shown);
        results.extend(told);
        vec![user(Value::Array(results))]
    }

    fn closer(&self, reply: &[Value], obs: &Observation, sent: (u32, u32), width: usize) -> Result<Vec<Value>, Failed> {
        let mut out = Vec::new();
        for c in tool_calls(reply) {
            if c.name != "zoom" {
                let said = if c.fault.is_empty() { LOOK_FIRST.to_string() } else { c.fault.clone() };
                out.push(result(&c, json!(said), true));
                continue;
            }
            let url = match c.args.get("region").and_then(Value::as_array).filter(|r| r.len() == 4) {
                Some(region) => closer(obs, region, sent, width).map_err(Failed::Picture)?.0,
                None => String::new(),
            };
            out.push(if url.is_empty() { result(&c, json!(NOTHING_THERE), true) } else { result(&c, json!([image(&url)]), false) });
        }
        Ok(vec![user(Value::Array(out))])
    }

    /// Not in a reply refused or cut short. One given up meanwhile still looks, as `stop` is not asked.
    fn looks(&self, r: &Reply, _stop: &Stop) -> bool {
        r.stop != "refusal" && !CUT_SHORT.contains(&r.stop.as_str())
    }

    fn said(&self, reply: &[Value]) -> Vec<Value> {
        vec![json!({"role": "assistant", "content": reply})]
    }

    fn shown(&self, reply: &[Value]) -> Vec<String> {
        let mut parts = Vec::new();
        for b in reply {
            match b["type"].as_str() {
                Some("thinking") if b.get("thinking").is_some_and(py::truthy) => {
                    parts.push(format!("<think>\n{}\n</think>", py::str_of(&b["thinking"])));
                }
                Some("text") => parts.push(b.get("text").map_or(String::new(), py::str_of)),
                Some("tool_use") => parts.push(format!("{} {}", b.get("name").map_or("None".into(), py::str_of),
                                                       pyjson::dumps(b.get("input").unwrap_or(&Value::Null), WIRE))),
                _ => {}
            }
        }
        parts
    }

    fn question(&self, client: &dyn Client, c: &Context, said: &str, url: &str) -> Result<Reply, Error> {
        let content = if url.is_empty() { json!(said) } else { json!([image(url), text(said)]) };
        let mut a = Asked::new();
        a.insert("system".into(), json!(""));
        a.insert("messages".into(), json!([user(content)]));
        a.insert("tools".into(), json!([]));
        a.insert("thinking".into(), thinking_for(c.model, "off"));
        a.insert("effort".into(), json!("low"));
        a.insert("max_tokens".into(), json!(1024));
        client.send(&a, None, None)
    }
}
