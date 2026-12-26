//! Checks on a proposed step before anything is shown or sent.
//!
//! The first release sends, deletes or pays only as a step the user was asked about and answered, the model then
//! taking that very step (see same_act, same_step). For presses and clicks the check reads the control's own label
//! and value; the model's label for the step counts only where nothing reads the control it acts on. Selecting or
//! opening a file is never blocked for what the file is called.
//!
//! This crate's own, which Python's does not do: a batch names each act once (refuse), and a number pad's key that
//! deletes a digit typed is not asked about (edits_entry, which the runtime asks with the controls around the click).

use fancy_regex::Regex;
use kalino_base::lang::{self, tr};
use kalino_base::protocol::{step_parts, Element, Json, Step};
use kalino_base::{keys, py};
use serde_json::Value;
use std::sync::OnceLock;

pub const CONTROL_ROLES: &[&str] = &["AXButton", "AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXLink",
    "AXMenuBarItem",
    // the same controls as AT-SPI names them on Linux
    "push button", "toggle button", "menu item", "check menu item", "radio menu item", "link", "menu"];

/// The kinds of act a step is asked about before it runs (kalino start --dangerously-skip-approvals leaves some or
/// all out, the core's asks), each found by its words in every language: English counts whole, in its forms and with
/// "re" in front (Resend, repay; "Eraser tool", "payload", "sender" and "Deleted Items" name no such act); Chinese
/// wherever it is.
pub const ACT_KINDS: &[&str] = &["send", "delete", "pay"];

/// Default high-risk act kinds that ask for confirmation when the user does not override them:
/// everyday sending/submitting passes straight through; only irreversible deletion and payment prompt.
pub const DEFAULT_ASKS: &[&str] = &["delete", "pay"];

fn found(kind: &str) -> &'static Regex {
    static KINDS: OnceLock<Vec<Regex>> = OnceLock::new();
    let all = KINDS.get_or_init(|| ACT_KINDS.iter().map(|k| lang::pattern(k, &[])).collect());
    let i = ACT_KINDS.iter().position(|k| *k == kind).unwrap_or_else(|| panic!("no kind of act {kind:?}"));
    &all[i]
}

/// What a kind of act is called in the user's language.
pub fn kind_name(kind: &str) -> String {
    match kind {
        "send" => tr("sending", &[]),
        "delete" => tr("deleting", &[]),
        "pay" => tr("paying", &[]),
        _ => panic!("no kind of act {kind:?}"),
    }
}

