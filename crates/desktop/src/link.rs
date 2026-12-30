//! The core's side of HTTP: a request to an agent (or to an OSWorld guest's server) and its answer, plain HTTP/1.1 to
//! this machine or to the end of a tunnel. Connections stay open between calls, since over an SSH tunnel a new one
//! costs a round trip: a call takes one at rest, whichever thread it is on, and puts it back once its answer was read
//! whole. The runtime calls from a new thread each time, so connections kept by thread would pile up at the other end
//! (an agent takes 64 at most); a few at rest are enough, and calls at once each have their own. One unused for IDLE is
//! opened anew. No proxy is asked: one the user's environment names is for the rest of the network, and an agent is
//! here or at this end of a tunnel.

use kalino_base::exceptions::Exception;
use kalino_wire::wire::{Json, HEAD_MOST};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A connection unused this long is opened anew before a request goes out on it: the other end may have let it go.
pub const IDLE: Duration = Duration::from_secs(10);
/// Connections kept at rest at most: calls at once beyond these open one each, closed once they are answered.
pub const KEPT: usize = 4;
/// What a head past HEAD_MOST is called (http.client's LineTooLong).
const TOO_LONG: &str = "headers too long";

#[derive(Debug)]
pub enum Fault {
    /// The other end refused the token (401).
    Token,
    /// The other end refused the token, to a request asked as urllib asks (once): an error status there.
    Refused,
    /// No connection, or it broke, or nothing came in time.
    Link(io::Error),
    /// A request asked as urllib asks (once) that never reached the other end: no connection, or it broke before the
    /// request was out (urllib's URLError).
    Unsent(io::Error),
    /// What came back is not HTTP.
    Garbled(String),
    /// An answer that is not the JSON object it should be.
    NotJson(String),
    /// An error status, where only a success is an answer.
    Status(u16),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Fault::Token | Fault::Refused => f.write_str("the agent refused the token"),
            Fault::Link(e) | Fault::Unsent(e) => write!(f, "{e}"),
            Fault::Garbled(why) => write!(f, "not an HTTP answer: {why}"),
            Fault::NotJson(why) => write!(f, "not a JSON object: {why}"),
            Fault::Status(code) => write!(f, "HTTP error {code}"),
        }
    }
}

impl std::error::Error for Fault {}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Fault {
        Fault::Link(e)
    }
}

impl Fault {
    /// A connection that broke or was never there, or an answer that broke off: a question may be asked again on a new
    /// connection. Nothing coming in time is not one of these: the other end may still be at it.
    pub fn broken(&self) -> bool {
        match self {
            Fault::Garbled(_) => true,
            Fault::Link(e) | Fault::Unsent(e) => matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::NotConnected),
            _ => false,
        }
    }

    /// Nothing came in time.
    pub fn timed_out(&self) -> bool {
        matches!(self, Fault::Link(e) | Fault::Unsent(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock))
    }

    /// The name of the exception Python's core raises for the same failure: on a link asked as http.client asks (call
    /// and stream, the agent's), the OSError subclass of the system's error, RemoteDisconnected for a connection closed
    /// before any answer and IncompleteRead for one closed inside it; on one asked as urllib asks (once: the guest's
    /// server, an agent's health), URLError for a request that never reached the other end and HTTPError for an error
    /// status.
    pub fn kind(&self) -> &'static str {
        match self {
            Fault::Token => Exception::PermissionError.name(),
            Fault::Unsent(_) => Exception::UrlError.name(),
            Fault::Status(_) | Fault::Refused => Exception::HttpError.name(),
            Fault::Garbled(why) if why == TOO_LONG => Exception::LineTooLong.name(),
            Fault::Garbled(_) => Exception::BadStatusLine.name(),
            Fault::NotJson(_) => Exception::JsonDecodeError.name(),
            Fault::Link(e) => os_error(e).name(),
        }
    }
}

