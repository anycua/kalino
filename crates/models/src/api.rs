//! Requests to a hosted model's HTTP API, the same for every provider: JSON goes out, JSON or server-sent events come
//! back, over HTTP/1.1 written here on the standard library's sockets and rustls, so no provider's SDK and no HTTP
//! library's own pool stands in the way of the rules below. Anthropic's Messages API, OpenAI's Responses API and
//! every Chat Completions API are plain POSTs. The prompt cache is the server's and rides on the request alone.
//!
//! Connections stay open between requests, for opening one takes several round trips (TCP, TLS). One serves a
//! request at a time, so requests under way at once each have their own; connect() opens one ahead of a request about
//! to come. They go through the proxy the environment or the system names, as Python's urllib finds it (proxies); a
//! server on this machine never does.
//!
//! What goes twice. A POST is paid for once the API has it, so one that got no answer (cut off, timed out) is not
//! sent again: whether to ask anew is the caller's to decide, and to pay for. It is sent again after a short wait when
//! the API turned it down in a way that may pass (408, 409, 429, a 5xx or 529, as its retry-after and x-should-retry
//! allow), or was never reached (Unreached); and at once, on a new connection, when one kept from before turns out to
//! be closed without a byte of an answer: the API had closed it while it idled, and the request crossed the news on
//! its way.
//!
//! Any other answer is an ApiError, which carries the status and the body as the API sent them. A redirect is
//! followed on the same host only: to any other the key would go along.
//!
//! Why no HTTP library. Whether a POST goes twice decides whether a call is paid for twice, and only the code that
//! holds the connection can tell a request sent on a connection kept from before, and answered by its closing before
//! any byte came, from one that may have reached the API: ureq keeps its pool to itself (no connection opened ahead
//! goes in it, and no request says whether it went on a kept one or what came back on it), and reaches a proxy its
//! own way (one proxy for every scheme, plain HTTP through CONNECT too); hyper would bring an async runtime, and its
//! size, into a core that has none. HTTP/1.1 as a client speaks it is small: a request line and headers out, a status
//! line, headers and a body framed by its length, by chunks or by the connection's end back. So it is written here,
//! on the TLS (rustls) and the WebSocket (tungstenite) crates the voice crate brings anyway.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, RwLock};
use std::time::{Duration, SystemTime};

use base64::Engine;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use kalino_base::exceptions::Exception;
use kalino_base::hosts::here;
use kalino_base::py::{str_of as said, truthy};
use serde_json::{Map, Value};

use crate::proxies::{self, Proxies};
use crate::values;

pub const USER_AGENT: &str = concat!("skyvox/", env!("CARGO_PKG_VERSION"));
pub const AGAIN: [u16; 8] = [408, 409, 429, 500, 502, 503, 504, 529];      // statuses that may pass when asked again
pub const RETRY_AFTER_MAX: f64 = 60.0;  // a retry-after longer than this is not waited for (the usual backoff is)
/// Seconds a connection may have idled and still be used. Servers close theirs after about a minute; and one from
/// before the machine slept or changed networks can be dead without a word, and the request on it would wait out its
/// timeout.
pub const KEEP_FOR: f64 = 45.0;
pub const KEPT: usize = 4;              // idle connections kept at most for one API
pub const LINGER: f64 = 0.5;            // seconds the end of a finished answer is waited for
pub const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
pub const HOPS: usize = 5;              // redirects followed at most
const LINE_MAX: usize = 65536;          // the longest status or header line read
const HEADERS_MAX: usize = 100;

/// A header as it goes out: its name and value.
pub type Header = (String, String);

// ----------------------------------------------------------------------------------------------------- the errors

/// An API's error answer: its status (the HTTP status; for an error inside a stream, the stream's own), the body as
/// JSON (empty when it was not JSON), and read from its error object: code, kind (its type), param and message. Its
/// text is the status and the body as it came, which is what a caller searches for words in.
#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: u16,
    pub text: String,
    pub url: String,
    pub body: Map<String, Value>,
    pub error: Map<String, Value>,
    pub code: String,
    pub kind: String,
    pub param: String,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, text: &str, url: &str) -> ApiError {
        let body = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(m)) if !text.is_empty() => m,
            _ => Map::new(),
        };
        let err = body.get("error").cloned().unwrap_or_else(|| Value::Object(body.clone()));
        let error = match err {
            Value::Object(m) => m,
            other => Map::from_iter([("message".to_string(), Value::String(said(&other)))]),
        };
        let field = |k: &str| error.get(k).filter(|v| truthy(v)).map(said).unwrap_or_default();
        let (code, kind, param, message) = (field("code"), field("type"), field("param"), field("message"));
        ApiError { status, text: text.to_string(), url: url.to_string(), body, error, code, kind, param, message }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text: String = self.text.chars().take(2000).collect();
        if self.url.is_empty() {
            write!(f, "{}: {}", self.status, text)
        } else {
            write!(f, "{} answered {}: {}", self.url, self.status, text)
        }
    }
}

/// What can become of a request.
#[derive(Clone, Debug)]
pub enum Error {
    /// The API answered with an error.
    Api(ApiError),
    /// No connection to the API could be opened, so the request was never sent.
    Unreached(String),
    /// No answer, or no more of it, within the time given.
    Timeout(String),
    /// The connection ended inside the answer (or before any, on a connection of its own).
    Cut(String),
    /// What came is not the answer it should be: not HTTP, not JSON, not the reply's shape.
    Broken(String),
    /// The request was given up while its answer was coming.
    Dropped(String),
    /// Not the address of an API.
    Address(String),
}

impl Error {
    /// Whether the API turned the request down or never had it (unreached, or no address to go to): nothing is paid
    /// for.
    pub fn refused(&self) -> bool {
        matches!(self, Error::Api(_) | Error::Unreached(_) | Error::Address(_))
    }