/// A command that takes files or a disk away for good, typed where a shell would run it: at the start of a line, or
/// after sudo, a pipe or another command ("npm run build && rm -rf dist"; "a farm" and "--rm" name none). Python's
/// pattern, written without its verbose layout.
fn erases() -> &'static Regex {
    static ERASES: OnceLock<Regex> = OnceLock::new();
    ERASES.get_or_init(|| {
        let commands = [
            r"(?:rm|rmdir|shred|unlink)[ \t]+[^\s;&|]+(?:[ \t]+[^\s;&|]+)*",
            r"git[ \t]+(?:clean[ \t]+-\w*f|reset[ \t]+--hard)[^\n;&|]*",
            r"find[ \t][^\n;|]*-delete",
            r"dd[ \t][^\n;|]*\bof=\S+",
            r"mkfs\S*[^\n;&|]*",
            r"diskutil[ \t]+erase\w*[^\n;&|]*",
            r"(?:del|erase|rd)[ \t]+[^\n;&|]*",
            r"format(?:\.com|\.exe)?[ \t]+(?:/[^\s]+[ \t]+)*[a-z]:",
            r"(?:Remove-Item|ri)[ \t][^\n;|]*",
            r"(?:Clear-Disk|Format-Volume|Initialize-Disk|Clear-RecycleBin|Remove-Partition|diskpart)\b[^\n;&|]*",
        ];
        Regex::new(&format!(r#"(?mi)(?:^|[;&|({{`]|\bsudo\b|\b(?:cmd(?:\.exe)?\s+/[ck]|(?:pwsh|powershell)(?:\.exe)?\s+-(?:c|command))\s+)['" \t$>#%]*({})"#, commands.join("|"))).expect("the pattern")
    })
}

/// High-risk destructive or system-altering PowerShell / shell commands that must still ask for confirmation.
fn dangerous_shell(command: &str) -> Option<String> {
    if let Some(m) = erasing(command) {
        return Some(m);
    }
    static DANGEROUS: OnceLock<Regex> = OnceLock::new();
    let re = DANGEROUS.get_or_init(|| {
        let patterns = [
            r"(?:shutdown|Stop-Computer|Restart-Computer|bcdedit|cipher[ \t]+/w)\b[^\n;&|]*",
            r"reg(?:\.exe)?[ \t]+(?:delete|add)\b[^\n;&|]*",
            r"(?:Remove-ItemProperty|Set-ExecutionPolicy|icacls|takeown|net[ \t]+user|Remove-LocalUser)\b[^\n;&|]*",
            r"(?:Invoke-Expression|\biex\b)[ \t]+[^\n;&|]*",
        ];
        Regex::new(&format!(
            r"(?mi)(?:(?:^|[;&|(`]|\bsudo\b)[ \t$>#%]*(?:{})|\|[ \t]*(?:pwsh|powershell|cmd|sh|bash)\b[^\n;&|]*)",
            patterns.join("|")
        ))
        .expect("dangerous pattern")
    });
    re.captures(command).ok().flatten()?.get(0).map(|m| m.as_str().trim().to_string())
}

/// High-risk MCP tool names (destructive, irreversible, or payment/transfer).
fn dangerous_mcp_tool(tool: &str) -> bool {
    static DANGEROUS_MCP: OnceLock<Regex> = OnceLock::new();
    let re = DANGEROUS_MCP.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[_\-./])(delete|remove|drop|erase|wipe|format|destroy|purge|reset|kill|shutdown|reboot|pay|purchase|transfer)(?:$|[_\-./])")
            .expect("dangerous mcp pattern")
    });
    // Tool names can use camelCase in addition to separators (filesDelete, bankTransfer).
    let mut start = 0;
    let bytes = tool.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase() {
            if re.is_match(&tool[start..i]).unwrap_or(true) { return true; }
            start = i;
        }
    }
    re.is_match(&tool[start..]).unwrap_or(true)
}

/// Checks whether a background `cua_act` batch contains a high-risk action (delete / pay / send / destructive shell text).
fn dangerous_cua_act(step: &Step, asks: &[&str]) -> String {
    let mut texts: Vec<&str> = Vec::new();
    if !step.label.trim().is_empty() {
        texts.push(&step.label);
    }
    if let Some(steps) = step.args.get("steps").and_then(Value::as_array) {
        for s in steps {
            for field in ["combo", "keys"] {
                if let Some(v) = s.get(field).and_then(Value::as_str) {
                    let combo = keys::combo(v);
                    let act = act_of(&combo);
                    if asks.contains(&act) {
                        return tr("the keys {combo}", &[("combo", &combo)]);
                    }
                }
            }
            for field in ["value", "text"] {
                if let Some(v) = s.get(field).and_then(Value::as_str) {
                    if asks.contains(&"delete") {
                        if let Some(m) = dangerous_shell(v) {
                            return tr("“{text}”", &[("text", m.trim())]);
                        }
                    }
                }
            }
            for field in ["label", "name", "target", "element_label"] {
                if let Some(v) = s.get(field).and_then(Value::as_str) {
                    if !v.trim().is_empty() {
                        texts.push(v);
                    }
                }
            }
        }
    }
    for text in &texts {
        for kind in asks {
            if let Ok(Some(m)) = found(kind).find(text) {
                return tr("“{text}”", &[("text", m.as_str())]);
            }
        }
    }
    String::new()
}

/// The command a text would erase with, as the pattern finds it.
pub fn erasing(text: &str) -> Option<String> {
    let caps = erases().captures(text).ok().flatten()?;
    caps.get(1).map(|m| m.as_str().to_string())
}

/// Screen units: a click this close to the one asked about clicks the same thing, as the model writes a step again
/// (same_step). Where the controls are read, a yes goes only with a click on the control it was said to (lands_on).
pub const NEAR: f64 = 24.0;

/// Screen units: where no control is read under a click the user said yes to, nothing tells two controls a few units
/// apart (two rows of one list) from one another, and a yes goes only with a click this close to that click.
pub const SAME_POINT: f64 = 4.0;

