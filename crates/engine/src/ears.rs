//! The user's voice, heard in this process: the agent's microphone (its /mic) through crates/voice's gateway, turn
//! by turn, each turn an utterance for the runtime (live). No kalino-hear runs beside it: the gateway is started here
//! for the session, takes the one connection this side opens to it, and is stopped with it, so the session leaves no
//! thread behind. The gateway tells the turns (its judges), and its recognizer the words: what crates/voice hears
//! with, models or stand-ins, is the caller's to give (Ears).
//!
//! The protocol is QVoice's open microphone, as Python's qvoice speaks it: "start" with turns, then the audio as it
//! comes; for each turn "began", its partials (and lulls), "over" with when its speech ended, and its "final".
//!
//! A real microphone and real recordings are heard on the machine's clock (Real): when a turn opened is told on it,
//! as a run that hears them runs on it.

use std::collections::VecDeque;
use std::io;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use kalino_base::exceptions::Exception;
use kalino_base::protocol::Json;
use kalino_models::api;
use kalino_planner::brief::bytes_repr;
use kalino_voice::gateway::{self, Ears};
use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::clock::{Clock, Real};
use crate::live::{stream_ended, Listen, Timing, Utterance, Utterances};

pub const CHUNK: f64 = 0.1;          // seconds of audio in a piece of a microphone, or of a recording played
pub const RATE: usize = 16000;       // its samples a second, 16-bit
pub const FINAL_WITHIN: f64 = 30.0;  // seconds the gateway may take over a final once the microphone has ended
pub const LEAD: f64 = 0.3;           // seconds of silence a recording is played with before its speech
pub const RELEASE: f64 = 0.3;        // push to talk: seconds after the last sound that the key comes up
pub const TAIL: f64 = 3.0;           // open microphone: silence recorded after the speech, longer than the endpointer's HOLD
pub const MARGIN: f64 = 0.05;        // seconds kept around a recording's speech, so soft onsets and endings stay in
pub const BACK_AFTER: f64 = 1.0;     // live microphone: seconds until a gateway that has gone is tried again
pub const OPEN_WITHIN: f64 = 10.0;   // seconds a gateway has to take the connection and its opening handshake (as
                                     // Python's websockets client has, its open_timeout)
const POLL: Duration = Duration::from_millis(5);     // how long a look at the gateway waits between two pieces