    /// The name Python gives the exception, as a worker that caught it writes it: an error answer is an APIError, no
    /// answer in time a TimeoutError, a connection that ended inside the answer a ConnectionError, an answer that is
    /// not what it should be a ValueError, anything else on the way an OSError.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Api(_) => Exception::ApiError.name(),
            Error::Timeout(_) => Exception::TimeoutError.name(),
            Error::Cut(_) => Exception::ConnectionError.name(),
            Error::Broken(_) => Exception::ValueError.name(),
            Error::Unreached(_) | Error::Dropped(_) | Error::Address(_) => Exception::OsError.name(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(e) => e.fmt(f),
            Error::Unreached(s) | Error::Timeout(s) | Error::Cut(s) | Error::Broken(s) | Error::Dropped(s)
            | Error::Address(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

/// A request given up: set once, by whoever no longer wants the answer, and seen by whoever is waiting for it. A
/// request sent under it (request_under, Stream::under) has its connection shut the moment it is set, from whichever
/// thread sets it: a reader blocked on the answer wakes at once with the answer ended (Dropped), and the server sees
/// the connection go, so a model server drops the request then, while it is still reading the prompt too. One set
/// before its request goes keeps the request from going.
#[derive(Clone, Default)]
pub struct Stop(Arc<(Mutex<Given>, Condvar)>);

/// Whether a Stop is set, and the connection its request is on.
#[derive(Default)]
struct Given {
    up: bool,
    on: Option<Arc<TcpStream>>,
}

/// Keep the original handle alive. On Windows shutdown alone can leave an
/// already pending recv blocked until SO_RCVTIMEO. Cancel that I/O too.
pub(crate) fn interrupt(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "kernel32")]
        extern "system" {
            fn CancelIoEx(handle: *mut std::ffi::c_void, overlapped: *mut std::ffi::c_void) -> i32;
        }
        // SAFETY: the borrowed stream owns this handle for the whole call.
        // Null cancels all pending operations on this retired connection.
        unsafe { CancelIoEx(stream.as_raw_socket() as *mut _, std::ptr::null_mut()); }
    }
}

impl Stop {
    pub fn new() -> Stop {
        Stop::default()
    }

    pub fn set(&self) {
        let mut g = lock(&self.0 .0);
        g.up = true;
        if let Some(conn) = g.on.take() {
            interrupt(&conn);
        }
        self.0 .1.notify_all();
    }

    pub fn clear(&self) {
        lock(&self.0 .0).up = false;
    }

    pub fn is_set(&self) -> bool {
        lock(&self.0 .0).up
    }

    /// Whether it was set within `seconds`.
    pub fn wait(&self, seconds: f64) -> bool {
        let guard = lock(&self.0 .0);
        let (g, _) = self.0 .1.wait_timeout_while(guard, secs(seconds), |g| !g.up).unwrap_or_else(|e| e.into_inner());
        g.up
    }

    /// The request goes on this connection, which is shut when this is set; false when it is set already.
    fn watch(&self, conn: &Arc<TcpStream>) -> bool {
        let mut g = lock(&self.0 .0);
        if g.up {
            return false;
        }
        g.on = Some(conn.clone());
        true
    }

    /// The connection is the request's no longer: its answer was let go, or it serves the next request.
    fn unwatch(&self) {
        lock(&self.0 .0).on = None;
    }
}

/// What a request under a Stop that was set comes to: no answer, nothing more read.
fn dropped(host: &str) -> Error {
    Error::Dropped(format!("{host}: given up"))
}

/// A mutex's guard, whether or not a thread that held it panicked.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn secs(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.clamp(0.001, 1e9))
}

// ---------------------------------------------------------------------------------------------- the addresses

/// An answer's headers, as they came; a name is looked up whatever its case, and the first of it counts.
#[derive(Clone, Debug, Default)]
pub struct Headers(pub Vec<(String, String)>);

impl Headers {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The content type, lowercased and without its parameters: text/plain when there is none, or none that reads.
    pub fn content_type(&self) -> String {
        let Some(value) = self.get("content-type") else { return "text/plain".into() };
        let kind = value.split(';').next().unwrap_or("").trim().to_lowercase();
        if kind.matches('/').count() == 1 { kind } else { "text/plain".into() }
    }
}

/// A URL in its parts, as Python's urllib.parse.urlsplit cuts it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Url {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

/// A URL in its parts, as urlsplit cuts it: the scheme lowercased, the netloc after //, then the path, the query and
/// the fragment.
pub fn split(url: &str) -> Url {
    let mut rest = url;
    let mut out = Url::default();
    if let Some(i) = rest.find(':') {
        let s = &rest[..i];
        if !s.is_empty() && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
            out.scheme = s.to_ascii_lowercase();
            rest = &rest[i + 1..];
        }
    }
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        out.netloc = after[..end].to_string();
        rest = &after[end..];
    }
    if let Some(i) = rest.find('#') {
        out.fragment = rest[i + 1..].to_string();
        rest = &rest[..i];
    }
    if let Some(i) = rest.find('?') {
        out.query = rest[i + 1..].to_string();
        rest = &rest[..i];
    }
    out.path = rest.to_string();
    out
}

impl Url {
    /// The URL written back whole, as urlunsplit writes it.
    pub fn unsplit(&self) -> String {
        let mut s = String::new();
        if !self.scheme.is_empty() {
            s += &self.scheme;
            s.push(':');
        }
        if !self.netloc.is_empty() || self.scheme == "http" || self.scheme == "https" {
            s += "//";
            s += &self.netloc;
        }
        s += &self.path;
        if !self.query.is_empty() {
            s.push('?');
            s += &self.query;
        }
        if !self.fragment.is_empty() {
            s.push('#');
            s += &self.fragment;
        }
        s
    }

    fn userinfo(&self) -> Option<&str> {
        self.netloc.rfind('@').map(|i| &self.netloc[..i])
    }

    /// The host and its port as written, without the user and password some addresses carry before them.
    pub fn hostport(&self) -> &str {
        self.netloc.rfind('@').map_or(&self.netloc[..], |i| &self.netloc[i + 1..])
    }

    /// The address as a message may say it: its scheme, host, port and path. Never the user and password before the
    /// host, nor the query or the fragment: either may hold a key (a signed address to a file holds one in its query).
    pub fn shown(&self) -> String {
        let scheme = if self.scheme.is_empty() { String::new() } else { format!("{}://", self.scheme) };
        format!("{scheme}{}{}", self.hostport(), self.path)
    }

    /// The host, lowercased, without the brackets around an IPv6 address; None when there is none.
    pub fn hostname(&self) -> Option<String> {
        let hp = self.hostport();
        let host = if let Some(inside) = hp.strip_prefix('[') {
            inside.split(']').next().unwrap_or("")
        } else {
            hp.split(':').next().unwrap_or("")
        };
        (!host.is_empty()).then(|| host.to_lowercase())
    }

    /// The port written in the URL; Address when it is not one.
    pub fn port(&self) -> Result<Option<u16>, Error> {
        let hp = self.hostport();
        let after = match hp.strip_prefix('[') {
            Some(inside) => inside.split_once(']').map(|(_, r)| r).unwrap_or(""),
            None => hp.split_once(':').map(|(_, p)| p).map_or("", |p| &hp[hp.len() - p.len() - 1..]),
        };
        let Some(digits) = after.strip_prefix(':') else { return Ok(None) };
        if digits.is_empty() {
            return Ok(None);
        }
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return Err(Error::Address(format!("the port of {:?} is no number", self.hostport())));
        }
        digits.parse::<u16>().map(Some).map_err(|_| Error::Address(format!("the port of {:?} is out of range", self.hostport())))
    }

    /// The user named before the host, when there is one.
    pub fn username(&self) -> Option<String> {
        self.userinfo().map(|u| u.split(':').next().unwrap_or("").to_string())
    }

    /// The password after the user, when there is one.
    pub fn password(&self) -> Option<String> {
        self.userinfo().and_then(|u| u.split_once(':').map(|(_, p)| p.to_string()))
    }
}