/// Why the link itself ended a read or a connection, for os_error to name: the other end closed the connection before
/// any answer, or inside one; or its name was not found.
#[derive(Debug)]
enum Cause {
    Unanswered,
    Midway,
    Lookup(String),
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Cause::Unanswered => f.write_str("Remote end closed connection without response"),
            Cause::Midway => f.write_str("the other end closed the connection"),
            Cause::Lookup(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Cause {}

/// The OSError subclass Python raises for a system's error (or http.client's, for a connection closed early).
fn os_error(e: &io::Error) -> Exception {
    match e.get_ref().and_then(|c| c.downcast_ref::<Cause>()) {
        Some(Cause::Unanswered) => return Exception::RemoteDisconnected,
        Some(Cause::Midway) => return Exception::IncompleteRead,
        Some(Cause::Lookup(_)) => return Exception::Gaierror,
        None => {}
    }
    match e.kind() {
        io::ErrorKind::ConnectionRefused => Exception::ConnectionRefusedError,
        io::ErrorKind::ConnectionReset => Exception::ConnectionResetError,
        io::ErrorKind::ConnectionAborted => Exception::ConnectionAbortedError,
        io::ErrorKind::BrokenPipe => Exception::BrokenPipeError,
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Exception::TimeoutError,
        io::ErrorKind::NotFound => Exception::FileNotFoundError,
        io::ErrorKind::AlreadyExists => Exception::FileExistsError,
        io::ErrorKind::PermissionDenied => Exception::PermissionError,
        io::ErrorKind::Interrupted => Exception::InterruptedError,
        _ => Exception::OsError,
    }
}

/// An answer as it came: its status, its Content-Type and its body.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub kind: String,
    pub body: Vec<u8>,
}

impl Answer {
    /// The body as a JSON object; an empty body is an empty object.
    pub fn json(&self) -> Result<Json, Fault> {
        object(&self.body)
    }

    /// The answer itself when its status is a success, else Fault::Status (Fault::Refused for 401), as urllib takes an
    /// answer.
    pub fn success(self) -> Result<Answer, Fault> {
        match self.status {
            200..=299 => Ok(self),
            401 => Err(Fault::Refused),
            code => Err(Fault::Status(code)),
        }
    }
}

/// Bytes as a JSON object; none at all is an empty one.
pub fn object(bytes: &[u8]) -> Result<Json, Fault> {
    if bytes.is_empty() {
        return Ok(Json::new());
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(other) => Err(Fault::NotJson(format!("{:.80}", other.to_string()))),
        Err(e) => Err(Fault::NotJson(e.to_string())),
    }
}

/// Where a URL points: its host, its port (`port` when it names none) and the path it gives before every request's own.
/// "host:port" without a scheme is taken as http.
pub fn place(url: &str, port: u16) -> (String, u16, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let (host, given) = if let Some(inner) = authority.strip_prefix('[') {
        match inner.split_once(']') {
            Some((h, after)) => (h, after.strip_prefix(':')),
            None => (inner, None),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let host = if host.is_empty() { "127.0.0.1".to_string() } else { host.to_lowercase() };
    let port = given.and_then(|p| p.parse::<u16>().ok()).filter(|&p| p != 0).unwrap_or(port);
    let path = path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').to_string();
    (host, port, path)
}

/// How an answer's body is framed, and so where it ends.
enum Framing {
    Length(u64),
    Chunked { left: u64, done: bool },
    /// Until the other end closes the connection.
    Close,
}

/// An answer's body as it comes, read as far as it goes and no further.
pub struct Body<R: BufRead> {
    from: R,
    framing: Framing,
}

impl<R: BufRead> Body<R> {
    fn chunk_size(&mut self) -> io::Result<u64> {
        let mut line = String::new();
        if self.from.by_ref().take(1024).read_line(&mut line)? == 0 {
            return Err(eof());
        }
        let size = line.trim().split(';').next().unwrap_or("").trim();
        u64::from_str_radix(size, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a chunk without its size"))
    }

    fn crlf(&mut self) -> io::Result<()> {
        let mut end = String::new();
        self.from.by_ref().take(16).read_line(&mut end)?;
        if end.trim().is_empty() && end.ends_with('\n') {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidData, "a chunk not ended by a line break"))
        }
    }
}

/// The other end closed the connection inside an answer.
fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, Cause::Midway)
}

