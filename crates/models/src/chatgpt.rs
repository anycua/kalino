//! ChatGPT plans through Sign in with ChatGPT: the stored grant, and the Responses API on the user's plan.
//!
//! Open-source apps that run on the user's own machine may spend the user's ChatGPT plan (Plus or Pro) with the user's
//! consent (developers.openai.com/siwc/token-sharing-open-source). The grant holds an access token that lasts an hour
//! and a refresh token that rotates, so every process on the machine reads and refreshes that one grant, one at a
//! time (a lock on a file beside it). Requests go to the public Responses API with the access token, never stored,
//! over WebSockets: on this route a connection is the prompt cache's group, and over HTTP every request is given a
//! group of its own, so none reads another's cache. A connection serves one request at a time, so requests under way
//! at once each take one of their own (Sockets). A plan error is reported as it is: there is no other way to pay to
//! fall back on. compact() has the API summarize a conversation (a compaction_trigger item after it): one compaction
//! item comes back, encrypted, and goes first in the requests after it in place of what it summarized.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use base64::Engine;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kalino_base::vault;
use kalino_base::{locks, places};
use serde_json::{json, Map, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use crate::api::{self, lock, Header, Stop};
use crate::reply::{effort_instead, Asked, Client, Error, Grew, Piece, Reply};
use crate::spend::Ledger;
use crate::values::{self, count, or};

/// OpenAI's sign-in, and its plan's scope: each written once, the addresses and scopes made of them.
macro_rules! issuer {
    () => {
        "https://auth.openai.com"
    };
}
macro_rules! plan_scope {
    () => {
        "chatgpt.tokens.use.direct"
    };
}
pub const ISSUER: &str = issuer!();
pub const AUTHORIZE: &str = concat!(issuer!(), "/api/accounts/authorize");
pub const TOKEN: &str = concat!(issuer!(), "/api/accounts/oauth/token");
pub const JWKS: &str = concat!(issuer!(), "/.well-known/jwks.json");
pub const API: &str = "https://api.openai.com/v1";
pub const SOCKET: &str = "wss://api.openai.com/v1/responses";
pub const SOCKET_LIFE: f64 = 55.0 * 60.0;   // seconds a connection is used for: the API ends one at 60 minutes
pub const SOCKETS: usize = 4;               // connections at most: one for each request under way at once
/// Seconds a request given up may go on before its connection is closed. A step's reply is in by about two, so one
/// still coming is long (a program typed out takes half a minute) and would hold one of the SOCKETS that long, while
/// the requests after it wait; one that ends sooner keeps its connection, and its cache, for the next request.
pub const DROP_AFTER: f64 = 4.0;
pub const CONNECTION_LIMIT: &str = "websocket_connection_limit_reached";
pub const FINAL: [&str; 3] = ["response.completed", "response.incomplete", "response.failed"];
/// What a piece is, by its event.
pub const DELTAS: [(&str, &str); 2] = [("response.output_text.delta", "text"), ("response.function_call_arguments.delta", "call")];
pub const NEW_CLIENT: &str = "dynamic_agent_client";
pub const PLAN_SCOPE: &str = plan_scope!();
pub const SCOPES: &str = concat!("openid profile email offline_access resource.invoke ", plan_scope!());
pub const APP_NAME: &str = "Kalino";
pub const CALLBACK: &str = "/auth/callback";
/// The port on this machine the browser comes back to after the sign-in.
pub const PORT: u16 = 1455;
pub const PORT_HELD: &str = "another sign-in waiting there (Codex's uses it too) has to finish or close first";
pub const NOT_ELIGIBLE: &str = "subscription_sharing_user_not_eligible";
pub const LIMIT: &str = "subscription_sharing_usage_limit_exceeded";
pub const UNSUPPORTED: &str = "subscription_sharing_unsupported_capability";

/// Where the grant is kept: the config folder's chatgpt.json.
pub fn store() -> PathBuf {
    places::config().join("chatgpt.json")
}

/// Where this machine's opaque id for OpenAI is kept.
pub fn host_file() -> PathBuf {
    places::config().join("chatgpt-host.json")
}

/// The sign-in page. The optional login_hint and id_token_hint are left out: both would put the user's email in the
/// URL, and the user picks the account in the browser anyway.
pub fn authorize_url(client_id: &str, redirect: &str, state: &str, nonce: &str, challenge: &str, host: &str) -> String {
    let mut q = vec![("response_type", "code"), ("client_id", client_id), ("redirect_uri", redirect), ("scope", SCOPES),
                     ("resource", API), ("state", state), ("nonce", nonce), ("code_challenge_method", "S256"),
                     ("code_challenge", challenge), ("ext_agent_host_id", host)];
    if client_id == NEW_CLIENT {
        q.push(("agent_name_hint", APP_NAME));
    }
    format!("{AUTHORIZE}?{}", form(&q))
}

fn plan_error(code: &str, message: &str) -> Error {
    Error::Plan { code: code.into(), message: message.into() }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Text as a form's field writes it (urlencode): letters, digits and _.-~ as they are, a space as +, the rest %XX.
pub fn form(pairs: &[(&str, &str)]) -> String {
    let field = |s: &str| -> String {
        s.bytes().map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            b => format!("%{b:02X}"),
        }).collect()
    };
    pairs.iter().map(|(k, v)| format!("{}={}", field(k), field(v))).collect::<Vec<_>>().join("&")
}

// ------------------------------------------------------------------------------------------------- the sign-in

/// What is kept in this file (the grant, this machine's id for OpenAI): {} when nothing is, or what is there cannot
/// be read. A file of its own, readable by the user alone (base's vault).
fn read_kept(path: &Path) -> Map<String, Value> {
    vault::read_secret(path).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Keeps `data` in this file, readable by the user alone.
fn write_kept(path: &Path, data: &Map<String, Value>) -> Result<(), Error> {
    vault::write_secret(path, &Value::Object(data.clone()))
        .map_err(|e| Error::SignIn(format!("the sign-in cannot be kept in {}: {e}", path.display())))
}

/// Bytes as base64url without its padding, as OAuth writes them.
pub fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    let _ = getrandom::fill(&mut b);
    b
}

