use super::{matches_id, remaining, Result, Strings, LIMIT, TIMEOUT};
use crate::link;
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs},
    sync::mpsc,
    thread,
    time::Instant,
};

pub(super) struct Http {
    host: String,
    port: u16,
    peer: Option<SocketAddr>,
    request: String,
    session: Option<String>,
    version: Option<String>,
}

fn header_value(s: &str) -> bool {
    s.len() <= 8192 && s.bytes().all(|c| (32..=126).contains(&c))
}

fn addresses(host: &str, port: u16, end: Instant) -> Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    // The OS resolver has no deadline. Its worker can only return addresses,
    // never send a delayed request after the caller has given up.
    let name = host.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(
                (name.as_str(), port)
                    .to_socket_addrs()
                    .map(|a| a.take(16).collect()),
            );
        })
        .map_err(|_| "cannot start MCP resolver")?;
    rx.recv_timeout(remaining(end)?)
        .map_err(|_| TIMEOUT)?
        .map_err(|_| "MCP host lookup failed".into())
}

fn local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

// A trickle of bytes must not reset the request timeout.
struct Socket(TcpStream, Instant);
impl Read for Socket {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let left = remaining(self.1).map_err(|_| io::ErrorKind::TimedOut)?;
        self.0.set_read_timeout(Some(left))?;
        self.0.read(dst)
    }
}

impl Http {
    pub(super) fn new(url: &str, headers: &Strings) -> Result<Self> {
        let rest = url.strip_prefix("http://").ok_or(
            "MCP supports only local/LAN http://; for https:// use a local proxy or stdio bridge",
        )?;
        if url.contains(['#', '\\']) || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("invalid MCP URL".into());
        }
        let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let invalid = "invalid MCP authority or embedded credentials";
        let (host, suffix) = if let Some(v) = authority.strip_prefix('[') {
            let (host, rest) = v.split_once(']').ok_or(invalid)?;
            host.parse::<Ipv6Addr>().map_err(|_| invalid)?;
            (host, rest)
        } else {
            let (host, rest) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
            {
                return Err(invalid.into());
            }
            (host, rest)
        };
        let port = if suffix.is_empty() {
            80
        } else {
            suffix
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or(invalid)?
        };
        let slash = if path.starts_with('/') { "" } else { "/" };
        let mut request = format!("POST {slash}{path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nConnection: close\r\n");
        for (name, value) in headers {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&c))
                || !header_value(value)
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "host"
                        | "connection"
                        | "content-length"
                        | "transfer-encoding"
                        | "accept"
                        | "content-type"
                        | "mcp-session-id"
                        | "mcp-protocol-version"
                        | "upgrade"
                        | "expect"
                )
            {
                return Err("invalid or reserved MCP HTTP header".into());
            }
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        Ok(Self {
            host: host.into(),
            port,
            peer: None,
            request,
            session: None,
            version: None,
        })
    }

    pub(super) fn protocol(&mut self, v: Option<&str>) -> Result<()> {
        if v.is_some_and(|s| !header_value(s)) {
            return Err("invalid MCP protocol version".into());
        }
        self.version = v.map(String::from);
        Ok(())
    }

    pub(super) fn post(&mut self, bytes: &[u8], id: Option<&Value>, end: Instant) -> Result<Value> {
        let mut stream = None;
        // Keep session credentials on the same resolved peer. Leave time for
        // IPv4 fallback when a Windows localhost listener only binds one family.
        let mut peers = match self.peer {
            Some(addr) => vec![addr],
            None => addresses(&self.host, self.port, end)?,
        };
        peers.retain(|a| local(a.ip()));
        let mut peers = peers.into_iter();
        while let Some(addr) = peers.next() {
            let timeout = remaining(end)? / (peers.len() as u32 + 1);
            if let Ok(s) = TcpStream::connect_timeout(&addr, timeout) {
                self.peer = Some(addr);
                stream = Some(s);
                break;
            }
        }
        let mut stream = stream.ok_or("cannot connect to local/LAN MCP server")?;
        let mut request = self.request.clone();
        if let Some(s) = &self.session {
            request.push_str(&format!("Mcp-Session-Id: {s}\r\n"))
        }
        if let Some(s) = &self.version {
            request.push_str(&format!("MCP-Protocol-Version: {s}\r\n"))
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n", bytes.len()));
        for mut part in [request.as_bytes(), bytes] {
            while !part.is_empty() {
                stream
                    .set_write_timeout(Some(remaining(end)?))
                    .map_err(|_| "MCP socket error")?;
                let n = stream
                    .write(part)
                    .map_err(|_| "MCP write failed or timed out")?;
                if n == 0 {
                    return Err("MCP server closed connection".into());
                }
                part = &part[n..];
            }
        }
        let mut reader = BufReader::new(Socket(stream, end));
        let h = link::head(&mut reader).map_err(|_| "invalid MCP HTTP response or timeout")?;
        if !matches!(h.status, 200 | 202 | 204) {
            return Err(format!("MCP HTTP {} (redirects disabled)", h.status));
        }
        if let Some(s) = h.headers.get("mcp-session-id") {
            if s.is_empty() || !header_value(s) {
                return Err("invalid MCP session id".into());
            }
            self.session = Some(s.clone());
        }
        if h.headers
            .get("content-length")
            .is_some_and(|s| !matches!(s.parse::<usize>(),Ok(n) if n <= LIMIT))
        {
            return Err("MCP response exceeds 1 MiB or invalid length".into());
        }
        let Some(id) = id else { return Ok(Value::Null) };
        let mut body = link::response_body(reader, &h)
            .map_err(|_| "invalid MCP HTTP framing")?
            .take(LIMIT as u64 + 1);
        let mime = h
            .headers
            .get("content-type")
            .and_then(|s| s.split(';').next())
            .unwrap_or("")
            .trim();
        if mime.eq_ignore_ascii_case("text/event-stream") {
            return event(BufReader::new(body), id);
        }
        let mut data = Vec::new();
        body.read_to_end(&mut data)
            .map_err(|_| "MCP body read failed or timed out")?;
        if data.len() > LIMIT {
            return Err("MCP response exceeds 1 MiB".into());
        }
        let v: Value = serde_json::from_slice(&data).map_err(|_| "invalid MCP JSON response")?;
        if matches_id(&v, id) {
            Ok(v)
        } else {
            Err("unexpected MCP response id".into())
        }
    }
}

fn event(mut reader: impl BufRead, id: &Value) -> Result<Value> {
    let mut total = 0;
    let mut data = String::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|_| "MCP event read failed or timed out")?;
        total += n;
        if total > LIMIT {
            return Err("MCP response exceeds 1 MiB".into());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if let Ok(v) = serde_json::from_str(&data) {
                if matches_id(&v, id) {
                    return Ok(v);
                }
            }
            data.clear();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
            data.push('\n');
        }
        if n == 0 {
            return Err("MCP event stream ended before response".into());
        }
    }
}