impl<R: BufRead> Read for Body<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.framing {
            Framing::Length(0) => Ok(0),
            Framing::Length(left) => {
                let most = buf.len().min(left.min(usize::MAX as u64) as usize);
                let n = self.from.read(&mut buf[..most])?;
                if n == 0 {
                    return Err(eof());
                }
                self.framing = Framing::Length(left - n as u64);
                Ok(n)
            }
            Framing::Chunked { done: true, .. } => Ok(0),
            Framing::Chunked { left, .. } => {
                let left = if left == 0 {
                    let size = self.chunk_size()?;
                    if size == 0 {
                        loop {                            // the trailer, up to the empty line that ends it
                            let mut line = String::new();
                            if self.from.by_ref().take(8192).read_line(&mut line)? == 0 || line.trim().is_empty() {
                                break;
                            }
                        }
                        self.framing = Framing::Chunked { left: 0, done: true };
                        return Ok(0);
                    }
                    size
                } else {
                    left
                };
                let most = buf.len().min(left.min(usize::MAX as u64) as usize);
                let n = self.from.read(&mut buf[..most])?;
                if n == 0 {
                    return Err(eof());
                }
                let left = left - n as u64;
                if left == 0 {
                    self.crlf()?;
                }
                self.framing = Framing::Chunked { left, done: false };
                Ok(n)
            }
            Framing::Close => self.from.read(buf),
        }
    }
}

/// Exactly `n` bytes from a body, however its chunks fall; UnexpectedEof when it ends first.
pub fn exactly(r: &mut impl Read, n: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![0u8; n];
    r.read_exact(&mut out).map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { eof() } else { e })?;
    Ok(out)
}

/// An answer's status line and headers (names in lower case).
struct Head {
    status: u16,
    headers: HashMap<String, String>,
    keeps: bool,              // HTTP/1.1, and the other end did not say it closes the connection
}

fn head(r: &mut impl BufRead) -> Result<Head, Fault> {
    let mut budget = HEAD_MOST;
    let mut line = || -> Result<String, Fault> {
        let mut raw = Vec::new();
        let n = r.by_ref().take(budget as u64).read_until(b'\n', &mut raw)?;
        if n == 0 {
            let cause = if budget == HEAD_MOST { Cause::Unanswered } else { Cause::Midway };
            return Err(Fault::Link(io::Error::new(io::ErrorKind::UnexpectedEof, cause)));
        }
        if !raw.ends_with(b"\n") {
            return Err(Fault::Garbled(TOO_LONG.into()));
        }
        budget -= n;
        Ok(String::from_utf8_lossy(&raw).trim_end_matches(['\r', '\n']).to_string())
    };
    let first = line()?;
    let mut words = first.splitn(3, ' ');
    let version = words.next().unwrap_or("");
    let status = words.next().and_then(|s| s.parse::<u16>().ok());
    let status = match (version.starts_with("HTTP/"), status) {
        (true, Some(s)) => s,
        _ => return Err(Fault::Garbled(format!("{first:.80}"))),
    };
    let mut headers = HashMap::new();
    loop {
        let l = line()?;
        if l.is_empty() {
            break;
        }
        if let Some((name, value)) = l.split_once(':') {
            headers.insert(name.trim().to_lowercase(), value.trim().to_string());
        }
    }
    let closes = headers.get("connection").map_or(false, |c| c.eq_ignore_ascii_case("close"));
    Ok(Head { status, keeps: version == "HTTP/1.1" && !closes, headers })
}