/// `n` random bytes as base64url text (Python's secrets.token_urlsafe).
fn token_urlsafe(n: usize) -> String {
    b64url(&random(n))
}

/// This machine's opaque id for OpenAI (urn:uuid), made once and kept for `path`.
pub fn host_id(path: &Path) -> Result<String, Error> {
    let mut kept = read_kept(path);
    if let Some(known) = kept.get("ext_agent_host_id").and_then(Value::as_str).filter(|k| !k.is_empty()) {
        return Ok(known.to_string());
    }
    let mut b = random(16);
    b[6] = (b[6] & 0x0f) | 0x40;                   // a version 4 uuid
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let made = format!("urn:uuid:{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
    kept = Map::from_iter([("ext_agent_host_id".to_string(), json!(made))]);
    write_kept(path, &kept)?;
    Ok(made)
}

/// A form POSTed to OpenAI's sign-in; its answer's JSON. An answer that is not a success, or none, is a SignIn error
/// in a line.
fn post_form(url: &str, fields: &[(&str, &str)]) -> Result<Value, Error> {
    let headers: [Header; 2] = [("Content-Type".into(), "application/x-www-form-urlencoded".into()),
                                ("Accept".into(), "application/json".into())];
    let text = api::request(url, Some(form(fields).as_bytes()), &headers, 60.0, 0, "application/json")
        .and_then(|mut a| a.text());
    let text = match text {
        Ok(t) => t,
        Err(api::Error::Api(e)) => {
            let body: String = e.text.chars().take(500).collect();
            return Err(Error::SignIn(format!("{url} answered {}: {body}", e.status)));
        }
        Err(e) => {
            let host = api::split(url).netloc;
            return Err(Error::SignIn(format!("{host} could not be reached ({e})")));
        }
    };
    serde_json::from_str(&text).map_err(|e| Error::SignIn(format!("{url} answered something that is not JSON: {e}")))
}

/// The ID token's claims once its signature (OpenAI's published keys, fetched from `jwks`), issuer, audience, expiry
/// and nonce check out.
pub fn verify_id_token(id_token: &str, client_id: &str, nonce: &str, jwks: &str) -> Result<Map<String, Value>, Error> {
    let keys = api::get(jwks, &[], 60.0, 1)
        .map_err(|e| Error::SignIn(format!("OpenAI's signing keys could not be fetched ({e})")))?;
    verify_with(id_token, client_id, nonce, &keys, now())
}

/// verify_id_token against these keys at this time (seconds since 1970): RS256, the key its kid names, the claims
/// exp, iss, aud and sub all there, issued by OpenAI for `client_id`, not expired, not issued or valid only later, and
/// carrying `nonce` when one is given.
pub fn verify_with(id_token: &str, client_id: &str, nonce: &str, keys: &Value, now: f64) -> Result<Map<String, Value>, Error> {
    let bad = |why: &str| Error::SignIn(format!("the ID token {why}"));
    let parts: Vec<&str> = id_token.split('.').collect();
    let [head, body, signature] = parts[..] else { return Err(bad("is not three parts")) };
    let decode = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.trim_end_matches('='));
    let as_json = |s: &str| -> Option<Value> { serde_json::from_slice(&decode(s).ok()?).ok() };
    let header = as_json(head).ok_or_else(|| bad("has a header that cannot be read"))?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(bad("is not signed with RS256"));
    }
    let kid = header.get("kid").and_then(Value::as_str);
    let all = values::list(keys, "keys");
    let key = all.iter().find(|k| kid.is_some() && k.get("kid").and_then(Value::as_str) == kid)
        .or_else(|| if kid.is_none() && all.len() == 1 { all.first() } else { None })
        .ok_or_else(|| bad("is signed with a key OpenAI does not publish"))?;
    let part = |k: &str| key.get(k).and_then(Value::as_str).and_then(|s| decode(s).ok());
    let (Some(n), Some(e)) = (part("n"), part("e")) else { return Err(bad("names a key that is not RSA")) };
    let signed = format!("{head}.{body}");
    let signature = decode(signature).map_err(|_| bad("has a signature that cannot be read"))?;
    ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
        .verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
        .map_err(|_| bad("does not carry OpenAI's signature"))?;
    let claims = as_json(body).and_then(|v| v.as_object().cloned()).ok_or_else(|| bad("has claims that cannot be read"))?;
    for needed in ["exp", "iss", "aud", "sub"] {
        if !claims.contains_key(needed) {
            return Err(bad(&format!("has no {needed}")));
        }
    }
    let int = |k: &str| claims.get(k).map(|v| kalino_base::py::int_of(v).map_err(|_| bad(&format!("has an {k} that is no number"))));
    if int("exp").transpose()?.is_some_and(|exp| (exp as f64) <= now) {
        return Err(bad("has expired"));
    }
    const IAT_CLOCK_SKEW: f64 = 30.0;
    for (k, skew) in [("iat", IAT_CLOCK_SKEW), ("nbf", 0.0)] {
        if int(k).transpose()?.is_some_and(|t| (t as f64) > now + skew) {
            return Err(bad(&format!("is not valid yet ({k})")));
        }
    }
    if claims.get("iss").and_then(Value::as_str) != Some(ISSUER) {
        return Err(bad("is not OpenAI's"));
    }
    let aud = &claims["aud"];
    let ours = aud.as_str() == Some(client_id) || aud.as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(client_id)));
    if !ours {
        return Err(bad("is for another client"));
    }
    if !nonce.is_empty() && claims.get("nonce").and_then(Value::as_str) != Some(nonce) {
        return Err(Error::SignIn("the ID token's nonce is not the one this sign-in sent".into()));
    }
    Ok(claims)
}

/// One browser sign-in: the page to open (url) and, once the browser has come back to the redirect with the answer,
/// the grant (finish). The answer reaches finish from wherever it lands: listen's listener on this machine, or the
/// Mac agent's (POST /signin), which hands it on, wherever the core runs. The page, the browser and what the user is
/// told are the app's; the addresses below are OpenAI's, and only the tests change them.
pub struct SignIn {
    pub store: PathBuf,
    pub host_file: PathBuf,
    pub port: u16,
    pub saved: Map<String, Value>,
    pub client_id: String,
    verifier: String,
    pub state: String,
    pub nonce: String,
    pub redirect: String,
    pub url: String,
    pub token_url: String,
    pub jwks_url: String,
}

