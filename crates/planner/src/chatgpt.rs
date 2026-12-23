//! Planner on the models of the user's ChatGPT plan, through the Responses API (Sign in with ChatGPT), and on any model
//! behind a chat API (models' chat speaks the same items): the port of Python's kalino/planner/chatgpt.py.
//!
//! The plan's route does not offer OpenAI's computer-use tool, so the computer is a handful of plain functions (click,
//! drag, draw, move, scroll, type, key, wait, and zoom, a closer look answered before any action runs) whose points are
//! pixels of the latest screenshot as sent. Several calls in one reply run in order as one action. With Settings.act the
//! screen's actions go as one function, act, whose list of 1 to ACT_MOST actions runs in order the same way, and a reply
//! reads as if each of them were a call of its own (tool_calls); its answer says what became of each. Store is off, so
//! every request carries the whole conversation: the screenshot and the user's words first, then each reply's items as
//! they came, each call answered with what became of it, and the screenshot after the action in a user message of its
//! own. A reply with no call is the model's last word to the user. The rest is every hosted planner's (hosted).

use crate::brief::{closer, draw, folded, identity, int_of, number, open_app, open_app_tool, own_tools, point_at,
                   stay_quiet_tool, wait_seconds, Failed, Machine, Tool, ALONGSIDE_TEXT, BATCH_TEXT, COLLAPSED,
                   LOOK_FIRST, SPEECH_TEXT, WATCH_TEXT};
use crate::hosted::{decided, Context, Exchange, Format, Settings, ToolCall};
use kalino_base::protocol::{Decision, Json, Observation, Step};
use kalino_base::{keys, py};
use kalino_models::reply::{Asked, Client, Error, Reply, LEAST};
use serde_json::{json, Map, Value};

fn int() -> Value {
    json!({"type": "integer"})
}