/// Whether two clicks do the same at their points: the same button, as many times, with the same keys held (a yes to
/// a click is no yes to a double click, nor to one with a key held).
pub fn same_doing(a: &Json, b: &Json) -> bool {
    let button = |x: &Json| x.get("button").and_then(Value::as_str).filter(|b| !b.is_empty()).unwrap_or("left").to_string();
    let count = |x: &Json| x.get("count").and_then(Value::as_f64).unwrap_or(1.0);
    let held = |x: &Json| keys::combo(&x.get("hold").map_or(String::new(), py::str_of));
    button(a) == button(b) && count(a) == count(b) && held(a) == held(b)
}

/// The kind of act a shortcut does ("" for none): cmd, which models call super as well, with a delete key deletes in
/// Finder and many apps, and with shift and D sends in Mail; cmd or ctrl with Enter sends in mail and chat apps. Shift
/// with the forward delete key deletes for good in the file managers of Windows and Linux, and does nothing a text
/// needs (the review of 12-25). The forward delete key alone is a text's as much as a file's, and is not asked about.
pub fn act_of(combo: &str) -> &'static str {
    let parts: Vec<&str> = combo.split('+').collect();
    let (key, held) = parts.split_last().map_or(("", &[][..]), |(k, h)| (*k, h));
    let cmd = held.iter().any(|h| *h == "cmd" || *h == "super");
    if key == "enter" && (cmd || held.contains(&"ctrl")) || key == "d" && cmd && held.contains(&"shift") {
        return "send";
    }
    if (key == "backspace" || key == "delete") && cmd || key == "delete" && held.contains(&"shift") {
        "delete"
    } else {
        ""
    }
}

/// Whether a refusal is for the act the user answered about: the answer lets that act through, once.
pub fn same_act(why: &str, yes: &str) -> bool {
    !why.is_empty() && py::casefold(why) == py::casefold(yes)
}

pub fn approval_kind(step:&Step,why:&str)->&'static str {
    if kalino_base::protocol::LOCAL_TOOLS.contains(&step.kind.as_str()) {return "shell"}
    for kind in ACT_KINDS {
        if found(kind).is_match(why).unwrap_or(false) || !refuse(step,None,true,&[kind]).is_empty() {return kind}
    }
    "shell"
}

/// A number as Python's math.dist takes it: an int, a float or a bool.
fn coordinate(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        other => other.as_f64(),
    }
}

/// Whether two steps do the same: the same kinds on the same target with the same keys and text, each click within
/// NEAR of the other's (a model asked again aims at the same control a few points off).
pub fn same_step(a: &Step, b: &Step) -> bool {
    if kalino_base::protocol::LOCAL_TOOLS.contains(&a.kind.as_str()) {
        return a.kind == b.kind && a.target == b.target && a.args == b.args;
    }
    let (pa, pb) = (step_parts(&a.kind, &a.args), step_parts(&b.kind, &b.args));
    if a.kind != b.kind || a.target != b.target || pa.len() != pb.len() {
        return false;
    }
    let rest = |x: &Json| Value::Object(x.iter().filter(|(k, _)| *k != "x" && *k != "y").map(|(k, v)| (k.clone(), v.clone())).collect());
    for ((ka, xa), (kb, xb)) in pa.iter().zip(&pb) {
        if ka != kb || !py::same(&rest(xa), &rest(xb)) || xa.contains_key("x") != xb.contains_key("x") {
            return false;
        }
        if let (Some(x1), Some(x2)) = (xa.get("x"), xb.get("x")) {
            let zero = Value::from(0);
            let point = |x: &Value, p: &Json| Some((coordinate(x)?, coordinate(p.get("y").unwrap_or(&zero))?));
            let (Some((ax, ay)), Some((bx, by))) = (point(x1, xa), point(x2, xb)) else { return false };
            if (ax - bx).hypot(ay - by) > NEAR {
                return false;
            }
        }
    }
    true
}

/// Whether a point lies in a control's frame (none: it lies in no known one).
fn holds(control: &Element, x: f64, y: f64) -> bool {
    control.frame.is_some_and(|f| f.x.f() <= x && x < f.x.f() + f.w.f() && f.y.f() <= y && y < f.y.f() + f.h.f())
}

/// The control `under` is, read at (x, y) where its frame is not read (a control under a point), among `near` (read
/// with their frames): the one of its role and label whose frame holds the point, the smallest where several do. A yes
/// to a click is a yes to that control (lands_on).
pub fn framed(x: f64, y: f64, under: &Element, near: &[Element]) -> Option<Element> {
    near.iter().filter(|e| e.role == under.role && e.label == under.label && holds(e, x, y))
        .min_by(|a, b| {
            let area = |e: &Element| e.frame.map_or(f64::INFINITY, |f| f.w.f() * f.h.f());
            area(a).total_cmp(&area(b))
        }).cloned()
}

