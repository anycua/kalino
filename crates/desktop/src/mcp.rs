//! One immutable configuration per local session. Discovery starts only the selected
//! server. Never retry a call after sending it, even when the connection broke.
mod http;
mod stdio;

use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
type Strings = BTreeMap<String, String>;
const LIMIT: usize = 1024 * 1024;
const TIMEOUT: &str = "MCP timeout; verify state before retrying";

#[derive(Default)]
pub struct Client {
    servers: BTreeMap<String, Server>,
}

struct Server {
    endpoint: Endpoint,
    readonly: Vec<String>,
    timeout: Duration,
    session: Mutex<Option<Session>>,
}

enum Endpoint {
    Command(String, Vec<String>, Strings),
    Http(String, Strings),
}

fn strings(v: Option<&Value>) -> Result<Vec<String>> {
    let Some(v) = v else { return Ok(vec![]) };
    v.as_array()
        .ok_or("expected array")?
        .iter()
        .map(|x| {
            x.as_str()
                .filter(|s| !s.contains('\0'))
                .map(String::from)
                .ok_or_else(|| "invalid string".into())
        })
        .collect()
}

fn pairs(v: Option<&Value>) -> Result<Strings> {
    let Some(v) = v else {
        return Ok(Strings::new());
    };
    v.as_object()
        .ok_or("expected string map")?
        .iter()
        .map(|(k, v)| {
            let value = v.as_str().ok_or("expected string value")?;
            if k.is_empty() || k.contains(['\0', '=']) || value.contains('\0') {
                return Err("invalid name or value".into());
            }
            Ok((k.clone(), value.to_string()))
        })
        .collect()
}

impl Server {
    fn parse(v: &Value) -> Result<Self> {
        let endpoint = match (
            v.get("command"),
            v.get("url").or_else(|| v.get("serverUrl")),
        ) {
            (Some(Value::String(c)), None) if !c.trim().is_empty() && !c.contains('\0') => {
                Endpoint::Command(c.clone(), strings(v.get("args"))?, pairs(v.get("env"))?)
            }
            (None, Some(Value::String(url))) if !url.is_empty() => {
                Endpoint::Http(url.clone(), pairs(v.get("headers"))?)
            }
            _ => return Err("expected either command or url".into()),
        };
        let seconds = match v.get("timeout_secs") {
            Some(t) => t.as_u64().ok_or("invalid timeout_secs")?.clamp(1, 60),
            None => 20,
        };
        Ok(Self {
            endpoint,
            readonly: strings(v.get("readonly_tools"))?,
            timeout: Duration::from_secs(seconds),
            session: Mutex::default(),
        })
    }

    fn request(&self, method: &str, params: Value) -> Result<Value> {
        let mut slot = self.session.try_lock().map_err(|_| "MCP server busy")?;
        let end = Instant::now() + self.timeout;
        let mut old = slot.take();
        let mut session = if old.as_mut().is_some_and(Session::alive) {
            old.unwrap()
        } else {
            drop(old);
            Session::open(&self.endpoint, end)?
        };
        let response = session.send(method, Some(params), end)?;
        *slot = Some(session);
        result(response)
    }
}