/// The microphone of a kalino-agent (its /mic at `agent`, with its token): 16 kHz 16-bit pieces of CHUNK seconds,
/// as they are recorded; with `played` two channels, left the microphone, right what the computer plays meanwhile,
/// for the ears to take the one out of the other. The agent's stream has no end of its own while the run goes on:
/// ending or breaking off, it failed, and the last item says so, as the runtime's microphone (Shared::microphone,
/// which a session puts it through to watch it for silence, as Python's does) would. It is open once its first piece
/// came, which is the first it gives: one that ends or fails before (no microphone to record from, a recorder that
/// ends at once, one the system does not let it use) is an error here, before the user is told they may speak. Errors
/// are written as Python raises them: their kind, their words.
pub fn agent_mic(agent: &str, token: &str, played: bool) -> Result<Box<dyn Iterator<Item = Result<Vec<u8>, String>> + Send>, String> {
    let base = agent.trim_end_matches('/');
    let url = format!("{base}/mic{}", if played { "?played=1" } else { "" });
    let headers: Vec<api::Header> = if token.is_empty() { vec![] } else { vec![("Authorization".into(), format!("Bearer {token}"))] };
    let mut answer = api::request(&url, None, &headers, 30.0, 0, "*/*").map_err(|e| match &e {
        api::Error::Api(a) => {             // the status, and the first 200 bytes that came with it
            let said: Vec<u8> = a.text.as_bytes().iter().copied().take(200).collect();
            format!("{}: the agent's microphone answered {}: {}", Exception::RuntimeError, a.status, bytes_repr(&said))
        }
        e => format!("{}: {e}", e.kind()),
    })?;
    let size = (CHUNK * RATE as f64) as usize * 2 * if played { 2 } else { 1 };
    let mut over = false;
    let mut pieces = std::iter::from_fn(move || {
        if over {
            return None;
        }
        let mut piece = vec![0u8; size];
        let mut got = 0;
        while got < size {
            match answer.read(&mut piece[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => {
                    over = true;
                    return Some(Err(format!("{}: {e}", Exception::OsError)));
                }
            }
        }
        if got == 0 {
            over = true;
            return Some(Err(stream_ended()));
        }
        piece.truncate(got);
        Some(Ok(piece))
    });
    match pieces.next() {
        Some(Ok(first)) => Ok(Box::new(std::iter::once(Ok(first)).chain(pieces))),
        Some(Err(e)) => Err(e),
        None => Err(stream_ended()),
    }
}

// ------------------------------------------------------------------------------------------------ recordings

/// The message that opens a session with a gateway (Python's _start): the context the recognizer reads, and the
/// words it is told to listen for, where there are any.
pub fn start_message(context: &str, words: &[String]) -> Json {
    let mut m = Json::new();
    m.insert("type".into(), json!("start"));
    m.insert("context".into(), json!(context));
    m.insert("language".into(), json!("Chinese"));
    if !words.is_empty() {
        m.insert("hotwords".into(), json!(words));
    }
    m
}

/// A 16 kHz mono 16-bit recording's samples, as Python's wave module reads them (up to its data chunk, whole
/// frames); what is wrong with it written as Python raises it.
fn wav(path: &Path) -> Result<Vec<u8>, String> {
    let b = std::fs::read(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => format!("{}: [Errno 2] No such file or directory: {}", Exception::FileNotFoundError,
                                           kalino_base::py::repr_str(&path.display().to_string())),
        _ => format!("{}: {e}", Exception::OsError),
    })?;
    if b.len() < 12 || &b[0..4] != b"RIFF" {
        return Err(format!("{}: file does not start with RIFF id", Exception::WaveError));
    }
    if &b[8..12] != b"WAVE" {
        return Err(format!("{}: not a WAVE file", Exception::WaveError));
    }
    let (mut at, mut format, mut data) = (12, None, None);
    while at + 8 <= b.len() {
        let size = u32::from_le_bytes([b[at + 4], b[at + 5], b[at + 6], b[at + 7]]) as usize;
        let body = &b[at + 8..(at + 8 + size).min(b.len())];
        match &b[at..at + 4] {
            b"fmt " if body.len() >= 16 => {
                let u16_at = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
                let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                format = Some((u16_at(0), u16_at(2), rate, u16_at(14)));
            }
            b"data" => {
                data = Some(body);
                break;
            }
            _ => {}
        }
        at += 8 + size + (size & 1);                 // chunks are word aligned
    }
    let (Some((tag, channels, rate, bits)), Some(data)) = (format, data) else {
        return Err(format!("{}: fmt chunk and/or data chunk missing", Exception::WaveError));
    };
    if tag != 1 && tag != 0xFFFE {
        return Err(format!("{}: unknown format: {tag}", Exception::WaveError));
    }
    if (rate as usize, channels, bits) != (RATE, 1, 16) {
        return Err(format!("{}: {}: want 16 kHz mono 16-bit", Exception::ValueError, path.display()));
    }
    Ok(data[..data.len() / 2 * 2].to_vec())
}

/// A recording and where speech sits in it, in seconds (Python's qvoice.Clip).
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub path: PathBuf,
    pub speech_start: f64,
    pub speech_end: f64,
}

