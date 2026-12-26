//! Planner on a vision-language model behind an OpenAI-compatible endpoint, in the computer-use format Qwen trains on;
//! recorded sessions hold every request body byte for byte.
//!
//! The computer_use tool is described in the system prompt with the screen presented as 1000x1000; the first user turn
//! carries the screenshot and the instruction, every later turn the new screenshot inside <tool_response>; the model
//! answers with one short "Action:" line and one <tool_call> in Qwen's XML form. Earlier turns are sent again verbatim,
//! so the server's prefix cache reuses them. Screenshots older than the last `image_max` collapse to a line of text, a
//! few at a time. With dialect "qwen4" the same conversation goes out in Qwen4's own message format.

use crate::brief::{how_it_ran, noted, shortcuts_said, taken};
use crate::brief::{click_of, folded, int_of, is_talk, laid_out, lines, miscalled, named, not_carried_out, number, only_waits,
                   open_app, own_tools, round_and_round, round_of, identity, screen_date, spoken_over, to_type,
                   wait_seconds, yes_answer, yes_question, check_answer, done_question, every, found, open_app_tool,
                   replaced, Begins, Call, Failed, GivenUp, Heard, Machine, Planner, Tool, Writing, ALONGSIDE_TEXT,
                   BATCH_TEXT, COLLAPSED, SPEECH_TEXT, TALK_QUESTION, UNFINISHED, WATCH_TEXT};
use kalino_agent_core::frame::Frame;
use kalino_base::frames::{changed_parts, data_url, glance, pixels_of, same_screen, shrunk, Grey, Part};
use kalino_base::json::{self as pyjson, PLAIN, WIRE};
use kalino_base::lang::tr;
use kalino_base::lexicon::{bare, thing_clicked};
use kalino_base::protocol::{check_decision, period, CheckDone, CheckYes, Decision, Json, Plan, Record, Step,
                            LONGEST_LOOP, OFF_SCREEN};
use kalino_base::{keys, py};
use kalino_models::api::{self, Header};
use kalino_models::server::{OLLAMA, VLLM};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

pub const ACTION_TEXT: &str = "* `key`: Performs key down presses on the arguments passed in order, then performs key releases in reverse order.
* `key_down`: Press and hold a single key without releasing it.
* `key_up`: Release a previously held single key.
* `left_mouse_down`: Press and hold the left mouse button.
* `left_mouse_up`: Release the left mouse button.
* `type`: Type a string of text on the keyboard.
* `mouse_move`: Move the cursor to a specified (x, y) pixel coordinate on the screen.
* `left_click`: Click the left mouse button.
* `left_click_drag`: Click and drag the cursor to a specified (x, y) pixel coordinate on the screen.
* `right_click`: Click the right mouse button.
* `middle_click`: Click the middle mouse button.
* `double_click`: Double-click the left mouse button.
* `triple_click`: Triple-click the left mouse button.
* `scroll`: Performs a scroll of the mouse scroll wheel.
* `hscroll`: Performs a horizontal scroll.
* `screenshot`: Capture a new screenshot of the current screen.
* `wait`: Wait specified seconds for the change to happen.
* `terminate`: Terminate the current task and report its completion status.
* `call_user`: Ask user for information or confirmation.";

pub const NO_LAUNCHER: &str = " You must click on desktop icons to start applications.";

pub fn description() -> String {
    ["Use a mouse and keyboard to interact with a computer, and take screenshots.".to_string(),
     format!("* This is an interface to a desktop GUI. You do not have access to a terminal or applications menu.{NO_LAUNCHER}"),
     "* Some applications may take time to start or process actions, so you may need to wait and take successive screenshots to see the results of your actions.".to_string(),
     "* The screen's resolution is 1000x1000.".to_string(),
     "* Whenever you intend to move the cursor to click on an element like an icon, you should consult a screenshot to determine the coordinates of the element before moving the cursor.".to_string(),
     "* If you tried clicking on a program or link but it failed to load, even after waiting, try adjusting your cursor position so that the tip of the cursor visually falls on the element that you want to click.".to_string(),
     "* Make sure to click any buttons, links, icons, etc with the cursor tip in the center of the element. Don't click boxes on their edges unless asked.".to_string()]
        .join("\n")
}

pub const ACTIONS: [&str; 19] = ["key", "key_down", "key_up", "left_mouse_down", "left_mouse_up", "type", "mouse_move",
    "left_click", "left_click_drag", "right_click", "middle_click", "double_click", "triple_click", "scroll", "hscroll",
    "screenshot", "wait", "terminate", "call_user"];

/// The computer_use tool as the scaffold gives it.
pub fn base_tool() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "computer_use",
            "description": description(),
            "parameters": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {"type": "string", "description": ACTION_TEXT, "enum": ACTIONS},
                    "keys": {"type": "array", "description": "Required only by `action=key`, `action=key_down`, or `action=key_up`."},
                    "text": {"type": "string", "description": "Required only by `action=type` and `action=call_user`."},
                    "coordinate": {"type": "array", "description": "(x, y) coordinates. Required only by `action=mouse_move` and `action=left_click_drag`, optional for `action=left_mouse_down` and `action=left_mouse_up`."},
                    "pixels": {"type": "number", "description": "Scroll amount. Required only by `action=scroll` or `action=hscroll`."},
                    "time": {"type": "number", "description": "Seconds to wait. Required only by `action=wait`."},
                    "status": {"type": "string", "description": "Task status for terminate.", "enum": ["success", "failure"]},
                },
            },
        },
    })
}

/// Where points lie, said in the system prompt beside the tool's "The screen's resolution is 1000x1000", and again
/// when a point fell off the screen. Without it Qwen4 now and then gives a point's x in the screenshot's own pixels
/// while its y stays on the grid (the click lands 1.92 times as far right on a 1920 screen, or off it).
pub const GRID: &str = "Points are on the screenshot's 1000x1000 grid: x and y each from 0 to 999.";

/// The tool's arguments that are strings (a value of theirs is never read as JSON).
const STRINGS: [&str; 3] = ["action", "text", "status"];

pub const CHANGED: &str = "Changed parts of the screen:";
pub const WHOLE: &str = "The whole screen:";

fn delta_text() -> String {
    format!("- A screenshot may show only the parts of the screen that changed since the last one, after the words \
             \"{CHANGED}\", each part after its number and its place on the screen as (left, top)-(right, bottom) in \
             the screen's 1000x1000 coordinates; the rest of the screen looks as last shown.\n")
}

fn delta_whole_text() -> String {
    format!("- A screenshot may show the parts of the screen that changed since the last one, after the words \
             \"{CHANGED}\", each part after its number and its place on the screen as (left, top)-(right, bottom) in \
             the screen's 1000x1000 coordinates, and then the whole screen at a lower resolution, after the words \
             \"{WHOLE}\".\n")
}

fn part_arg() -> Value {
    json!({"type": "integer", "description": "The number of the changed part that `coordinate` lies in, when it lies in \
                                              one; `coordinate` is then in that part's own 1000x1000 coordinates."})
}

/// The computer_use tool; with delta frames a call may name the changed part its point lies in; the calls of our own
/// (brief's own_tools) are actions of it like the others.
pub fn tool(delta: bool, own: &[Tool]) -> Value {
    let mut t = base_tool();
    if !(delta || !own.is_empty()) {
        return t;
    }
    let f = t["function"].as_object_mut().expect("the tool's function");
    let props = f["parameters"]["properties"].as_object_mut().expect("its properties");
    if delta {
        props.insert("part".into(), part_arg());
    }
    for o in own {
        let a = props["action"].clone();
        let mut enumed = a["enum"].as_array().cloned().unwrap_or_default();
        enumed.push(json!(o.name));
        let mut action = a.as_object().cloned().unwrap_or_default();
        action.insert("description".into(), json!(format!("{}\n* `{}`: {}", a["description"].as_str().unwrap_or(""), o.name, o.text)));
        action.insert("enum".into(), Value::Array(enumed));
        props.insert("action".into(), Value::Object(action));
        for (arg, what) in o.args.as_object().into_iter().flatten() {
            let mut w = what.as_object().cloned().unwrap_or_default();
            w.insert("description".into(), json!(format!("Required only by `action={}`: {}.", o.name,
                                                          what["description"].as_str().unwrap_or(""))));
            props.insert(arg.clone(), Value::Object(w));
        }
    }
    if own.iter().any(|o| o.name == open_app_tool().name) {
        let text = f["description"].as_str().unwrap_or("").replace(NO_LAUNCHER, "");
        f.insert("description".into(), json!(text));
    }
    t
}

/// What Qwen3.8's chat template writes at the top of the system message when the request thinks, by effort.
pub fn reasoning_instructions(effort: &str) -> &'static str {
    match effort {
        "xhigh" => "Reasoning effort is set to xhigh. Please think carefully through the task, validate key \
                    assumptions, consider plausible alternatives, and prioritize correctness, consistency, and clarity \
                    in the final answer.",
        "low" => "Reasoning effort is set to low. Keep your thinking brief and focused, moving directly to the conclusion \
                  without unnecessary elaboration.",
        _ => "",
    }
}

/// The tool as Qwen3's template lays it out in the system message.
pub fn tools_text(spec: &Value) -> String {
    format!("# Tools\n\nYou have access to the following functions:\n\n<tools>\n{}\n</tools>\n\n\
             If you choose to call a function ONLY reply in the following format with NO suffix:\n\n\
             <tool_call>\n<function=example_function_name>\n<parameter=example_parameter_1>\nvalue_1\n</parameter>\n\
             <parameter=example_parameter_2>\nThis is the value for the second parameter\nthat can span\n\
             multiple lines\n</parameter>\n</function>\n</tool_call>\n\n", pyjson::dumps(spec, WIRE))
}

/// What the system message says, beside the date (see system_prompt).
#[derive(Clone, Debug, Default)]
pub struct Prompt {
    pub spoken: bool,
    /// The computer_use tool, or None for a format whose encoder writes it from the request's tools field (Qwen4).
    pub tools: Option<Value>,
    pub batch: bool,
    pub terse: bool,
    pub delta: bool,
    pub quiet: bool,
    pub whole: bool,
    pub machine: Machine,
    pub alongside: bool,
    /// The model it goes to, named when the planner knows it (Settings' runs_on) and the computer says what it is.
    pub runs_on: String,
}