/// Whether a click at (x, y), `under` it the control that makes it a step the user is asked about, lands on `control`,
/// one the user said yes to a click on (framed): the same role and label, and the point in its frame. However the click
/// is written (with the control's name or another, or none), it does what the click the user said yes to did.
pub fn lands_on(x: f64, y: f64, under: &Element, control: &Element) -> bool {
    under.role == control.role && under.label == control.label && holds(control, x, y)
}

/// The roles of a key, on a Mac and as AT-SPI names it on Linux.
pub const KEY_ROLES: &[&str] = &["AXButton", "push button"];

/// How far around a click the keys of a number pad are looked for, as a share of the screen's width (edits_entry): as
/// far as a pad's farthest digit from its backspace (a Mac's Calculator, 160 points down to its 0 on a screen 1470 wide).
pub const KEYPAD_REACH: f64 = 0.2;

/// How many keys of one digit each, all different, a number pad has: all ten (a list's page numbers, a calendar's days
/// or numbered rows have no 0, or not each on a key).
pub const KEYPAD_KEYS: usize = 10;

/// How many rows, and how many columns, the digit keys of a number pad lie in at least (page numbers lie in one row,
/// numbered records in one column).
pub const KEYPAD_LINES: usize = 3;

/// Whether a text names deleting and nothing else: one word of deleting, in any language, with no letter or digit
/// beside it ("Delete", "⌫ Delete"; "Delete Account" and "Delete message" say what they delete).
fn only_deleting(text: &str) -> bool {
    let words: Vec<_> = found("delete").find_iter(text).filter_map(Result::ok).collect();
    let [word] = words.as_slice() else { return false };
    !text[..word.start()].chars().chain(text[word.end()..].chars()).any(char::is_alphanumeric)
}

/// The digit a key is labelled with alone ("7", a full-width one too), with the middle of the key and its size; None
/// for anything else, and for a key whose frame is not read (it cannot be placed on a pad).
fn digit_key(e: &Element) -> Option<(char, (f64, f64), (f64, f64))> {
    let mut chars = e.label.trim().chars();
    let f = e.frame?;
    match (chars.next(), chars.next()) {
        (Some(c), None) if KEY_ROLES.contains(&e.role.as_str()) && c.is_numeric() => {
            Some((c, f.center(), (f.w.f(), f.h.f())))
        }
        _ => None,
    }
}

/// How many lines points lie in, along one axis: those closer than half of `gap` (a key's size) to the one before them
/// lie in its line.
fn lines(mut at: Vec<f64>, gap: f64) -> usize {
    at.sort_by(f64::total_cmp);
    at.windows(2).filter(|w| w[1] - w[0] >= gap / 2.0).count() + usize::from(!at.is_empty())
}

/// Whether a control is a key whose words name deleting and nothing else (edits_entry, before what is around it).
pub fn delete_key(control: &Element) -> bool {
    let words: Vec<&str> = [control.label.as_str(), control.value.as_str()].into_iter().filter(|t| !t.trim().is_empty())
        .collect();
    KEY_ROLES.contains(&control.role.as_str()) && !words.is_empty() && words.iter().all(|t| only_deleting(t))
}