fn framing(h: &Head) -> Result<Framing, Fault> {
    if h.headers.get("transfer-encoding").map_or(false, |t| t.to_lowercase().contains("chunked")) {
        return Ok(Framing::Chunked { left: 0, done: false });
    }
    match h.headers.get("content-length") {
        Some(n) => n.parse::<u64>().map(Framing::Length).map_err(|_| Fault::Garbled(format!("Content-Length {n}"))),
        None if h.status == 204 || h.status == 304 || (100..200).contains(&h.status) => Ok(Framing::Length(0)),
        None => Ok(Framing::Close),
    }
}

/// One connection to the other end, read through a buffer that stays with it.
struct Conn {
    reader: BufReader<TcpStream>,
}

fn connect(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let lookup = |why: String| io::Error::new(io::ErrorKind::NotFound, Cause::Lookup(why));
    let mut last = lookup(format!("no address for {host}"));
    for addr in (host, port).to_socket_addrs().map_err(|e| lookup(e.to_string()))? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The request as it goes on the wire.
fn request(host: &str, port: u16, method: &str, path: &str, token: &str, body: Option<&[u8]>, close: bool) -> Vec<u8> {
    let at = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut out = format!("{method} {path} HTTP/1.1\r\nHost: {at}\r\nAccept-Encoding: identity\r\n");
    if !token.is_empty() {
        out += &format!("Authorization: Bearer {token}\r\n");
    }
    if close {
        out += "Connection: close\r\n";
    }
    if let Some(b) = body {
        out += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len());
    }
    out += "\r\n";
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body.unwrap_or_default());
    bytes
}

impl Conn {
    fn open(host: &str, port: u16, timeout: Duration) -> Result<Conn, Fault> {
        Ok(Conn { reader: BufReader::new(connect(host, port, timeout)?) })
    }

    /// A request and its whole answer; whether the connection may carry another.
    fn exchange(&mut self, wire: &[u8]) -> Result<(Answer, bool), Fault> {
        self.reader.get_mut().write_all(wire)?;
        self.answer()
    }

    /// The whole answer to the request sent; whether the connection may carry another.
    fn answer(&mut self) -> Result<(Answer, bool), Fault> {
        let h = head(&mut self.reader)?;
        let framing = framing(&h)?;
        let keeps = h.keeps && !matches!(framing, Framing::Close);
        let mut body = Vec::new();
        if let Framing::Length(n) = framing {
            body.reserve(n.min(1 << 26) as usize);
        }
        Body { from: &mut self.reader, framing }.read_to_end(&mut body)?;
        let kind = h.headers.get("content-type").cloned().unwrap_or_default();
        Ok((Answer { status: h.status, kind, body }, keeps))
    }
}

/// A body that streams on (an agent's /watch), with what it takes to end it from another thread.
pub struct Stream {
    pub status: u16,
    pub body: Body<BufReader<TcpStream>>,
    socket: TcpStream,
}

impl Stream {
    /// A handle that ends the stream: a read blocked on it returns at once.
    pub fn ender(&self) -> io::Result<Ender> {
        Ok(Ender(self.socket.try_clone()?))
    }
}

/// Ends a stream from another thread.
pub struct Ender(TcpStream);