impl Client {
    pub fn load(path: &Path) -> Self {
        let mut data = Vec::new();
        let read = File::open(path).and_then(|f| f.take(LIMIT as u64 + 1).read_to_end(&mut data));
        let parsed = match read {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => Err(e.to_string()),
            Ok(n) if n > LIMIT => Err("configuration exceeds 1 MiB".into()),
            Ok(_) => Self::parse(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data)),
        };
        parsed.unwrap_or_else(|e| {
            eprintln!("skyvox: ignoring MCP config {} ({e})", path.display());
            Self::default()
        })
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self::default());
        }
        let root: Value = serde_json::from_slice(data)
            .map_err(|e| format!("invalid JSON at {}:{}", e.line(), e.column()))?;
        let mut client = Self::default();
        for (name, v) in root["mcpServers"]
            .as_object()
            .ok_or("expected mcpServers object")?
        {
            if v["disabled"] == true {
                continue;
            }
            if name.trim().is_empty()
                || name.len() > 128
                || name.chars().any(char::is_control)
                || v.get("disabled").is_some_and(|b| !b.is_boolean())
            {
                return Err("invalid server name or disabled flag".into());
            }
            let server = Server::parse(v).map_err(|why| format!("server {name}: {why}"))?;
            client.servers.insert(name.clone(), server);
        }
        Ok(client)
    }

    pub fn names(&self) -> Vec<String> {
        self.servers.keys().cloned().collect()
    }

    pub fn readonly(&self, server: &str, tool: &str) -> bool {
        self.servers
            .get(server)
            .is_some_and(|s| s.readonly.iter().any(|t| t == tool))
    }

    pub fn preapproved(&self, step: &kalino_base::protocol::Step) -> bool {
        step.kind == "mcp_call"
            && self.available(&step.kind, &step.args)
            && self.readonly(
                step.args["server"].as_str().unwrap(),
                step.args["tool"].as_str().unwrap(),
            )
    }

    pub fn available(&self, kind: &str, args: &serde_json::Map<String, Value>) -> bool {
        let Some(name) = args.get("server").and_then(Value::as_str) else {
            return false;
        };
        match kind {
            "mcp_list" => {
                if name.is_empty() {
                    !self.servers.is_empty()
                } else {
                    self.servers.contains_key(name)
                }
            }
            "mcp_call" => {
                self.servers.contains_key(name)
                    && args.get("arguments").is_some_and(Value::is_object)
                    && args.get("tool").and_then(Value::as_str).is_some_and(|s| {
                        !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
                    })
            }
            _ => false,
        }
    }

    pub fn execute(&self, kind: &str, args: &Value) -> Result<String> {
        if !args.as_object().is_some_and(|a| self.available(kind, a)) {
            return Err("invalid or disabled MCP tool".into());
        }
        let name = args["server"].as_str().unwrap();
        if name.is_empty() {
            return Ok(short(json!(self.names()).to_string(), 8192));
        }
        let server = &self.servers[name];
        if kind == "mcp_list" {
            let query = args["query"].as_str().unwrap_or("").to_lowercase();
            let mut tools = vec![];
            let mut cursor: Option<String> = None;
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..16 {
                let params = match &cursor {
                    Some(c) => json!({"cursor": c}),
                    None => json!({}),
                };
                let list = server.request("tools/list", params)?;
                for t in list["tools"]
                    .as_array()
                    .ok_or("invalid MCP tools/list result")?
                {
                    let Some(name) = t["name"].as_str() else {
                        continue;
                    };
                    let desc = t["description"].as_str().unwrap_or("");
                    if !name.to_lowercase().contains(&query) && !desc.to_lowercase().contains(&query) {
                        continue;
                    }
                    let schema = &t["inputSchema"];
                    let params: Vec<_> = schema["properties"]
                        .as_object()
                        .into_iter()
                        .flat_map(|o| o.keys())
                        .take(32)
                        .collect();
                    let required: Vec<_> = schema["required"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .take(32)
                        .collect();
                    tools.push(json!({"name":name,"description":short(desc.into(),160),"params":params,"required":required}));
                    if tools.len() == 24 {
                        break;
                    }
                }
                if tools.len() == 24 {
                    break;
                }
                match list
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    Some(next) if seen.insert(next.to_string()) => cursor = Some(next.to_string()),
                    _ => break,
                }
            }
            return Ok(short(Value::Array(tools).to_string(), 8192));
        }
        let mut v = server.request(
            "tools/call",
            json!({"name":args["tool"],"arguments":args["arguments"]}),
        )?;
        let failed = v["isError"] == true;
        if v["structuredContent"].is_object() || v["structuredContent"].is_array() {
            v = v["structuredContent"].take();
        }
        kalino_base::protocol::redact_mcp(&mut v);
        let text = short(v.to_string(), 8192);
        if failed {
            Err(text)
        } else {
            Ok(text)
        }
    }

    pub fn close(&self) {
        for s in self.servers.values() {
            s.session.lock().unwrap_or_else(|p| p.into_inner()).take();
        }
    }
}

fn short(mut s: String, max: usize) -> String {
    const END: &str = " [truncated]";
    if s.len() > max {
        s.truncate(s.floor_char_boundary(max - END.len()));
        s.push_str(END);
    }
    s
}

fn result(mut message: Value) -> Result<Value> {
    if let Some(error) = message.get("error") {
        return Err(format!(
            "MCP JSON-RPC error {}",
            error["code"].as_i64().unwrap_or(-1)
        ));
    }
    message
        .get_mut("result")
        .map(Value::take)
        .ok_or_else(|| "missing MCP result".into())
}

struct Session {
    transport: Transport,
    id: u64,
}

enum Transport {
    Pipe(stdio::Pipe),
    Http(http::Http),
}

impl Session {
    fn open(endpoint: &Endpoint, end: Instant) -> Result<Self> {
        let transport = match endpoint {
            Endpoint::Command(cmd, args, env) => {
                Transport::Pipe(stdio::Pipe::open(cmd, args, env)?)
            }
            Endpoint::Http(url, headers) => Transport::Http(http::Http::new(url, headers)?),
        };
        let mut s = Self { transport, id: 0 };
        let init = result(s.send(
            "initialize",
            Some(json!({
                "protocolVersion":"2024-11-05","capabilities":{},
                "clientInfo":{"name":"skyvox","version":env!("CARGO_PKG_VERSION")}
            })),
            end,
        )?)?;
        if let Transport::Http(h) = &mut s.transport {
            h.protocol(init["protocolVersion"].as_str())?;
        }
        s.send("notifications/initialized", None, end)?;
        Ok(s)
    }

    fn alive(&mut self) -> bool {
        match &mut self.transport {
            Transport::Pipe(pipe) => pipe.alive(),
            Transport::Http(_) => true,
        }
    }

    fn send(&mut self, method: &str, params: Option<Value>, end: Instant) -> Result<Value> {
        let mut msg = json!({"jsonrpc":"2.0","method":method});
        if let Some(params) = params {
            self.id += 1;
            msg["id"] = json!(self.id);
            msg["params"] = params;
        }
        let mut bytes = serde_json::to_vec(&msg).map_err(|_| "invalid MCP request")?;
        if bytes.len() > LIMIT {
            return Err("MCP request exceeds 1 MiB".into());
        }
        let id = msg.get("id");
        match &mut self.transport {
            Transport::Pipe(pipe) => pipe.exchange(&mut bytes, id, end),
            Transport::Http(http) => http.post(&bytes, id, end),
        }
    }
}

fn matches_id(message: &Value, id: &Value) -> bool {
    message["jsonrpc"] == "2.0" && message.get("method").is_none() && message.get("id") == Some(id)
}

fn remaining(end: Instant) -> Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| TIMEOUT.into())
}