/// The system message (Python's system_prompt, its keyword arguments in `p`).
pub fn system_prompt(today: &str, p: &Prompt) -> String {
    let calls = if p.batch { "One or more <tool_call>...</tool_call> blocks" } else { "A single <tool_call>...</tool_call> block" };
    let mut s = String::from("You are a multi-purpose intelligent assistant. Based on my requests, you can use tools to \
                              help me complete various tasks.\n\n");
    if let Some(t) = &p.tools {
        s += &tools_text(t);
    }
    s += "<IMPORTANT>\nReminder:\n\
          - Function calls MUST follow the specified format: an inner <function=...></function> block must be nested within <tool_call></tool_call> XML tags\n\
          - Required parameters MUST be specified\n";
    s += if p.quiet { "- Write nothing before or after the function call\n" } else {
        "- You may provide optional reasoning for your function call in natural language BEFORE the function call, but NOT after\n" };
    s += "- If there is no function call available, answer the question like normal with your current knowledge and do not tell the user about function calls\n";
    s += &format!("- The current date is {today}.\n");
    // Who it is and what it runs on, beside the computer it drives, where that computer says what it is: a desktop
    // that says nothing of itself (an OSWorld guest) keeps the prompt OSWorld's runs were measured with.
    if !p.machine.platform.is_empty() {
        s += &format!("- You are {}.\n", identity(&p.runs_on));
        s += &format!("- You operate {}.\n", p.machine.called());
        let said = shortcuts_said(&p.machine);
        if !said.is_empty() {
            s += &format!("- {said}\n");
        }
    }
    s += &format!("- {GRID}\n");
    s += &format!("- Collapsed screenshots appear as text: {COLLAPSED}\n");
    if p.delta {
        s += &if p.whole { delta_whole_text() } else { delta_text() };
    }
    s += "</IMPORTANT>\n\n# Response format\n\nFor normal UI interaction steps:\n";
    s += if p.quiet { "" } else if p.terse { "1) Action: a few words naming what to do in the UI.\n" } else {
        "1) Action: a short imperative describing what to do in the UI.\n" };
    s += if p.quiet { "" } else { "2) " };
    s += &if p.batch { format!("{calls}. {BATCH_TEXT}\n\n") } else { format!("{calls}.\n\n") };
    if p.quiet {
        s += "Write no words before or after the call.\n\n";
    }
    s += "For terminal steps, you may either:\n\
          - output a final natural-language response with no tool call, or\n\
          - use a terminal tool call such as call_user or terminate.\n\nRules:\n";
    s += &if p.quiet {
        format!("- For non-terminal UI steps, output the <tool_call> block{} and nothing else.\n", if p.batch { "s" } else { "" })
    } else if p.batch {
        "- For non-terminal UI steps, output exactly in the order: Action, then the <tool_call> blocks.\n".to_string()
    } else {
        "- For non-terminal UI steps, output exactly in the order: Action, <tool_call>.\n".to_string()
    };
    s += if p.quiet { "- Be brief: one short sentence for a final response.\n" } else if p.terse {
        "- Be brief: a few words for Action, and one short sentence for a final response.\n" } else {
        "- Be brief: one sentence for Action.\n" };
    s += if p.batch { "- Do not output anything after the last tool call.\n" } else {
        "- Do not output anything after a tool call.\n" };
    s += "- Use call_user when you need user information or confirmation.\n\
          - Use terminate when you want to explicitly end the task with a success or failure status.\n\
          - A final response, and the text of call_user, go to me as they are: speak to me, in the language I use.\n";
    s += &format!("- {WATCH_TEXT}\n");
    s += "- If the task is infeasible, say so explicitly in the response.";
    if p.spoken {
        s += &format!("\n\n{SPEECH_TEXT}");
        if p.alongside {
            s += &format!("\n\n{ALONGSIDE_TEXT}");
        }
    }
    s
}

/// The text of the first message: the user's words as the scaffold asks for the next move by them. `before`: the
/// steps left out before it.
pub fn opening(words: &str, spoken: bool, before: usize) -> String {
    let previous = if before > 0 { format!("{before} earlier steps, not shown.") } else { "None".to_string() };
    if spoken {
        return format!("\n{words}") + &if before > 0 { format!("\n\nPrevious actions:\n{previous}") } else { String::new() };
    }
    format!("\nPlease generate the next move according to the UI screenshot, instruction and previous actions.\n\n\
             {words}\n\nPrevious actions:\n{previous}")
}

// ------------------------------------------------------------------ parsing

/// A call written the way Qwen writes it.
pub fn tool_call_text(name: &str, args: &Json) -> String {
    let params: String = args.iter().map(|(k, v)| {
        let v = match v { Value::String(s) => s.clone(), other => pyjson::dumps(other, WIRE) };
        format!("<parameter={k}>\n{v}\n</parameter>\n")
    }).collect();
    format!("<tool_call>\n<function={name}>\n{params}</function>\n</tool_call>")
}

/// The reply's one-line action and its computer_use calls in the order written.
pub fn parse_calls(text: &str) -> (String, Vec<Json>) {
    let body = replaced(r"(?s)<think>.*?</think>", text, "");
    let head = body.split("<tool_call>").next().unwrap_or("").trim();
    let last = if head.is_empty() { "" } else { lines(head).last().copied().unwrap_or("") };
    let line = replaced(r"^\s*(\d\)\s*)?Action\s*:\s*", last, "").trim().to_string();
    let mut calls = Vec::new();
    for m in every(r"(?s)<tool_call>(.*?)(?:</tool_call>|(?=\n\z)|\z)", &body) {
        let block = m.get(1).map_or("", |g| g.as_str());
        if let Some(c) = xml_call(block).or_else(|| json_call(block)) {
            calls.push(c);
        }
    }
    (line, calls)
}

/// The reply's line and its first call.
pub fn parse_reply(text: &str) -> (String, Option<Json>) {
    let (line, calls) = parse_calls(text);
    (line, calls.into_iter().next())
}

/// What a call types, written so far.
fn text_so_far(content: &str) -> Vec<String> {
    every(r"(?s)<parameter=text>\n(.*?)(?:\n</parameter>|\z)", content).iter()
        .map(|m| m.get(1).map_or("", |g| g.as_str()).to_string()).collect()
}

/// A reply's words, without its calls.
fn words_of(reply: &str) -> String {
    replaced(r"(?s)<tool_call>.*", reply, "")
}