fn default_port(u: &Url) -> Result<u16, Error> {
    Ok(match u.port()? {
        Some(p) if p != 0 => p,
        _ if u.scheme == "https" => 443,
        _ => 80,
    })
}

/// Where a redirect's Location leads from `base`, as urljoin resolves it.
pub fn join(base: &str, to: &str) -> String {
    if to.is_empty() {
        return base.to_string();
    }
    let b = split(base);
    let t = split(to);
    if !t.scheme.is_empty() && (t.scheme != b.scheme || !t.netloc.is_empty()) {
        return to.to_string();
    }
    let mut out = Url { scheme: b.scheme.clone(), fragment: t.fragment.clone(), ..Url::default() };
    if to.starts_with("//") || (!t.scheme.is_empty() && !t.netloc.is_empty()) {
        out.netloc = t.netloc;
        out.path = dots(&t.path);
        out.query = t.query;
        return out.unsplit();
    }
    out.netloc = b.netloc.clone();
    if t.path.is_empty() {
        out.path = b.path.clone();
        out.query = if to.contains('?') { t.query } else { b.query };
    } else {
        out.path = if t.path.starts_with('/') {
            dots(&t.path)
        } else {
            let dir = b.path.rfind('/').map_or("/", |i| &b.path[..=i]);
            dots(&format!("{}{}", if dir.is_empty() { "/" } else { dir }, t.path))
        };
        out.query = t.query;
    }
    out.unsplit()
}

/// A path with its "." and ".." segments taken out.
fn dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let parts: Vec<&str> = path.split('/').collect();
    for (i, seg) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        match *seg {
            "." => {
                if last {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

/// The way to an API: its scheme, host and port, and the proxy it goes through ("" for none).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Way {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub proxy: String,
}

pub(crate) fn way(url: &str) -> Result<Way, Error> {
    way_in(url, &proxies::current())
}

/// The way to the API at `url` with these proxies.
pub(crate) fn way_in(url: &str, all: &Proxies) -> Result<Way, Error> {
    let u = split(url);
    let wrong = |why: &str| Error::Address(format!("not the address of an API: {} ({why})", kalino_base::py::repr_str(&u.shown())));
    let host = u.hostname().filter(|_| u.scheme == "http" || u.scheme == "https")
        .ok_or_else(|| wrong("no http or https, or no host"))?;
    let port = default_port(&u).map_err(|e| wrong(&e.to_string()))?;
    let past = here(&host) || all.passes(&u.netloc);        // no proxy finds a server on this machine
    let proxy = if past { String::new() } else { all.of(&u.scheme) };
    Ok(Way { scheme: u.scheme, host, port, proxy })
}

/// Where a proxy is (host and port), and the header that carries its user and password when its address does.
struct Proxy {
    host: String,
    port: u16,
    login: Option<String>,
}

fn proxy_of(address: &str) -> Result<Proxy, Error> {
    let at = split(&if address.contains("://") { address.to_string() } else { format!("http://{address}") });
    let host = at.hostname().ok_or_else(|| Error::Address(format!("not the address of a proxy: {:?}", at.shown())))?;
    let port = default_port(&at)?;
    let login = at.username().map(|user| {
        let pair = format!("{}:{}", unquote(&user, false), unquote(&at.password().unwrap_or_default(), false));
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair))
    });
    Ok(Proxy { host, port, login })
}

/// %XX decoded, as Python's unquote does; with `plus`, a + as a space too, as unquote_plus reads a form's field.
pub fn unquote(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(if plus && b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ------------------------------------------------------------------------------------------- the connections

static TLS: RwLock<Option<Arc<ClientConfig>>> = RwLock::new(None);

/// How HTTPS is checked from now on: tests trust a certificate of their own. HTTP/1.1 is what it offers.
pub fn set_tls(mut config: ClientConfig) {
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    *TLS.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(config));
}

/// How HTTPS is checked: by the system, as it checks its own (the macOS and Windows verifiers, and Linux's
/// certificates), set up once.
pub(crate) fn tls() -> Result<Arc<ClientConfig>, String> {
    if let Some(c) = TLS.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return Ok(c.clone());
    }
    use rustls_platform_verifier::BuilderVerifierExt;
    #[allow(deprecated)]        // ring has no post-quantum key exchange; the APIs take the classic ones as well
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()
        .and_then(|b| b.with_platform_verifier()).map_err(|e| e.to_string())?.with_no_client_auth();
    let mut config = config;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TLS.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| Arc::new(config)).clone())
}

pub(crate) struct SharedTcp(Arc<TcpStream>);

impl Read for SharedTcp {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> { self.0.as_ref().read(out) }
}

impl Write for SharedTcp {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> { self.0.as_ref().write(buf) }
    fn flush(&mut self) -> io::Result<()> { self.0.as_ref().flush() }
}

pub(crate) enum Pipe {
    Plain(Arc<TcpStream>),
    Tls(Box<StreamOwned<ClientConnection, SharedTcp>>),
}

/// An open connection, with what has been read from it and not yet taken.
pub(crate) struct Conn {
    pipe: Pipe,
    buf: Vec<u8>,
    at: usize,
}

impl Conn {
    pub(crate) fn tcp(&self) -> &Arc<TcpStream> {
        match &self.pipe {
            Pipe::Plain(s) => s,
            Pipe::Tls(t) => &t.sock.0,
        }
    }

    pub(crate) fn set_timeout(&self, seconds: f64) {
        let _ = self.tcp().set_read_timeout(Some(secs(seconds)));
        let _ = self.tcp().set_write_timeout(Some(secs(seconds)));
    }

    /// Whether an idle connection is still open at the other end: a read finds nothing to read yet. TLS has messages
    /// of its own that may come meanwhile (session tickets), which are taken in and are no answer.
    pub(crate) fn open_still(&mut self) -> bool {
        if self.at < self.buf.len() || self.tcp().set_nonblocking(true).is_err() {
            return false;
        }
        let mut one = [0u8; 1];
        let alive = match &mut self.pipe {
            Pipe::Plain(s) => matches!(s.peek(&mut one), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
            Pipe::Tls(t) => loop {
                match t.conn.reader().read(&mut one) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    _ => break false,                  // closed, or words nobody asked for
                }
                match t.conn.read_tls(&mut t.sock) {
                    Ok(0) => break false,
                    Ok(_) if t.conn.process_new_packets().is_ok() => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break true,
                    _ => break false,
                }
            },
        };
        alive && self.tcp().set_nonblocking(false).is_ok()
    }