impl SignIn {
    /// A sign-in for the grant kept in `store` (store() for the user's) and this machine's id kept in `host_file`
    /// (host_file()), coming back to `port` (PORT) on this machine.
    pub fn new(store: &Path, host_file: &Path, port: u16) -> Result<SignIn, Error> {
        let saved = read_kept(store);
        let client_id = saved.get("client_id").and_then(Value::as_str).filter(|c| !c.is_empty()).unwrap_or(NEW_CLIENT).to_string();
        let verifier = token_urlsafe(64);
        let (state, nonce) = (token_urlsafe(24), token_urlsafe(24));
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");
        use sha2::Digest;
        let challenge = b64url(&sha2::Sha256::digest(verifier.as_bytes()));
        let url = authorize_url(&client_id, &redirect, &state, &nonce, &challenge, &host_id(host_file)?);
        Ok(SignIn { store: store.into(), host_file: host_file.into(), port, saved, client_id, verifier, state, nonce,
                    redirect, url, token_url: TOKEN.into(), jwks_url: JWKS.into() })
    }

    /// The listener the browser comes back to, listening before the browser opens. A port another sign-in holds is a
    /// SignIn error that says so.
    pub fn listen(&self) -> Result<Callback, Error> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", self.port)).map_err(|e| {
            Error::SignIn(format!("port {} on this machine is taken ({}); {PORT_HELD}", self.port, held_why(&e)))
        })?;
        Callback::serve(listener)
    }

    /// The stored grant from the redirect's query (`got`, each field's first value). A SignIn error when it is not
    /// this sign-in's answer, or says no.
    pub fn finish(&self, got: &Map<String, Value>) -> Result<Map<String, Value>, Error> {
        let field = |k: &str| got.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if got.get("state").and_then(Value::as_str) != Some(self.state.as_str()) {
            return Err(Error::SignIn("the answer's state is not this sign-in's".into()));
        }
        if !field("error").is_empty() {
            let said = format!("{}: {}", field("error"), field("error_description"));
            return Err(Error::SignIn(said.trim_matches(|c| c == ':' || c == ' ').to_string()));
        }
        let mut client_id = self.client_id.clone();
        let issued = field("client_id");
        if client_id == NEW_CLIENT {
            if issued.is_empty() || issued == NEW_CLIENT {
                return Err(Error::SignIn("registration incomplete: the answer carries no client id".into()));
            }
            client_id = issued;
            let mut registered = self.saved.clone();
            registered.insert("client_id".into(), json!(client_id));
            registered.insert("ext_agent_host_id".into(), json!(host_id(&self.host_file)?));
            write_kept(&self.store, &registered)?;
        } else if !issued.is_empty() && issued != client_id {
            return Err(Error::SignIn("the answer names another client id than this registration's".into()));
        }
        let tok = post_form(&self.token_url, &[("grant_type", "authorization_code"), ("client_id", &client_id),
                                               ("code", &field("code")), ("code_verifier", &self.verifier),
                                               ("redirect_uri", &self.redirect), ("resource", API)])?;
        let id_token = tok.get("id_token").and_then(Value::as_str).ok_or_else(|| Error::SignIn("no ID token came".into()))?;
        let claims = verify_id_token(id_token, &client_id, &self.nonce, &self.jwks_url)?;
        let sub = claims.get("sub").cloned().unwrap_or(Value::Null);
        if self.saved.get("sub").is_some_and(kalino_base::py::truthy) && self.saved.get("sub") != Some(&sub) {
            return Err(Error::SignIn("signed in as another account than the saved one: sign out first (kalino logout)".into()));
        }
        let scope = or(&tok, "scope").or_else(|| got.get("scope").filter(|s| kalino_base::py::truthy(s)))
            .and_then(Value::as_str).unwrap_or("");
        let t = now();
        let mut grant = Map::new();
        for (k, v) in [("client_id", json!(client_id)), ("ext_agent_host_id", json!(host_id(&self.host_file)?)),
                       ("email", claims.get("email").cloned().unwrap_or(json!(""))), ("iss", claims["iss"].clone()),
                       ("sub", sub), ("id_token", json!(id_token)),
                       ("access_token", tok.get("access_token").cloned().unwrap_or(Value::Null)),
                       ("refresh_token", tok.get("refresh_token").cloned().unwrap_or(json!(""))),
                       ("token_type", tok.get("token_type").cloned().unwrap_or(json!("Bearer"))),
                       ("expires_at", json!(t + tok.get("expires_in").and_then(Value::as_f64).unwrap_or(3600.0))),
                       ("scopes", json!(scope.split_whitespace().collect::<Vec<_>>())), ("saved_at", json!(t))] {
            grant.insert(k.into(), v);
        }
        write_kept(&self.store, &grant)?;
        Ok(grant)
    }
}

/// Why a port could not be listened on, as Python's OSError.strerror says it: a port another program holds, "Address
/// already in use"; anything else in the system's words.
fn held_why(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::AddrInUse { "Address already in use".to_string() } else { e.to_string() }
}

