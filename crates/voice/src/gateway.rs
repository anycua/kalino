//! The gateway: these ears behind QVoice's protocol, so `kalino live --qvoice ws://127.0.0.1:8895/ws` hears with them.
//! A client says first what it wants, then sends 16 kHz mono 16-bit audio as binary messages:
//!
//! - One utterance, its end told by the client (QVoice's own protocol): {"type": "start", "context": text, "language":
//!   "Chinese"}, answered {"type": "ready"}; {"type": "finish"} when the speaker is done. The gateway sends {"type":
//!   "partial", "text"} as the words come and {"type": "final", "text"} after "finish".
//! - An open microphone, its turns heard here: "start" with "turns": true, answered {"type": "ready", "turns": true} (a
//!   gateway that does not know turns leaves that out). For every turn in the audio come {"type": "began", "at",
//!   "now"}, its partials, {"type": "over", "at", "now", "speech_end", "endpointed", "windows"} and its final (times in
//!   seconds of the audio); "finish" says the microphone has ended. An "error" in a turn costs that turn alone. When
//!   the user falls silent for a moment (endpoint's LULL), {"type": "lull", "text"} brings the words so far as the
//!   final will have them unless the user speaks on: a client can plan from them while the turn may yet go on.
//! - The two questions an endpointer asks, for a client that keeps its rule itself (its recognizer is another
//!   gateway): {"type": "judge"}, answered {"type": "ready"}; each binary message is a window, answered {"type":
//!   "speech", "p"}, and {"type": "done"} is answered {"type": "done", "p"} of all the windows so far. Another "judge"
//!   begins anew.
//!
//! "start" may give "hotwords", a list, in place of "context": the context that names them to the recognizer. An open
//! microphone may come with "channels": 2, right what the computer plays meanwhile: it is taken out of the left, the
//! microphone, before anything is heard in that (echo.rs). {"type":
//! "error", "message"} says what went wrong. Each client gets a thread, and each decode one of its own while audio keeps
//! coming, one at a time: a partial still running when the words are to be heard out is stopped, and that starts at
//! once.

use crate::asr::{Failed, Spoken};
use crate::echo::Canceller;
use crate::endpoint::{Endpointer, Judge, HOLD, THETA};
use crate::listen::PAUSE;
use crate::turns::{Over, Piece, Turns};
use crate::words;
use serde_json::{json, Value};
use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::{Bytes, Message, WebSocket};

pub const PORT: u16 = 8895;
pub const MAX_PCM: usize = 120 * crate::mel::SR * 2;
const POLL: Duration = Duration::from_millis(20);   // how long a read waits before a finished partial is sent
const LAST: Duration = Duration::from_secs(1);      // how long a client may take to close once it was told

/// An utterance as a recognizer hears it.
pub trait Take: Send + Sync {
    /// Whether a short pause warrants a speculative final decode.
    fn on_lull(&self) -> bool { true }
    /// Add 16 kHz mono 16-bit little-endian audio.
    fn add(&self, pcm: &[u8]);
    /// Whether a partial decode would see enough new audio.
    fn due(&self) -> bool;
    /// End decode number `n`, running or yet to begin.
    fn cancel(&self, n: u64);
    /// The text of the audio so far, as the final has it when `last`; `n`, this decode's number, counted up from 1.
    fn decode(&self, n: u64, last: bool) -> Result<String, Failed>;
}

impl Take for Spoken {
    fn add(&self, pcm: &[u8]) {
        Spoken::add(self, pcm)
    }
    fn due(&self) -> bool {
        Spoken::due(self)
    }
    fn cancel(&self, n: u64) {
        Spoken::cancel(self, n)
    }
    fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        Spoken::decode(self, n, last)
    }
}

/// Begins an utterance in a context and a language.
pub type Recognizer = Box<dyn Fn(&str, &str) -> Result<Arc<dyn Take>, String> + Send + Sync>;
/// Makes the judge of one turn.
pub type Judges = Box<dyn Fn() -> Box<dyn Judge> + Send + Sync>;

/// What the gateway hears with. Without a recognizer it hears turns alone, and no words: their finals are empty.
pub struct Ears {
    pub recognizer: Option<Recognizer>,
    pub judges: Judges,
}

type Socket = WebSocket<TcpStream>;

enum Got {
    Audio(Bytes),
    Said(Value),
    Nothing,
    Gone,
}

fn send(ws: &mut Socket, v: Value) -> Result<(), String> {
    ws.send(Message::text(v.to_string())).map_err(|e| e.to_string())
}