/// What the model is about to do, for a reply with no words before its call: the last sentence of its thinking.
pub fn meant(thinking: &str) -> String {
    let t = thinking.trim();
    let mut last = t;
    let mut at = 0;
    for m in every(r"(?<=[.!?])\s+|\n", t) {
        let g = m.get(0).expect("a match");
        at = g.end();
    }
    if at > 0 {
        last = &t[at..];
    }
    let said = replaced(r"(?i)^(?:(?:now|so|actually|first|then|next|ok|okay),? )*(?:let me|let's|i'll|i will|i need to|i should|i can) (?:(?:now|first|just|also|try|start by) )*",
                        last, "");
    let mut chars = said.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// A reply with a call written <invoke name="...">, as Qwen4 now and then does, in Qwen's own form.
pub fn in_own_form(reply: &str) -> String {
    let plain = replaced(r"</?function_calls>\s*", reply, "");
    let re = fancy_regex::Regex::new(r#"(?s)<invoke name="([^"]*)">(.*?)</invoke>"#).expect("a pattern");
    re.replace_all(&plain, |m: &fancy_regex::Captures| {
        let args: Json = every(r#"(?s)<parameter name="([^"]*)">(.*?)</parameter>"#, m.get(2).map_or("", |g| g.as_str()))
            .iter().map(|p| (p.get(1).map_or("", |g| g.as_str()).to_string(), json!(p.get(2).map_or("", |g| g.as_str()))))
            .collect();
        tool_call_text(m.get(1).map_or("", |g| g.as_str()), &args)
    }).into_owned()
}

/// Qwen's template writes a parameter as "<parameter=NAME>\n" + value + "\n</parameter>", a string value raw and any
/// other as JSON. Only those two newlines are the format's.
fn xml_call(block: &str) -> Option<Json> {
    let m = found(r"<function=([^>]+)>", block)?;
    if m.get(1).map_or("", |g| g.as_str()).trim() != "computer_use" {
        return None;
    }
    let mut params = Json::new();
    for p in every(r"(?s)<parameter=([^>]+)>\n?(.*?)\n?</parameter>", block) {
        let name = p.get(1).map_or("", |g| g.as_str()).trim().to_string();
        let raw = p.get(2).map_or("", |g| g.as_str());
        if name == "text" {
            params.insert(name, json!(raw));
            continue;
        }
        let value = raw.trim();
        if !STRINGS.contains(&name.as_str()) && (value.is_empty() || value.starts_with(['[', '{'])) {
            if let Ok(v) = serde_json::from_str::<Value>(value) {
                params.insert(name, v);
                continue;
            }
        }
        params.insert(name, json!(value));
    }
    (!params.is_empty()).then_some(params)
}

fn json_call(block: &str) -> Option<Json> {
    let d: Value = serde_json::from_str(block.trim()).ok()?;
    if d.get("name").and_then(Value::as_str) == Some("computer_use") {
        return d.get("arguments").and_then(Value::as_object).cloned();
    }
    None
}

/// The point a call gives in its coordinate, as written (the model's 0..999 square, or a part's).
fn xy(call: &Json) -> Option<(f64, f64)> {
    let xy = call.get("coordinate")?;
    let got: Vec<Value> = match xy {
        Value::String(s) => every(r"-?\d+(?:\.\d+)?", s).iter()
            .map(|m| json!(m.get(0).map_or(0.0, |g| g.as_str().parse::<f64>().unwrap_or(0.0)))).collect(),
        Value::Array(a) => a.clone(),
        _ => return None,
    };
    (got.len() >= 2).then(|| (number(got.first(), 0.0), number(got.get(1), 0.0)))
}

/// A changed part as the planner keeps it: its place as the model reads it, its data URL ("" once let go), and its box
/// as fractions of the screen.
pub type View = (String, String, (f64, f64, f64, f64));

/// Python's round(x, 1).
fn round1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

/// The calls with each point given in a changed part moved onto the screen's 0..999 square. `parts`: every part shown
/// in the conversation, numbered from 1. A number that names no part leaves the point as given.
pub fn on_screen(calls: Vec<Json>, parts: &[View]) -> Vec<Json> {
    calls.into_iter().map(|c| {
        let Some(part) = c.get("part") else { return c };
        let n = found(r"\d+", &py::str_of(part)).and_then(|m| m.get(0).and_then(|g| g.as_str().parse::<usize>().ok()))
            .unwrap_or(0);
        let mut c: Json = c.into_iter().filter(|(k, _)| k != "part").collect();
        if let Some((x, y)) = xy(&c).filter(|_| (1..=parts.len()).contains(&n)) {
            let (l, t, r, b) = parts[n - 1].2;
            c.insert("coordinate".into(), json!([round1(999.0 * l + x * (r - l)), round1(999.0 * t + y * (b - t))]));
        }
        c
    }).collect()
}

/// The combo a call gives, as a list of keys or as text, in its one form (keys::combo).
fn keys_of(raw: &Value) -> String {
    let raw = match raw {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| raw.clone()),
        other => other.clone(),
    };
    let said = match &raw {
        Value::Array(items) => items.iter().map(py::str_of).collect::<Vec<_>>().join("+"),
        other => py::str_of(other),
    };
    keys::combo(&said.chars().filter(|c| !" \"'[]".contains(*c)).collect::<String>())
}

/// How a reply begins when the server computed it on corrupted state: every token after it reads "!".
pub const GARBLED: &str = "!!!!!!!!!!!!!!!!";
/// The opening of a call, up to the action's name, written into a request without thinking under bare.
pub const BARE: &str = "<tool_call>\n<function=computer_use>\n<parameter=action>";
/// The same opening for Qwen4, on a server that continues the message.
pub const BARE_QWEN4: &str = "<tool_call>\n<function=computer_use>\n<parameter=action>\n";

fn step(kind: &str, args: Json, label: &str) -> Step {
    Step { kind: kind.into(), args, label: label.into(), ..Step::default() }
}

fn act(s: Step) -> Decision {
    Decision { kind: "act".into(), step: Some(s), ..Decision::default() }
}

fn said(kind: &str, text: &str) -> Decision {
    Decision { kind: kind.into(), text: text.into(), ..Decision::default() }
}

/// The core's decision for one reply; coordinates go from the model's 0..999 square to screen pixels. A reply with no
/// call is the model's last word to the user (`text` is the reply without its think block). Several calls run as one
/// action, in order ("seq"); what is not an action among them waits for the next turn.
pub fn to_decision(line: &str, calls: &[Json], width: f64, height: f64, text: &str) -> Result<Decision, Failed> {
    let mut steps = Vec::new();
    if calls.len() > 1 {
        for c in calls {
            let d = decision_of(line, Some(c), width, height, "")?;
            if let (true, Some(s)) = (d.kind == "act", d.step) {
                let zero = s.kind == "wait" && !s.args.get("seconds").is_some_and(py::truthy);
                if !zero {
                    steps.push(s);
                }
            }
        }
    }
    let d = match steps.len() {
        0 => decision_of(line, calls.first(), width, height, text)?,
        1 => act(steps.remove(0)),
        _ => act(step("seq", json!({"steps": steps.iter().map(|s| json!({"kind": s.kind, "args": s.args}))
                                    .collect::<Vec<_>>()}).as_object().cloned().unwrap_or_default(), line)),
    };
    let wrong = check_decision(&d);
    if !wrong.is_empty() {
        return Err(Failed::Unusable(wrong));
    }
    Ok(worded(d, line))
}

/// An action with its words for the overlay (brief's named), a click with the name they give what it clicks.
fn worded(d: Decision, line: &str) -> Decision {
    let Some(s) = d.step.clone().filter(|_| d.kind == "act") else { return d };
    let name = if s.kind == "click" { thing_clicked(line) } else { String::new() };
    let s = if name.is_empty() { s } else {
        let mut args = s.args.clone();
        args.insert("name".into(), json!(name));
        Step { args, ..s }
    };
    Decision { step: Some(named(s, line)), ..d }
}

/// Python's round(x) of a float: to the nearest integer, a half to the even one.
fn round(x: f64) -> i64 {
    x.round_ties_even() as i64
}

fn decision_of(line: &str, call: Option<&Json>, width: f64, height: f64, text: &str) -> Result<Decision, Failed> {
    let Some(call) = call else {
        let words = text.trim();
        let said_ = if words.is_empty() { line } else { words };
        if said_.is_empty() || said_.contains("<|im_start|>") || said_.contains("<parameter") || said_.starts_with(GARBLED) {
            let shown: String = said_.chars().take(80).collect();
            return Err(Failed::Unusable(if shown.is_empty() { "the reply is empty".into() } else { shown }));
        }
        return Ok(said("say", said_));
    };
    let action = replaced(r"[\s-]+", call.get("action").map_or(String::new(), py::str_of).trim().to_lowercase().as_str(), "_");
    let point = || -> Result<Json, Failed> {
        let Some((x, y)) = xy(call) else { return Ok(Json::new()) };
        let mut p = Json::new();
        if (0.0..=999.0).contains(&x) && (0.0..=999.0).contains(&y) {
            p.insert("x".into(), json!(round_of(x * width / 999.0)?.min(width as i64 - 1)));
            p.insert("y".into(), json!(round_of(y * height / 999.0)?.min(height as i64 - 1)));
        } else {
            p.insert("x".into(), json!(round_of(x * width / 999.0)?));
            p.insert("y".into(), json!(round_of(y * height / 999.0)?));
        }
        Ok(p)
    };
    let label = if line.is_empty() { action.as_str() } else { line };
    let held = |args: &mut Json| {
        if let Some(t) = call.get("text").filter(|t| py::truthy(t)) {
            args.insert("hold".into(), json!(keys_of(t)));
        }
    };
    if let Some((button, count)) = click_of(&action) {
        let mut args = point()?;
        args.insert("button".into(), json!(button));
        args.insert("count".into(), json!(count));
        held(&mut args);
        return Ok(act(step("click", args, label)));
    }
    Ok(match action.as_str() {
        "mouse_move" => act(step("move", point()?, label)),
        "left_click_drag" => act(step("drag", point()?, label)),
        "left_mouse_down" => act(step("mouse_down", point()?, label)),
        "left_mouse_up" => act(step("mouse_up", point()?, label)),
        "type" => act(step("type", call.get("text").map(|t| Json::from_iter([("text".to_string(), json!(py::str_of(t)))]))
                                     .unwrap_or_default(), label)),
        "key" | "key_down" | "key_up" => {
            let combo = keys_of(call.get("keys").unwrap_or(&json!([])));
            if action == "key" {
                act(step("keys", if combo.is_empty() { Json::new() } else { Json::from_iter([("combo".to_string(), json!(combo))]) }, label))
            } else {
                let key = combo.split('+').next().unwrap_or("").to_string();
                act(step(&action, if combo.is_empty() { Json::new() } else { Json::from_iter([("key".to_string(), json!(key))]) }, label))
            }
        }
        "scroll" | "hscroll" => {
            let mut args = Json::new();
            args.insert("amount".into(), json!(int_of(number(call.get("pixels"), 0.0))?));
            args.insert("axis".into(), json!(if action == "hscroll" { "h" } else { "v" }));
            args.extend(point()?);
            held(&mut args);
            act(step("scroll", args, label))
        }
        "wait" => act(step("wait", Json::from_iter([("seconds".to_string(), json!(wait_seconds(call.get("time"))))]), label)),
        "screenshot" => act(step("wait", Json::from_iter([("seconds".to_string(), json!(0.0))]), label)),
        "open_app" => act(Step { label: label.into(), ..open_app(call).unwrap_or(step("activate_app", Json::new(), "")) }),
        name if kalino_base::protocol::LOCAL_TOOLS.contains(&name) => act(step(name,call.clone(),label)),
        "stay_quiet" => said("say", ""),
        "call_user" => {
            let t = call.get("text").map_or(String::new(), py::str_of);
            said("say", if t.is_empty() { line } else { &t })
        }
        "terminate" => {
            let status = call.get("status").map_or("success".to_string(), py::str_of).to_lowercase();
            if ["failure", "fail", "failed", "infeasible"].contains(&status.as_str()) {
                said("say", &if line.is_empty() { tr("This was not done.", &[]) } else { line.to_string() })
            } else {
                said("done", line)
            }
        }
        _ => act(step(&action, Json::new(), label)),
    })
}

// ---------------------------------------------------------------- the planner

/// A picture's data URL as the planner keeps it: shared, never copied, between its turn, the requests that carry it and
/// the uuids the server knows it by; a key hashed by its length and a few pieces of it, not all of it (a screenshot's is
/// some 400 KB, and each request looks up each of its pictures), and compared whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Url(Arc<str>);

/// The pieces of a Url its hash reads.
const PIECES: usize = 16;

impl Hash for Url {
    fn hash<H: Hasher>(&self, h: &mut H) {
        let b = self.0.as_bytes();
        b.len().hash(h);
        for k in 0..PIECES {
            let at = b.len() * k / PIECES;
            h.write(&b[at..b.len().min(at + 32)]);
        }
    }
}

impl Deref for Url {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<String> for Url {
    fn from(s: String) -> Url {
        Url(s.into())
    }
}

impl From<&str> for Url {
    fn from(s: &str) -> Url {
        Url(s.into())
    }
}

/// One step of the conversation: the picture asked about and the reply the core acted on.
#[derive(Clone, Default)]
pub struct Turn {
    /// the picture as a data URL; "" once collapsed for good
    pub image: Url,
    /// what the model said after thinking, its call in Qwen's XML form included
    pub reply: String,
    /// its thinking, sent back in the message's reasoning field
    pub reasoning: String,
    /// what became of the action this reply asked for, told with the next picture
    pub note: String,
    /// what the user had said by its picture
    pub words: Heard,
    /// history records there were when this turn was asked for
    pub seen: usize,
    /// the reply made a call: the next picture comes back as its result
    pub called: bool,
    /// the reply was the model's last word on the task (terminate, call_user)
    pub ended: bool,
    /// how its picture went out: None whole, else the changed parts
    pub parts: Option<Vec<View>>,
    /// its picture shrunk, to tell a loop from moves that change the screen
    pub glance: Option<Grey>,
    /// part of a loop: goes back as its calls alone
    pub hushed: bool,
    /// the reply read once, for every request that sends it back
    read: OnceLock<Read>,
}

/// A reply as the conversation sends it back: its computer_use calls, and its words with the calls taken out.
#[derive(Clone, Default)]
struct Read {
    calls: Vec<Json>,
    words: String,
}

impl Turn {
    /// Whether the reply spoke to the user: words alone, or the call that ends the task.
    pub fn told(&self) -> bool {
        !self.called || self.ended
    }

    /// The reply read with the patterns, the first time a request sends it back: every later request sends the same
    /// reply again (a turn's reply does not change once it is in the conversation), and reading them all again for
    /// each request took longer the longer the conversation.
    fn read(&self) -> &Read {
        self.read.get_or_init(|| Read {
            calls: parse_calls(&self.reply).1,
            words: replaced(r"(?s)<tool_call>.*?(?:</tool_call>|\z)", &self.reply, "").trim().to_string(),
        })
    }
}

/// How the planner asks its model (Python's VLMPlanner fields, their defaults the same).
#[derive(Clone, Debug)]
pub struct Settings {
    pub url: String,
    pub model: String,
    pub key: String,
    pub think: String,
    pub effort: String,
    pub think_switch: String,
    pub think_cap: i64,
    pub recheck: bool,
    pub final_think: String,
    pub dialect: String,
    pub batch: bool,
    pub terse: bool,
    pub quiet: bool,
    pub bare: bool,
    pub server_continues: bool,
    pub spoken: bool,
    pub alongside: bool,
    pub regroup: String,
    pub warm_up: bool,
    pub machine: Machine,
    /// the model it runs on as the system prompt names it, such as "qwen4-35b-a3b"; "" names none
    pub runs_on: String,
    pub max_tokens: i64,
    pub timeout: f64,
    pub image_max: usize,
    pub resend: bool,
    pub server: String,
    pub fold: usize,
    pub image_limit: usize,
    pub context: i64,
    pub delta: f64,
    pub delta_whole: usize,
}

impl Settings {
    pub fn new(url: &str, model: &str) -> Settings {
        Settings { url: url.into(), model: model.into(), key: String::new(), think: "on".into(), effort: String::new(),
                   think_switch: "template".into(), think_cap: 0, recheck: false, final_think: "always".into(),
                   dialect: "qwen3".into(), batch: false, terse: false, quiet: false, bare: false,
                   server_continues: false, spoken: false, alongside: false, regroup: "end".into(), warm_up: true,
                   machine: Machine::default(), runs_on: String::new(), max_tokens: 4096, timeout: 120.0,
                   image_max: 20, resend: false, server: String::new(), fold: 10, image_limit: 24, context: 131072,
                   delta: 0.0, delta_whole: 0 }
    }
}

/// A reply with something wrong with it is asked for once more: with or without thinking as here, or else sampled.
fn think_again(why: &str) -> Option<bool> {
    match why {
        "overthought" => Some(false),
        "rethought" => Some(true),
        _ => None,
    }
}

pub const SAMPLED: f64 = 0.8;
/// Tokens the second look at an ending in words may think.
pub const REPLY_THINKING: i64 = 512;
/// Share of the server's window a request may fill before the oldest turns go.
pub const ROOM: f64 = 0.75;

/// The window a server names when it refuses a request as too long; 0 for any other refusal.
pub fn window_of(refusal: &str) -> i64 {
    found(r"(?:maximum context length|context size)\D{0,4}(\d+)", refusal)
        .and_then(|m| m.get(1).and_then(|g| g.as_str().parse().ok())).unwrap_or(0)
}

/// A value with every object's keys in order, as json.dumps(sort_keys=True) writes it.
fn sorted_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, Value> = m.iter().map(|(k, x)| (k, sorted_keys(x))).collect();
            Value::Object(sorted.into_iter().map(|(k, x)| (k.clone(), x)).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}

fn calls_key(calls: &[Json]) -> String {
    pyjson::dumps(&sorted_keys(&Value::Array(calls.iter().cloned().map(Value::Object).collect())), PLAIN)
}

/// Whether a message carries a picture.
fn pictured(m: &Value) -> bool {
    m.get("content").and_then(Value::as_array).is_some_and(|c| c.iter().any(|p| p["type"] == "image_url"))
}

/// A message cut just after its last picture.
fn through_picture(m: &Value) -> Value {
    let content = m["content"].as_array().cloned().unwrap_or_default();
    let last = content.iter().rposition(|p| p["type"] == "image_url").unwrap_or(content.len().saturating_sub(1));
    let mut out = m.clone();
    out["content"] = Value::Array(content[..=last].to_vec());
    out
}

/// The conversation a warm-up computes: through the newest picture, cut just after it, or with no whole picture up to
/// the last reply.
fn warm_cut(messages: &[Value], picture: bool) -> Vec<Value> {
    if picture {
        let last = messages.iter().rposition(pictured).unwrap_or(0);
        let mut out = messages[..last].to_vec();
        out.push(through_picture(&messages[last]));
        return out;
    }
    let last = messages.iter().rposition(|m| m["role"] == "assistant").unwrap_or(0);
    messages[..=last].to_vec()
}

/// A part's box in pixels as its place on the screen in the scaffold's 1000x1000 coordinates.
fn place((l, t, r, b): (usize, usize, usize, usize), width: usize, height: usize) -> String {
    let at = |v: usize, of: usize| round(v as f64 * 1000.0 / of as f64);
    format!("({}, {})-({}, {})", at(l, width), at(t, height), at(r, width), at(b, height))
}

/// Changed parts as the planner keeps them.
pub fn part_views(found: &[Part], width: usize, height: usize) -> Vec<View> {
    found.iter().map(|p| {
        let (l, t, r, b) = p.r#box;
        (place(p.r#box, width, height), p.url.clone(),
         (l as f64 / width as f64, t as f64 / height as f64, r as f64 / width as f64, b as f64 / height as f64))
    }).collect()
}

/// What the planner keeps between requests.
#[derive(Default)]
struct State {
    heard: Heard,
    warmed: Option<(Heard, usize, Url)>,
    latest: Url,
    turns: Vec<Turn>,
    folded: usize,
    dropped: usize,
    trimmed: usize,
    pending: HashMap<String, (Turn, String, Option<Frame>)>,
    today: String,
    cancelled: GivenUp,
    /// request -> what shuts its reply's connection while it is read (cancel sets it)
    reading: HashMap<String, api::Stop>,
    held: HashSet<String>,
    uids: HashMap<Url, String>,
    salt: String,
    first: HashMap<String, Instant>,
    canvas: Option<Frame>,
    base: usize,
    released: usize,
    /// turns before this one are dropped and their words let go (release)
    let_go: usize,
    context: i64,
    calls: Vec<Call>,
    warmups: Vec<(f64, i64, i64)>,
    resalted: Vec<String>,
}

struct Shared {
    s: Settings,
    state: Mutex<State>,
    writing: Mutex<Option<Writing>>,
    begins: Mutex<Option<Begins>>,
    /// Where a conversation read ahead in the background (a warm-up) goes instead, when set (tests).
    ahead: Mutex<Option<Box<dyn Fn(Vec<Value>) + Send + Sync>>>,
    /// Where any conversation read into the server's cache goes instead of the server, when set (tests).
    read: Mutex<Option<Box<dyn Fn(Vec<Value>) + Send + Sync>>>,
    /// Told each phase of a step as it comes, when set (step_marks_to).
    marks: Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>,
}

/// The planner on a Qwen model behind an OpenAI-compatible endpoint.
pub struct VLMPlanner {
    shared: Arc<Shared>,
}

/// One request's reply as it came: its text (its calls in Qwen's form), its thinking, its usage, why it stopped.
struct Reply {
    text: String,
    reasoning: String,
    usage: Value,
    finish: String,
}

impl VLMPlanner {
    pub fn new(s: Settings) -> VLMPlanner {
        let context = s.context;
        VLMPlanner { shared: Arc::new(Shared { s, state: Mutex::new(State { context, ..State::default() }),
                                               writing: Mutex::new(None), begins: Mutex::new(None),
                                               ahead: Mutex::new(None),
                                               read: Mutex::new(None), marks: Mutex::new(None) }) }
    }

    pub fn settings(&self) -> &Settings {
        &self.shared.s
    }

    /// Where a conversation read ahead in the background goes in place of a thread that reads it in (tests); None
    /// reads it in.
    pub fn send_ahead_to(&self, to: Option<Box<dyn Fn(Vec<Value>) + Send + Sync>>) {
        *self.shared.ahead.lock().unwrap_or_else(|e| e.into_inner()) = to;
    }

    /// Where a conversation read into the server's cache goes in place of the server (tests); None sends it.
    pub fn read_in_to(&self, to: Option<Box<dyn Fn(Vec<Value>) + Send + Sync>>) {
        *self.shared.read.lock().unwrap_or_else(|e| e.into_inner()) = to;
    }

    /// Who is told each phase of a step the moment it comes, to time them: "picture" (the screenshot
    /// about to be read), "pictured" (written as a data URL and glanced at), "sent" (the request put together and about
    /// to go), "read" (its reply read whole; again for each one asked anew), "decided" (the reply read into a
    /// decision). None, as at first: nobody is, and nothing else changes either way.
    pub fn step_marks_to(&self, to: Option<Box<dyn Fn(&str) + Send + Sync>>) {
        *self.shared.marks.lock().unwrap_or_else(|e| e.into_inner()) = to;
    }

    /// The server's window as it stands.
    pub fn context(&self) -> i64 {
        self.shared.lock().context
    }
}

/// A request's reply while it is read: its Stop registered for cancel to set, and let go once the reading ends. None for
/// a request with no name (a warm-up), which nothing cancels, and set already for one cancelled before it went.
struct Reading<'a> {
    shared: &'a Shared,
    request: &'a str,
    stop: Option<api::Stop>,
}

impl<'a> Reading<'a> {
    fn of(shared: &'a Shared, request: &'a str) -> Reading<'a> {
        if request.is_empty() {
            return Reading { shared, request, stop: None };
        }
        let stop = api::Stop::new();
        let mut st = shared.lock();
        if st.cancelled.has(request) {
            stop.set();
        }
        st.reading.insert(request.to_string(), stop.clone());
        Reading { shared, request, stop: Some(stop) }
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        if self.stop.is_some() {
            self.shared.lock().reading.remove(self.request);
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A phase of a step has come (step_marks_to).
    fn mark(&self, phase: &str) {
        if let Some(to) = self.marks.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            to(phase);
        }
    }

    fn budgeted(&self) -> bool {
        self.s.dialect == "qwen4" && self.s.think_switch == "budget"
    }

    fn template_kwargs(&self, think: bool) -> Value {
        let s = &self.s;
        if s.think == "auto" && s.dialect == "qwen3" {
            return if think { json!({"enable_thinking": true, "reasoning_effort": "medium"}) } else { json!({"enable_thinking": false}) };
        }
        if self.budgeted() {
            return if s.effort.is_empty() { json!({"enable_thinking": true}) } else {
                json!({"enable_thinking": true, "reasoning_effort": s.effort}) };
        }
        if !s.effort.is_empty() && think { json!({"enable_thinking": think, "reasoning_effort": s.effort}) } else {
            json!({"enable_thinking": think}) }
    }

    fn ollama(&self, think: bool, body: &mut Json) {
        if self.s.server == OLLAMA {
            let effort = if think { if self.s.effort.is_empty() { "medium" } else { &self.s.effort } } else { "none" };
            body.insert("reasoning_effort".into(), json!(effort));
        }
    }

    fn opening(&self, think: bool) -> &'static str {
        if !self.s.bare || think {
            return "";
        }
        if self.s.dialect == "qwen3" {
            return BARE;
        }
        if self.s.server_continues && !self.budgeted() { BARE_QWEN4 } else { "" }
    }

    fn budget(&self, think: bool, body: &mut Json) {
        if self.budgeted() && !think {
            body.insert("thinking_token_budget".into(), json!(0));
        } else if think && self.s.think_cap != 0 && self.s.dialect == "qwen4" {
            body.insert("thinking_token_budget".into(), json!(self.s.think_cap));
        }
    }

    fn tool(&self) -> Value {
        tool(self.s.delta > 0.0 && self.s.delta_whole == 0, &own_tools(&self.s.machine, self.s.spoken))
    }

    fn tools(&self, body: &mut Json) {
        if self.s.dialect == "qwen4" {
            body.insert("tools".into(), json!([self.tool()]));
        }
    }

    fn salted(&self, st: &State, body: &mut Json) {
        if !st.salt.is_empty() {
            body.insert("cache_salt".into(), json!(st.salt));
        }
    }

    fn system(&self, today: &str) -> String {
        let s = &self.s;
        let text = system_prompt(today, &Prompt {
            spoken: s.spoken, tools: (s.dialect == "qwen3").then(|| self.tool()), batch: s.batch, terse: s.terse,
            delta: s.delta > 0.0, quiet: s.quiet || s.bare, whole: s.delta > 0.0 && s.delta_whole > 0,
            machine: s.machine.clone(), alongside: s.alongside, runs_on: s.runs_on.clone() });
        let lead = if s.think == "auto" && s.dialect == "qwen3" {
            reasoning_instructions(if s.effort.is_empty() { "xhigh" } else { &s.effort })
        } else {
            ""
        };
        if lead.is_empty() { text } else { format!("{lead}\n\n{text}") }
    }

    fn images(&self, parts: Option<&Vec<View>>) -> usize {
        match parts {
            None => 1,
            Some(p) => p.len() + usize::from(!p.is_empty() && self.s.delta_whole > 0),
        }
    }

    fn fold(&self, st: &State, new: usize) -> usize {
        let mut images: Vec<usize> = st.turns.iter().map(|t| self.images(t.parts.as_ref())).collect();
        images.push(new);
        folded(&images, st.folded, self.s.image_max, self.s.fold, self.s.image_limit)
    }

    fn layout(&self, st: &State, now: Option<&Heard>) -> Vec<String> {
        let mut heard: Vec<Heard> = st.turns.iter().map(|t| t.words.clone()).collect();
        if let Some(n) = now {
            heard.push(n.clone());
        }
        laid_out(&heard, self.s.spoken, &self.s.regroup)
    }

    /// The model's calls since it last spoke to the user, oldest first, each as sorted JSON.
    fn run(&self, st: &State) -> Vec<String> {
        let mut run = Vec::new();
        for t in st.turns.iter().rev() {
            if t.told() {
                break;
            }
            run.insert(0, calls_key(&t.read().calls));
        }
        run
    }

    fn came_back(&self, st: &State, glanced: Option<&Grey>) -> bool {
        let p = period(&self.run(st)).0;
        p > 0 && (p..=LONGEST_LOOP).step_by(p).any(|k| {
            st.turns.len() >= k && same_screen(st.turns[st.turns.len() - k].glance.as_ref(), glanced)
        })
    }

    fn note(&self, st: &State, history: &[Record], glanced: Option<&Grey>, unfinished: &str) -> String {
        let Some(last) = st.turns.last() else { return String::new() };
        if !unfinished.is_empty() && last.ended {
            return UNFINISHED.replace("{why}", unfinished);
        }
        if !last.called {
            return String::new();
        }
        let new = &history[last.seen.min(history.len())..];
        let why = not_carried_out(new, "The previous action");
        if !why.is_empty() && new.last().is_some_and(|r| r.reason == OFF_SCREEN) {
            // Told only that, a model that wrote its point in pixels goes on looking for the screen's edge.
            return format!("{why} {GRID}");
        }
        if !why.is_empty() {
            return why;
        }
        if self.came_back(st, glanced) { round_and_round(&self.run(st)) } else { String::new() }
    }

    fn repeated(&self, st: &State) -> bool {
        let calls: Vec<String> = st.turns.iter().rev().take(2).rev().filter(|t| t.called)
            .map(|t| t.reply.find("<tool_call>").map_or(t.reply.clone(), |i| t.reply[i..].to_string())).collect();
        calls.len() == 2 && calls[0] == calls[1]
    }

    fn thinks(&self, st: &State, now: &Heard, note: &str, image: &str) -> bool {
        if self.s.think != "auto" {
            return self.s.think != "off";
        }
        if now.partial {
            return self.repeated(st);
        }
        let texts = |h: &Heard| h.said.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        let whole = st.heard.partial && !(self.s.final_think == "changed" && now.ids() == st.heard.ids()
                                          && bare(&texts(now)) == bare(&texts(&st.heard)));
        if !note.is_empty() || st.turns.is_empty() || now.upto() != st.heard.upto() || whole {
            return true;
        }
        let last = st.turns.last().expect("a turn");
        last.called && &*last.image == image || self.repeated(st)
    }

    /// The last n turns go round a loop: from now on they go back as their calls alone.
    fn hush(&self, st: &mut State, n: usize) {
        let len = st.turns.len();
        for t in st.turns[len - n.min(len)..].iter_mut() {
            t.hushed = true;
        }
    }

    fn trim(&self, st: &mut State, over: bool) {
        let sizes: Vec<i64> = st.calls[st.trimmed.min(st.calls.len())..].iter().map(|c| c.prompt_tokens).filter(|t| *t != 0)
            .collect();
        if !(over || sizes.last().is_some_and(|s| *s as f64 > ROOM * st.context as f64)) {
            return;
        }
        let left = st.turns.len() as i64 - st.dropped as i64;
        let collapsed = st.folded as i64 - st.dropped as i64;
        if left > 0 {
            st.dropped += (if collapsed > 0 { collapsed } else { left } / 2).max(1) as usize;
        }
        st.folded = st.folded.max(st.dropped);
        st.trimmed = st.calls.len();
    }

    fn picture(&self, st: &mut State, img: &Url) -> Value {
        if self.s.resend {
            return json!({"type": "image_url", "image_url": {"url": &**img}});
        }
        let uid = st.uids.entry(img.clone()).or_insert_with(|| {
            let digest = Sha256::digest(img.as_bytes());
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            format!("osd-{}", &hex[..40])
        }).clone();
        if st.held.contains(&uid) {
            return json!({"type": "image_url", "image_url": null, "uuid": uid});
        }
        json!({"type": "image_url", "image_url": {"url": &**img}, "uuid": uid})
    }

    fn shown(&self, st: &mut State, img: &Url, parts: Option<&Vec<View>>, first: usize) -> Vec<Value> {
        let Some(parts) = parts else { return vec![self.picture(st, img)] };
        if parts.is_empty() {
            return vec![json!({"type": "text", "text": format!("{CHANGED} none.")})];
        }
        let mut out = vec![json!({"type": "text", "text": CHANGED})];
        for (k, (place, url, _)) in parts.iter().enumerate() {
            out.push(json!({"type": "text", "text": format!("\nPart {} at {place}:", first + k)}));
            out.push(self.picture(st, &url.as_str().into()));
        }
        if self.s.delta_whole > 0 {
            out.push(json!({"type": "text", "text": format!("\n{WHOLE}")}));
            let small = shrunk(img, self.s.delta_whole).unwrap_or_else(|_| img.to_string());
            out.push(self.picture(st, &small.into()));
        }
        out
    }

    fn texts(items: &[&str], lead: &str) -> Vec<Value> {
        items.iter().filter(|s| !s.is_empty()).map(|s| json!({"type": "text", "text": format!("{lead}{s}")})).collect()
    }

    /// The whole conversation: what was sent before, word for word, then the new picture; `now` the words heard by
    /// then, against which a turn planned while they were still spoken goes back as its call alone (spoken_over).
    fn messages(&self, st: &mut State, image: &Url, words: &[String], note: &str, parts: Option<&Vec<View>>, now: &Heard)
                -> Vec<Value> {
        st.folded = self.fold(st, self.images(parts));
        let today = st.today.clone();
        let mut msgs = vec![json!({"role": "system", "content": [{"type": "text", "text": self.system(&today)}]})];
        let mut images: Vec<Url> = st.turns.iter().map(|t| t.image.clone()).collect();
        images.push(image.clone());
        let mut shown: Vec<Option<Vec<View>>> = st.turns.iter().map(|t| t.parts.clone()).collect();
        shown.push(parts.cloned());
        let mut firsts = vec![1usize];
        for p in &shown {
            firsts.push(firsts.last().copied().unwrap_or(1) + p.as_ref().map_or(0, Vec::len));
        }
        let n = st.turns.len();
        for i in st.dropped..images.len() {
            let picture = if i + 1 <= st.folded {
                vec![json!({"type": "text", "text": COLLAPSED})]
            } else {
                self.shown(st, &images[i], shown[i].as_ref(), firsts[i])
            };
            if i == st.dropped {
                let said_: String = words[1..=i.min(words.len() - 1)].iter().filter(|w| !w.is_empty()).cloned()
                    .collect::<Vec<_>>().join("\n");
                let told = if i == n { note } else { "" };
                let mut content = picture;
                content.push(json!({"type": "text", "text": opening(&words[0], self.s.spoken, i)}));
                content.extend(Self::texts(&[&said_, told], "\n"));
                msgs.push(json!({"role": "user", "content": content}));
            } else if !st.turns[i - 1].called {
                let told = if i < n { st.turns[i - 1].note.clone() } else { note.to_string() };
                let mut content = picture;
                content.extend(Self::texts(&[&told, &words[i]], "\n"));
                msgs.push(json!({"role": "user", "content": content}));
            } else {
                let told = if i < n { st.turns[i - 1].note.clone() } else { note.to_string() };
                msgs.extend(self.result(st, i - 1, picture, &told, &words[i]));
            }
            if i < n {
                msgs.push(self.reply(st, i, now));
            }
        }
        msgs
    }

    fn result(&self, st: &State, i: usize, picture: Vec<Value>, told: &str, words: &str) -> Vec<Value> {
        if self.s.dialect == "qwen3" {
            let mut content = vec![json!({"type": "text", "text": "<tool_response>\n"})];
            content.extend(picture);
            content.extend(Self::texts(&[told], "\n"));
            content.push(json!({"type": "text", "text": "\n</tool_response>"}));
            content.extend(Self::texts(&[words], "\n"));
            return vec![json!({"role": "user", "content": content})];
        }
        let count = st.turns[i].read().calls.len().max(1);
        let ids: Vec<String> = (0..count).map(|k| format!("call_{i}_{k}")).collect();
        let mut out: Vec<Value> = ids[..ids.len() - 1].iter()
            .map(|c| json!({"role": "tool", "tool_call_id": c, "content": ""})).collect();
        let mut content = picture;
        content.extend(Self::texts(&[told], "\n"));
        out.push(json!({"role": "tool", "tool_call_id": ids[ids.len() - 1], "content": content}));
        if !words.is_empty() {
            out.push(json!({"role": "user", "content": [{"type": "text", "text": words}]}));
        }
        out
    }

    /// Turn i's reply as the conversation sends it back, `now` the words heard by then: a hushed turn's, and one
    /// spoken over in them, as its call alone.
    fn reply(&self, st: &State, i: usize, now: &Heard) -> Value {
        let t = &st.turns[i];
        let hushed = t.hushed || spoken_over(&t.words, now);
        let reasoning = if i + 1 <= st.folded || hushed { "" } else { t.reasoning.as_str() };
        if self.s.dialect == "qwen3" {
            let text = match (hushed, t.reply.find("<tool_call>")) {
                (true, Some(at)) => &t.reply[at..],
                _ => t.reply.as_str(),
            };
            let mut m = json!({"role": "assistant", "content": [{"type": "text", "text": text}]});
            if !reasoning.is_empty() {
                m["reasoning"] = json!(reasoning);
            }
            return m;
        }
        let Read { calls, words } = t.read();
        let words = if (self.s.bare || hushed) && !calls.is_empty() { "" } else { words.as_str() };
        let mut m = json!({"role": "assistant", "content": words, "reasoning": reasoning, "reasoning_content": reasoning});
        if !calls.is_empty() {
            m["tool_calls"] = Value::Array(calls.iter().enumerate().map(|(k, c)| json!({
                "id": format!("call_{i}_{k}"), "type": "function",
                "function": {"name": "computer_use", "arguments": pyjson::dumps(&Value::Object(c.clone()), WIRE)}}))
                .collect());
        }
        m
    }

    /// The same conversation with every picture whole, for a server that no longer holds one of them.
    fn whole(&self, st: &State, messages: &[Value]) -> Vec<Value> {
        let pictures: HashMap<&str, &str> = st.uids.iter().map(|(img, uid)| (uid.as_str(), &**img)).collect();
        messages.iter().map(|m| {
            let Some(content) = m.get("content").and_then(Value::as_array) else { return m.clone() };
            let mut out = m.clone();
            out["content"] = Value::Array(content.iter().map(|p| {
                let uid = p.get("uuid").and_then(Value::as_str);
                match uid.and_then(|u| pictures.get(u)) {
                    Some(img) if p["type"] == "image_url" && p["image_url"].is_null() => {
                        let mut q = p.clone();
                        q["image_url"] = json!({"url": img});
                        q
                    }
                    _ => p.clone(),
                }
            }).collect());
            out
        }).collect()
    }

    /// The server answered a request: it now holds every picture that went out whole.
    fn had(&self, st: &mut State, messages: &[Value]) {
        for m in messages {
            for p in m.get("content").and_then(Value::as_array).into_iter().flatten() {
                if p["type"] == "image_url" && !p["image_url"].is_null() {
                    if let Some(uid) = p.get("uuid").and_then(Value::as_str).filter(|u| !u.is_empty()) {
                        st.held.insert(uid.to_string());
                    }
                }
            }
        }
    }

    fn headers(&self) -> Vec<Header> {
        if self.s.key.is_empty() { vec![] } else { vec![("Authorization".into(), format!("Bearer {}", self.s.key))] }
    }

    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.s.url.trim_end_matches('/'))
    }

    fn tell(&self, request: &str, content: &str, calls: &BTreeMap<i64, (String, String)>) {
        if request.is_empty() {
            return;
        }
        let writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = writing.as_ref() else { return };
        let args: Vec<&str> = calls.values().map(|(_, a)| a.as_str()).collect();
        let mut typed = to_type(&args.join(" "));
        if typed.is_empty() {
            typed = text_so_far(content).join("\n");
        }
        if typed.is_empty() {
            w(request, content.split("<tool_call>").next().unwrap_or("").trim(), false);
        } else {
            w(request, &typed, true);
        }
    }

    /// One request, its reply streamed. A reply that begins GARBLED is dropped there and asked once more under a fresh
    /// cache salt. Under bare, a request without thinking carries the opening of a call as the start of the reply.
    fn post(&self, messages: &[Value], request: &str, think: bool, again: bool, temperature: f64) -> Result<Reply, Failed> {
        let opening = self.opening(think);
        let mut body = Json::new();
        body.insert("model".into(), json!(self.s.model));
        let mut all = messages.to_vec();
        if !opening.is_empty() {
            all.push(json!({"role": "assistant", "content": opening}));
        }
        body.insert("messages".into(), Value::Array(all));
        if !opening.is_empty() {
            body.insert("continue_final_message".into(), json!(true));
            body.insert("add_generation_prompt".into(), json!(false));
        }
        body.insert("max_tokens".into(), json!(self.s.max_tokens));
        body.insert("temperature".into(), json!(temperature));
        body.insert("top_p".into(), json!(0.9));
        body.insert("stream".into(), json!(true));
        body.insert("stream_options".into(), json!({"include_usage": true}));
        body.insert("chat_template_kwargs".into(), self.template_kwargs(think));
        self.salted(&self.lock(), &mut body);
        self.tools(&mut body);
        self.budget(think, &mut body);
        self.ollama(think, &mut body);
        let (mut content, mut reasoning, mut usage, mut finish, mut garbled) =
            (String::new(), String::new(), Value::Null, String::new(), false);
        let mut calls: BTreeMap<i64, (String, String)> = BTreeMap::new();
        let mut begun = false;          // its first words or call told (set_begins)
        let cancelled = |shared: &Shared| shared.lock().cancelled.has(request);
        let reading = Reading::of(self, request);
        let opened = api::Stream::under(&self.endpoint(), &Value::Object(body), &self.headers(), self.s.timeout, 0,
                                        reading.stop.as_ref());
        let mut stream = match opened {
            Ok(s) => s,
            Err(api::Error::Api(e)) => {
                let said_: Vec<u8> = e.text.as_bytes().iter().copied().take(300).collect();
                if e.status == 400 && String::from_utf8_lossy(&said_).contains("Cache miss") && !self.s.resend {
                    let whole = {
                        let mut st = self.lock();
                        st.held.clear();
                        self.whole(&st, messages)
                    };
                    // Asked again only when that sends whole a picture that went by its uuid: once the pictures it
                    // still has have all gone whole, the server's miss stands (asked again without end, the calls
                    // overflowed the stack).
                    if whole.as_slice() != messages {
                        return self.post(&whole, request, think, again, temperature);
                    }
                }
                return Err(Failed::Endpoint(e));
            }
            Err(e) => {
                if cancelled(self) {
                    return Ok(Reply { text: String::new(), reasoning: String::new(), usage: Value::Null, finish: String::new() });
                }
                return Err(Failed::Link(e));
            }
        };
        loop {
            if cancelled(self) {
                break;
            }
            let chunk = match stream.next() {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => {
                    if cancelled(self) {
                        break;
                    }
                    return Err(Failed::Link(e));
                }
            };
            if let Some(u) = chunk.get("usage").filter(|u| py::truthy(u)) {
                usage = u.clone();
            }
            for ch in chunk.get("choices").and_then(Value::as_array).into_iter().flatten() {
                if let Some(f) = ch.get("finish_reason").filter(|f| py::truthy(f)) {
                    finish = py::str_of(f);
                }
                let delta = ch.get("delta").cloned().unwrap_or(json!({}));
                let piece = |k: &str| delta.get(k).filter(|v| py::truthy(v)).map(py::str_of).unwrap_or_default();
                let tool_calls = delta.get("tool_calls").and_then(Value::as_array).cloned().unwrap_or_default();
                if !request.is_empty() && (!piece("content").is_empty() || !piece("reasoning_content").is_empty()
                                           || !piece("reasoning").is_empty() || !tool_calls.is_empty()) {
                    self.lock().first.entry(request.to_string()).or_insert_with(Instant::now);
                }
                content += &piece("content");
                let r = piece("reasoning_content");
                reasoning += if r.is_empty() { piece("reasoning") } else { r }.as_str();
                for tc in &tool_calls {
                    let index = tc.get("index").and_then(Value::as_i64).unwrap_or(0);
                    let slot = calls.entry(index).or_insert((String::new(), String::new()));
                    let f = tc.get("function").cloned().unwrap_or(json!({}));
                    slot.0 += &f.get("name").filter(|v| py::truthy(v)).map(py::str_of).unwrap_or_default();
                    slot.1 += &f.get("arguments").filter(|v| py::truthy(v)).map(py::str_of).unwrap_or_default();
                }
            }
            self.tell(request, &content, &calls);
            let start: String = (if reasoning.is_empty() { &content } else { &reasoning }).chars().take(64).collect();
            if start.trim_start().starts_with(GARBLED) {
                garbled = true;
                break;
            }
            if !begun && !request.is_empty() && (!content.is_empty() || !calls.is_empty()) {
                begun = true;
                if let Some(b) = self.begins.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    b(request);
                }
            }
        }
        let gone = cancelled(self);
        if finish.is_empty() && !garbled && !gone {
            return Err(Failed::CutOff);
        }
        if !gone {
            self.had(&mut self.lock(), messages);
        }
        if garbled && again {
            // The old reply shut first: a server with one slot (llama-server) would go on writing it, and the request
            // again would wait for it to end.
            drop(stream);
            drop(reading);
            {
                let mut st = self.lock();
                st.salt = format!("osd-{}", salt_hex());
                st.resalted.push(request.to_string());
            }
            return self.post(messages, request, think, false, temperature);
        }
        let mut reply = in_own_form((opening.to_string() + &content).trim());
        for (name, arguments) in calls.values() {
            let args = serde_json::from_str::<Value>(if arguments.is_empty() { "{}" } else { arguments })
                .ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
            reply = (if reply.is_empty() { String::new() } else { reply + "\n" }) + &tool_call_text(name, &args);
        }
        Ok(Reply { text: reply, reasoning: reasoning.trim().to_string(), usage, finish })
    }

    fn call(&self, request: &str, t0: Instant, usage: &Value, reply: &str, finish: &str, think: bool) -> Call {
        let first = self.lock().first.remove(request);
        let n = |v: Option<&Value>| v.and_then(Value::as_i64).unwrap_or(0);
        Call { request: request.into(), seconds: t0.elapsed().as_secs_f64(), prompt_tokens: n(usage.get("prompt_tokens")),
               completion_tokens: n(usage.get("completion_tokens")),
               cached_tokens: n(usage.get("prompt_tokens_details").and_then(|d| d.get("cached_tokens"))),
               reply: reply.into(), finish: finish.into(), think,
               first: first.filter(|f| *f >= t0).map_or(0.0, |f| ((f - t0).as_secs_f64() * 1000.0).round() / 1000.0),
               parts: -1, written: 0, cost: 0.0, model: String::new() }
    }

    /// What is wrong with a reply, for each of which it is asked for once more.
    fn amiss(&self, reply: &str, finish: &str, think: bool, around: &str, partial: bool) -> Vec<&'static str> {
        let (line, calls) = parse_calls(reply);
        let mut out = Vec::new();
        if think && finish == "length" && calls.is_empty() {
            out.push("overthought");
        }
        if self.s.recheck && self.s.think == "auto" && !think && calls.is_empty() && !partial {
            out.push("rethought");
        }
        if !around.is_empty() && calls_key(&calls) == around {
            out.push("looped");
        }
        match to_decision(&line, &calls, 1000.0, 1000.0, &words_of(reply)) {
            Err(_) => out.push("unusable"),
            Ok(d) => {
                if !calls.is_empty() && miscalled(&line, d.step.as_ref()) {
                    out.push("miscalled");
                }
            }
        }
        out
    }

    fn parts(&self, st: &State, pixels: Option<Frame>) -> (Option<Vec<View>>, Option<Frame>) {
        let Some(pixels) = pixels else { return (None, None) };
        let Some(canvas) = &st.canvas else { return (None, Some(pixels)) };
        let found = match changed_parts(Some(canvas), &pixels, self.s.delta) {
            Ok(Some(f)) => f,
            _ => return (None, Some(pixels)),
        };
        if st.base <= self.fold(st, self.images(Some(&part_views(&found, 1, 1)))) {
            return (None, Some(pixels));
        }
        let (w, h) = (pixels.width, pixels.height);
        let mut next = canvas.clone();
        for p in &found {
            let (l, t, r, b) = p.r#box;
            for y in t..b {
                let at = (y * w + l) * 4;
                next.pixels[at..(y * w + r) * 4].copy_from_slice(&pixels.pixels[at..(y * w + r) * 4]);
            }
        }
        (Some(part_views(&found, w, h)), Some(next))
    }

    fn step(self: &Arc<Self>, req: &Plan) -> Result<Decision, Failed> {
        let partial = req.partial;
        let now = Heard::of(req);
        self.mark("picture");
        let image: Url = data_url(&req.observation).map_err(Failed::Picture)?.into();
        let glanced = glance(&image).ok();
        self.mark("pictured");
        let pixels = if self.s.delta > 0.0 { pixels_of(&image).ok() } else { None };
        let (mut messages, words, note, parts, canvas, shown, think, run, period_);
        let told: String;               // the note, how the last action ran, when the screenshot was taken
        {
            let mut st = self.lock();
            if st.today.is_empty() {
                st.today = screen_date(&req.observation);
            }
            note = self.note(&st, &req.history, glanced.as_ref(), &req.unfinished);
            // kept with the turn before (accept): the conversation's first screenshot keeps none, and goes without
            told = st.turns.last().map_or(note.clone(), |t| {
                let new = &req.history[t.seen.min(req.history.len())..];
                let how = if t.called { how_it_ran(new) } else { String::new() };
                noted(&[&note, &how, &taken(&req.since)])
            });
            words = self.layout(&st, Some(&now));
            self.trim(&mut st, false);
            run = self.run(&st);
            let (p, rounds) = if self.came_back(&st, glanced.as_ref()) { period(&run) } else { (0, 0) };
            period_ = p;
            self.hush(&mut st, p * rounds);
            (parts, canvas) = self.parts(&st, pixels);
            messages = self.messages(&mut st, &image, &words, &told, parts.as_ref(), &now);
            st.latest = if parts.is_none() { image.clone() } else { Url::default() };
            shown = st.turns.iter().filter_map(|t| t.parts.clone()).flatten().chain(parts.clone().unwrap_or_default())
                .collect::<Vec<View>>();
            think = self.thinks(&st, &now, &note, &image);
        }
        let mut think = think;
        self.mark("sent");
        let mut t0 = Instant::now();
        let mut got = match self.post(&messages, &req.request, think, true, 0.0) {
            Err(e @ Failed::Endpoint(_)) if window_of(&e.to_string()) > 0 => {
                let window = window_of(&e.to_string());
                {
                    let mut st = self.lock();
                    st.context = st.context.min(window);
                    self.trim(&mut st, true);
                    // Laid out again from the turns as they are now: a reply accepted meanwhile has a turn, and words,
                    // of its own.
                    let words = self.layout(&st, Some(&now));
                    messages = self.messages(&mut st, &image, &words, &told, parts.as_ref(), &now);
                }
                self.post(&messages, &req.request, think, true, 0.0)?
            }
            other => other?,
        };
        self.mark("read");
        let around = if period_ > 0 { run[run.len() - period_].clone() } else { String::new() };
        let mut asked: HashSet<&'static str> = HashSet::new();
        while !self.lock().cancelled.has(&req.request) {
            let Some(why) = self.amiss(&got.text, &got.finish, think, &around, partial).into_iter()
                .find(|w| !asked.contains(w)) else { break };
            asked.insert(why);
            let c = self.call(&req.request, t0, &got.usage, &got.text, why, think);
            self.lock().calls.push(c);
            t0 = Instant::now();
            think = think_again(why).unwrap_or(think || self.s.think == "auto");
            got = self.post(&messages, &req.request, think, true, if think_again(why).is_some() { 0.0 } else { SAMPLED })?;
            self.mark("read");
        }
        let (line, calls) = parse_calls(&got.text);
        let line = if line.is_empty() && !calls.is_empty() { meant(&got.reasoning) } else { line };
        let full = if got.reasoning.is_empty() { got.text.clone() } else {
            format!("<think>\n{}\n</think>\n\n{}", got.reasoning, got.text) };
        let gone = self.lock().cancelled.has(&req.request);
        let mut c = self.call(&req.request, t0, &got.usage, &full, if gone { "cancelled" } else { &got.finish }, think);
        c.parts = parts.as_ref().map_or(-1, |p| p.len() as i64);
        self.lock().calls.push(c);
        let s = &req.observation.screen;
        let d = to_decision(&line, &on_screen(calls.clone(), &shown), s.width.f(), s.height.f(), &words_of(&got.text))?;
        let mut st = self.lock();
        if !st.cancelled.has(&req.request) && !only_waits(req, &d) {
            let turn = Turn { image, reply: got.text, reasoning: got.reasoning, words: now, seen: req.history.len(),
                              called: !calls.is_empty(), ended: d.kind != "act", parts, glance: glanced,
                              ..Turn::default() };
            st.pending.insert(req.request.clone(), (turn, told, canvas));
        }
        drop(st);
        self.mark("decided");
        Ok(d)
    }

    fn release(&self, st: &mut State) {
        let upto = st.folded.min(st.turns.len().saturating_sub(1));
        let from = st.released;
        for t in st.turns[from.min(upto)..upto].iter_mut() {
            t.image = Url::default();
            if let Some(parts) = t.parts.as_mut() {
                for p in parts.iter_mut() {
                    p.1 = String::new();           // its picture goes: clear() would keep the memory it took
                }
            }
        }
        st.released = st.released.max(upto);
        // A dropped turn is out of the conversation for good: only its words heard (the turns after it are laid out
        // against them) and its calls (a loop is told by them) are read again. Its reply, thinking and note go; the
        // reply read first, for its calls. The last turn stays whole, whatever is dropped.
        let dropped = st.dropped.min(st.turns.len().saturating_sub(1));
        for t in st.turns[st.let_go.min(dropped)..dropped].iter_mut() {
            t.read();
            t.reply = String::new();
            t.reasoning = String::new();
            t.note = String::new();
        }
        st.let_go = st.let_go.max(dropped);
        let kept: HashSet<Url> = st.turns[st.released..].iter().flat_map(|t| self.pictures(t)).collect();
        let gone: Vec<Url> = st.uids.keys().filter(|u| !kept.contains(*u)).cloned().collect();
        for url in gone {
            if let Some(uid) = st.uids.remove(&url) {
                st.held.remove(&uid);
            }
        }
    }

    fn pictures(&self, t: &Turn) -> Vec<Url> {
        match &t.parts {
            None => vec![t.image.clone()],
            Some(parts) => {
                let mut out: Vec<Url> = parts.iter().map(|p| p.1.as_str().into()).collect();
                if !parts.is_empty() && self.s.delta_whole > 0 {
                    out.push(shrunk(&t.image, self.s.delta_whole).unwrap_or_default().into());
                }
                out
            }
        }
    }

    fn fold_ahead(&self, st: &mut State) -> Option<Vec<Value>> {
        if !self.s.warm_up || self.s.delta > 0.0 || self.fold(st, 1) <= st.folded
            || !(self.s.think == "on" || self.s.think == "off" || self.budgeted()) {
            return None;
        }
        let image = st.turns.last()?.image.clone();
        let mut words = self.layout(st, None);
        words.push(String::new());
        let now = st.heard.clone();
        let messages = self.messages(st, &image, &words, "", None, &now);
        let reply = messages.iter().rposition(|m| m["role"] == "assistant")?;
        messages[..reply].iter().any(pictured).then(|| warm_cut(&messages[..reply], true))
    }

    fn background(self: &Arc<Self>, messages: Vec<Value>) {
        if let Some(to) = self.ahead.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            to(messages);
            return;
        }
        let me = self.clone();
        let _ = std::thread::Builder::new().name("prefill".into()).spawn(move || me.read_in(messages));
    }

    /// Compute a conversation into the server's prefix cache: continue its last message by one token.
    fn read_in(&self, messages: Vec<Value>) {
        if let Some(to) = self.read.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            to(messages);
            return;
        }
        let think = self.s.think != "off";
        let mut body = Json::new();
        body.insert("model".into(), json!(self.s.model));
        body.insert("messages".into(), Value::Array(messages.clone()));
        body.insert("max_tokens".into(), json!(1));
        body.insert("temperature".into(), json!(0.0));
        if self.s.dialect != "qwen4" {
            body.insert("continue_final_message".into(), json!(true));
            body.insert("add_generation_prompt".into(), json!(false));
        }
        body.insert("chat_template_kwargs".into(), self.template_kwargs(think));
        self.salted(&self.lock(), &mut body);
        self.tools(&mut body);
        self.ollama(think, &mut body);
        let t0 = Instant::now();
        match api::post(&self.endpoint(), &Value::Object(body), &self.headers(), self.s.timeout, 0) {
            Ok(answer) => {
                let usage = answer.get("usage").cloned().unwrap_or(Value::Null);
                let mut st = self.lock();
                self.had(&mut st, &messages);
                let n = |v: Option<&Value>| v.and_then(Value::as_i64).unwrap_or(0);
                st.warmups.push(((t0.elapsed().as_secs_f64() * 1000.0).round() / 1000.0, n(usage.get("prompt_tokens")),
                                 n(usage.get("prompt_tokens_details").and_then(|d| d.get("cached_tokens")))));
            }
            Err(e) => {
                let mut st = self.lock();
                if matches!(&e, api::Error::Api(a) if a.status == 400) {
                    st.held.clear();
                }
                st.warmups.push(((t0.elapsed().as_secs_f64() * 1000.0).round() / 1000.0, 0, 0));
            }
        }
    }

    /// The text of a reply asked for in one piece (the second looks), and why it stopped.
    fn answer(&self, body: Value) -> Result<(String, String), Failed> {
        let d = api::post(&self.endpoint(), &body, &self.headers(), self.s.timeout, 0).map_err(Failed::Link)?;
        let choice = &d["choices"][0];
        Ok((choice["message"].get("content").filter(|c| py::truthy(c)).map(py::str_of).unwrap_or_default(),
            choice.get("finish_reason").filter(|c| py::truthy(c)).map(py::str_of).unwrap_or_default()))
    }

    fn question(&self, text: &str, tokens: i64) -> Result<(String, String), Failed> {
        let mut body = Json::new();
        body.insert("model".into(), json!(self.s.model));
        body.insert("max_tokens".into(), json!(tokens));
        body.insert("temperature".into(), json!(0.0));
        body.insert("messages".into(), json!([{"role": "user", "content": text}]));
        body.insert("chat_template_kwargs".into(), json!({"enable_thinking": false}));
        self.ollama(false, &mut body);
        self.answer(Value::Object(body))
    }
}