/// The browser's way back: a listener on this machine's port for the sign-in, until its answer comes.
pub struct Callback {
    port: u16,
    got: std::sync::mpsc::Receiver<Map<String, Value>>,
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Callback {
    fn serve(listener: std::net::TcpListener) -> Result<Callback, Error> {
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        listener.set_nonblocking(true).map_err(|e| Error::SignIn(e.to_string()))?;
        let (tx, got) = std::sync::mpsc::channel();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let over = done.clone();
        let started = std::thread::Builder::new().name("sign-in".into()).spawn(move || {
            while !over.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, _)) => {
                        if let Some(answer) = callback(s) {
                            let _ = tx.send(answer);
                            return;
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(25)),
                }
            }
        });
        started.map_err(|e| Error::SignIn(e.to_string()))?;
        Ok(Callback { port, got, done })
    }

    /// The port it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The answer the browser came back with (the redirect's query, each field's first value); a SignIn error when
    /// none comes within `seconds`.
    pub fn wait(&self, seconds: f64) -> Result<Map<String, Value>, Error> {
        self.got.recv_timeout(Duration::from_secs_f64(seconds.max(0.0)))
            .map_err(|_| Error::SignIn("no answer from the browser".into()))
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One request to the listener: the sign-in's answer when it is the callback (answered with a page that says it came),
/// else None (answered 404).
fn callback(mut s: TcpStream) -> Option<Map<String, Value>> {
    use std::io::{Read, Write};
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut head = Vec::new();
    let mut one = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && !head.ends_with(b"\n\n") && head.len() < 65536 {
        if s.read(&mut one).ok()? == 0 {
            return None;
        }
        head.push(one[0]);
    }
    let text = String::from_utf8_lossy(&head);
    let target = text.lines().next()?.split_whitespace().nth(1)?.to_string();
    let u = api::split(&target);
    if u.path != CALLBACK {
        let _ = s.write_all(b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return None;
    }
    let mut got = Map::new();
    for pair in u.query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (api::unquote(k, true), api::unquote(v, true));
        if !v.is_empty() && !got.contains_key(&k) {
            got.insert(k, json!(v));
        }
    }
    let page = "<p>Kalino: sign-in received. You can close this tab.</p>";
    let answer = format!("HTTP/1.0 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{page}",
                         page.len());
    let _ = s.write_all(answer.as_bytes());
    Some(got)
}

/// The access token for a request, fresh; and a new one once the API has turned the one given down.
pub trait Tokens: Send + Sync {
    fn token(&self) -> Result<String, Error>;
    /// A new access token. `used` is the refresh token the caller saw: when another process has refreshed meanwhile,
    /// its token is taken instead of asking again.
    fn refresh(&self, used: &str) -> Result<String, Error>;
}

/// The stored grant, its access token refreshed when it is about to end; kept in `store`.
pub struct Session {
    pub store: PathBuf,
    turn: Mutex<()>,
}

impl Session {
    pub fn new(store: PathBuf) -> Session {
        Session { store, turn: Mutex::new(()) }
    }

    pub fn grant(&self) -> Result<Map<String, Value>, Error> {
        let g = read_kept(&self.store);
        if !g.get("access_token").is_some_and(kalino_base::py::truthy) {
            return Err(Error::SignIn(format!("not signed in with ChatGPT: run `kalino login` ({} has no grant)",
                                             self.store.display())));
        }
        let scopes = g.get("scopes").and_then(Value::as_array).cloned().unwrap_or_default();
        if !scopes.iter().any(|s| s.as_str() == Some(PLAN_SCOPE)) {
            return Err(plan_error(NOT_ELIGIBLE, "the sign-in did not allow this app to use the ChatGPT plan"));
        }
        Ok(g)
    }

    fn expires(g: &Map<String, Value>) -> f64 {
        g.get("expires_at").and_then(Value::as_f64).unwrap_or(0.0)
    }
}

impl Tokens for Session {
    fn token(&self) -> Result<String, Error> {
        let g = self.grant()?;
        if Session::expires(&g) - 120.0 > now() {
            return Ok(values::text(&Value::Object(g), "access_token").to_string());
        }
        self.refresh(g.get("refresh_token").and_then(Value::as_str).unwrap_or(""))
    }

    /// One process at a time, and none when another one has just refreshed.
    fn refresh(&self, used: &str) -> Result<String, Error> {
        let _turn = lock(&self.turn);
        let gone = |e: io::Error| Error::SignIn(format!("the grant cannot be kept in {}: {e}", self.store.display()));
        if let Some(folder) = self.store.parent() {
            std::fs::create_dir_all(folder).map_err(gone)?;
        }
        let name = self.store.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let _lock = locks::held(&self.store.with_file_name(format!("{name}.lock")), true).map_err(gone)?;
        let mut g = self.grant()?;
        let refresh = g.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string();
        if !used.is_empty() && refresh != used && Session::expires(&g) - 120.0 > now() {
            return Ok(g.get("access_token").and_then(Value::as_str).unwrap_or("").into());   // refreshed meanwhile
        }
        let client = g.get("client_id").and_then(Value::as_str).unwrap_or("").to_string();
        let body = form(&[("grant_type", "refresh_token"), ("client_id", &client), ("refresh_token", &refresh),
                          ("resource", API)]);
        let headers: [Header; 2] = [("Content-Type".into(), "application/x-www-form-urlencoded".into()),
                                    ("Accept".into(), "application/json".into())];
        let tok = api::request(TOKEN, Some(body.as_bytes()), &headers, 60.0, 0, "application/json")
            .and_then(|mut a| a.text())
            .map_err(|e| Error::SignIn(e.to_string()))?;
        let tok: Value = serde_json::from_str(&tok).map_err(|e| Error::SignIn(e.to_string()))?;
        let access = tok.get("access_token").and_then(Value::as_str)
            .ok_or_else(|| Error::SignIn("the refresh gave no access token".into()))?.to_string();
        g.insert("access_token".into(), json!(access));
        g.insert("refresh_token".into(), or(&tok, "refresh_token").cloned().unwrap_or(json!(refresh)));
        let life = tok.get("expires_in").and_then(Value::as_f64).unwrap_or(3600.0);
        g.insert("expires_at".into(), json!(now() + life));
        let scope = or(&tok, "scope").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| {
            g.get("scopes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")
        });
        g.insert("scopes".into(), json!(scope.split_whitespace().collect::<Vec<_>>()));
        if let Some(id) = or(&tok, "id_token") {
            g.insert("id_token".into(), id.clone());
        }
        g.insert("saved_at".into(), json!(now()));
        write_kept(&self.store, &g)?;
        Ok(access)
    }
}

/// What each kind of output item takes back as input (store is off, so items go back whole): only these, the fields
/// an input item takes (the plan turns down the output's others, its status and the id of an item never stored), and
/// a message's parts only their kind and words.
const TAKES_BACK: [(&str, &[&str]); 3] = [("function_call", &["type", "call_id", "name", "arguments"]),
                                          ("message", &["type", "role", "content"]),
                                          ("reasoning", &["type", "id", "summary", "encrypted_content"])];