    /// More bytes into the buffer, after what is not taken yet: how many came (0 at the end).
    fn more(&mut self) -> io::Result<usize> {
        if self.at > 0 {
            self.buf.drain(..self.at);
            self.at = 0;
        }
        let mut chunk = [0u8; 16384];
        let n = unbroken(|| match &mut self.pipe {
            Pipe::Plain(s) => s.as_ref().read(&mut chunk),
            Pipe::Tls(t) => t.read(&mut chunk),
        })?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n)
    }

    /// A line, its end ("\n") kept; what there is at the end of the connection; past `most` bytes, an error.
    fn line(&mut self, most: usize) -> io::Result<Vec<u8>> {
        loop {
            if let Some(i) = self.buf[self.at..].iter().position(|&b| b == b'\n') {
                let line = self.buf[self.at..self.at + i + 1].to_vec();
                self.at += i + 1;
                return Ok(line);
            }
            if self.buf.len() - self.at > most {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "a line too long"));
            }
            if self.more()? == 0 {
                let line = self.buf[self.at..].to_vec();
                self.at = self.buf.len();
                return Ok(line);
            }
        }
    }

    /// Up to `out.len()` bytes: what is in the buffer first.
    fn take(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.buf.len() && self.more()? == 0 {
            return Ok(0);
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }

    /// Whether a first byte of an answer comes (false: the connection was closed without one).
    fn first(&mut self) -> io::Result<bool> {
        if self.at < self.buf.len() {
            return Ok(true);
        }
        Ok(self.more()? > 0)
    }
}

impl Read for Conn {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.take(out)
    }
}

impl Write for Conn {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        unbroken(|| match &mut self.pipe {
            Pipe::Plain(s) => s.as_ref().write(data),
            Pipe::Tls(t) => t.write(data),
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        unbroken(|| match &mut self.pipe {
            Pipe::Plain(s) => s.as_ref().flush(),
            Pipe::Tls(t) => t.flush(),
        })
    }
}

/// `call` made again while a signal breaks into it (EINTR), as Python's socket does (PEP 475): on a socket with a
/// timeout the system never restarts a call a signal handler interrupted, so a terminal resized (SIGWINCH) or Ctrl-C's
/// handler would otherwise end the answer under way.
fn unbroken<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// A TCP connection to host and port, each of its addresses tried in turn.
fn tcp(host: &str, port: u16, seconds: f64) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address for the name");
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, secs(seconds)) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn bracketed(host: &str) -> String {
    if host.contains(':') { format!("[{host}]") } else { host.to_string() }
}

/// HTTPS through the proxy: CONNECT to the API's host and port, the proxy's login with it.
fn tunnel(s: &mut SharedTcp, way: &Way, login: Option<&str>) -> io::Result<()> {
    let mut ask = format!("CONNECT {}:{} HTTP/1.1\r\n", bracketed(&way.host), way.port);
    if let Some(login) = login {
        ask += &format!("Proxy-Authorization: {login}\r\n");
    }
    ask += &format!("Host: {}:{}\r\n\r\n", way.host, way.port);
    s.write_all(ask.as_bytes())?;
    let mut head = Vec::new();
    let mut one = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && !head.ends_with(b"\n\n") {
        if unbroken(|| s.read(&mut one))? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the proxy closed the tunnel"));
        }
        head.push(one[0]);
        if head.len() > LINE_MAX {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the proxy's answer is too long"));
        }
    }
    let text = String::from_utf8_lossy(&head);
    let first = text.lines().next().unwrap_or("");
    let mut parts = first.splitn(3, ' ');
    let (_, code, message) = (parts.next(), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if code != "200" {
        return Err(io::Error::other(format!("Tunnel connection failed: {code} {}", message.trim())));
    }
    Ok(())
}

/// TLS on a TCP connection, its handshake done.
fn handshake(mut s: SharedTcp, host: &str) -> Result<Box<StreamOwned<ClientConnection, SharedTcp>>, String> {
    let name = ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    let mut conn = ClientConnection::new(tls()?, name).map_err(|e| e.to_string())?;
    while conn.is_handshaking() {
        conn.complete_io(&mut s).map_err(|e| e.to_string())?;
    }
    Ok(Box::new(StreamOwned::new(conn, s)))
}

/// A new connection, open: TCP, through the proxy when there is one, then TLS for HTTPS. Unreached when none can be
/// had.
pub(crate) fn dial(way: &Way, seconds: f64) -> Result<Conn, Error> {
    dial_watched(way, seconds, |_| true)
}

/// Watch the original socket before a proxy or TLS peer can block the first read.
pub(crate) fn dial_watched(way: &Way, seconds: f64, watch: impl FnOnce(&Arc<TcpStream>) -> bool) -> Result<Conn, Error> {
    let through = !way.proxy.is_empty();
    let unreached = |why: String| {
        Error::Unreached(format!("{} could not be reached{}: {why}", way.host, if through { " through the proxy" } else { "" }))
    };
    let proxy = if through { Some(proxy_of(&way.proxy).map_err(|e| unreached(e.to_string()))?) } else { None };
    let (host, port) = proxy.as_ref().map_or((way.host.as_str(), way.port), |p| (p.host.as_str(), p.port));
    let s = Arc::new(tcp(host, port, seconds).map_err(|e| unreached(e.to_string()))?);
    if !watch(&s) { return Err(dropped(&way.host)); }
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(secs(seconds)));
    let _ = s.set_write_timeout(Some(secs(seconds)));
    let pipe = if way.scheme == "https" {
        let mut s = SharedTcp(s);
        if let Some(p) = &proxy {
            tunnel(&mut s, way, p.login.as_deref()).map_err(|e| unreached(e.to_string()))?;
        }
        Pipe::Tls(handshake(s, &way.host).map_err(unreached)?)
    } else {
        Pipe::Plain(s)
    };
    Ok(Conn { pipe, buf: Vec::new(), at: 0 })
}

/// The connections open between requests.
pub(crate) struct Idle {
    inner: Mutex<IdleInner>,
}

#[derive(Default)]
struct IdleInner {
    kept: HashMap<Way, Vec<(Conn, SystemTime)>>,
    coming: HashSet<Way>,                     // being opened ahead
}

/// By the wall clock: a machine's own clock may stand still while it sleeps.
fn fresh(since: SystemTime, most: f64) -> bool {
    SystemTime::now().duration_since(since).map_or(0.0, |d| d.as_secs_f64()) < most
}

impl Idle {
    /// The one freed last that is still open; None when there is none.
    fn take(&self, way: &Way) -> Option<Conn> {
        loop {
            let (mut conn, since) = lock(&self.inner).kept.get_mut(way)?.pop()?;
            if fresh(since, KEEP_FOR) && conn.open_still() {
                return Some(conn);
            }
        }
    }

