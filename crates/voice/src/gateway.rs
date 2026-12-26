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
use std::collections::VecDeque;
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
/// Maximum number of completed turns allowed to wait in the asynchronous final-decode queue.
pub const MAX_PENDING_FINALS: usize = 6;
const POLL: Duration = Duration::from_millis(20);       // idle poll interval waiting for socket or decode news
const POLL_BUSY: Duration = Duration::from_millis(5);   // faster poll while background decodes are in flight
const SEND_TIMEOUT: Duration = Duration::from_secs(10); // upper bound for flushing a non-blocking WebSocket write
const LAST: Duration = Duration::from_secs(1);          // how long a client may take to close once it was told
const ERROR_IO_PENDING: i32 = 997;                      // Windows WSA_IO_PENDING / ERROR_IO_PENDING

/// Returns true when an I/O error only indicates that no data is ready yet or an overlapped
/// Windows socket operation is still pending (os error 997), rather than a broken connection.
pub fn is_pending_io(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
        || (cfg!(windows) && e.raw_os_error() == Some(ERROR_IO_PENDING))
}

/// Wait up to `timeout` for `stream` to become readable (`writable == false`) or writable (`writable == true`).
#[cfg(windows)]
pub fn wait_socket(stream: &TcpStream, writable: bool, timeout: Duration) {
    use std::os::windows::io::AsRawSocket;
    #[repr(C)]
    struct FdSet {
        fd_count: u32,
        fd_array: [usize; 64],
    }
    #[repr(C)]
    struct TimeVal {
        tv_sec: i32,
        tv_usec: i32,
    }
    #[link(name = "ws2_32")]
    extern "system" {
        fn select(
            nfds: i32,
            readfds: *mut FdSet,
            writefds: *mut FdSet,
            exceptfds: *mut FdSet,
            timeout: *const TimeVal,
        ) -> i32;
    }
    let mut set = FdSet { fd_count: 1, fd_array: [0; 64] };
    set.fd_array[0] = stream.as_raw_socket() as usize;
    let tv = TimeVal {
        tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
        tv_usec: timeout.subsec_micros() as i32,
    };
    let (r, w) = if writable {
        (std::ptr::null_mut(), &mut set as *mut _)
    } else {
        (&mut set as *mut _, std::ptr::null_mut())
    };
    // SAFETY: `set` holds a valid SOCKET with fd_count == 1 and standard FD_SETSIZE (64) capacity;
    // `tv` is valid for the duration of the synchronous call.
    let rc = unsafe { select(0, r, w, std::ptr::null_mut(), &tv) };
    if rc < 0 {
        thread::sleep(timeout.min(Duration::from_millis(2)));
    }
}

#[cfg(unix)]
pub fn wait_socket(stream: &TcpStream, writable: bool, timeout: Duration) {
    use std::os::unix::io::AsRawFd;
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    const POLLIN: i16 = 0x0001;
    const POLLOUT: i16 = 0x0004;
    extern "C" {
        fn poll(fds: *mut PollFd, nfds: std::ffi::c_ulong, timeout: i32) -> i32;
    }
    let mut pfd = PollFd { fd: stream.as_raw_fd(), events: if writable { POLLOUT } else { POLLIN }, revents: 0 };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: `pfd` points to a valid PollFd struct for a live descriptor owned by `stream`.
    let rc = unsafe { poll(&mut pfd, 1, ms) };
    if rc < 0 {
        thread::sleep(timeout.min(Duration::from_millis(2)));
    }
}

#[cfg(not(any(windows, unix)))]
pub fn wait_socket(_stream: &TcpStream, _writable: bool, timeout: Duration) {
    thread::sleep(timeout.min(Duration::from_millis(2)));
}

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