const PART_TAKES_BACK: [&str; 3] = ["type", "text", "refusal"];

/// An output item as an input item for the next request.
pub fn plain(item: &Value) -> Value {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let Some((_, keep)) = TAKES_BACK.iter().find(|(k, _)| *k == kind) else { return item.clone() };
    let pick = |v: &Value, keys: &[&str]| -> Map<String, Value> {
        keys.iter().filter_map(|k| Some((k.to_string(), v.get(*k)?.clone()))).collect()
    };
    let mut out = pick(item, keep);
    if let Some(Value::Array(parts)) = out.get("content") {
        let parts = parts.iter().map(|p| Value::Object(pick(p, &PART_TAKES_BACK))).collect();
        out.insert("content".into(), Value::Array(parts));
    }
    Value::Object(out)
}

/// The instructions as the conversation's first message, a developer message: from GPT-6.2 on, the request's own
/// instructions field is put after the input and never cached, so a long one is paid in full every step and the
/// cached prefix stops short of it.
pub fn developer(instructions: &str) -> Value {
    json!({"role": "developer", "content": [{"type": "input_text", "text": instructions}]})
}

/// An open connection to the plan's Responses API, and when it was opened.
pub struct Socket {
    pub(crate) ws: WebSocket<api::Conn>,
    pub(crate) opened: Instant,
}

impl Socket {
    /// Whether the API still holds it open: a look finds nothing to read yet (a ping is answered and looked past). It
    /// blocks again afterwards whatever the look found: left not blocking, the next read on it would find nothing yet
    /// and take that for a reply timed out.
    fn open(&mut self) -> bool {
        let tcp = self.ws.get_ref().tcp();
        if tcp.set_nonblocking(true).is_err() {
            return false;
        }
        let open = loop {
            match self.ws.read() {
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(tungstenite::Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => break true,
                _ => break false,
            }
        };
        let blocks = self.ws.get_ref().tcp().set_nonblocking(false).is_ok();
        open && blocks
    }
}

/// A connection closed in the background: closing waits on the API's answer to it.
fn close(mut s: Socket) {
    let _ = std::thread::Builder::new().name("close".into()).spawn(move || {
        s.ws.get_ref().set_timeout(1.0);
        let _ = s.ws.close(None);
        while s.ws.read().is_ok() {}
    });
}

#[derive(Default)]
struct Pool {
    retired: bool,
    active: Vec<std::sync::Weak<TcpStream>>,
    idle: Vec<Socket>,
    busy: usize,
    waiting: usize,
}

/// The plan's WebSocket connections. A request takes the one freed last (its cache the warmest), or opens one when
/// every one is busy (SOCKETS at most; past that it waits); one older than SOCKET_LIFE is closed instead of used. A
/// request `apart` (a summary written beside the conversation) leaves that one to the conversation: it takes the one
/// freed first, or a new one, and goes back below the others. A connection goes back to the others only when its
/// request ended cleanly (a final event or an error event): one left mid-reply would hand that reply to the next
/// request.
pub struct Sockets {
    pub url: String,
    pub most: usize,
    pool: Mutex<Pool>,
    turn: Condvar,
}

impl Sockets {
    pub fn new(url: &str, most: usize) -> Sockets {
        Sockets { url: url.into(), most, pool: Mutex::default(), turn: Condvar::new() }
    }

    /// Whether a request is waiting for a connection: one given up should free its own at once.
    pub fn wanted(&self) -> bool {
        lock(&self.pool).waiting > 0
    }

    /// How many are busy and how many idle.
    pub fn counts(&self) -> (usize, usize) {
        let p = lock(&self.pool);
        (p.busy, p.idle.len())
    }

    /// A connection for one request, opened with this access token when none is free. The API's refusal to open one
    /// (401 for a token it does not take) is an ApiError; a request given up (`stop`) before it has one is Dropped:
    /// it is never sent.
    pub fn take(&self, token: &str, timeout: f64, apart: bool, stop: Option<&Stop>) -> Result<Socket, Error> {
        {
            let mut p = lock(&self.pool);
            loop {
                if p.retired {
                    return Err(Error::SignIn("ChatGPT signed out".into()));
                }
                if stop.is_some_and(Stop::is_set) {
                    return Err(api::Error::Dropped("given up before it had a connection".into()).into());
                }
                if apart && p.busy < self.most && p.idle.len() < 2 {
                    p.busy += 1;                        // the warm one stays for the conversation
                    break;
                }
                while !p.idle.is_empty() {
                    let at = if apart { 0 } else { p.idle.len() - 1 };
                    let s = p.idle.remove(at);
                    if s.opened.elapsed().as_secs_f64() < SOCKET_LIFE {
                        p.busy += 1;
                        return Ok(s);
                    }
                    close(s);
                }
                if p.busy < self.most {
                    p.busy += 1;
                    break;
                }
                p.waiting += 1;
                p = self.turn.wait_timeout(p, Duration::from_millis(250)).unwrap_or_else(|e| e.into_inner()).0;
                p.waiting -= 1;                         // and look at `stop` again
            }
        }
        self.dial(token, timeout).map_err(|e| {
            self.give(None, false, false);
            if lock(&self.pool).retired { Error::SignIn("ChatGPT signed out".into()) } else { e }
        })
    }

    /// One opened in the background for a request about to come, when none is open or being opened: the first
    /// request, or one after a pause the API ended the last in. Those the API has closed meanwhile (or too old to
    /// use) are let go here, so that no request takes one.
    pub fn ahead(self: &Arc<Self>, token: impl FnOnce() -> Result<String, Error> + Send + 'static, timeout: f64) {
        {
            let mut p = lock(&self.pool);
            for mut s in std::mem::take(&mut p.idle) {
                if s.opened.elapsed().as_secs_f64() < SOCKET_LIFE && s.open() {
                    p.idle.push(s);
                } else {
                    close(s);
                }
            }
            if p.retired || p.busy > 0 || !p.idle.is_empty() {
                return;
            }
            p.busy += 1;
        }
        let me = self.clone();
        let started = std::thread::Builder::new().name("connect".into()).spawn(move || {
            let s = token().and_then(|t| me.dial(&t, timeout)).ok();     // else the request itself will say why
            me.give(s, true, false);
        });
        if started.is_err() {
            self.give(None, false, false);
        }
    }