impl Clip {
    /// 16-bit samples from the start of the recording to `after` seconds past the last sound, and when speech ends
    /// and the recording stops, in seconds from its start: cut to its speech, MARGIN kept around it, LEAD seconds of
    /// silence before.
    pub fn audio(&self, after: f64) -> Result<(Vec<u8>, f64, f64), String> {
        let pcm = wav(&self.path)?;
        let n = (pcm.len() / 2) as i64;
        let rate = RATE as f64;
        let a = (((self.speech_start - MARGIN) * rate) as i64).max(0);
        let b = (((self.speech_end + MARGIN) * rate) as i64).min(n);
        let end = LEAD + self.speech_end - a as f64 / rate;
        let stop = end + after;
        let mut out = vec![0u8; 2 * (LEAD * rate) as usize];
        if b > a {
            out.extend_from_slice(&pcm[2 * a as usize..2 * b as usize]);
        }
        out.resize(2 * ((stop * rate).round_ties_even() as i64).max(0) as usize, 0);
        Ok((out, crate::live::r3(end), crate::live::r3(stop)))
    }
}

/// Recordings played one after another at the pace they were recorded, `gap` seconds of silence before each and
/// `tail` after the last, CHUNK at a time (Python's ClipMic, a stand-in microphone). One that cannot be read is the
/// first item.
pub fn clip_mic(paths: &[PathBuf], gap: f64, tail: f64) -> Box<dyn Iterator<Item = Result<Vec<u8>, String>> + Send> {
    let mut audio = Vec::new();
    for path in paths {
        match wav(path) {
            Ok(pcm) => {
                audio.resize(audio.len() + 2 * (gap * RATE as f64) as usize, 0);
                audio.extend_from_slice(&pcm);
            }
            Err(e) => return Box::new(std::iter::once(Err(e))),
        }
    }
    audio.resize(audio.len() + 2 * (tail * RATE as f64) as usize, 0);
    let step = (CHUNK * RATE as f64) as usize * 2;
    let mut k = 0;
    let mut t0 = None;
    Box::new(std::iter::from_fn(move || {
        if k >= audio.len() {
            return None;
        }
        let t0 = *t0.get_or_insert_with(Instant::now);
        let piece = audio[k..(k + step).min(audio.len())].to_vec();
        k += piece.len();
        let due = t0 + Duration::from_secs_f64(k as f64 / 2.0 / RATE as f64);    // a buffer comes once recorded
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        Some(Ok(piece))
    }))
}

// ---------------------------------------------------------------------------------------------- the gateway

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// What went wrong with the connection to a gateway, as Python's websockets raises it (one that went without a word
/// is its ConnectionClosedError).
fn link(e: tungstenite::Error) -> String {
    use tungstenite::error::ProtocolError;
    match e {
        tungstenite::Error::Io(e) if e.kind() == io::ErrorKind::ConnectionRefused => format!("{}: {e}", Exception::ConnectionRefusedError),
        tungstenite::Error::Io(e) if e.kind() == io::ErrorKind::ConnectionReset => {
            format!("{}: no close frame received or sent", Exception::ConnectionClosedError)
        }
        tungstenite::Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            format!("{}: no close frame received or sent", Exception::ConnectionClosedError)
        }
        tungstenite::Error::Io(e) => format!("{}: {e}", Exception::OsError),
        e => format!("{}: {e}", Exception::ConnectionError),
    }
}