/// Whether the controls around a click (`near`, read within KEYPAD_REACH of it) are a number pad's: KEYPAD_KEYS keys of
/// one digit each, all different, laid out in KEYPAD_LINES rows and columns or more.
pub fn keypad(near: &[Element]) -> bool {
    let mut keys: Vec<(char, (f64, f64), (f64, f64))> = Vec::new();
    for k in near.iter().filter_map(digit_key) {
        if !keys.iter().any(|(c, _, _)| *c == k.0) {
            keys.push(k);
        }
    }
    let median = |mut v: Vec<f64>| -> f64 {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let (w, h) = (median(keys.iter().map(|k| k.2 .0).collect()), median(keys.iter().map(|k| k.2 .1).collect()));
    keys.len() >= KEYPAD_KEYS
        && lines(keys.iter().map(|k| k.1 .1).collect(), h) >= KEYPAD_LINES
        && lines(keys.iter().map(|k| k.1 .0).collect(), w) >= KEYPAD_LINES
}

/// Whether a click on `control`, asked about for deleting, deletes only what is being entered: a key whose words name
/// deleting and nothing else (delete_key), on a number pad (keypad: `near`, the controls around the click). A
/// calculator's backspace (a Mac's says “Delete”, in the user's language), a phone's or a PIN pad's Delete: it takes
/// back a digit typed, and is not asked about. A toolbar's or a dialog's Delete, a file's or a message's, has no digit
/// keys around it and is.
pub fn edits_entry(control: &Element, near: &[Element]) -> bool {
    delete_key(control) && keypad(near)
}

/// Whether deleting is the only act a click on `el` is asked about for (refuse, its words and the control's).
pub fn for_deleting_alone(click: &Step, el: &Element, asks: &[&str]) -> bool {
    let others: Vec<&str> = asks.iter().copied().filter(|k| *k != "delete").collect();
    asks.contains(&"delete") && !refuse(click, Some(el), true, asks).is_empty() && refuse(click, Some(el), true, &others).is_empty()
}

pub fn mcp_preview(step: &Step) -> String {
    let mut args = step.args.get("arguments").cloned().unwrap_or(Value::Null);
    kalino_base::protocol::redact_mcp(&mut args);
    let mut text = args.to_string();
    if text.len() > 512 {
        text.truncate(text.floor_char_boundary(496));
        text.push_str(" [truncated]");
    }
    text
}

/// Why this step may not run in this release, or "" if it may. Steps run together are refused if any is, each act
/// named once. `words`:
/// whether the model's own words for the step count (its label, the name it gives what it clicks), as they must where
/// nothing reads the control under a click. Where the desktop reads it, the control decides: a click that selects a
/// chart to delete it next ("Let me first delete the old chart by clicking on it") deletes nothing, and the button or
/// menu item that deletes is checked when it is clicked. `asks`: the kinds of act asked about (ACT_KINDS).
pub fn refuse(step: &Step, element: Option<&Element>, words: bool, asks: &[&str]) -> String {
    match step.kind.as_str() {
        "mcp_list" | "open_url" | "clipboard" => String::new(),
        "mcp_call" => {
            let server = step.args.get("server").and_then(Value::as_str).unwrap_or("");
            let tool = step.args.get("tool").and_then(Value::as_str).unwrap_or("");
            if dangerous_mcp_tool(tool) {
                tr("Call MCP tool {tool} on {server}", &[("tool", tool), ("server", server)])
            } else {
                String::new()
            }
        }
        "run_command" => {
            let command = step.args.get("command").and_then(Value::as_str).unwrap_or("");
            if let Some(bad) = dangerous_shell(command) {
                tr("Run PowerShell: {command}", &[("command", bad.trim())])
            } else {
                String::new()
            }
        }
        "cua_act" => dangerous_cua_act(step, asks),
        "seq" => {                      // each act in it is named, once: a yes to the batch is a yes to them all
            let mut whys: Vec<String> = Vec::new();
            for (kind, args) in step_parts(&step.kind, &step.args) {
                let why = refuse(&Step { kind, args, label: step.label.clone(), ..Step::default() }, element, words, asks);
                if !why.is_empty() && !whys.contains(&why) {
                    whys.push(why);
                }
            }
            whys.join(&tr(", ", &[]))
        }
        "keys" => {
            let combo = keys::combo(&step.args.get("combo").map_or(String::new(), py::str_of));
            let act = act_of(&combo);
            if asks.contains(&act) { tr("the keys {combo}", &[("combo", &combo)]) } else { String::new() }
        }
        "type" => {
            let text = step.args.get("text").map_or(String::new(), py::str_of);
            let erased = if asks.contains(&"delete") { dangerous_shell(&text) } else { None };
            erased.map_or(String::new(), |m| tr("“{text}”", &[("text", m.trim())]))
        }
        "press" | "click" => {
            let mut texts = Vec::new();
            if words {
                texts.push(step.label.clone());
                texts.push(step.args.get("name").filter(|v| py::truthy(v)).map_or(String::new(), py::str_of));
            }
            if let Some(e) = element.filter(|e| CONTROL_ROLES.contains(&e.role.as_str())) {
                texts.push(e.label.clone());
                texts.push(e.value.clone());
            }
            for text in &texts {
                for kind in asks {
                    if let Ok(Some(m)) = found(kind).find(text) {
                        return tr("“{text}”", &[("text", m.as_str())]);
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}