    fn dial(&self, token: &str, timeout: f64) -> Result<Socket, Error> {
        let http = self.url.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1);
        let way = api::way(&http)?;
        let conn = api::dial_watched(&way, timeout, |tcp| {
            let mut pool = lock(&self.pool);
            if pool.retired { return false; }
            pool.active.retain(|tcp| tcp.strong_count() != 0);
            pool.active.push(Arc::downgrade(tcp));
            true
        })?;
        let mut ask = self.url.as_str().into_client_request()
            .map_err(|e| api::Error::Address(format!("{}: {e}", self.url)))?;
        let headers = ask.headers_mut();
        for (k, v) in [("Authorization", format!("Bearer {token}")), ("User-Agent", api::USER_AGENT.into())] {
            let value = v.parse().map_err(|_| api::Error::Address(format!("a header that cannot be sent: {k}")))?;
            headers.insert(k, value);
        }
        let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        match tungstenite::client::client_with_config(ask, conn, Some(config)) {
            Ok((ws, _)) => Ok(Socket { ws, opened: Instant::now() }),
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(answer))) => {
                let text = String::from_utf8_lossy(answer.body().as_deref().unwrap_or(&[])).into_owned();
                Err(api::Error::Api(api::ApiError::new(answer.status().as_u16(), &text, &self.url)).into())
            }
            Err(e) => Err(api::Error::Unreached(format!("{} could not be reached: {e}", self.url)).into()),
        }
    }

    /// Closes the free connections: opened with a token since refreshed, or found closed by the API.
    pub fn clear(&self) {
        let idle = std::mem::take(&mut lock(&self.pool).idle);
        idle.into_iter().for_each(close);
    }

    /// A connection back once its request is over: kept for the next one (below the others when `apart`), or closed,
    /// outside the lock and in the background: closing waits on the API's answer to it, and under the lock would
    /// hold up every request meanwhile.
    pub fn give(&self, s: Option<Socket>, keep: bool, apart: bool) {
        let closing = {
            let mut p = lock(&self.pool);
            p.busy = p.busy.saturating_sub(1);
            let closing = match s {
                Some(s) if keep && !p.retired => {
                    let at = if apart { 0 } else { p.idle.len() };
                    p.idle.insert(at, s);
                    None
                }
                other => other,
            };
            self.turn.notify_one();
            closing
        };
        if let Some(s) = closing {
            close(s);
        }
    }
}

/// What came of one request on a connection.
enum Exchange {
    FailedAfterOutput(api::ApiError),
    Done(Value, BTreeMap<i64, Value>, f64),
    /// The connection was closed before the request's first event: it is sent again on another.
    Closed,
}

pub struct ChatGPTClient {
    pub model: String,
    pub session: Arc<dyn Tokens>,
    pub timeout: f64,
    pub keep_reasoning: bool,            // ask for encrypted reasoning so it can go back in the next request
    pub sockets: Arc<Sockets>,
    pub drop_after: f64,                 // DROP_AFTER, but in the tests
    without: Mutex<HashSet<String>>,     // request fields the plan turned down once
    efforts: Mutex<HashMap<String, String>>,   // an effort the model turned down -> the one it takes instead
}

impl ChatGPTClient {
    pub fn new(model: &str, session: Arc<dyn Tokens>, sockets: Arc<Sockets>) -> ChatGPTClient {
        ChatGPTClient { model: model.into(), session, timeout: 120.0, keep_reasoning: true, sockets,
                        drop_after: DROP_AFTER, without: Mutex::default(), efforts: Mutex::default() }
    }