    pub(crate) fn give(&self, way: Way, conn: Conn) {
        let spare = {
            let mut inner = lock(&self.inner);
            let kept = inner.kept.entry(way).or_default();
            kept.push((conn, SystemTime::now()));
            (kept.len() > KEPT).then(|| kept.remove(0))
        };
        drop(spare);
    }

    /// One opened in the background, unless one that will do for a while yet is there, or on its way.
    fn ahead(&'static self, way: Way, seconds: f64) {
        {
            let mut inner = lock(&self.inner);
            let IdleInner { kept, coming } = &mut *inner;
            let ready = kept.get_mut(&way).is_some_and(|k| k.iter_mut().any(|(c, since)| fresh(*since, KEEP_FOR / 2.0) && c.open_still()));
            if coming.contains(&way) || ready {
                return;
            }
            coming.insert(way.clone());
        }
        let started = std::thread::Builder::new().name("connect".into()).spawn(move || {
            if let Ok(conn) = dial(&way, seconds) {        // else the request itself will find out, and say so
                self.give(way.clone(), conn);
            }
            lock(&self.inner).coming.remove(&way);
        });
        if started.is_err() {
            lock(&self.inner).coming.clear();
        }
    }

    /// How many are kept for the API at `url`, and whether one is being opened for it.
    #[cfg(test)]
    pub(crate) fn count(&self, url: &str) -> (usize, bool) {
        let Ok(w) = way(url) else { return (0, false) };
        let inner = lock(&self.inner);
        (inner.kept.get(&w).map_or(0, Vec::len), inner.coming.contains(&w))
    }

    /// Makes the connections kept for the API at `url` older by `seconds`, as a machine that slept would find them
    #[cfg(test)]
    pub(crate) fn age(&self, url: &str, seconds: f64) {
        let Ok(w) = way(url) else { return };
        for (_, since) in lock(&self.inner).kept.get_mut(&w).into_iter().flatten() {
            *since -= Duration::from_secs_f64(seconds);
        }
    }
}

pub(crate) static IDLING: LazyLock<Idle> = LazyLock::new(|| Idle { inner: Mutex::new(IdleInner::default()) });

/// Opens a connection to the API at `url` in the background, for a request about to come. Never fails: what is
/// wrong with the address or the network, the request itself says.
pub fn connect(url: &str, seconds: f64) {
    if let Ok(w) = way(url) {
        IDLING.ahead(w, seconds);
    }
}

// --------------------------------------------------------------------------------------------- the requests

/// How the body of an answer ends.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Framing {
    Length(u64),
    Chunked(Option<u64>),       // what is left of the chunk being read; None between chunks
    Close,                      // at the end of the connection
    Over,
}

/// An API's answer being read; its connection serves the next request once it is read to its end, and is closed when
/// it is not.
pub struct Answer {
    way: Way,
    conn: Option<Conn>,
    pub status: u16,
    pub reason: String,
    pub headers: Headers,
    framing: Framing,
    will_close: bool,
    stop: Option<Stop>,         // what shuts its connection when the request is given up
}

fn timeout_or_cut(e: io::Error, what: &str) -> Error {
    match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Error::Timeout(format!("{what}: timed out")),
        _ => Error::Cut(format!("{what}: {e}")),
    }
}

/// The status line and headers of an answer, after the interim ones before it (100 Continue, 102 Processing, 103 Early
/// Hints: any 1xx but 101, as HTTP has a client read past them). Taken for the answer, an interim one would leave the
/// answer itself unread on the connection, for the next request to read as its own.
fn head(conn: &mut Conn) -> Result<(u8, u16, String, Headers), io::Error> {
    loop {
        let raw = conn.line(LINE_MAX)?;
        if raw.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed without an answer"));
        }
        let line: String = raw.iter().map(|&b| b as char).collect();
        let mut parts = line.trim_end_matches(['\r', '\n']).splitn(3, char::is_whitespace);
        let version = parts.next().unwrap_or("");
        let status = parts.next().unwrap_or("").trim();
        let reason = parts.next().unwrap_or("").trim().to_string();
        let bad = || io::Error::new(io::ErrorKind::InvalidData, format!("not an HTTP answer: {line:?}"));
        if !version.starts_with("HTTP/") {
            return Err(bad());
        }
        let code: u16 = status.parse().ok().filter(|c| (100..=999).contains(c) && status.len() == 3).ok_or_else(bad)?;
        let v = match version {
            "HTTP/1.0" | "HTTP/0.9" => 10,
            v if v.starts_with("HTTP/1.") => 11,
            _ => return Err(bad()),
        };
        let mut headers = Vec::new();
        loop {
            let raw = conn.line(LINE_MAX)?;
            if raw.is_empty() || raw == b"\r\n" || raw == b"\n" {
                break;
            }
            if headers.len() >= HEADERS_MAX {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "too many headers"));
            }
            let text: String = raw.iter().map(|&b| b as char).collect();
            let text = text.trim_end_matches(['\r', '\n']);
            if let Some((k, v)) = text.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        if !(100..200).contains(&code) || code == 101 {
            return Ok((v, code, reason, Headers(headers)));
        }
    }
}

