//! No daemon startup, focus activation, arbitrary driver arguments or permission changes.
use crate::local_tools::{bounded, bounded_input, hidden};
use serde_json::{json, Value};
use std::time::Duration;

pub fn available(enabled: bool) -> bool {
    enabled
        && cfg!(windows)
        && bounded(
            hidden("cua-driver.exe").args(["call", "list_windows", r#"{"pid":2147483647}"#]),
            Duration::from_millis(750),
            4096,
        )
        .is_ok_and(|s| {
            serde_json::from_str::<Value>(&s)
                .is_ok_and(|v| (v.is_object() || v.is_array()) && !failed(&v))
        })
}

pub fn request(kind: &str, a: &Value) -> Result<(&'static str, Value), String> {
    let pid = a["pid"].as_u64().filter(|n| u32::try_from(*n).is_ok()).ok_or("invalid pid")?;
    let window = a["window_id"].as_u64().ok_or("missing window_id")?;
    let query = a["query"].as_str().unwrap_or("");
    if kind == "cua_inspect" && window == 0 {
        let mut p = json!({});
        if pid != 0 {
            p["pid"] = json!(pid)
        }
        if !query.is_empty() {
            p["app"] = json!(query)
        }
        return Ok(("list_windows", p));
    }
    if pid == 0 || window == 0 {
        return Err("select a window first".into());
    }
    let mut p =
        json!({"pid":pid,"window_id":window,"session":format!("kalino-{}",std::process::id())});
    match kind {
        "cua_inspect" => {
            p["include_screenshot"] = json!(false);
            p["max_elements"] = json!(100);
            if !query.is_empty() {
                p["query"] = json!(query)
            }
            Ok(("get_window_state", p))
        }
        "cua_browser" => Ok(("get_browser_state", p)),
        "cua_act" => {
            let actions = a["steps"]
                .as_array()
                .filter(|s| (1..=12).contains(&s.len()))
                .ok_or("expected 1-12 steps")?;
            let mut steps = vec![];
            for action in actions {
                let token = action["element_token"]
                    .as_str()
                    .filter(|s| {
                        s.rsplit_once(':')
                            .is_some_and(|(id, i)| !id.is_empty() && i.parse::<u32>().is_ok())
                    })
                    .ok_or("need snapshot_id:index")?;
                steps.push(match action["op"].as_str(){
                    Some("click")=>json!({"click":{"element_token":token}}),
                    Some("set_value")=>json!({"set_value":{"element_token":token,"value":action["value"].as_str().ok_or("missing value")?}}),
                    _=>return Err("use click or set_value".into())
                });
            }
            p["steps"] = Value::Array(steps);
            p["delivery_mode"] = json!("background");
            p["foreground_fallback"] = json!(false);
            p["observe"] = json!({"include_screenshot":false,"max_elements":80});
            Ok(("run_steps", p))
        }
        _ => Err("unsupported driver call".into()),
    }
}
/// Preserve original indices from filtered trees. Never manufacture a token from
/// the position in a filtered array or return passwords and image payloads.
pub fn compact(v: &mut Value, snapshot: Option<&str>) {
    match v {
        Value::Array(rows) => {
            for row in rows {
                compact(row, snapshot);
            }
        }
        Value::Object(obj) => {
            if obj.get("type").and_then(Value::as_str) == Some("image") {
                obj.remove("data");
            }
            for k in [
                "image",
                "screenshot",
                "accessibility_tree_raw",
                "raw_tree",
                "screenshot_frame",
                "frame",
                "bounds",
            ] {
                obj.remove(k);
            }
            if obj.get("is_password") == Some(&Value::Bool(true)) {
                obj.retain(|k, _| matches!(k.as_str(), "is_password" | "index" | "role" | "element_token"));
            }
            let id = obj
                .get("snapshot_id")
                .and_then(Value::as_str)
                .or(snapshot)
                .map(str::to_owned);
            if let (Some(id), Some(i)) = (&id, obj.get("index").and_then(Value::as_u64)) {
                if obj.contains_key("role") && !obj.contains_key("element_token") {
                    obj.insert("element_token".into(), json!(format!("{id}:{i}")));
                }
            }
            for child in obj.values_mut() {
                compact(child, id.as_deref());
            }
        }
        _ => {}
    }
}

fn failed(v: &Value) -> bool {
    v["isError"] == true || v.get("error").is_some_and(|e| !e.is_null()) || v["ok"] == false
        || v.get("refusal").is_some_and(|e| !e.is_null())
}

pub fn result(raw: &str) -> Result<String, String> {
    let mut v: Value =
        serde_json::from_str(raw).map_err(|_| "invalid or oversized driver result")?;
    if failed(&v) || failed(&v["structuredContent"]) || !(v.is_object() || v.is_array()) {
        return Err("driver refused or failed; verify state before retrying".into());
    }
    // An MCP envelope can repeat the whole unredacted tree as text.
    if v["structuredContent"].is_object() || v["structuredContent"].is_array() {
        v = v["structuredContent"].take();
    }
    compact(&mut v, None);
    let s = v.to_string();
    Ok(if s.len() > 12000 {
        format!(
            "{}… [truncated; narrow query]",
            s.chars().take(8000).collect::<String>()
        )
    } else {
        s
    })
}

pub fn execute(kind: &str, args: &Value) -> Result<String, String> {
    let (tool, p) = request(kind, args)?;
    // The 0.86 CLI accepts JSON over stdin. Keep values out of process listings.
    let raw = bounded_input(
        hidden("cua-driver.exe").args(["call", tool]),
        Duration::from_secs(12),
        512 * 1024,
        Some(serde_json::to_vec(&p).map_err(|e| e.to_string())?),
    ).map_err(|_| "driver call failed or timed out; verify state before retrying")?;
    result(&raw)
}