/// A connection to the gateway at `url`, its session opened with `start`: what the gateway answered once ready
/// (Python's _ready). The connection and its handshake take OPEN_WITHIN at most, and the gateway's word that it is
/// ready FINAL_WITHIN: a gateway that does not answer (an address nothing answers at, a tunnel half up) is an error
/// then, never a wait without end. Reads on it then wait POLL at most.
fn opened(url: &str, start: &Json) -> Result<(Socket, Value), String> {
    let mut ws = connect(url)?;
    ws.send(Message::text(Value::Object(start.clone()).to_string())).map_err(link)?;
    let until = Instant::now() + Duration::from_secs_f64(FINAL_WITHIN);
    let ready = loop {
        if let Some(m) = said(&mut ws)? {
            break m;
        }
        if Instant::now() >= until {
            return Err(format!("{}: the gateway did not say it was ready", Exception::TimeoutError));
        }
    };
    if ready["type"] != "ready" {
        let why = ready["message"].as_str().map_or_else(|| format!("gateway answered {}", kalino_base::py::repr(&ready)), str::to_string);
        return Err(format!("{}: {why}", Exception::RuntimeError));
    }
    if let MaybeTlsStream::Plain(s) = ws.get_ref() {
        // Switch to non-blocking mode after the opening handshake to avoid Windows SO_RCVTIMEO
        // overlapped I/O races (ERROR_IO_PENDING / os error 997), and wait via select/poll instead.
        let _ = s.set_read_timeout(None);
        let _ = s.set_write_timeout(None);
        if s.set_nonblocking(true).is_err() {
            let _ = s.set_read_timeout(Some(POLL));
        }
    }
    Ok((ws, ready))
}

fn wait_ws(ws: &Socket, writable: bool, timeout: Duration) {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => gateway::wait_socket(s, writable, timeout),
        _ => std::thread::sleep(timeout.min(Duration::from_millis(2))),
    }
}

fn flush_ws(ws: &mut Socket, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match ws.flush() {
            Ok(()) => return Ok(()),
            Err(tungstenite::Error::Io(ref e)) if gateway::is_pending_io(e) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(link(tungstenite::Error::Io(io::Error::new(io::ErrorKind::TimedOut, e.to_string()))));
                }
                wait_ws(ws, true, left.min(POLL));
            }
            Err(e) => return Err(link(e)),
        }
    }
}

fn send_ws(ws: &mut Socket, mut msg: Message) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs_f64(OPEN_WITHIN);
    loop {
        match ws.write(msg) {
            Ok(()) => return flush_ws(ws, deadline.saturating_duration_since(Instant::now())),
            Err(tungstenite::Error::WriteBufferFull(unsent)) => {
                msg = unsent;
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(format!("{}: websocket write timed out", Exception::TimeoutError));
                }
                flush_ws(ws, left)?;
            }
            Err(tungstenite::Error::Io(ref e)) if gateway::is_pending_io(e) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(link(tungstenite::Error::Io(io::Error::new(io::ErrorKind::TimedOut, e.to_string()))));
                }
                return flush_ws(ws, left);
            }
            Err(e) => return Err(link(e)),
        }
    }
}

/// A WebSocket connection to `url` (ws://, as tungstenite::connect opens one and says why not) whose TCP connection and
/// opening handshake take OPEN_WITHIN at most: past that, a TimeoutError as Python's websockets says it.
fn connect(url: &str) -> Result<Socket, String> {
    use tungstenite::client::{uri_mode, IntoClientRequest};
    use tungstenite::error::UrlError;
    use tungstenite::handshake::HandshakeError;
    let timed_out = || format!("{}: timed out during opening handshake", Exception::TimeoutError);
    let late = |e: &io::Error| matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock);
    let request = url.into_client_request().map_err(link)?;
    if matches!(uri_mode(request.uri()).map_err(link)?, tungstenite::stream::Mode::Tls) {
        return Err(link(tungstenite::Error::Url(UrlError::TlsFeatureNotEnabled)));
    }
    let host = request.uri().host().ok_or_else(|| link(tungstenite::Error::Url(UrlError::NoHostName)))?;
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host).to_string();
    let port = request.uri().port_u16().unwrap_or(80);
    let within = Duration::from_secs_f64(OPEN_WITHIN);
    let mut stream = None;
    let mut timed = false;
    for addr in std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port)).map_err(|e| link(e.into()))? {
        match TcpStream::connect_timeout(&addr, within) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => timed |= late(&e),
        }
    }
    let Some(stream) = stream else {
        let unreached = || link(tungstenite::Error::Url(UrlError::UnableToConnect(url.into())));
        return Err(if timed { timed_out() } else { unreached() });
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(within));
    let _ = stream.set_write_timeout(Some(within));
    match tungstenite::client(request, MaybeTlsStream::Plain(stream)) {
        Ok((ws, _)) => Ok(ws),
        Err(HandshakeError::Interrupted(_)) => Err(timed_out()),
        Err(HandshakeError::Failure(tungstenite::Error::Io(e))) if late(&e) => Err(timed_out()),
        Err(HandshakeError::Failure(e)) => Err(link(e)),
    }
}