fn read(ws: &mut Socket) -> Result<Got, String> {
    match ws.read() {
        Ok(Message::Binary(b)) => Ok(Got::Audio(b)),
        Ok(Message::Text(t)) => Ok(Got::Said(serde_json::from_str(t.as_str()).unwrap_or(Value::Null))),
        Ok(Message::Close(_)) => Ok(Got::Gone),
        Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => Ok(Got::Gone),
        Err(tungstenite::Error::Io(e)) if !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            Err(e.to_string())
        }
        Ok(_) | Err(tungstenite::Error::Io(_)) => {
            let _ = ws.flush();             // answers a ping
            Ok(Got::Nothing)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// An utterance under way: its take, the decode running beside the connection, what the client was told. One decode
/// runs at a time, on a thread of its own, while audio keeps coming: the words so far whenever enough of it has come;
/// in a lull at once, as the final would have them, which are the final unless the user speaks on. Let go before its
/// final (the client gone, the session failed), the decode still running for it is stopped.
struct Utterance {
    take: Arc<dyn Take>,
    done: Option<mpsc::Sender<(u64, Result<String, Failed>)>>,   // None once the final is waited for
    came: mpsc::Receiver<(u64, Result<String, Failed>)>,
    n: u64,                      // the last decode begun
    running: bool,               // whether what it gives is still wanted
    lull: bool,
    whole: Option<String>,       // the words heard out in this lull
    shown: String,
}

impl Utterance {
    fn begin(ears: &Ears, start: &Value) -> Result<Utterance, String> {
        let recognizer = ears.recognizer.as_ref().ok_or("this gateway hears turns alone, no words")?;
        let named = start["hotwords"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let context = match start["context"].as_str() {
            Some(c) if !c.is_empty() => c.to_string(),
            _ => words::context(named),
        };
        let language = start["language"].as_str().unwrap_or("Chinese");
        if context.len() > 4096 || language.len() > 64 {
            return Err("speech context or language too long".into());
        }
        let take = recognizer(&context, language)?;
        let (done, came) = mpsc::channel();
        Ok(Utterance { take, done: Some(done), came, n: 0, running: false, lull: false, whole: None,
                       shown: String::new() })
    }

    fn decode(&mut self, last: bool) {
        let Some(done) = self.done.clone() else { return };
        self.n += 1;
        self.running = true;
        let (take, n) = (self.take.clone(), self.n);
        thread::spawn(move || {
            let _ = done.send((n, take.decode(n, last)));
        });
    }

    fn add(&mut self, pcm: &[u8], allow_partial: bool) {
        self.take.add(pcm);
        if allow_partial && !self.running && !self.lull && self.take.due() {
            self.decode(false);
        }
    }

    /// The user fell silent: the words so far are heard out at once. Or they spoke on: what was heard out is not all.
    fn lull(&mut self, lull: bool) {
        self.take.cancel(self.n);
        (self.lull, self.running, self.whole) = (lull, false, None);
        if lull {
            self.decode(true);
        }
    }

    /// What has come since, for the client: more words, or the words heard out.
    fn news(&mut self) -> Result<Option<Value>, String> {
        while let Ok((n, got)) = self.came.try_recv() {
            if n != self.n || !self.running {
                continue;                        // cancelled meanwhile
            }
            self.running = false;
            match got {
                Ok(text) if self.lull => {
                    self.shown.clone_from(&text);
                    self.whole = Some(text.clone());
                    return Ok(Some(json!({"type": "lull", "text": text})));
                }
                Ok(text) if !text.is_empty() && text != self.shown => {
                    self.shown.clone_from(&text);
                    return Ok(Some(json!({"type": "partial", "text": text})));
                }
                Err(Failed::Error(e)) => return Err(e),
                _ => {}
            }
        }
        Ok(None)
    }

    /// The speaker is done: the final. Its own sender goes first, so the decodes hold the only ones: should the final's
    /// end without a word (its thread panicked), the wait ends with them instead of holding the connection for good.
    fn last(mut self) -> Result<String, String> {
        if !self.lull {                          // cut short: by the client, at the longest, or by the microphone's end
            self.lull(true);
        }
        if let Some(text) = self.whole.take() {
            return Ok(text);
        }
        self.done = None;
        loop {
            let got = self.came.recv().map_err(|_| "the final's decode ended without its words".to_string())?;
            match got {
                (n, _) if n != self.n => {}
                (_, Ok(text)) => {
                    self.running = false;
                    return Ok(text);
                }
                (_, Err(Failed::Error(e))) => {
                    self.running = false;
                    return Err(e);
                }
                (_, Err(Failed::Cancelled)) => return Err("the final was cancelled".into()),
            }
        }
    }
}

impl Drop for Utterance {
    /// Let go before its final: the decode still running for it ends, which would otherwise go on reading audio nobody
    /// waits for.
    fn drop(&mut self) {
        if self.running {
            self.take.cancel(self.n);
        }
    }
}

/// One utterance: start, audio, finish.
fn utterance(ws: &mut Socket, ears: &Ears, start: &Value) -> Result<(), String> {
    let mut utt = Utterance::begin(ears, start)?;
    let mut bytes = 0;
    send(ws, json!({"type": "ready"}))?;
    loop {
        if let Some(news) = utt.news()? {
            send(ws, news)?;
        }
        match read(ws)? {
            Got::Audio(b) => {
                bytes += b.len();
                if bytes > MAX_PCM { return Err("audio exceeds 120 seconds".into()); }
                utt.add(&b, true);
            }
            Got::Said(m) if m["type"] == "finish" => {
                if bytes % 2 != 0 { return Err("incomplete PCM16 sample".into()); }
                let text = utt.last()?;
                return send(ws, json!({"type": "final", "text": text}));
            }
            Got::Gone => return Ok(()),
            _ => {}
        }
    }
}

fn round(x: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (x * k).round() / k
}

fn over(o: &Over) -> Value {
    let windows: Vec<Value> = o.windows.iter().map(|w| w.as_json()).collect();
    json!({"type": "over", "at": round(o.at, 3), "now": round(o.now, 3), "speech_end": round(o.speech_end, 3),
           "endpointed": o.endpointed, "windows": windows})
}

/// An open microphone: every turn heard in it, until the client says it has ended.
fn microphone(ws: &mut Socket, ears: &Ears, start: &Value) -> Result<(), String> {
    // Final-only services submit each utterance once. Preserve their full
    // silence tail so a hesitation cannot trigger a second cloud request.
    let mut first = ears.recognizer.as_ref().map(|_| Utterance::begin(ears, start)).transpose()?;
    let (pause, hold) = if first.as_ref().is_some_and(|u| !u.take.on_lull()) {
        (6,9)
    } else {
        (PAUSE,HOLD)
    };
    let mut turns = Turns::new(|| Endpointer::new((ears.judges)(), pause, THETA, hold));
    let mut utt: Option<Utterance> = None;       // the turn under way; none once it failed
    let mut echo = (start["channels"] == 2).then(Canceller::new);
    send(ws, json!({"type": "ready", "turns": true}))?;
    loop {
        match utt.as_mut().map_or(Ok(None), Utterance::news) {
            Ok(Some(news)) => send(ws, news)?,
            Ok(None) => {}
            Err(e) => {
                utt = None;
                send(ws, json!({"type": "error", "message": e}))?;
            }
        }
        let (ended, ending) = match read(ws)? {
            Got::Audio(b) => {
                let parted = echo.as_mut().map(|e| e.apart(&b));
                let piece = parted.as_ref().map_or(Piece::plain(&b), |(voice, judged, signs)| Piece { judged, voice, signs });
                let step = turns.feed(piece)?;
                // Never launch a partial only to cancel it on this very frame.
                let partial = step.over.is_none() && step.lull != Some(true);
                if let Some(t) = step.began {
                    send(ws, json!({"type": "began", "at": round(t.at, 3), "now": round(t.now, 3)}))?;
                    if ears.recognizer.is_some() {
                        match first.take().map_or_else(|| Utterance::begin(ears, start), Ok) {
                            Ok(mut u) => {
                                u.add(&t.audio, partial);
                                utt = Some(u);
                            }
                            Err(e) => send(ws, json!({"type": "error", "message": e}))?,
                        }
                    }
                } else if let Some(u) = &mut utt {
                    u.add(piece.voice, partial);
                }
                if let (Some(u), Some(lull)) = (&mut utt, step.lull) {
                    if u.take.on_lull() {
                        u.lull(lull);
                    }
                }
                (step.over, false)
            }
            Got::Said(m) if m["type"] == "finish" => (turns.end(), true),
            Got::Gone => return Ok(()),
            _ => (None, false),
        };
        if let Some(o) = ended.filter(|_| utt.is_some() || ears.recognizer.is_none()) {
            send(ws, over(&o))?;
            match utt.take().map_or(Ok(String::new()), Utterance::last) {
                Ok(text) => send(ws, json!({"type": "final", "text": text}))?,
                Err(e) => send(ws, json!({"type": "error", "message": e}))?,
            }
        }
        if ending {
            return Ok(());
        }
    }
}

/// The two questions alone, answered of the windows as they come.
fn judge(ws: &mut Socket, ears: &Ears) -> Result<(), String> {
    let (mut judge, mut audio) = ((ears.judges)(), Vec::new());
    send(ws, json!({"type": "ready"}))?;
    loop {
        let answer = match read(ws)? {
            Got::Audio(window) => {
                if window.len() > MAX_PCM - audio.len() { return Err("audio exceeds 120 seconds".into()); }
                audio.extend_from_slice(&window);
                json!({"type": "speech", "p": judge.speech(&window)?})
            }
            Got::Said(m) if m["type"] == "done" => json!({"type": "done", "p": judge.done(&audio)?}),
            Got::Said(m) if m["type"] == "judge" => {
                (judge, audio) = ((ears.judges)(), Vec::new());
                json!({"type": "ready"})
            }
            Got::Gone => return Ok(()),
            _ => continue,
        };
        send(ws, answer)?;
    }
}

fn session(ws: &mut Socket, ears: &Ears) -> Result<(), String> {
    let first = loop {
        match read(ws)? {
            Got::Said(m) => break m,
            Got::Gone => return Ok(()),
            _ => {}
        }
    };
    match first["type"].as_str() {
        Some("start") if first["turns"] == true => microphone(ws, ears, &first),
        Some("start") => utterance(ws, ears, &first),
        Some("judge") => judge(ws, ears),
        other => Err(format!("expected start, got {}", other.unwrap_or("None"))),
    }
}

/// One client, on a connection of its own, until it goes: what serve does with each connection, for a program that
/// hears in its own process (kalino's runtime) and gives the gateway the one connection it opens itself.
pub fn client(stream: TcpStream, ears: Arc<Ears>) {
    let timeout = Some(Duration::from_secs(10));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_frame_size(Some(MAX_PCM)).max_message_size(Some(MAX_PCM));
    let Ok(mut ws) = tungstenite::accept_with_config(stream, Some(config)) else { return };
    let _ = ws.get_ref().set_read_timeout(Some(POLL));
    if let Err(e) = session(&mut ws, &ears) {
        let _ = send(&mut ws, json!({"type": "error", "message": e}));
    }
    let _ = ws.close(None);
    let told = Instant::now();               // audio still coming is read: a socket closed on it would take back
    while told.elapsed() < LAST && matches!(read(&mut ws), Ok(got) if !matches!(got, Got::Gone)) {}   // the last words
}

/// A gateway answering at a port of its own until it is stopped: for a session that hears in its own process, and
/// leaves no thread behind once it is over.
pub struct Served {
    pub port: u16,
    stop: Arc<AtomicBool>,
    accepting: Option<thread::JoinHandle<()>>,
}

impl Served {
    /// No more clients: the thread that takes them ends here (each client's own ends with its connection).
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));       // wakes the accept, which then sees the stop
        if let Some(t) = self.accepting.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Answer clients at ws://127.0.0.1:port (0: any free port) until the returned Served is stopped.
pub fn start(port: u16, ears: Arc<Ears>) -> io::Result<Served> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let port = listener.local_addr()?.port();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let accepting = thread::Builder::new().name("gateway".into()).spawn(move || {
        for stream in listener.incoming() {
            if stopped.load(Ordering::SeqCst) {
                return;
            }
            let Ok(stream) = stream else { continue };
            let _ = stream.set_nodelay(true);
            let ears = ears.clone();
            thread::spawn(move || client(stream, ears));
        }
    })?;
    Ok(Served { port, stop, accepting: Some(accepting) })
}

/// Answer clients at ws://host:port (any path) until stopped; `ready` is told the port once listening.
pub fn serve(host: &str, port: u16, ears: Arc<Ears>, ready: Option<mpsc::Sender<u16>>) -> io::Result<()> {
    let listener = TcpListener::bind((host, port))?;
    if let Some(ready) = ready {
        let _ = ready.send(listener.local_addr()?.port());
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let _ = stream.set_nodelay(true);
        let ears = ears.clone();
        thread::spawn(move || client(stream, ears));
    }
    Ok(())
}