impl Answer {
    fn new(way: Way, conn: Conn, version: u8, status: u16, reason: String, headers: Headers) -> Answer {
        let chunked = headers.get("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked"));
        let connection = headers.get("connection").unwrap_or("").to_lowercase();
        let mut will_close = if version == 11 {
            connection.contains("close")
        } else {
            !(headers.get("keep-alive").is_some_and(|v| !v.is_empty()) || connection.contains("keep-alive")
                || headers.get("proxy-connection").is_some_and(|p| p.to_lowercase().contains("keep-alive")))
        };
        let mut length = if chunked {
            None
        } else {
            headers.get("content-length").and_then(|l| l.trim().parse::<i64>().ok()).filter(|l| *l >= 0).map(|l| l as u64)
        };
        if status == 204 || status == 304 || (100..200).contains(&status) {
            length = Some(0);
        }
        if !will_close && !chunked && length.is_none() || status == 101 {
            will_close = true;                          // after 101 the connection speaks something else than HTTP
        }
        let framing = match (chunked, length) {
            (true, _) => Framing::Chunked(None),
            (false, Some(0)) => Framing::Over,
            (false, Some(n)) => Framing::Length(n),
            (false, None) => Framing::Close,
        };
        Answer { way, conn: Some(conn), status, reason, headers, framing, will_close, stop: None }
    }

    /// What a failed read comes to: Dropped once the request was given up (its connection shut under it), else a
    /// timeout or a connection cut.
    fn failed(&self, e: io::Error) -> Error {
        if self.stop.as_ref().is_some_and(Stop::is_set) { dropped(&self.way.host) } else { timeout_or_cut(e, &self.way.host) }
    }

    /// Whether it has been read to its end.
    pub fn done(&self) -> bool {
        self.framing == Framing::Over
    }

    fn conn(&mut self) -> io::Result<&mut Conn> {
        self.conn.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "the answer was let go"))
    }

    /// Some of the body (0 bytes at its end).
    fn body(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let short = || io::Error::new(io::ErrorKind::UnexpectedEof, "the connection closed inside the answer");
        loop {
            match self.framing {
                Framing::Over => return Ok(0),
                Framing::Length(left) => {
                    let want = out.len().min(left.min(usize::MAX as u64) as usize);
                    let n = self.conn()?.take(&mut out[..want])?;
                    if n == 0 {
                        return Err(short());
                    }
                    self.framing = if left - n as u64 == 0 { Framing::Over } else { Framing::Length(left - n as u64) };
                    return Ok(n);
                }
                Framing::Close => {
                    let n = self.conn()?.take(out)?;
                    if n == 0 {
                        if self.stop.as_ref().is_some_and(Stop::is_set) {   // shut under it: what came is not all
                            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "given up"));
                        }
                        self.framing = Framing::Over;
                    }
                    return Ok(n);
                }
                Framing::Chunked(Some(left)) if left > 0 => {
                    let want = out.len().min(left.min(usize::MAX as u64) as usize);
                    let n = self.conn()?.take(&mut out[..want])?;
                    if n == 0 {
                        return Err(short());
                    }
                    self.framing = Framing::Chunked(Some(left - n as u64));
                    return Ok(n);
                }
                Framing::Chunked(at) => {
                    let conn = self.conn()?;
                    if at.is_some() {
                        let end = conn.line(LINE_MAX)?;    // the end of the chunk just read
                        if end.is_empty() {
                            return Err(short());
                        }
                    }
                    let raw = conn.line(LINE_MAX)?;
                    let size = String::from_utf8_lossy(&raw);
                    let size = size.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size, 16).map_err(|_| short())?;
                    if size == 0 {
                        loop {                              // the trailer, to its blank line
                            let line = conn.line(LINE_MAX)?;
                            if line.is_empty() || line == b"\r\n" || line == b"\n" {
                                break;
                            }
                        }
                        self.framing = Framing::Over;
                        return Ok(0);
                    }
                    self.framing = Framing::Chunked(Some(size));
                }
            }
        }
    }

    /// Some of the body as it comes, for an answer that streams (a microphone's): up to `out.len()` bytes, 0 at its
    /// end.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        self.body(out).map_err(|e| self.failed(e))
    }

    /// The rest of the body.
    pub fn bytes(&mut self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        let mut chunk = vec![0u8; 16384];
        loop {
            match self.body(&mut chunk) {
                Ok(0) => return Ok(out),
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                Err(e) => return Err(self.failed(e)),
            }
        }
    }

    /// The rest of the body as text.
    pub fn text(&mut self) -> Result<String, Error> {
        Ok(String::from_utf8_lossy(&self.bytes()?).into_owned())
    }

    /// A line of the body, its end kept; empty at the end of the body. What the buffer holds of the body is taken up
    /// to its end of line at once, so each byte is looked at once however long the line; past `most` bytes without an
    /// end the answer is Broken, rather than held whole.
    fn line(&mut self, most: usize) -> Result<Vec<u8>, Error> {
        let mut line = Vec::new();
        let mut piece = Vec::new();
        loop {
            let left = match self.framing {
                Framing::Length(left) | Framing::Chunked(Some(left)) => left.min(usize::MAX as u64) as usize,
                Framing::Close => usize::MAX,
                Framing::Chunked(None) | Framing::Over => 0,
            };
            let ready = self.conn.as_ref().map_or(&[][..], |c| &c.buf[c.at..c.at + left.min(c.buf.len() - c.at)]);
            // nothing of the body waiting: a byte read through body(), which reads on (and a chunk's head first)
            let want = ready.iter().position(|&b| b == b'\n').map_or(ready.len(), |i| i + 1).max(1);
            piece.resize(want, 0);
            let n = self.body(&mut piece).map_err(|e| self.failed(e))?;
            if n == 0 {
                return Ok(line);
            }
            line.extend_from_slice(&piece[..n]);
            if line.ends_with(b"\n") {
                return Ok(line);
            }
            if line.len() > most {
                return Err(Error::Broken(format!("{}: a line of its answer longer than {most} bytes", self.way.host)));
            }
        }
    }

    /// Reads what is left of an answer that has said all it had to, for its connection to serve the next request.
    fn linger(&mut self) {
        if self.will_close {
            return;                                     // it closes with this answer
        }
        if let Some(c) = &self.conn {
            c.set_timeout(LINGER);
        }
        let _ = self.bytes();
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.unwatch();                             // before the connection can serve another request
        }
        if let Some(conn) = self.conn.take() {
            if self.done() && !self.will_close {
                IDLING.give(self.way.clone(), conn);
            }
        }
    }
}

/// Coalesce short bodies with the headers, but don't copy an entire recording.
const INLINE_BODY: usize = 64 * 1024;

fn request_bytes(method: &str, target: &str, way: &Way, headers: &[Header], data: Option<&[u8]>) -> Vec<u8> {
    let mut out = format!("{method} {target} HTTP/1.1\r\n");
    let named = |n: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
    if !named("host") {
        let netloc = if target.starts_with("http") { split(target).netloc } else { String::new() };
        let host = if !netloc.is_empty() {
            netloc
        } else if way.port == if way.scheme == "https" { 443 } else { 80 } {
            bracketed(&way.host)
        } else {
            format!("{}:{}", bracketed(&way.host), way.port)
        };
        out += &format!("Host: {host}\r\n");
    }
    if !named("accept-encoding") {
        out += "Accept-Encoding: identity\r\n";
    }
    if !named("content-length") && !named("transfer-encoding") {
        match data {
            Some(d) => out += &format!("Content-Length: {}\r\n", d.len()),
            None if ["POST", "PUT", "PATCH"].contains(&method) => out += "Content-Length: 0\r\n",
            None => {}
        }
    }
    for (k, v) in headers {
        out += &format!("{k}: {v}\r\n");
    }
    out += "\r\n";
    let mut bytes = out.into_bytes();
    if let Some(d) = data.filter(|d| d.len() <= INLINE_BODY) {
        bytes.extend_from_slice(d);
    }
    bytes
}