/// What the gateway said, read without waiting longer than the socket's read timeout; None when nothing came.
fn said(ws: &mut Socket) -> Result<Option<Value>, String> {
    match ws.read() {
        Ok(Message::Text(t)) => Ok(Some(serde_json::from_str(t.as_str()).unwrap_or(Value::Null))),
        Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
            Err(closed())
        }
        Ok(Message::Ping(_)) => {
            let _ = ws.flush();
            Ok(None)
        }
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(e)) if gateway::is_pending_io(&e) => Ok(None),
        Err(e) => Err(link(e)),
    }
}

/// The gateway closed the connection, a turn still under way or the microphone still on.
fn closed() -> String {
    format!("{}: the gateway closed the connection", Exception::ConnectionError)
}

/// Play `clip` into the gateway at `url` and hand on what it hears, each partial and the final (a partial said again
/// as it was is a lull: the words hold still), by push to talk, or into an open microphone when an `endpointer` is
/// given (fed the same pieces on a thread of its own, it may fall behind the recording and never holds it up; true
/// once the user has finished). The pieces go out CHUNK at a time on the wall clock, each once it would have been
/// recorded. How it went: when the recording started and, in seconds from then, when speech ended, the turn closed and
/// the final came; whether the endpointer closed the turn (None for push to talk). Blocks until the final (Python's
/// qvoice.speak).
pub fn speak(url: &str, clip: &Clip, heard: &mut dyn FnMut(&str, bool, bool), start: Json,
             endpointer: Option<Box<dyn FnMut(&[u8]) -> bool + Send>>) -> Result<Timing, String> {
    let judging = endpointer.is_some();
    let (audio, end, stop) = clip.audio(if judging { TAIL } else { RELEASE })?;
    let step = (CHUNK * RATE as f64) as usize * 2;
    let (mut ws, _) = opened(url, &start)?;
    let (t0, at) = (Instant::now(), Real.now());
    let fired: Arc<Mutex<Option<f64>>> = Arc::default();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut endpointer) = endpointer {
        let fired = fired.clone();
        std::thread::spawn(move || {
            for pcm in rx {
                if endpointer(&pcm) {
                    *fired.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::live::r3(t0.elapsed().as_secs_f64()));
                    return;
                }
            }
        });
    }
    let over = || fired.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let mut last = String::new();
    let mut final_at = None;
    let mut take = |m: &Value, final_at: &mut Option<f64>| -> Result<(), String> {
        let text = m["text"].as_str().unwrap_or("");
        match m["type"].as_str().unwrap_or("") {
            "partial" => {
                heard(text, false, text == last);
                last = text.to_string();
            }
            "final" if final_at.is_none() => {
                *final_at = Some(crate::live::r3(t0.elapsed().as_secs_f64()));
                heard(text, true, false);
            }
            "error" => return Err(format!("{}: {}", Exception::RuntimeError, m["message"].as_str().unwrap_or(""))),
            _ => {}
        }
        Ok(())
    };
    let mut k = 0;
    while k < audio.len() {
        let piece = &audio[k..(k + step).min(audio.len())];
        let due = t0 + Duration::from_secs_f64((k + piece.len()) as f64 / 2.0 / RATE as f64);
        while Instant::now() < due && !over() {
            match said(&mut ws)? {
                Some(m) => take(&m, &mut final_at)?,
                None => wait_ws(&ws, false, due.saturating_duration_since(Instant::now()).min(POLL)),
            }
        }
        if over() {
            break;
        }
        send_ws(&mut ws, Message::binary(piece.to_vec()))?;
        if judging {
            let _ = tx.send(piece.to_vec());
        }
        k += step;
    }
    drop(tx);
    let fired_at = *fired.lock().unwrap_or_else(|e| e.into_inner());
    send_ws(&mut ws, Message::text(json!({"type": "finish"}).to_string()))?;
    let until = Instant::now() + Duration::from_secs_f64(FINAL_WITHIN);
    while final_at.is_none() {
        if Instant::now() >= until {
            return Err(format!("{}: ", Exception::TimeoutError));
        }
        match said(&mut ws)? {
            Some(m) => take(&m, &mut final_at)?,
            None => wait_ws(&ws, false, POLL),
        }
    }
    let _ = ws.close(None);
    let _ = flush_ws(&mut ws, Duration::from_millis(100));
    Ok(Timing { started: Some(at), speech_end: Some(end), closed: fired_at.unwrap_or(stop),
                endpointed: judging.then_some(fired_at.is_some()), final_at, ended: false, error: String::new(), windows: None })
}