impl Ender {
    pub fn end(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

struct Kept {
    conn: Conn,
    used: Instant,
}

/// The other end of HTTP: where it is, the token every request carries, how long to wait, and the connections to it
/// at rest.
pub struct Link {
    pub host: String,
    pub port: u16,
    prefix: String,
    token: String,
    timeout: Duration,
    kept: Mutex<Vec<Kept>>,
}

impl Link {
    /// `url` as http://host:port (or host:port), with `port` when it names none; `token` empty for none; `timeout` for
    /// connecting and for each wait on the other end.
    pub fn new(url: &str, port: u16, token: &str, timeout: Duration) -> Link {
        let (host, port, prefix) = place(url, port);
        Link { host, port, prefix, token: token.into(), timeout: timeout.max(Duration::from_millis(1)),
               kept: Mutex::new(Vec::new()) }
    }

    pub fn url(&self) -> String {
        let at = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("http://{at}:{}{}", self.port, self.prefix)
    }

    /// A connection at rest, the one used last, or (`fresh`, or none at rest) a new one.
    fn take(&self, fresh: bool) -> Result<Conn, Fault> {
        let kept = if fresh { None } else {
            let mut kept = self.kept.lock().unwrap();
            kept.retain(|k| k.used.elapsed() <= IDLE);                // one left too long closes as it goes
            kept.pop()
        };
        match kept {
            Some(k) => Ok(k.conn),
            None => Conn::open(&self.host, self.port, self.timeout),
        }
    }

    /// A connection whose answer was read whole, back at rest; past KEPT, the one at rest longest closes.
    fn keep(&self, conn: Conn) {
        let mut kept = self.kept.lock().unwrap();
        kept.retain(|k| k.used.elapsed() <= IDLE);
        kept.push(Kept { conn, used: Instant::now() });
        if kept.len() > KEPT {
            kept.remove(0);
        }
    }

    /// The connections at rest now.
    #[cfg(test)]
    pub fn at_rest(&self) -> usize {
        self.kept.lock().unwrap().len()
    }

    /// One request on a connection at rest (or a new one), its body the JSON given. A question (GET) is asked once more
    /// on a new connection when the one at rest turns out to be closed; anything else never is, since it may have been
    /// done. Any status is an answer but 401, which is Fault::Token.
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Answer, Fault> {
        let data = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        let wire = request(&self.host, self.port, method, &(self.prefix.clone() + path), &self.token,
                           data.as_deref(), false);
        for attempt in 0..2 {
            let outcome = self.take(attempt > 0).and_then(|mut c| c.exchange(&wire).map(|got| (c, got)));
            match outcome {
                Ok((conn, (answer, keeps))) => {
                    if keeps {
                        self.keep(conn);
                    }
                    if answer.status == 401 {
                        return Err(Fault::Token);
                    }
                    return Ok(answer);
                }
                Err(e) if attempt == 0 && method == "GET" && e.broken() => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!("the second attempt returns")
    }

    /// One request on a connection of its own, closed after it, waiting up to `timeout`: a success, or the status as
    /// a Fault.
    pub fn once(&self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<Answer, Fault> {
        self.request_once(method, path, body, timeout)?.success()
    }

    /// Keep the status and body for callers that must distinguish a rejected action from a lost acknowledgement.
    pub(super) fn request_once(&self, method: &str, path: &str, body: Option<&Value>, timeout: Duration)
                               -> Result<Answer, Fault> {
        let data = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        let wire = request(&self.host, self.port, method, &(self.prefix.clone() + path), &self.token,
                           data.as_deref(), true);
        // As urllib's urlopen: a failure before the request is out is URLError; one in the answer is itself.
        let unsent = |f: Fault| if let Fault::Link(e) = f { Fault::Unsent(e) } else { f };
        let mut c = Conn::open(&self.host, self.port, timeout.max(Duration::from_millis(1))).map_err(unsent)?;
        c.reader.get_mut().write_all(&wire).map_err(|e| unsent(e.into()))?;
        Ok(c.answer()?.0)
    }

    /// A GET whose answer streams on, on a connection of its own: each wait on it up to `timeout`.
    pub fn stream(&self, path: &str, timeout: Duration) -> Result<Stream, Fault> {
        let wire = request(&self.host, self.port, "GET", &(self.prefix.clone() + path), &self.token, None, false);
        let socket = connect(&self.host, self.port, timeout.max(Duration::from_millis(1)))?;
        let mut reader = BufReader::new(socket.try_clone()?);
        reader.get_mut().write_all(&wire)?;
        let h = head(&mut reader)?;
        let framing = framing(&h)?;
        Ok(Stream { status: h.status, body: Body { from: reader, framing }, socket })
    }
}