/// One request (GET, HEAD or POST), sent; the API's answer, whatever it says. Under `stop`, its connection is shut when that is set, and
/// it is not sent when that was set before.
fn send(method: &str, url: &str, data: Option<&[u8]>, headers: &[Header], seconds: f64, stop: Option<&Stop>, retry_idle: bool)
        -> Result<Answer, Error> {
    let w = way(url)?;
    let u = split(url);
    let mut target = format!("{}{}", if u.path.is_empty() { "/" } else { &u.path }, if u.query.is_empty() { String::new() } else { format!("?{}", u.query) });
    let mut headers = headers.to_vec();
    if !w.proxy.is_empty() && w.scheme == "http" {     // a proxy takes a plain request whole, HTTPS through a tunnel
        target = url.to_string();
        if let Some(login) = proxy_of(&w.proxy)?.login {
            headers.push(("Proxy-Authorization".into(), login));
        }
    }
    let bytes = request_bytes(method, &target, &w, &headers, data);
    let given_up = || stop.is_some_and(Stop::is_set);
    let host = w.host.clone();
    if given_up() {
        return Err(dropped(&host));                     // no connection is opened for it
    }
    let mut taken = IDLING.take(&w);
    // A request that came to nothing: its connection is the Stop's no longer, and one given up is Dropped.
    let failed = |e: Error| -> Error {
        if let Some(s) = stop {
            s.unwatch();
        }
        if given_up() { dropped(&host) } else { e }
    };
    loop {
        let kept = taken.is_some();
        let mut conn = match taken.take() {
            Some(c) => {
                if stop.is_some_and(|s| !s.watch(c.tcp())) {
                    IDLING.give(w.clone(), c);
                    return Err(dropped(&host));
                }
                c
            }
            None => dial_watched(&w, seconds, |tcp| stop.is_none_or(|s| s.watch(tcp))).map_err(failed)?,
        };
        conn.set_timeout(seconds);
        let written = conn.write_all(&bytes).and_then(|_| {
            if let Some(body) = data.filter(|d| d.len() > INLINE_BODY) { conn.write_all(body)?; }
            conn.flush()
        });
        if let Err(e) = written {
            let timed = matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut);
            if retry_idle && kept && !timed && !given_up() {
                continue;
            }
            return Err(failed(timeout_or_cut(e, &w.host)));
        }
        let shut = match conn.first() {
            Ok(true) => false,
            Ok(false) => true,
            Err(e) => match e.kind() {
                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe => true,
                _ => return Err(failed(timeout_or_cut(e, &w.host))),
            },
        };
        if shut {
            if retry_idle && kept && !given_up() {
                continue;
            }
            return Err(failed(Error::Cut(format!("{} closed the connection without an answer", w.host))));
        }
        return match head(&mut conn) {
            Ok((version, status, reason, headers)) => {
                let mut answer = Answer::new(w, conn, version, status, reason, headers);
                answer.stop = stop.cloned();
                Ok(answer)
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(failed(Error::Broken(format!("{}: {e}", w.host)))),
            Err(e) => Err(failed(timeout_or_cut(e, &w.host))),
        };
    }
}

/// Seconds before asking again: what the API's retry-after-ms or retry-after says, else 0.5 s doubling to 8 s,
/// shortened by up to a quarter so that clients turned down together do not come back together.
pub(crate) fn wait(attempt: u32, headers: Option<&Headers>) -> f64 {
    if let Some(h) = headers {
        for (name, scale) in [("retry-after-ms", 0.001), ("retry-after", 1.0)] {
            if let Some(said) = h.get(name).and_then(|v| v.trim().parse::<f64>().ok()).map(|v| v * scale) {
                if (0.0..=RETRY_AFTER_MAX).contains(&said) {
                    return said;
                }
            }
        }
    }
    (0.5 * 2f64.powi(attempt.min(16) as i32)).min(8.0) * (1.0 - 0.25 * random())
}

/// A number in [0, 1), from the system's randomness.
pub(crate) fn random() -> f64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    (u64::from_le_bytes(b) >> 11) as f64 / (1u64 << 53) as f64
}

fn again(status: u16, headers: &Headers) -> bool {
    let said = headers.get("x-should-retry").unwrap_or("").to_lowercase();
    said == "true" || (said != "false" && AGAIN.contains(&status))
}

/// Where a redirect leads, when it may be followed: on the same host and port, or the same host's HTTPS, and, for a
/// POST, only by an answer that asks for the POST itself again. An ApiError when it may not.
fn follow(url: &str, post: bool, status: u16, location: &str) -> Result<String, Error> {
    let to = join(url, location);
    let (was, now) = (split(url), split(&to));
    let port = |u: &Url| default_port(u).unwrap_or(0);
    let same = now.hostname() == was.hostname()
        && ((now.scheme == was.scheme && port(&now) == port(&was)) || (was.scheme == "http" && now.scheme == "https"));
    if !same || (post && status != 307 && status != 308) {
        let text = format!("it points to {}://{}{}, which is not followed: the key goes to the address given and to no \
                            other", now.scheme, now.netloc, now.path);
        return Err(Error::Api(ApiError::new(status, &text, url)));
    }
    Ok(to)
}

/// The API's answer once its status is a success; an ApiError for any other, after the retries.
pub fn request(url: &str, data: Option<&[u8]>, headers: &[Header], seconds: f64, retries: u32, accept: &str)
               -> Result<Answer, Error> {
    request_under(url, data, headers, seconds, retries, accept, None)
}