// ----------------------------------------------------------------------------------------- the microphone

/// A turn the gateway heard, as an utterance for the runtime: when it opened, on this clock and in the
/// microphone's audio, and how it went.
struct Turn {
    utterance: Utterance,
    at: f64,                               // when it opened, on the machine's clock (a real microphone's run's)
    t0: Instant,
    now: f64,
    timing: Option<(f64, f64, bool)>,      // its speech's end (from its start), when it was closed, whether endpointed
    windows: Option<Value>,                // the windows the gateway's judge judged it by, once it is over
}

impl Turn {
    fn new(begin: Utterances, now: f64) -> Turn {
        Turn { utterance: begin(), at: Real.now(), t0: Instant::now(), now, timing: None, windows: None }
    }

    fn since(&self) -> f64 {
        crate::live::r3(self.t0.elapsed().as_secs_f64())
    }

    fn so_far(&mut self, text: &str, lull: bool) {
        (self.utterance.heard)(text, false, lull);
    }

    fn over(&mut self, speech_end: f64, endpointed: bool, windows: Value) {
        self.timing = Some((crate::live::r3(speech_end - self.now), self.since(), endpointed));
        self.windows = Some(windows);
    }

    fn last(mut self, text: &str, ended: bool) {
        let at = self.since();
        (self.utterance.heard)(text, true, false);
        let (speech_end, closed, endpointed) = self.timing.map_or((None, at, false), |(e, c, p)| (Some(e), c, p));
        (self.utterance.done)(Timing { started: Some(self.at), speech_end, closed, endpointed: Some(endpointed),
                                       final_at: Some(at), ended, error: String::new(), windows: self.windows });
    }

    /// It was lost: `error` as Python writes the exception that lost it, its kind and its words.
    fn lost(self, error: &str, ended: bool) {
        let closed = self.since();
        (self.utterance.done)(Timing { started: Some(self.at), speech_end: None, closed, endpointed: Some(false),
                                       final_at: None, ended, error: error.to_string(), windows: self.windows });
    }
}

/// Listen to `mic` (pieces of `channels`, see agent_mic; a live one through the runtime's microphone) with `ears`,
/// until it ends or `over()` says the run is: a Listen for the runtime. The gateway is started here for the session,
/// and stopped with it; `start` opens the session (start_message). The microphone's failing is an error, which the
/// runtime tells the user of; the gateway's going is not (hear_at).
pub fn hear(mic: Box<dyn Iterator<Item = Result<Vec<u8>, String>> + Send>, ears: Arc<Ears>, start: Json, channels: usize,
            over: impl Fn() -> bool + Send + Sync + 'static) -> Listen {
    Box::new(move |begin: Utterances| {
        let served = gateway::start(0, ears).map_err(|e| format!("{}: the ears did not start: {e}", Exception::OsError))?;
        let got = listen_at(&format!("ws://127.0.0.1:{}/ws", served.port), mic, start, channels, Arc::new(over), begin);
        served.stop();
        got
    })
}