/// A function as the Responses API takes it: strict, every argument needed.
pub fn function(name: &str, description: &str, props: Value) -> Value {
    let required: Vec<String> = props.as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
    json!({"type": "function", "name": name, "description": description, "strict": true,
           "parameters": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

/// The screen's actions: each one's name, what it does and its fields, as a function of its own has them (functions)
/// and as one of act's actions (act_function).
pub fn screen_actions() -> Vec<Tool> {
    vec![
        Tool { name: "click", text: "Click at a point.", args: json!({
            "x": int(), "y": int(), "button": {"type": "string", "enum": BUTTONS},
            "count": {"type": "integer", "enum": [1, 2, 3]},
            "hold": {"type": "string", "description": "keys held down during the click, e.g. \"ctrl\"; \"\" for none"},
            "name": {"type": "string", "description": "the text or label of what is clicked, as the screen shows it; \"\" when it has none"}}) },
        Tool { name: "drag", text: "Press the left button at one point, move to another and release it.",
               args: json!({"x1": int(), "y1": int(), "x2": int(), "y2": int()}) },
        Tool { name: "draw", text: "Press the left button at the first point, move through the others in order and release \
                                    it at the last: a curve, a signature, a pattern to unlock.",
               args: json!({"points": {"type": "array", "items": {"type": "object", "properties": {"x": int(), "y": int()},
                                                                  "required": ["x", "y"], "additionalProperties": false}}}) },
        Tool { name: "move", text: "Move the pointer to a point.", args: json!({"x": int(), "y": int()}) },
        Tool { name: "scroll", text: "Scroll at a point.", args: json!({
            "x": int(), "y": int(), "direction": {"type": "string", "enum": ["up", "down", "left", "right"]}, "amount": int()}) },
        Tool { name: "type", text: "Type text with the keyboard.", args: json!({"text": {"type": "string"}}) },
        Tool { name: "key", text: "Press a key or a combination of keys, e.g. \"enter\", \"ctrl+s\".",
               args: json!({"keys": {"type": "string"}}) },
        Tool { name: "wait", text: "Wait some seconds.", args: json!({"seconds": {"type": "number"}}) },
    ]
}

/// A closer look, its own function whether or not the screen's actions go as act.
fn zoom() -> Value {
    function("zoom", "Look closer at an area of the latest screenshot, given by its top-left and bottom-right corners: \
                      it comes back enlarged, from the screen at full resolution. Nothing on the screen changes.",
             json!({"x0": int(), "y0": int(), "x1": int(), "y1": int()}))
}

/// The screen's actions each a function of its own, and the closer look.
pub fn functions() -> Vec<Value> {
    let mut out: Vec<Value> = screen_actions().into_iter().map(|t| function(t.name, t.text, t.args)).collect();
    out.push(zoom());
    out
}

/// The function the screen's actions go as, several to a call, with Settings.act.
pub const ACT: &str = "act";
/// The most actions one act call takes: its list is 1 to this many long.
pub const ACT_MOST: usize = 6;
/// What the system prompt says of act, in BATCH_TEXT's place.
pub const ACT_TEXT: &str = "act carries out its actions in order, and the next screenshot shows the screen after the \
    last of them.";
/// act as its function describes it.
pub const ACT_ABOUT: &str = "Carry out actions on the computer.";

/// The actions act takes on `machine`: the screen's, and opening an app where its agent opens apps by name.
fn act_actions(machine: &Machine) -> Vec<Tool> {
    let mut out = screen_actions();
    out.extend(own_tools(machine, false));
    out
}

/// What one of act's actions cannot run without: what its function needs and, for a click, the name of what it clicks
/// (the engine checks a later click of a batch against it before it runs).
fn act_needs(name: &str) -> Vec<String> {
    let mut need = needs(name).unwrap_or_default();
    if name == "click" {
        need.push("name".into());
    }
    need
}

/// act, as the Responses API takes a function (models' chat_tools makes a chat API's of it): one argument, actions, a
/// list of 1 to ACT_MOST, each an action by name with the fields its function has. The name's description gives each
/// action's line: the fields it needs (act_needs) and those it may have, and what it does. A field two actions
/// describe apart says what it is to each. Not strict: an action has its own fields alone.
pub fn act_function(machine: &Machine) -> Value {
    let all = act_actions(machine);
    let mut fields: Vec<(String, Vec<(&str, Value)>)> = Vec::new();
    for t in &all {
        for (k, v) in t.args.as_object().into_iter().flatten() {
            match fields.iter_mut().find(|(name, _)| name == k) {
                Some((_, seen)) => seen.push((t.name, v.clone())),
                None => fields.push((k.clone(), vec![(t.name, v.clone())])),
            }
        }
    }
    let line = |t: &Tool| {
        let need = act_needs(t.name);
        let rest: Vec<&str> = t.args.as_object().into_iter().flatten().map(|(k, _)| k.as_str())
            .filter(|k| !need.iter().any(|n| n == k)).collect();
        let fields = match (need.is_empty(), rest.is_empty()) {
            (_, true) => need.join(", "),
            (true, false) => format!("optionally {}", rest.join(", ")),
            (false, false) => format!("{}, and optionally {}", need.join(", "), rest.join(", ")),
        };
        format!("{} ({fields}): {}", t.name, t.text)
    };
    let mut properties = Map::new();
    properties.insert("action".into(), json!({"type": "string", "enum": all.iter().map(|t| t.name).collect::<Vec<_>>(),
                                              "description": all.iter().map(line).collect::<Vec<_>>().join("\n")}));
    for (k, seen) in fields {
        let mut field = seen[0].1.clone();
        if seen.iter().any(|(_, v)| *v != seen[0].1) {
            let each: Vec<String> = seen.iter()
                .filter_map(|(a, v)| v.get("description").and_then(Value::as_str).map(|d| format!("{a}: {d}"))).collect();
            field["description"] = json!(each.join("\n"));
        }
        properties.insert(k, field);
    }
    let item = json!({"type": "object", "properties": properties, "required": ["action"], "additionalProperties": false});
    json!({"type": "function", "name": ACT, "description": ACT_ABOUT, "strict": false,
           "parameters": {"type": "object",
                          "properties": {"actions": {"type": "array", "items": item, "minItems": 1, "maxItems": ACT_MOST}},
                          "required": ["actions"], "additionalProperties": false}})
}

/// The buttons a click takes; any other is the left one.
const BUTTONS: [&str; 3] = ["left", "right", "middle"];

/// What each function, and each of act's actions, cannot run without; the rest has defaults. A provider that does not
/// hold the model to the schema lets it leave these out, or call a function it was not given (None).
fn needs(name: &str) -> Option<Vec<String>> {
    let these: &[&str] = match name {
        "click" | "move" => &["x", "y"],
        "drag" => &["x1", "y1", "x2", "y2"],
        "draw" => &["points"],
        "scroll" | "wait" => &[],
        "type" => &["text"],
        "key" => &["keys"],
        "zoom" => ZOOM,
        ACT => &["actions"],
        _ => {
            let own = [open_app_tool(), stay_quiet_tool()].into_iter().find(|t| t.name == name)?;
            return Some(own.args.as_object().map(|a| a.keys().cloned().collect()).unwrap_or_default());
        }
    };
    Some(these.iter().map(|s| s.to_string()).collect())
}

/// A closer look's corners, in the order brief.closer takes them.
const ZOOM: &[&str] = &["x0", "y0", "x1", "y1"];

/// The system prompt: the model told it is Kalino (based on the model it runs on, `runs_on`, when the planner knows
/// that) and the computer it drives; with `act`, the screen's actions go as act.
#[allow(clippy::too_many_arguments)]
pub fn chatgpt_system(today: &str, width: u32, height: u32, spoken: bool, machine: &Machine, alongside: bool,
                      runs_on: &str, act: bool) -> String {
    let batch = if act { ACT_TEXT } else { BATCH_TEXT };
    let mut s = format!("You are {}, and you operate {} for the user. What they say is a request to carry out on it: do \
                         it yourself with the computer functions. Points are pixel coordinates in the latest screenshot, \
                         which is {width}x{height}.\nThe current date is {today}.\nEarlier screenshots may appear as \
                         text: {COLLAPSED}\n{WATCH_TEXT}\n{batch}\nWhen the task is done, or cannot be done, reply \
                         in one short sentence without calling a function.", identity(runs_on), machine.called());
    if spoken {
        s += &format!("\n\n{SPEECH_TEXT}");
        if alongside {
            s += &format!("\n\n{ALONGSIDE_TEXT}");
        }
    }
    s
}

/// Whether an action can be one of act's: the screen's, or opening an app.
fn is_action(name: &str) -> bool {
    screen_actions().iter().chain(&[open_app_tool()]).any(|t| t.name == name)
}

/// An act call's actions, each as a call of its own that answers to the act call (`call`, as it came); or why the call
/// cannot run (a list not 1 to ACT_MOST long, an action that cannot be read or lacks what it needs), when nothing in
/// it runs.
fn act_calls(call: &Json, args: &Json) -> Result<Vec<ToolCall>, String> {
    let nothing = "nothing was done for this call.";
    let Some(list) = args.get("actions").and_then(Value::as_array) else {
        return Err(format!("The actions of this call are not a JSON array; {nothing}"));
    };
    if list.is_empty() {
        return Err(format!("This call has no actions; {nothing}"));
    }
    if list.len() > ACT_MOST {
        return Err(format!("This call has {} actions, more than {ACT_MOST}; {nothing}", list.len()));
    }
    let mut out = Vec::new();
    for (k, item) in list.iter().enumerate() {
        let n = k + 1;
        let Some(a) = item.as_object() else {
            return Err(format!("Action {n} of this call is not a JSON object; {nothing}"));
        };
        let Some(named) = a.get("action") else {
            return Err(format!("Action {n} of this call lacks action; {nothing}"));
        };
        let Some(name) = named.as_str().filter(|name| is_action(name)) else {
            return Err(format!("Action {n} of this call: there is no action named {}; {nothing}", py::repr(named)));
        };
        let missing: Vec<String> = act_needs(name).into_iter().filter(|f| !a.contains_key(f)).collect();
        if !missing.is_empty() {
            return Err(format!("Action {n} of this call ({name}) lacks {}; {nothing}", missing.join(", ")));
        }
        let mut own = a.clone();
        own.shift_remove("action");
        out.push(ToolCall { name: name.into(), args: own, raw: call.clone(), fault: String::new() });
    }
    Ok(out)
}

/// A reply's calls, each with why it cannot run when it cannot; an act call's actions each a call of their own (but
/// for an act call that cannot run: then it stays one, and says why).
pub fn tool_calls(items: &[Value]) -> Vec<ToolCall> {
    items.iter().filter(|i| i["type"] == "function_call").flat_map(|i| {
        let named = i.get("name").cloned().unwrap_or(json!(""));
        let name = py::str_of(&named);
        let text = i.get("arguments").filter(|a| py::truthy(a)).map_or("{}".to_string(), py::str_of);
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        let object = parsed.as_ref().and_then(Value::as_object);
        let mut fault = match (needs(&name), object) {
            (None, _) => format!("There is no function named {}; nothing was done for this call.", py::repr(&named)),
            (Some(_), None) => "The arguments of this call are not a JSON object; nothing was done for this call.".into(),
            (Some(need), Some(a)) => {
                let missing: Vec<&str> = need.iter().map(String::as_str).filter(|k| !a.contains_key(*k)).collect();
                if missing.is_empty() { String::new() } else {
                    format!("This call lacks {}; nothing was done for this call.", missing.join(", ")) }
            }
        };
        let (args, raw) = (object.cloned().unwrap_or_default(), i.as_object().cloned().unwrap_or_default());
        if name == ACT && fault.is_empty() {
            match act_calls(&raw, &args) {
                Ok(each) => return each,
                Err(why) => fault = why,
            }
        }
        vec![ToolCall { name, args, raw, fault }]
    }).collect()
}

/// Whether a call is one of an act call's actions: it answers to that call.
fn of_act(c: &ToolCall) -> bool {
    c.name != ACT && c.raw.get("name").and_then(Value::as_str) == Some(ACT)
}

/// The calls' outputs, each with what became of it; an act call's one output says what became of each of its actions,
/// a numbered line each.
fn outputs<'a>(answers: impl IntoIterator<Item = (&'a ToolCall, &'a str)>) -> Vec<Value> {
    let (mut out, mut lines): (Vec<Value>, Vec<String>) = (Vec::new(), Vec::new());
    let mut act: Option<&ToolCall> = None;
    for (c, said) in answers {
        if !(of_act(c) && act.is_some_and(|a| a.raw == c.raw)) {
            if let Some(a) = act.take() {
                out.push(output(a, &lines.join("\n")));
                lines.clear();
            }
            if !of_act(c) {
                out.push(output(c, said));
                continue;
            }
            act = Some(c);
        }
        lines.push(format!("{}. {}: {said}", lines.len() + 1, c.name));
    }
    if let Some(a) = act {
        out.push(output(a, &lines.join("\n")));
    }
    out
}

fn words_of(message: &Value) -> Vec<String> {
    message.get("content").and_then(Value::as_array).into_iter().flatten().filter(|c| c["type"] == "output_text")
        .map(|c| c.get("text").map_or(String::new(), py::str_of)).collect()
}

/// The core's decision for one reply, points scaled from the screenshot to the screen by (sx, sy).
pub fn chatgpt_decision(items: &[Value], sx: f64, sy: f64, width: f64, height: f64) -> Result<Decision, Failed> {
    let words: Vec<String> = items.iter().filter(|i| i["type"] == "message").flat_map(words_of).collect();
    decided("the model", words.join("\n").trim(), &tool_calls(items), |c| steps(&c.name, &c.args, sx, sy, width, height))
}

fn step(kind: &str, args: Json) -> Step {
    Step { kind: kind.into(), args, ..Step::default() }
}

/// One call as the steps it runs; none for one that changes nothing on the screen (zoom).
fn steps(name: &str, a: &Json, sx: f64, sy: f64, width: f64, height: f64) -> Result<Vec<Step>, Failed> {
    let point = |kx: &str, ky: &str| -> Result<Json, Failed> {
        if !a.contains_key(kx) || !a.contains_key(ky) {
            return Ok(Json::new());
        }
        point_at(a.get(kx), a.get(ky), sx, sy, width, height)
    };
    Ok(match name {
        "click" => {
            let hold = keys::combo(&a.get("hold").map_or(String::new(), py::str_of));
            let button = a.get("button").and_then(Value::as_str).filter(|b| BUTTONS.contains(b)).unwrap_or("left");
            let count = int_of(number(a.get("count"), 1.0))?.clamp(1, 3);
            let label = a.get("name").filter(|n| py::truthy(n)).map_or(String::new(), py::str_of).trim().to_string();
            let mut args = point("x", "y")?;
            args.insert("button".into(), json!(button));
            args.insert("count".into(), json!(count));
            if !hold.is_empty() {
                args.insert("hold".into(), json!(hold));
            }
            if !label.is_empty() {
                args.insert("name".into(), json!(label));
            }
            vec![step("click", args)]
        }
        "drag" => vec![step("move", point("x1", "y1")?), step("drag", point("x2", "y2")?)],
        "draw" => {
            let points: Vec<Json> = a.get("points").and_then(Value::as_array).into_iter().flatten()
                .filter(|p| p.get("x").is_some() && p.get("y").is_some())
                .map(|p| point_at(p.get("x"), p.get("y"), sx, sy, width, height)).collect::<Result<_, _>>()?;
            draw(&points)
        }
        "move" => vec![step("move", point("x", "y")?)],
        "scroll" => {
            let way = a.get("direction").map_or("down".to_string(), py::str_of).to_lowercase();
            let n = int_of(number(a.get("amount"), 3.0))?.max(1);
            let mut args = Json::new();
            args.insert("amount".into(), json!(if way == "up" || way == "right" { n } else { -n }));
            args.insert("axis".into(), json!(if way == "left" || way == "right" { "h" } else { "v" }));
            args.extend(point("x", "y")?);
            vec![step("scroll", args)]
        }
        "type" => vec![step("type", Json::from_iter([("text".to_string(), json!(a.get("text").map_or(String::new(), py::str_of)))]))],
        "key" => vec![step("keys", Json::from_iter([("combo".to_string(),
                                                      json!(keys::combo(&a.get("keys").map_or(String::new(), py::str_of))))]))],
        "wait" => vec![step("wait", Json::from_iter([("seconds".to_string(), json!(wait_seconds(a.get("seconds"))))]))],
        _ if name == open_app_tool().name => open_app(a).into_iter().collect(),
        _ => vec![],
    })
}

fn text(t: &str) -> Value {
    json!({"type": "input_text", "text": t})
}

fn image(url: &str) -> Value {
    json!({"type": "input_image", "image_url": url, "detail": "high"})
}

fn user(content: Vec<Value>) -> Value {
    json!({"role": "user", "content": content})
}

fn output(call: &ToolCall, said: &str) -> Value {
    json!({"type": "function_call_output", "call_id": call.raw.get("call_id").cloned().unwrap_or(json!("")), "output": said})
}

/// A step's input items with its screenshots as COLLAPSED text.
fn collapsed(items: &[Value]) -> Vec<Value> {
    items.iter().map(|i| match i.get("content").and_then(Value::as_array) {
        Some(content) => {
            let mut out = i.clone();
            out["content"] = Value::Array(content.iter().map(|c| if c["type"] == "input_image" { text(COLLAPSED) } else {
                c.clone() }).collect());
            out
        }
        None => i.clone(),
    }).collect()
}

/// The ChatGPT plan's Responses API, and any chat API.
pub struct ChatGPT;

impl ChatGPT {
    /// The functions a request gives: the screen's actions each a function of its own, or with Settings.act all in act
    /// (opening an app one of them); the closer look, and our own calls.
    fn tools(s: &Settings) -> Vec<Value> {
        let mut out = if s.act { vec![act_function(&s.machine), zoom()] } else { functions() };
        out.extend(own_tools(&s.machine, s.spoken).iter().filter(|t| !s.act || t.name != open_app_tool().name)
            .map(|t| function(t.name, t.text, t.args.clone())));
        out
    }
}

impl Format for ChatGPT {
    fn request(&self, c: &Context, conversation: Vec<Value>) -> Asked {
        let mut a = Asked::new();
        a.insert("instructions".into(), json!(chatgpt_system(c.today, c.size.0, c.size.1, c.s.spoken, &c.s.machine,
                                                             c.s.alongside, &c.s.runs_on, c.s.act)));
        a.insert("items".into(), Value::Array(conversation));
        a.insert("tools".into(), Value::Array(ChatGPT::tools(c.s)));
        a.insert("effort".into(), json!(if c.s.think == "off" { LEAST } else { &c.s.effort }));
        a
    }

    fn conversation_key(&self) -> &'static str {
        "items"
    }

    /// act's actions type text too: its type actions' text is what it types.
    fn types(&self, tool: &str) -> bool {
        tool == "type" || tool == ACT
    }

    fn calls(&self, reply: &[Value]) -> Vec<ToolCall> {
        tool_calls(reply)
    }

    fn decide(&self, reply: &[Value], sx: f64, sy: f64, width: f64, height: f64) -> Result<Decision, Failed> {
        chatgpt_decision(reply, sx, sy, width, height)
    }

    /// An act call's actions are answered in one output, a line each (outputs).
    fn next(&self, url: &str, answers: &[(ToolCall, String, bool)], note: &str, words: &str) -> Vec<Value> {
        let mut out = outputs(answers.iter().map(|(c, said, _)| (c, said.as_str())));
        let mut content = vec![image(url)];
        content.extend([note, words].iter().filter(|t| !t.is_empty()).map(|t| text(t)));
        out.push(user(content));
        out
    }

    /// The enlarged areas go in a user message after the answers; an act call is answered once.
    fn closer(&self, reply: &[Value], obs: &Observation, sent: (u32, u32), width: usize) -> Result<Vec<Value>, Failed> {
        let (mut out, mut seen) = (Vec::new(), Vec::new());
        let mut answered: Option<Json> = None;
        for c in tool_calls(reply) {
            if of_act(&c) {
                if answered.as_ref() == Some(&c.raw) {
                    continue;
                }
                answered = Some(c.raw.clone());
            }
            let (url, said) = if c.name != "zoom" {
                (String::new(), LOOK_FIRST.to_string())
            } else if !c.fault.is_empty() {
                (String::new(), c.fault.clone())
            } else {
                let corners: Vec<Value> = ZOOM.iter().map(|k| c.args.get(*k).cloned().unwrap_or(Value::Null)).collect();
                closer(obs, &corners, sent, width).map_err(Failed::Picture)?
            };
            out.push(output(&c, &said));
            if !url.is_empty() {
                seen.push(image(&url));
            }
        }
        if !seen.is_empty() {
            out.push(user(seen));
        }
        Ok(out)
    }

    fn said(&self, reply: &[Value]) -> Vec<Value> {
        reply.to_vec()
    }

    fn shown(&self, reply: &[Value]) -> Vec<String> {
        let mut parts = Vec::new();
        for i in reply {
            match i["type"].as_str() {
                Some("reasoning") => {
                    let said: Vec<String> = i.get("summary").and_then(Value::as_array).into_iter().flatten()
                        .map(|s| s.get("text").map_or(String::new(), py::str_of)).collect();
                    let said = said.join(" ");
                    if !said.is_empty() {
                        parts.push(format!("<think>\n{said}\n</think>"));
                    }
                }
                Some("message") => parts.extend(words_of(i)),
                Some("function_call") => parts.push(format!("{} {}", i.get("name").map_or("None".into(), py::str_of),
                                                            i.get("arguments").map_or("None".into(), py::str_of))),
                _ => {}
            }
        }
        parts
    }

    /// The functions go along: a chat API may refuse an empty list.
    fn question(&self, client: &dyn Client, c: &Context, said: &str, url: &str) -> Result<Reply, Error> {
        let mut content = if url.is_empty() { vec![] } else { vec![image(url)] };
        content.push(text(said));
        let mut a = Asked::new();
        a.insert("instructions".into(), json!("Answer the question."));
        a.insert("effort".into(), json!(LEAST));
        a.insert("tools".into(), Value::Array(ChatGPT::tools(c.s)));
        a.insert("items".into(), json!([user(content)]));
        client.send(&a, None, None)
    }

    /// For good, as folding only grows: the screenshots go out of memory too.
    fn collapse(&self, s: &Settings, turns: &mut [Exchange]) {
        let gone = turns.iter().filter(|t| t.collapsed).count();
        let upto = folded(&vec![1; turns.len() + 1], gone, s.image_max, s.fold, 0);
        let end = upto.min(turns.len());
        for t in turns[gone.min(end)..end].iter_mut() {
            t.user = collapsed(&t.user);
            t.between = collapsed(&t.between);
            t.collapsed = true;
        }
    }
}