/// request, its connection shut the moment `stop` is set (see Stop); given up before it goes, it is not sent.
pub fn request_under(url: &str, data: Option<&[u8]>, headers: &[Header], seconds: f64, retries: u32, accept: &str,
                     stop: Option<&Stop>) -> Result<Answer, Error> {
    let mut sent: Vec<Header> = vec![("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), accept.into())];
    if data.is_some_and(|d| !d.is_empty()) {
        sent.push(("Content-Type".into(), "application/json".into()));
    }
    for (k, v) in headers {
        match sent.iter_mut().find(|(n, _)| n == k) {
            Some(slot) => slot.1 = v.clone(),
            None => sent.push((k.clone(), v.clone())),
        }
    }
    let (mut attempt, mut hops) = (0u32, 0usize);
    let mut url = url.to_string();
    // The wait before asking again, which a request given up meanwhile ends at once: then it is not asked again.
    let rested = |seconds: f64, url: &str| -> Result<(), Error> {
        match stop {
            Some(s) if s.wait(seconds) => Err(dropped(&split(url).hostname().unwrap_or_default())),
            Some(_) => Ok(()),
            None => {
                std::thread::sleep(secs(seconds));
                Ok(())
            }
        }
    };
    loop {
        let mut answer = match send(if data.is_none() { "GET" } else { "POST" }, &url, data, &sent, seconds, stop, true) {
            Ok(a) => a,
            Err(e) => {
                let again = !matches!(e, Error::Address(_) | Error::Dropped(_))
                    && (data.is_none() || matches!(e, Error::Unreached(_)));
                if attempt < retries && again {        // a GET costs nothing twice
                    rested(wait(attempt, None), &url)?;
                    attempt += 1;
                    continue;
                }
                return Err(e);
            }
        };
        let status = answer.status;
        if (200..300).contains(&status) {
            return Ok(answer);
        }
        let text = answer.text()?;
        let said = std::mem::take(&mut answer.headers);
        drop(answer);
        if REDIRECTS.contains(&status) && said.get("location").is_some_and(|l| !l.is_empty()) && hops < HOPS {
            url = follow(&url, data.is_some(), status, said.get("location").unwrap_or(""))?;
            hops += 1;
            continue;
        }
        if attempt < retries && again(status, &said) {
            rested(wait(attempt, Some(&said)), &url)?;
            attempt += 1;
            continue;
        }
        return Err(Error::Api(ApiError::new(status, &text, &url)));
    }
}

/// A potentially billable upload. Never replay it, even on a stale pooled
/// connection or a 307 redirect. The caller bounds the body for every status.
pub fn post_once_under(url: &str, data: &[u8], headers: &[Header], seconds: f64, stop: &Stop) -> Result<Answer, Error> {
    let mut sent = vec![("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), "application/json".into())];
    sent.extend_from_slice(headers);
    send("POST", url, Some(data), &sent, seconds, Some(stop), false)
}

/// One request as it goes, and its answer whatever it says: no redirect followed, nothing asked again. For a file
/// anyone may have (a voice model's weights), whose redirects lead to other hosts: following them is the caller's,
/// for no key goes along. The answer to a HEAD has no body, whatever length it gives.
pub fn exchange(method: &str, url: &str, headers: &[Header], seconds: f64) -> Result<Answer, Error> {
    let mut sent: Vec<Header> = vec![("User-Agent".into(), USER_AGENT.into())];
    sent.extend_from_slice(headers);
    let mut answer = send(method, url, None, &sent, seconds, None, true)?;
    if method == "HEAD" {
        answer.framing = Framing::Over;
    }
    Ok(answer)
}

/// JSON read from an answer's text ({} when it is empty).
fn parsed(text: &str, url: &str) -> Result<Value, Error> {
    if text.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(text).map_err(|e| Error::Broken(format!("{url} answered something that is not JSON: {e}")))
}

/// POST body as JSON; the answer's JSON.
pub fn post(url: &str, body: &Value, headers: &[Header], seconds: f64, retries: u32) -> Result<Value, Error> {
    post_body(url, values::dumps(body).as_bytes(), headers, seconds, retries)
}

/// POST a body written already (JSON, as values::dumps writes it); the answer's JSON.
pub fn post_body(url: &str, data: &[u8], headers: &[Header], seconds: f64, retries: u32) -> Result<Value, Error> {
    let text = request(url, Some(data), headers, seconds, retries, "application/json")?.text()?;
    parsed(&text, url)
}

/// GET; the answer's JSON.
pub fn get(url: &str, headers: &[Header], seconds: f64, retries: u32) -> Result<Value, Error> {
    let text = request(url, None, headers, seconds, retries, "application/json")?.text()?;
    parsed(&text, url)
}

/// A POST answered with server-sent events: next() gives each event's data as JSON. An error event (its event name
/// error, or data of type error, as Anthropic and OpenAI send one) is an ApiError. headers are the answer's
/// (Anthropic's request-id among them). Read to its end, its connection serves the next request.
pub struct Stream {
    pub url: String,
    pub headers: Headers,
    answer: Answer,
    event: String,
    data: Vec<String>,
    held: usize,                // bytes of the event so far, which EVENT_MOST bounds
    ended: bool,
}

/// The most bytes an event of a stream comes to: no model's event is anywhere near (a whole reply with all its
/// reasoning is a few hundred kilobytes), and past it the answer is taken for broken rather than held whole.
pub const EVENT_MOST: usize = 16 << 20;

impl Stream {
    pub fn open(url: &str, body: &Value, headers: &[Header], seconds: f64, retries: u32) -> Result<Stream, Error> {
        Stream::under(url, body, headers, seconds, retries, None)
    }

    /// open, its connection shut the moment `stop` is set (see Stop): next() is Dropped from then on.
    pub fn under(url: &str, body: &Value, headers: &[Header], seconds: f64, retries: u32, stop: Option<&Stop>)
                 -> Result<Stream, Error> {
        Stream::under_body(url, values::dumps(body).as_bytes(), headers, seconds, retries, stop)
    }

    /// under, with a body written already (JSON, as values::dumps writes it).
    pub fn under_body(url: &str, data: &[u8], headers: &[Header], seconds: f64, retries: u32, stop: Option<&Stop>)
                      -> Result<Stream, Error> {
        let answer = request_under(url, Some(data), headers, seconds, retries, "text/event-stream", stop)?;
        let headers = answer.headers.clone();
        Ok(Stream { url: url.to_string(), headers, answer, event: String::new(), data: Vec::new(), held: 0, ended: false })
    }

    /// Whether its request was given up.
    fn given_up(&self) -> bool {
        self.answer.stop.as_ref().is_some_and(Stop::is_set)
    }

    /// The answer when it came as one piece of JSON after all; None when it is events.
    pub fn whole(&mut self) -> Result<Option<Value>, Error> {
        if self.headers.content_type() != "application/json" {
            return Ok(None);
        }
        let text = self.answer.text()?;
        serde_json::from_str(&text).map(Some)
            .map_err(|e| Error::Broken(format!("{} answered something that is not JSON: {e}", self.url)))
    }

    /// The next event's data; None once the answer has ended.
    pub fn next(&mut self) -> Result<Option<Value>, Error> {
        while !self.ended {
            if self.given_up() {
                return Err(dropped(&self.answer.way.host));
            }
            let raw = self.answer.line(EVENT_MOST.saturating_sub(self.held))?;
            if raw.is_empty() {
                if self.given_up() {                             // its connection was shut under it
                    return Err(dropped(&self.answer.way.host));
                }
                self.ended = true;
                break;
            }
            self.held += raw.len();
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches(['\r', '\n']);
            if !line.is_empty() {
                let (field, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "event" => self.event = value.to_string(),
                    "data" => self.data.push(value.to_string()),
                    _ => {}
                }
                continue;
            }
            let event = std::mem::take(&mut self.event);
            let data = std::mem::take(&mut self.data);
            self.held = 0;
            if data.is_empty() {                                 // a blank line ends an event
                continue;
            }
            let text = data.join("\n");
            if text == "[DONE]" {                                // what ends the answer itself is right behind it
                self.ended = true;
                self.answer.linger();
                break;
            }
            let got: Value = serde_json::from_str(&text)
                .map_err(|e| Error::Broken(format!("{} sent an event that is not JSON: {e}", self.url)))?;
            if event == "error" || got.get("type").and_then(Value::as_str) == Some("error") {
                return Err(Error::Api(ApiError::new(self.answer.status, &text, &self.url)));
            }
            return Ok(Some(got));
        }
        Ok(None)
    }

    /// The answer's status.
    pub fn status(&self) -> u16 {
        self.answer.status
    }
}

#[cfg(test)]
#[path = "../../../tests/rust/models/api.rs"]
pub(crate) mod tests;