fn flush_ws(ws: &mut Socket, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match ws.flush() {
            Ok(()) => return Ok(()),
            Err(tungstenite::Error::Io(ref e)) if is_pending_io(e) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(e.to_string());
                }
                wait_socket(ws.get_ref(), true, left.min(POLL));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn send(ws: &mut Socket, v: Value) -> Result<(), String> {
    let mut msg = Message::text(v.to_string());
    let deadline = Instant::now() + SEND_TIMEOUT;
    loop {
        match ws.write(msg) {
            Ok(()) => return flush_ws(ws, deadline.saturating_duration_since(Instant::now())),
            Err(tungstenite::Error::WriteBufferFull(unsent)) => {
                msg = unsent;
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err("websocket write timed out".into());
                }
                flush_ws(ws, left)?;
            }
            Err(tungstenite::Error::Io(ref e)) if is_pending_io(e) => {
                // tungstenite retains the frame in its write buffer on transient I/O errors.
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(e.to_string());
                }
                return flush_ws(ws, left);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn read(ws: &mut Socket) -> Result<Got, String> {
    match ws.read() {
        Ok(Message::Binary(b)) => Ok(Got::Audio(b)),
        Ok(Message::Text(t)) => Ok(Got::Said(serde_json::from_str(t.as_str()).unwrap_or(Value::Null))),
        Ok(Message::Close(_)) => Ok(Got::Gone),
        Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => Ok(Got::Gone),
        Err(tungstenite::Error::Io(e)) if !is_pending_io(&e) => Err(e.to_string()),
        Ok(Message::Ping(_)) => {
            let _ = ws.flush();             // answers a ping
            Ok(Got::Nothing)
        }
        Ok(_) | Err(tungstenite::Error::Io(_)) => Ok(Got::Nothing),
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

    fn cancel(&mut self) {
        if self.running {
            self.take.cancel(self.n);
            self.running = false;
        }
    }

    /// What has come since, for the client: more words, or the words heard out.
    fn news(&mut self, turn_id: Option<u64>) -> Result<Option<Value>, String> {
        while let Ok((n, got)) = self.came.try_recv() {
            if n != self.n || !self.running {
                continue;                        // cancelled meanwhile
            }
            self.running = false;
            match got {
                Ok(text) if self.lull => {
                    self.shown.clone_from(&text);
                    self.whole = Some(text.clone());
                    return Ok(Some(match turn_id {
                        Some(id) => json!({"type": "lull", "turn": id, "text": text}),
                        None => json!({"type": "lull", "text": text}),
                    }));
                }
                Ok(text) if !text.is_empty() && text != self.shown => {
                    self.shown.clone_from(&text);
                    return Ok(Some(match turn_id {
                        Some(id) => json!({"type": "partial", "turn": id, "text": text}),
                        None => json!({"type": "partial", "text": text}),
                    }));
                }
                Err(Failed::Error(e)) => return Err(e),
                _ => {}
            }
        }
        Ok(None)
    }

    /// Begin (or continue) the final decode in the background without blocking the caller.
    fn start_final(&mut self) {
        if !self.lull {
            self.lull(true);
        }
        // Drop our own sender so only spawned decode threads hold one; a panic closes the channel.
        self.done = None;
    }

    /// Non-blocking poll for the final decode result after `start_final`.
    fn poll_final(&mut self) -> Option<Result<String, String>> {
        if let Some(text) = self.whole.take() {
            self.running = false;
            return Some(Ok(text));
        }
        loop {
            match self.came.try_recv() {
                Ok((n, _)) if n != self.n => continue,
                Ok((_, Ok(text))) => {
                    self.running = false;
                    return Some(Ok(text));
                }
                Ok((_, Err(Failed::Error(e)))) => {
                    self.running = false;
                    return Some(Err(e));
                }
                Ok((_, Err(Failed::Cancelled))) => {
                    self.running = false;
                    return Some(Err("the final was cancelled".into()));
                }
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.running = false;
                    return Some(Err("the final's decode ended without its words".into()));
                }
            }
        }
    }
}

impl Drop for Utterance {
    /// Let go before its final: the decode still running for it ends, which would otherwise go on reading audio nobody
    /// waits for.
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One utterance: start, audio, finish.
fn utterance(ws: &mut Socket, ears: &Ears, start: &Value) -> Result<(), String> {
    let mut utt = Utterance::begin(ears, start)?;
    let mut bytes = 0;
    send(ws, json!({"type": "ready"}))?;
    loop {
        let mut progressed = false;
        if let Some(news) = utt.news(None)? {
            send(ws, news)?;
            progressed = true;
        }
        match read(ws)? {
            Got::Audio(b) => {
                bytes += b.len();
                if bytes > MAX_PCM { return Err("audio exceeds 120 seconds".into()); }
                utt.add(&b, true);
            }
            Got::Said(m) if m["type"] == "cancel" => {
                utt.cancel();
                return send(ws, json!({"type": "cancelled"}));
            }
            Got::Said(m) if m["type"] == "finish" => {
                if m["cancel"] == true {
                    utt.cancel();
                    return Ok(());
                }
                if bytes % 2 != 0 { return Err("incomplete PCM16 sample".into()); }
                utt.start_final();
                loop {
                    if let Some(res) = utt.poll_final() {
                        let text = res?;
                        return send(ws, json!({"type": "final", "text": text}));
                    }
                    match read(ws)? {
                        Got::Gone => {
                            utt.cancel();
                            return Ok(());
                        }
                        Got::Said(m) if m["type"] == "cancel" || (m["type"] == "finish" && m["cancel"] == true) => {
                            utt.cancel();
                            return Ok(());
                        }
                        Got::Nothing => wait_socket(ws.get_ref(), false, POLL_BUSY),
                        _ => {}
                    }
                }
            }
            Got::Gone => return Ok(()),
            Got::Said(_) => {}
            Got::Nothing => {
                if !progressed {
                    wait_socket(ws.get_ref(), false, if utt.running { POLL_BUSY } else { POLL });
                }
            }
        }
    }
}

fn round(x: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (x * k).round() / k
}

fn over(o: &Over, turn_id: u64) -> Value {
    let windows: Vec<Value> = o.windows.iter().map(|w| w.as_json()).collect();
    json!({"type": "over", "turn": turn_id, "at": round(o.at, 3), "now": round(o.now, 3),
           "speech_end": round(o.speech_end, 3), "endpointed": o.endpointed, "windows": windows})
}

/// A finished turn whose final decode runs asynchronously and is delivered strictly in spoken FIFO order.
struct PendingFinal {
    turn_id: u64,
    utt: Option<Utterance>,
    ready: Option<Result<String, String>>,
}

impl PendingFinal {
    fn cancel(&mut self) {
        if let Some(mut u) = self.utt.take() {
            u.cancel();
        }
    }
}

/// Poll all background final decodes and emit every ready head item in strict FIFO order.
fn drain_pending(ws: &mut Socket, pending: &mut VecDeque<PendingFinal>) -> Result<bool, String> {
    for entry in pending.iter_mut() {
        if entry.ready.is_none() {
            if let Some(u) = entry.utt.as_mut() {
                if let Some(res) = u.poll_final() {
                    entry.ready = Some(res);
                    entry.utt = None;
                }
            }
        }
    }
    let mut sent = false;
    while let Some(entry) = pending.front_mut() {
        let Some(result) = entry.ready.take() else { break };
        match result {
            Ok(text) => send(ws, json!({"type": "final", "turn": entry.turn_id, "text": text}))?,
            Err(e) => send(ws, json!({"type": "error", "turn": entry.turn_id, "message": e}))?,
        }
        pending.pop_front();
        sent = true;
    }
    Ok(sent)
}

fn cancel_all(active: &mut Option<(u64, Utterance)>, pending: &mut VecDeque<PendingFinal>) {
    if let Some((_, mut u)) = active.take() {
        u.cancel();
    }
    for mut entry in pending.drain(..) {
        entry.cancel();
    }
}

fn enqueue_final(
    ws: &mut Socket,
    active: &mut Option<(u64, Utterance)>,
    active_no_rec: &mut Option<u64>,
    pending: &mut VecDeque<PendingFinal>,
    o: &Over,
    no_recognizer: bool,
) -> Result<(), String> {
    let (turn_id, utt) = if let Some((id, u)) = active.take() {
        (id, Some(u))
    } else if no_recognizer {
        let Some(id) = active_no_rec.take() else { return Ok(()) };
        (id, None)
    } else {
        return Ok(());
    };
    send(ws, over(o, turn_id))?;
    drain_pending(ws, pending)?;
    if pending.len() >= MAX_PENDING_FINALS {
        if let Some(mut u) = utt {
            u.cancel();
        }
        send(ws, json!({
            "type": "error",
            "turn": turn_id,
            "message": "too many pending final recognitions",
        }))?;
        return Ok(());
    }
    match utt {
        Some(mut u) => {
            u.start_final();
            let ready = u.poll_final();
            let utt = if ready.is_some() { None } else { Some(u) };
            pending.push_back(PendingFinal { turn_id, utt, ready });
        }
        None => {
            pending.push_back(PendingFinal { turn_id, utt: None, ready: Some(Ok(String::new())) });
        }
    }
    drain_pending(ws, pending)?;
    Ok(())
}

/// Wait for already-confirmed turns to finish after a graceful "finish", while still cancelling immediately
/// if the client sends "cancel" or disconnects.
fn finish_pending(ws: &mut Socket, pending: &mut VecDeque<PendingFinal>) -> Result<(), String> {
    while !pending.is_empty() {
        let progressed = drain_pending(ws, pending)?;
        if pending.is_empty() {
            break;
        }
        match read(ws)? {
            Got::Gone => {
                for mut entry in pending.drain(..) {
                    entry.cancel();
                }
                return Ok(());
            }
            Got::Said(m) if m["type"] == "cancel" || (m["type"] == "finish" && m["cancel"] == true) => {
                for mut entry in pending.drain(..) {
                    entry.cancel();
                }
                return Ok(());
            }
            Got::Nothing if !progressed => wait_socket(ws.get_ref(), false, POLL_BUSY),
            _ => {}
        }
    }
    Ok(())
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
    let mut next_turn: u64 = 0;
    let mut active: Option<(u64, Utterance)> = None;   // the turn currently being spoken; none once it failed
    let mut active_no_rec: Option<u64> = None;         // turn id when running without a recognizer
    let mut pending: VecDeque<PendingFinal> = VecDeque::new();
    let mut echo = (start["channels"] == 2).then(Canceller::new);
    send(ws, json!({"type": "ready", "turns": true}))?;
    loop {
        let mut progressed = drain_pending(ws, &mut pending)?;
        if let Some((turn_id, u)) = active.as_mut() {
            match u.news(Some(*turn_id)) {
                Ok(Some(news)) => {
                    send(ws, news)?;
                    progressed = true;
                }
                Ok(None) => {}
                Err(e) => {
                    let failed_turn = *turn_id;
                    active = None;
                    send(ws, json!({"type": "error", "turn": failed_turn, "message": e}))?;
                    progressed = true;
                }
            }
        }
        match read(ws)? {
            Got::Audio(b) => {
                let parted = echo.as_mut().map(|e| e.apart(&b));
                let piece = parted.as_ref().map_or(Piece::plain(&b), |(voice, judged, signs)| Piece { judged, voice, signs });
                let step = turns.feed(piece)?;
                // Never launch a partial only to cancel it on this very frame.
                let partial = step.over.is_none() && step.lull != Some(true);
                if let Some(t) = step.began {
                    // Cancel any stale partial from an unfinished previous utterance before starting a new turn.
                    if let Some((_, mut stale)) = active.take() {
                        stale.cancel();
                    }
                    next_turn += 1;
                    let turn_id = next_turn;
                    send(ws, json!({"type": "began", "turn": turn_id, "at": round(t.at, 3), "now": round(t.now, 3)}))?;
                    if ears.recognizer.is_some() {
                        match first.take().map_or_else(|| Utterance::begin(ears, start), Ok) {
                            Ok(mut u) => {
                                u.add(&t.audio, partial);
                                active = Some((turn_id, u));
                            }
                            Err(e) => send(ws, json!({"type": "error", "turn": turn_id, "message": e}))?,
                        }
                    } else {
                        active_no_rec = Some(turn_id);
                    }
                } else if let Some((_, u)) = &mut active {
                    u.add(piece.voice, partial);
                }
                if let (Some((_, u)), Some(lull)) = (&mut active, step.lull) {
                    if u.take.on_lull() {
                        u.lull(lull);
                    }
                }
                if let Some(o) = step.over {
                    enqueue_final(ws, &mut active, &mut active_no_rec, &mut pending, &o, ears.recognizer.is_none())?;
                }
            }
            Got::Said(m) if m["type"] == "cancel" => {
                cancel_all(&mut active, &mut pending);
                active_no_rec = None;
                let _ = turns.end();
                send(ws, json!({"type": "cancelled"}))?;
            }
            Got::Said(m) if m["type"] == "finish" => {
                if m["cancel"] == true {
                    cancel_all(&mut active, &mut pending);
                    return Ok(());
                }
                if let Some(o) = turns.end() {
                    enqueue_final(ws, &mut active, &mut active_no_rec, &mut pending, &o, ears.recognizer.is_none())?;
                } else if let Some((_, mut u)) = active.take() {
                    u.cancel();
                }
                return finish_pending(ws, &mut pending);
            }
            Got::Gone => {
                cancel_all(&mut active, &mut pending);
                return Ok(());
            }
            Got::Said(_) => {}
            Got::Nothing => {
                if !progressed {
                    let busy = !pending.is_empty() || active.as_ref().is_some_and(|(_, u)| u.running);
                    wait_socket(ws.get_ref(), false, if busy { POLL_BUSY } else { POLL });
                }
            }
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
            Got::Nothing => {
                wait_socket(ws.get_ref(), false, POLL);
                continue;
            }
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
            Got::Nothing => wait_socket(ws.get_ref(), false, POLL),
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
    // Switch to non-blocking mode after the handshake to avoid Windows SO_RCVTIMEO overlapped
    // I/O races (ERROR_IO_PENDING / os error 997) while still polling promptly via select/poll.
    let _ = ws.get_ref().set_read_timeout(None);
    let _ = ws.get_ref().set_write_timeout(None);
    if ws.get_ref().set_nonblocking(true).is_err() {
        let _ = ws.get_ref().set_read_timeout(Some(POLL));
        let _ = ws.get_ref().set_write_timeout(timeout);
    }
    if let Err(e) = session(&mut ws, &ears) {
        let _ = send(&mut ws, json!({"type": "error", "message": e}));
    }
    let _ = ws.close(None);
    let _ = flush_ws(&mut ws, Duration::from_millis(100));
    let told = Instant::now();               // audio still coming is read: a socket closed on it would take back
    while told.elapsed() < LAST {
        match read(&mut ws) {
            Ok(Got::Gone) | Err(_) => break,
            Ok(Got::Nothing) => wait_socket(ws.get_ref(), false, POLL),
            Ok(_) => {}
        }
    }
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
        if self.accepting.is_none() {
            return;
        }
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