/// Listen to `mic` with the gateway at `url`, which hears its turns (kalino-hear's), as hear does. When the gateway
/// goes, the turn under way is lost (or one is told as lost, so that the user learns of it), and it is tried again
/// BACK_AFTER seconds later until it is back: what is said meanwhile is not heard (Python's qvoice._microphone).
pub fn hear_at(url: String, mic: Box<dyn Iterator<Item = Result<Vec<u8>, String>> + Send>, start: Json, channels: usize,
               over: impl Fn() -> bool + Send + Sync + 'static) -> Listen {
    Box::new(move |begin: Utterances| listen_at(&url, mic, start, channels, Arc::new(over), begin))
}

fn listen_at(url: &str, mic: Box<dyn Iterator<Item = Result<Vec<u8>, String>> + Send>, start: Json, channels: usize,
             over: Arc<dyn Fn() -> bool + Send + Sync>, begin: Utterances) -> Result<(), String> {
    let mut first = start;
    first.insert("type".into(), json!("start"));
    first.insert("turns".into(), json!(true));
    if channels > 1 {
        first.insert("channels".into(), json!(channels));
    }
    // the microphone read on a thread of its own, its pieces queued for the gateway (None: it has ended)
    let (tx, pieces) = mpsc::channel::<Option<Vec<u8>>>();
    let failed: Arc<Mutex<Option<String>>> = Arc::default();
    {
        let (failed, over) = (failed.clone(), over.clone());
        std::thread::spawn(move || {
            for piece in mic {
                match piece {
                    Ok(piece) => {
                        if tx.send(Some(piece)).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                        break;
                    }
                }
                if over() {
                    break;
                }
            }
            let _ = tx.send(None);
        });
    }
    let (mut ended, mut told) = (false, false);    // the microphone has ended; the gateway's going has been told
    while !ended {
        let mut active: Option<(Option<u64>, Turn)> = None;
        let mut pending: VecDeque<(Option<u64>, Turn)> = VecDeque::new();
        let take_turn = |turn_id: Option<u64>, pending: &mut VecDeque<(Option<u64>, Turn)>, active: &mut Option<(Option<u64>, Turn)>| -> Option<Turn> {
            if let Some(id) = turn_id {
                if let Some(pos) = pending.iter().position(|(tid, _)| *tid == Some(id)) {
                    return pending.remove(pos).map(|(_, t)| t);
                }
                if active.as_ref().is_some_and(|(tid, _)| *tid == Some(id)) {
                    return active.take().map(|(_, t)| t);
                }
                return None;
            }
            pending.pop_front().map(|(_, t)| t).or_else(|| active.take().map(|(_, t)| t))
        };
        let went = (|| -> Result<(), String> {
            let (mut ws, ready) = opened(url, &first)?;
            if ready["turns"] != true {
                return Err(format!("{}: the gateway does not hear turns", Exception::RuntimeError));
            }
            let mut finished: Option<Instant> = None;          // when "finish" went out: the gateway then closes
            loop {
                if over() {
                    // Explicit user stop/cancel: cancel any in-flight or queued gateway decodes immediately
                    // instead of waiting for a long recognition to finish.
                    ended = true;
                    let _ = send_ws(&mut ws, Message::text(json!({"type": "finish", "cancel": true}).to_string()));
                    let _ = ws.close(None);
                    let _ = flush_ws(&mut ws, Duration::from_millis(50));
                    return Ok(());
                }
                let mut sent_any = false;
                while finished.is_none() {
                    let piece = if over() { Ok(None) } else { pieces.try_recv() };
                    match piece {
                        Ok(Some(piece)) => {
                            send_ws(&mut ws, Message::binary(piece))?;
                            sent_any = true;
                        }
                        Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                            ended = true;
                            if over() {
                                let _ = send_ws(&mut ws, Message::text(json!({"type": "finish", "cancel": true}).to_string()));
                                let _ = ws.close(None);
                                let _ = flush_ws(&mut ws, Duration::from_millis(50));
                                return Ok(());
                            }
                            finished = Some(Instant::now());
                            send_ws(&mut ws, Message::text(json!({"type": "finish"}).to_string()))?;
                            sent_any = true;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
                let has_inflight = active.is_some() || !pending.is_empty();
                let m = match said(&mut ws) {
                    Ok(Some(m)) => m,
                    Ok(None) if finished.is_some_and(|t| t.elapsed().as_secs_f64() > FINAL_WITHIN) => {
                        return if !has_inflight { Ok(()) } else { Err(closed()) };     // no final in time
                    }
                    Ok(None) => {
                        if !sent_any {
                            wait_ws(&ws, false, POLL);
                        }
                        continue;
                    }
                    Err(_) if !has_inflight && ended => return Ok(()),
                    Err(e) => return Err(e),
                };
                let text = m["text"].as_str().unwrap_or("");
                let turn_id = m["turn"].as_u64();
                match m["type"].as_str().unwrap_or("") {
                    "began" => {
                        if let Some(prev) = active.take() {
                            pending.push_back(prev);
                        }
                        active = Some((turn_id, Turn::new(begin, m["now"].as_f64().unwrap_or(0.0))));
                        told = false;
                    }
                    kind @ ("partial" | "lull") => {
                        if let Some((aid, t)) = active.as_mut() {
                            if turn_id.is_none() || *aid == turn_id {
                                t.so_far(text, kind == "lull");
                            }
                        }
                    }
                    "over" => {
                        let matched = match active.as_ref() {
                            Some((aid, _)) if turn_id.is_none() || *aid == turn_id => active.take(),
                            _ => None,
                        };
                        if let Some((aid, mut t)) = matched {
                            t.over(m["speech_end"].as_f64().unwrap_or(0.0), m["endpointed"].as_bool().unwrap_or(false),
                                   m["windows"].clone());
                            pending.push_back((aid.or(turn_id), t));
                        }
                    }
                    "final" => {
                        if let Some(t) = take_turn(turn_id, &mut pending, &mut active) {
                            t.last(text, ended);
                        }
                    }
                    "error" => {
                        let err = format!("{}: {}", Exception::RuntimeError, m["message"].as_str().unwrap_or(""));
                        if let Some(t) = take_turn(turn_id, &mut pending, &mut active) {
                            t.lost(&err, ended);
                        } else if turn_id.is_none() {
                            return Err(err);
                        }
                    }
                    _ => {}
                }
            }
        })();
        if let Err(ex) = went {
            if over() {                              // the listening is over: the gateway may go
                for (_, t) in pending.drain(..) {
                    t.lost("", true);
                }
                if let Some((_, t)) = active.take() {
                    t.lost("", true);
                }
                break;
            }
            if pending.is_empty() && active.is_none() && !told {
                active = Some((None, Turn::new(begin, 0.0)));
            }
            for (_, t) in pending.drain(..) {
                t.lost(&ex, ended);
            }
            if let Some((_, t)) = active.take() {
                t.lost(&ex, ended);
            }
            told = true;
            std::thread::sleep(Duration::from_secs_f64(if ended { 0.0 } else { BACK_AFTER }));
            while let Ok(piece) = pieces.try_recv() {     // said while nobody heard it
                ended = ended || piece.is_none();
            }
        } else if over() {
            for (_, t) in pending.drain(..) {
                t.lost("", true);
            }
            if let Some((_, t)) = active.take() {
                t.lost("", true);
            }
        }
        ended = ended || over();
    }
    let failed = failed.lock().unwrap_or_else(|e| e.into_inner()).take();
    match failed {
        Some(e) if !over() => Err(e),
        _ => Ok(()),
    }
}