    /// The models the account's plan offers, in the order its catalog gives them, hidden ones left out. The catalog
    /// is {"models": [{"slug", "visibility", ...}]}, not the API's usual {"data": [...]}, so it is read as it comes.
    pub fn models(&self, url: &str) -> Result<Vec<String>, Error> {
        let mut got = Value::Null;
        for attempt in 0..2 {
            let headers: [Header; 1] = [("Authorization".into(), format!("Bearer {}", self.session.token()?))];
            match api::get(&format!("{url}/models"), &headers, self.timeout, 1) {
                Ok(v) => {
                    got = v;
                    break;
                }
                Err(api::Error::Api(e)) if e.status == 401 && attempt == 0 => {
                    self.session.refresh("")?;
                }
                Err(api::Error::Api(e)) => {
                    let text: String = e.text.chars().take(300).collect();
                    return Err(plan_error(&e.status.to_string(), &format!("the plan's models were not listed: {text}")));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(values::list(&got, "models").iter()
            .filter(|m| or(m, "slug").is_some() && m.get("visibility").and_then(Value::as_str).unwrap_or("list") == "list")
            .filter_map(|m| m["slug"].as_str().map(str::to_string)).collect())
    }

    /// One request on a connection: the response its final event carries, the items each
    /// response.output_item.done gave, and the seconds until the first item began. An error event, or a final
    /// response.failed, is an ApiError; `stop` set (the request given up) once it has gone on drop_after, Dropped, its
    /// connection closed. `grew`: see reply::Client.
    fn exchange(&self, body: &Map<String, Value>, began: Instant, apart: bool, stop: Option<&Stop>, grew: Option<Grew>)
                -> Result<Exchange, Error> {
        if lock(&self.sockets.pool).retired {
            return Err(Error::SignIn("ChatGPT signed out".into()));
        }
        let token = self.session.token()?;
        let mut s = self.sockets.take(&token, self.timeout, apart, stop)?;
        let (mut done, mut first, mut heard, mut keep) = (BTreeMap::new(), 0.0, false, false);
        let mut output = false;
        let mut ask = Map::new();
        ask.insert("type".into(), json!("response.create"));
        ask.extend(body.clone());
        let out = (|| -> Result<Exchange, Error> {
            if lock(&self.sockets.pool).retired { return Err(Error::SignIn("ChatGPT signed out".into())); }
            s.ws.get_ref().set_timeout(self.timeout);
            if s.ws.send(Message::text(values::dumps(&Value::Object(ask)))).is_err() {
                return Ok(Exchange::Closed);
            }
            loop {
                let text = match s.ws.read() {
                    Ok(Message::Text(t)) => t.to_string(),
                    Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
                    Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => continue,
                    Err(tungstenite::Error::Io(e)) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                        return Err(api::Error::Timeout("the plan's reply: timed out".into()).into());
                    }
                    Ok(Message::Close(_)) | Err(_) if heard => {
                        return Err(api::Error::Cut("the plan's connection closed during the reply".into()).into());
                    }
                    Ok(Message::Close(_)) | Err(_) => return Ok(Exchange::Closed),
                };
                let e: Value = serde_json::from_str(&text).map_err(|e| api::Error::Broken(format!("an event that is not JSON: {e}")))?;
                heard = true;
                let kind = e.get("type").and_then(Value::as_str).unwrap_or("");
                if stop.is_some_and(Stop::is_set) && (began.elapsed().as_secs_f64() >= self.drop_after || self.sockets.wanted()) {
                    return Err(api::Error::Dropped("given up while its reply was coming".into()).into());
                }
                output |= kind.starts_with("response.output_") || kind.starts_with("response.function_call")
                    || kind.starts_with("response.content_part") || kind.ends_with(".delta");
                if kind == "error" {        // a request's error leaves the connection usable, but for these two
                    let code = e.get("error").and_then(|x| x.get("code")).and_then(Value::as_str);
                    keep = code != Some(CONNECTION_LIMIT) && e.get("status").and_then(Value::as_i64) != Some(401);
                    let status = count(or(&e, "status")) as u16;
                    return Err(api::Error::Api(api::ApiError::new(status, &values::dumps(&e), SOCKET)).into());
                }
                if kind == "response.output_item.added" {
                    if first == 0.0 {
                        first = began.elapsed().as_secs_f64();
                    }
                } else if let Some((_, piece)) = DELTAS.iter().find(|(k, _)| *k == kind) {
                    if let Some(g) = grew {
                        let said = or(&e, "delta").and_then(Value::as_str).unwrap_or("");
                        // no call's name is told here, so no call is read as it comes: its pieces are shown alone
                        g(if *piece == "text" { Piece::Text(said) } else { Piece::Call(0, said) });
                    }
                } else if kind == "response.output_item.done" && e.get("item").is_some_and(Value::is_object) {
                    let at = e.get("output_index").and_then(Value::as_i64).unwrap_or(done.len() as i64);
                    done.insert(at, e["item"].clone());
                } else if FINAL.contains(&kind) {
                    keep = true;
                    let resp = or(&e, "response").cloned().unwrap_or(json!({}));
                    if kind == "response.failed" {
                        let error = json!({"error": or(&resp, "error").cloned().unwrap_or(json!({}))});
                        let status = e["status"].as_u64().or_else(|| resp["error"]["status"].as_u64()).unwrap_or(400);
                        output |= resp["output"].as_array().is_some_and(|items| !items.is_empty());
                        return Err(api::Error::Api(api::ApiError::new(status as u16, &values::dumps(&error), SOCKET)).into());
                    }
                    return Ok(Exchange::Done(resp, std::mem::take(&mut done), first));
                }
            }
        })();
        self.sockets.give(Some(s), keep, apart);
        if lock(&self.sockets.pool).retired {
            return Err(Error::SignIn("ChatGPT signed out".into()));
        }
        if output {
            if let Err(Error::Api(api::Error::Api(e))) = out {
                return Ok(Exchange::FailedAfterOutput(e));
            }
        }
        out
    }

    /// One request on the user's plan; a plan's refusal is Error::Plan, never paid another way. The reply is the
    /// response that response.completed (or response.incomplete) carries; its output, when that comes empty, the
    /// items each response.output_item.done gave.
    pub fn ask(&self, instructions: &str, items: &[Value], tools: &[Value], effort: &str, apart: bool,
               stop: Option<&Stop>, grew: Option<Grew>) -> Result<Reply, Error> {
        self.ask_with_tier(instructions, items, tools, effort, apart, stop, grew, false)
    }

    fn ask_with_tier(&self, instructions: &str, items: &[Value], tools: &[Value], effort: &str, apart: bool,
                     stop: Option<&Stop>, grew: Option<Grew>, fast: bool) -> Result<Reply, Error> {
        let (mut refreshed, mut reopened, mut reconnected, mut changed_effort) = (false, false, false, false);
        // One retry per cause, including each of the three independently rejected fields.
        for _ in 0..8 {
            let mut kw = Map::new();
            kw.insert("model".into(), json!(self.model));
            kw.insert("input".into(), Value::Array([developer(instructions)].into_iter().chain(items.iter().cloned()).collect()));
            kw.insert("tools".into(), json!(tools));
            kw.insert("store".into(), json!(false));
            kw.insert("parallel_tool_calls".into(), json!(true));
            if fast && !apart && !lock(&self.without).contains("service_tier") {
                kw.insert("service_tier".into(), json!("priority"));
            }
            if !effort.is_empty() && !lock(&self.without).contains("reasoning") {
                let instead = lock(&self.efforts).get(effort).cloned().unwrap_or_else(|| effort.into());
                kw.insert("reasoning".into(), json!({"effort": instead}));
            }
            if self.keep_reasoning && !lock(&self.without).contains("include") {
                kw.insert("include".into(), json!(["reasoning.encrypted_content"]));
            }
            let t0 = Instant::now();
            let e = match self.exchange(&kw, t0, apart, stop, grew) {
                Ok(Exchange::Done(resp, done, first)) => return Ok(reply(&resp, done, first, t0)),
                Ok(Exchange::Closed) => {              // the API closed it while it waited, and likely the others too
                    if reopened {
                        return Err(api::Error::Broken("the plan's connection closed again".into()).into());
                    }
                    reopened = true;
                    self.sockets.clear();
                    continue;
                }
                Ok(Exchange::FailedAfterOutput(e)) => return Err(api::Error::Api(e).into()),
                Err(Error::Api(api::Error::Api(e))) => e,
                Err(other) => return Err(other),
            };
            let tier_error = e.param == "service_tier" || (e.code == UNSUPPORTED || e.kind == UNSUPPORTED)
                && e.text.to_lowercase().contains("service_tier");
            if e.status == 401 && !refreshed && !tier_error {
                refreshed = true;
                self.session.refresh("")?;
                self.sockets.clear();
                continue;
            }
            let code = if e.code.is_empty() { e.kind.clone() } else { e.code.clone() };
            if matches!(code.as_str(), NOT_ELIGIBLE | LIMIT) {
                return Err(plan_error(&code, if e.message.is_empty() { &e.text } else { &e.message }));
            }
            if matches!(e.status, 401 | 403 | 429) || code.contains("quota") || code.contains("rate_limit")
                || code.contains("usage_limit") || code.contains("insufficient") {
                return Err(api::Error::Api(e).into());
            }
            if code == CONNECTION_LIMIT && !reconnected {
                reconnected = true;
                self.sockets.clear();
                continue;
            }
            if tier_error && kw.contains_key("service_tier") && matches!(e.status, 0 | 400 | 422) {
                lock(&self.without).insert("service_tier".into());
                continue;
            }
            if let (true, Some(asked)) = (e.param == "reasoning.effort", kw.get("reasoning").and_then(|r| r["effort"].as_str())) {
                let instead = effort_instead(&e.text, asked);
                if !changed_effort && !instead.is_empty() && instead != asked {
                    changed_effort = true;
                    lock(&self.efforts).insert(effort.into(), instead);
                    continue;
                }
            }
            if code == UNSUPPORTED && !tier_error {   // a field this plan route does not take: drop it once
                let text = e.text.to_lowercase();
                let gone = ["include", "reasoning"].into_iter().find(|f| text.contains(f) && kw.contains_key(*f));
                if let Some(f) = gone {
                    lock(&self.without).insert(f.into());
                    continue;
                }
            }
            if [NOT_ELIGIBLE, LIMIT, UNSUPPORTED].contains(&code.as_str()) {
                return Err(plan_error(&code, if e.message.is_empty() { &e.text } else { &e.message }));
            }
            return Err(api::Error::Api(e).into());
        }
        Err(api::Error::Broken("the request did not go through".into()).into())
    }

    /// A summary of a conversation (`items`, as a request carries them): the reply, and the items that take the
    /// place of `items` in the requests after it ([] when none came, or the response did not complete: half a
    /// summary would lose the rest for good).
    pub fn summary(&self, instructions: &str, items: &[Value], tools: &[Value], effort: &str)
                   -> Result<(Reply, Vec<Value>), Error> {
        let mut all = items.to_vec();
        all.push(json!({"type": "compaction_trigger"}));
        let r = self.ask(instructions, &all, tools, effort, true, None, None)?;
        let head = if r.stop == "completed" {
            r.content.iter().filter(|i| i.get("type").and_then(Value::as_str) == Some("compaction")).cloned().collect()
        } else {
            vec![]
        };
        Ok((r, head))
    }
}

/// The reply a final response makes.
fn reply(resp: &Value, done: BTreeMap<i64, Value>, first: f64, t0: Instant) -> Reply {
    let u = or(resp, "usage").cloned().unwrap_or(json!({}));
    let cached = count(or(&Value::Object(values::object(&u, "input_tokens_details")), "cached_tokens"));
    let stop = or(&Value::Object(values::object(resp, "incomplete_details")), "reason").or_else(|| or(resp, "status"))
        .and_then(Value::as_str).unwrap_or("").to_string();
    let output: Vec<Value> = match or(resp, "output").and_then(Value::as_array) {
        Some(items) => items.clone(),
        None => done.into_values().collect(),
    };
    Reply {
        content: output.iter().map(plain).collect(),
        stop,
        input_tokens: count(or(&u, "input_tokens")) - cached,
        cache_write: 0,
        cache_read: cached,
        output_tokens: count(or(&u, "output_tokens")),
        cost: 0.0,
        seconds: t0.elapsed().as_secs_f64(),
        first,
        request_id: or(resp, "id").and_then(Value::as_str).unwrap_or("").into(),
        model: or(resp, "model").and_then(Value::as_str).unwrap_or("").into(),
        before: None,
    }
}

impl Client for ChatGPTClient {
    fn model(&self) -> &str {
        &self.model
    }

    fn url(&self) -> &str {
        ""                               // OpenAI's own
    }

    fn ledger(&self) -> Option<&Ledger> {
        None                             // the subscription pays: nothing to count
    }

    fn send(&self, asked: &Asked, stop: Option<&Stop>, grew: Option<Grew>) -> Result<Reply, Error> {
        let list = |k: &str| asked.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let text = |k: &str| asked.get(k).and_then(Value::as_str).unwrap_or("");
        let apart = asked.get("apart").and_then(Value::as_bool).unwrap_or(false);
        self.ask_with_tier(text("instructions"), list("items"), list("tools"), text("effort"), apart, stop, grew,
                           text("service_tier") == "priority")
    }

    fn disconnect(&self) {
        let active = {
            let mut pool = lock(&self.sockets.pool);
            pool.retired = true;
            self.sockets.turn.notify_all();
            std::mem::take(&mut pool.active)
        };
        for stream in active.into_iter().filter_map(|tcp| tcp.upgrade()) {
            api::interrupt(&stream);
        }
        self.sockets.clear();
    }

    fn compact(&self, asked: &Asked) -> Result<(Reply, Vec<Value>), Error> {
        let list = |k: &str| asked.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let text = |k: &str| asked.get(k).and_then(Value::as_str).unwrap_or("");
        self.summary(text("instructions"), list("items"), list("tools"), text("effort"))
    }

    fn connect(&self) {
        let session = self.session.clone();
        self.sockets.ahead(move || session.token(), self.timeout);
    }

    /// Its replies always come as events on its connection.
    fn pieces(&self) -> bool {
        true
    }
}

/// The plan's socket pool as it is made for the user: OpenAI's address, SOCKETS at most.
pub fn sockets() -> Arc<Sockets> {
    Arc::new(Sockets::new(SOCKET, SOCKETS))
}

/// A session on the grant kept in `path` (store() for the user's).
pub fn session(path: &Path) -> Arc<dyn Tokens> {
    Arc::new(Session::new(path.to_path_buf()))
}