/// Eight random bytes in hex, for a fresh cache salt.
fn salt_hex() -> String {
    let mut bytes = [0u8; 8];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes));
    if bytes == [0u8; 8] {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        bytes = (t as u64 ^ std::process::id() as u64).to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Planner for VLMPlanner {
    fn plan(&self, req: &Plan) -> Result<Decision, Failed> {
        self.shared.step(req)
    }

    /// Read the request `req` would make into the server's cache: its words taken as final, its picture the screen as
    /// it is now, the conversation laid out as the request after the final will have it; continued by one token, so
    /// the reply is not asked for. Nothing joins the conversation, and a failure changes nothing. False where the
    /// request after would not read it the same: thinking switched per request (auto) in Qwen4's template, which writes
    /// it on the first line, or parts of a screen (delta), which depend on the screen last shown.
    fn prefill(&self, req: &Plan) -> Result<bool, Failed> {
        let me = &self.shared;
        if !me.s.warm_up || me.s.delta > 0.0 || (me.s.dialect == "qwen4" && me.s.think == "auto" && !me.budgeted()) {
            return Ok(false);
        }
        let now = Heard::of(req);
        let image: Url = data_url(&req.observation).map_err(Failed::Picture)?.into();
        let glanced = glance(&image).ok();
        let messages = {
            let mut st = me.lock();
            if st.today.is_empty() {
                st.today = screen_date(&req.observation);
            }
            let note = me.note(&st, &req.history, glanced.as_ref(), &req.unfinished);
            let words = me.layout(&st, Some(&now));
            me.trim(&mut st, false);
            let run = me.run(&st);
            let (p, rounds) = if me.came_back(&st, glanced.as_ref()) { period(&run) } else { (0, 0) };
            me.hush(&mut st, p * rounds);
            me.messages(&mut st, &image, &words, &note, None, &now)
        };
        me.read_in(messages);
        Ok(true)
    }

    fn address(&self) -> String {
        self.shared.s.url.clone()
    }

    /// The core acted on this reply: it joins the conversation, and replies asked for alongside it are void.
    fn accept(&self, request: &str) {
        let me = &self.shared;
        let ahead = {
            let mut st = me.lock();
            let Some((turn, note, canvas)) = st.pending.remove(request) else { return };
            st.pending.clear();
            if let Some(last) = st.turns.last_mut() {
                last.note = note;
            }
            st.turns.push(turn);
            let len = st.turns.len();
            if len > LONGEST_LOOP {
                st.turns[len - LONGEST_LOOP - 1].glance = None;
            }
            st.latest = Url::default();
            st.heard = st.turns.last().map(|t| t.words.clone()).unwrap_or_default();
            if let Some(c) = canvas {
                st.canvas = Some(c);
                if st.turns.last().is_some_and(|t| t.parts.is_none()) {
                    st.base = st.turns.len();
                }
            }
            let ahead = me.fold_ahead(&mut st);
            me.release(&mut st);
            ahead
        };
        if let Some(m) = ahead {
            me.background(m);
        }
    }

    /// The core no longer wants this reply: stop reading it, and keep it out of the conversation. Its connection is
    /// shut at once, so the server drops the request even before the first word comes (a llama-server with one slot
    /// would otherwise compute all of it while the next request waits).
    fn cancel(&self, request: &str) {
        let stop = {
            let mut st = self.shared.lock();
            st.cancelled.add(request);
            st.pending.remove(request);
            st.reading.get(request).cloned()
        };
        if let Some(stop) = stop {
            stop.set();
        }
    }

    fn check_yes(&self, c: &CheckYes) -> Result<bool, Failed> {
        let (text, stop) = self.shared.question(&yes_question(c), 64)?;
        Ok(yes_answer(&text, &stop))
    }

    fn heard_talk(&self, words: &str) -> Result<bool, Failed> {
        Ok(is_talk(&self.shared.question(&TALK_QUESTION.replace("{words}", words), 8)?.0))
    }

    /// A second look at the model's last word on a task: the user's words, its words and the screen as it is, in a
    /// request of its own; (done, what is left).
    fn check_done(&self, c: &CheckDone) -> Result<(bool, String), Failed> {
        let me = &self.shared;
        let think = me.s.dialect == "qwen4" && me.s.server == VLLM;
        let question = done_question(c, think);
        let mut body = Json::new();
        body.insert("model".into(), json!(me.s.model));
        body.insert("max_tokens".into(), json!(if think { 1024 } else { 256 }));
        body.insert("temperature".into(), json!(0.0));
        body.insert("messages".into(), json!([{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": data_url(&c.observation).map_err(Failed::Picture)?}},
            {"type": "text", "text": question}]}]));
        body.insert("chat_template_kwargs".into(), json!({"enable_thinking": think}));
        me.ollama(false, &mut body);
        if think {
            body.insert("thinking_token_budget".into(), json!(REPLY_THINKING));
        }
        Ok(check_answer(&me.answer(Value::Object(body))?.0))
    }

    /// The user's words have stopped changing: send the conversation as it will read once they are final, through the
    /// newest picture a request has carried since the last reply, as a prefill in the background.
    fn warm(&self, words: &str) -> bool {
        let me = &self.shared;
        let messages = {
            let mut st = me.lock();
            let (image, h) = (st.latest.clone(), st.heard.clone());
            if !(me.s.warm_up && !st.turns.is_empty() && h.partial) || (me.s.dialect == "qwen4" && !me.budgeted()) {
                return false;
            }
            let mut said_ = h.said.clone();
            said_.pop();
            said_.push(words.into());
            let now = Heard { first: h.first, said: said_, partial: false };
            let key = (now.clone(), st.turns.len(), image.clone());
            if st.warmed.as_ref() == Some(&key) {
                return false;
            }
            let words_now = me.layout(&st, Some(&now));
            if words_now[..words_now.len() - 1] == me.layout(&st, None)[..] {
                return false;
            }
            let mut layout = words_now[..words_now.len() - 1].to_vec();
            layout.push(String::new());
            let m = warm_cut(&me.messages(&mut st, &image, &layout, "", None, &now), !image.is_empty());
            st.warmed = Some(key);
            m
        };
        me.background(messages);
        true
    }

    fn calls(&self) -> Vec<Call> {
        self.shared.lock().calls.clone()
    }

    fn warmups(&self) -> Vec<(f64, i64, i64)> {
        self.shared.lock().warmups.clone()
    }

    fn resalted(&self) -> Vec<String> {
        self.shared.lock().resalted.clone()
    }

    fn set_writing(&self, writing: Option<Writing>) {
        *self.shared.writing.lock().unwrap_or_else(|e| e.into_inner()) = writing;
    }

    fn set_begins(&self, begins: Option<Begins>) {
        *self.shared.begins.lock().unwrap_or_else(|e| e.into_inner()) = begins;
    }

    /// Its replies always come in pieces (request's stream).
    fn in_pieces(&self) -> bool {
        true
    }
}

#[cfg(test)]
#[path = "../../../tests/rust/planner/vlm.rs"]
pub(crate) mod tests;
