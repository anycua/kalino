use kalino_voice::asr::{
    select_hotword_candidates, Failed, HOT_MARGIN, HOT_MAX_POSITIONS, HOT_MAX_SCORES,
    HOT_MAX_TOKENS, HOT_MAX_WORDS_PER_POS,
};
use kalino_voice::endpoint::{Judge, WINDOW};
use kalino_voice::gateway::{self, Ears, Take, MAX_PENDING_FINALS};
use kalino_voice::listen::PAUSE;
use serde_json::{json, Value};
use std::io;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

type ClientWs = WebSocket<MaybeTlsStream<TcpStream>>;

fn speech_chunk() -> Vec<u8> {
    vec![0x7f; WINDOW * 2]
}

fn silence_chunks(n: usize) -> Vec<u8> {
    vec![0u8; WINDOW * 2 * n]
}

struct EnergyJudge;

impl Judge for EnergyJudge {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
        Ok(if window.iter().any(|&b| b != 0) { 1.0 } else { 0.0 })
    }

    fn done(&mut self, _audio: &[u8]) -> Result<f64, String> {
        Ok(1.0)
    }
}

/// A mock Take with controllable partial/final delays, barriers, and cancellation tracking.
struct MockTake {
    text: String,
    partial_text: Option<String>,
    final_delay: Duration,
    partial_wait_cancel: bool,
    release_gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    partial_started: Arc<(Mutex<bool>, Condvar)>,
    final_started: Arc<(Mutex<bool>, Condvar)>,
    cancelled_max: AtomicU64,
    cancelled_flag: Arc<(Mutex<bool>, Condvar)>,
    cancel_calls: AtomicUsize,
    due_once: AtomicBool,
    on_lull_enabled: bool,
}

impl MockTake {
    fn new(text: &str, final_delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            text: text.to_string(),
            partial_text: None,
            final_delay,
            partial_wait_cancel: false,
            release_gate: None,
            partial_started: Arc::new((Mutex::new(false), Condvar::new())),
            final_started: Arc::new((Mutex::new(false), Condvar::new())),
            cancelled_max: AtomicU64::new(0),
            cancelled_flag: Arc::new((Mutex::new(false), Condvar::new())),
            cancel_calls: AtomicUsize::new(0),
            due_once: AtomicBool::new(false),
            on_lull_enabled: true,
        })
    }

    fn is_cancelled(&self, n: u64) -> bool {
        self.cancelled_max.load(Ordering::SeqCst) >= n
    }

    fn wait_until_cancelled(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.cancelled_flag;
        let guard = lock.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, timeout, |cancelled| !*cancelled)
            .unwrap();
        *guard
    }

    fn wait_partial_started(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.partial_started;
        let guard = lock.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, timeout, |started| !*started)
            .unwrap();
        *guard
    }

    fn wait_final_started(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.final_started;
        let guard = lock.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, timeout, |started| !*started)
            .unwrap();
        *guard
    }
}

impl Take for MockTake {
    fn on_lull(&self) -> bool {
        self.on_lull_enabled
    }

    fn add(&self, _pcm: &[u8]) {}

    fn due(&self) -> bool {
        self.due_once.swap(false, Ordering::SeqCst)
    }

    fn cancel(&self, n: u64) {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        self.cancelled_max.fetch_max(n, Ordering::SeqCst);
        let (lock, cv) = &*self.cancelled_flag;
        *lock.lock().unwrap() = true;
        cv.notify_all();
        if let Some(gate) = &self.release_gate {
            gate.1.notify_all();
        }
    }

    fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        if !last {
            {
                let (lock, cv) = &*self.partial_started;
                *lock.lock().unwrap() = true;
                cv.notify_all();
            }
            if self.partial_wait_cancel {
                let deadline = Instant::now() + Duration::from_secs(3);
                while Instant::now() < deadline {
                    if self.is_cancelled(n) {
                        return Err(Failed::Cancelled);
                    }
                    let _ = self.wait_until_cancelled(Duration::from_millis(20));
                }
                return Err(Failed::Error("partial was never cancelled".into()));
            }
            return Ok(self.partial_text.clone().unwrap_or_default());
        }

        {
            let (lock, cv) = &*self.final_started;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        if let Some(gate) = &self.release_gate {
            let (lock, cv) = &**gate;
            let mut guard = lock.lock().unwrap();
            while !*guard {
                if self.is_cancelled(n) {
                    return Err(Failed::Cancelled);
                }
                let (g, _) = cv.wait_timeout(guard, Duration::from_millis(20)).unwrap();
                guard = g;
            }
        }

        let deadline = Instant::now() + self.final_delay;
        while Instant::now() < deadline {
            if self.is_cancelled(n) {
                return Err(Failed::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let _ = self.wait_until_cancelled(left.min(Duration::from_millis(20)));
        }
        if self.is_cancelled(n) {
            return Err(Failed::Cancelled);
        }
        Ok(self.text.clone())
    }
}

fn connect_turns(port: u16) -> ClientWs {
    let url = format!("ws://127.0.0.1:{port}/ws");
    let (mut ws, _) = tungstenite::connect(&url).expect("connect to gateway");
    if let MaybeTlsStream::Plain(s) = ws.get_ref() {
        let _ = s.set_read_timeout(Some(Duration::from_secs(4)));
    }
    ws.send(Message::text(json!({"type": "start", "turns": true}).to_string()))
        .expect("send start");
    let ready = read_json(&mut ws);
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["turns"], true);
    ws
}

fn read_json(ws: &mut ClientWs) -> Value {
    match ws.read().expect("read message from gateway") {
        Message::Text(t) => serde_json::from_str(t.as_str()).expect("valid json"),
        other => panic!("expected text JSON frame, got {other:?}"),
    }
}

fn try_read_json(ws: &mut ClientWs) -> Option<Value> {
    match ws.read() {
        Ok(Message::Text(t)) => Some(serde_json::from_str(t.as_str()).expect("valid json")),
        Ok(Message::Close(_))
        | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => None,
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
            ) =>
        {
            None
        }
        other => panic!("unexpected ws read result: {other:?}"),
    }
}

#[test]
fn slow_final_does_not_block_next_turn_and_preserves_fifo_order() {
    let t1 = MockTake::new("第一句慢速指令", Duration::from_millis(600));
    let t2 = MockTake::new("第二句快速指令", Duration::from_millis(20));
    let takes: Arc<Mutex<Vec<Arc<MockTake>>>> = Arc::new(Mutex::new(vec![t2.clone(), t1.clone()]));
    let takes_for_rec = takes.clone();
    let ears = Arc::new(Ears {
        recognizer: Some(Box::new(move |_, _| {
            let take = takes_for_rec
                .lock()
                .unwrap()
                .pop()
                .expect("enough mock takes");
            Ok(take)
        })),
        judges: Box::new(|| Box::new(EnergyJudge)),
    });
    let served = gateway::start(0, ears).expect("start gateway");
    let mut ws = connect_turns(served.port);

    // Turn 1: speech then PAUSE silence windows in one piece so `over` starts the 600ms final.
    ws.send(Message::binary(speech_chunk())).unwrap();
    let m = read_json(&mut ws);
    assert_eq!(m["type"], "began");
    assert_eq!(m["turn"], 1);

    ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
    let over1 = read_json(&mut ws);
    assert_eq!(over1["type"], "over");
    assert_eq!(over1["turn"], 1);
    assert!(t1.wait_final_started(Duration::from_millis(300)));

    // Immediately speak Turn 2 while Turn 1's 600ms final is still running.
    let turn2_sent = Instant::now();
    ws.send(Message::binary(speech_chunk())).unwrap();
    let began2 = read_json(&mut ws);
    let elapsed_to_began2 = turn2_sent.elapsed();
    assert_eq!(
        began2["type"], "began",
        "gateway must emit turn 2 began while turn 1 final is still running, got {began2}"
    );
    assert_eq!(began2["turn"], 2);
    assert!(
        elapsed_to_began2 < Duration::from_millis(250),
        "main loop was blocked by turn 1 final: took {elapsed_to_began2:?}"
    );

    // End Turn 2 quickly (its 20ms final finishes well before Turn 1's 600ms final).
    ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
    let over2 = read_json(&mut ws);
    assert_eq!(over2["type"], "over");
    assert_eq!(over2["turn"], 2);

    ws.send(Message::text(json!({"type": "finish"}).to_string()))
        .unwrap();

    // Collect remaining finals and verify strict FIFO ordering with no overwrite.
    let mut finals = Vec::new();
    while let Some(msg) = try_read_json(&mut ws) {
        if msg["type"] == "final" {
            finals.push((msg["turn"].as_u64(), msg["text"].as_str().unwrap().to_string()));
        } else if msg["type"] == "error" {
            panic!("unexpected error: {msg}");
        }
    }
    assert_eq!(
        finals,
        vec![
            (Some(1), "第一句慢速指令".to_string()),
            (Some(2), "第二句快速指令".to_string()),
        ]
    );

    served.stop();
}

#[test]
fn stale_partial_is_cancelled_when_lull_or_final_begins() {
    let take = Arc::new(MockTake {
        text: "完整指令".to_string(),
        partial_text: Some("部分".to_string()),
        final_delay: Duration::from_millis(20),
        partial_wait_cancel: true,
        release_gate: None,
        partial_started: Arc::new((Mutex::new(false), Condvar::new())),
        final_started: Arc::new((Mutex::new(false), Condvar::new())),
        cancelled_max: AtomicU64::new(0),
        cancelled_flag: Arc::new((Mutex::new(false), Condvar::new())),
        cancel_calls: AtomicUsize::new(0),
        due_once: AtomicBool::new(true),
        on_lull_enabled: true,
    });
    let take_for_rec = take.clone();
    let ears = Arc::new(Ears {
        recognizer: Some(Box::new(move |_, _| Ok(take_for_rec.clone()))),
        judges: Box::new(|| Box::new(EnergyJudge)),
    });
    let served = gateway::start(0, ears).expect("start gateway");
    let mut ws = connect_turns(served.port);

    // Speech triggers began + partial decode (n = 1) which blocks until cancelled.
    ws.send(Message::binary(speech_chunk())).unwrap();
    assert_eq!(read_json(&mut ws)["type"], "began");
    assert!(
        take.wait_partial_started(Duration::from_millis(300)),
        "partial decode should have started"
    );

    // Sending PAUSE silence triggers over -> start_final -> must cancel n=1 immediately and run n=2.
    ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
    assert!(
        take.wait_until_cancelled(Duration::from_millis(200)),
        "stale partial must be cancelled immediately when entering final"
    );
    assert!(take.cancelled_max.load(Ordering::SeqCst) >= 1);

    let over = read_json(&mut ws);
    assert_eq!(over["type"], "over");
    let fin = read_json(&mut ws);
    assert_eq!(fin["type"], "final");
    assert_eq!(fin["text"], "完整指令");

    ws.send(Message::text(json!({"type": "finish"}).to_string()))
        .unwrap();
    served.stop();
}

#[test]
fn cancel_and_disconnect_abort_slow_final_immediately() {
    // Case A: {"type": "finish", "cancel": true} during a 3-second final decode.
    {
        let slow = MockTake::new("永不应等待的慢句", Duration::from_secs(3));
        let slow_rec = slow.clone();
        let ears = Arc::new(Ears {
            recognizer: Some(Box::new(move |_, _| Ok(slow_rec.clone()))),
            judges: Box::new(|| Box::new(EnergyJudge)),
        });
        let served = gateway::start(0, ears).expect("start gateway");
        let mut ws = connect_turns(served.port);

        ws.send(Message::binary(speech_chunk())).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "began");
        ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "over");
        assert!(slow.wait_final_started(Duration::from_millis(300)));

        let t0 = Instant::now();
        ws.send(Message::text(
            json!({"type": "finish", "cancel": true}).to_string(),
        ))
        .unwrap();
        assert!(
            slow.wait_until_cancelled(Duration::from_millis(150)),
            "slow final was not cancelled promptly on finish(cancel=true)"
        );
        assert!(
            t0.elapsed() < Duration::from_millis(150),
            "cancel took too long: {:?}",
            t0.elapsed()
        );
        let _ = try_read_json(&mut ws);
        served.stop();
    }

    // Case B: {"type": "cancel"} aborts slow final and keeps session alive for a new turn.
    {
        let slow = MockTake::new("被取消的长句", Duration::from_secs(3));
        let next = MockTake::new("取消后的新指令", Duration::from_millis(15));
        let takes: Arc<Mutex<Vec<Arc<MockTake>>>> =
            Arc::new(Mutex::new(vec![next.clone(), slow.clone()]));
        let takes_rec = takes.clone();
        let ears = Arc::new(Ears {
            recognizer: Some(Box::new(move |_, _| {
                Ok(takes_rec.lock().unwrap().pop().expect("take"))
            })),
            judges: Box::new(|| Box::new(EnergyJudge)),
        });
        let served = gateway::start(0, ears).expect("start gateway");
        let mut ws = connect_turns(served.port);

        ws.send(Message::binary(speech_chunk())).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "began");
        ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "over");
        assert!(slow.wait_final_started(Duration::from_millis(300)));

        let t0 = Instant::now();
        ws.send(Message::text(json!({"type": "cancel"}).to_string()))
            .unwrap();
        let ack = read_json(&mut ws);
        assert_eq!(ack["type"], "cancelled");
        assert!(
            slow.wait_until_cancelled(Duration::from_millis(150)),
            "slow final was not cancelled promptly on cancel"
        );
        assert!(t0.elapsed() < Duration::from_millis(150));

        // Session stays responsive for a fresh utterance right after cancel.
        ws.send(Message::binary(speech_chunk())).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "began");
        ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "over");
        let fin = read_json(&mut ws);
        assert_eq!(fin["type"], "final");
        assert_eq!(fin["text"], "取消后的新指令");

        ws.send(Message::text(json!({"type": "finish"}).to_string()))
            .unwrap();
        served.stop();
    }

    // Case C: Abrupt client disconnect immediately cancels in-flight slow final.
    {
        let slow = MockTake::new("断连后的慢句", Duration::from_secs(3));
        let slow_rec = slow.clone();
        let ears = Arc::new(Ears {
            recognizer: Some(Box::new(move |_, _| Ok(slow_rec.clone()))),
            judges: Box::new(|| Box::new(EnergyJudge)),
        });
        let served = gateway::start(0, ears).expect("start gateway");
        let mut ws = connect_turns(served.port);

        ws.send(Message::binary(speech_chunk())).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "began");
        ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
        assert_eq!(read_json(&mut ws)["type"], "over");
        assert!(slow.wait_final_started(Duration::from_millis(300)));

        let t0 = Instant::now();
        drop(ws);
        assert!(
            slow.wait_until_cancelled(Duration::from_millis(150)),
            "slow final was not cancelled promptly on client disconnect"
        );
        assert!(t0.elapsed() < Duration::from_millis(150));
        served.stop();
    }
}

#[test]
fn bounded_pending_queue_protects_confirmed_finals_and_reports_overflow() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let mut all_takes = Vec::new();
    for i in 1..=(MAX_PENDING_FINALS + 1) {
        all_takes.push(Arc::new(MockTake {
            text: format!("指令{i}"),
            partial_text: None,
            final_delay: Duration::from_millis(5),
            partial_wait_cancel: false,
            release_gate: Some(gate.clone()),
            partial_started: Arc::new((Mutex::new(false), Condvar::new())),
            final_started: Arc::new((Mutex::new(false), Condvar::new())),
            cancelled_max: AtomicU64::new(0),
            cancelled_flag: Arc::new((Mutex::new(false), Condvar::new())),
            cancel_calls: AtomicUsize::new(0),
            due_once: AtomicBool::new(false),
            on_lull_enabled: true,
        }));
    }
    let overflow_take = all_takes.last().unwrap().clone();
    let pool = Arc::new(Mutex::new(all_takes.into_iter().rev().collect::<Vec<_>>()));
    let pool_rec = pool.clone();
    let ears = Arc::new(Ears {
        recognizer: Some(Box::new(move |_, _| {
            Ok(pool_rec.lock().unwrap().pop().expect("mock take"))
        })),
        judges: Box::new(|| Box::new(EnergyJudge)),
    });
    let served = gateway::start(0, ears).expect("start gateway");
    let mut ws = connect_turns(served.port);

    // Fill the bounded pending queue completely.
    for i in 1..=MAX_PENDING_FINALS {
        ws.send(Message::binary(speech_chunk())).unwrap();
        let b = read_json(&mut ws);
        assert_eq!(b["type"], "began");
        assert_eq!(b["turn"], i as u64);
        ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
        let o = read_json(&mut ws);
        assert_eq!(o["type"], "over");
        assert_eq!(o["turn"], i as u64);
    }

    // One more turn beyond MAX_PENDING_FINALS must emit an explicit error and NOT overwrite queued turns.
    ws.send(Message::binary(speech_chunk())).unwrap();
    assert_eq!(read_json(&mut ws)["type"], "began");
    ws.send(Message::binary(silence_chunks(PAUSE))).unwrap();
    let over_extra = read_json(&mut ws);
    assert_eq!(over_extra["type"], "over");
    let err_extra = read_json(&mut ws);
    assert_eq!(err_extra["type"], "error");
    assert_eq!(err_extra["turn"], (MAX_PENDING_FINALS + 1) as u64);
    assert!(err_extra["message"]
        .as_str()
        .unwrap_or("")
        .contains("too many pending"));
    assert_eq!(overflow_take.cancel_calls.load(Ordering::SeqCst), 0);

    // Release the gate and finish: all MAX_PENDING_FINALS confirmed commands arrive in strict FIFO order.
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    ws.send(Message::text(json!({"type": "finish"}).to_string()))
        .unwrap();

    let mut finals = Vec::new();
    while let Some(msg) = try_read_json(&mut ws) {
        if msg["type"] == "final" {
            finals.push(msg["text"].as_str().unwrap().to_string());
        }
    }
    let expected: Vec<String> = (1..=MAX_PENDING_FINALS).map(|i| format!("指令{i}")).collect();
    assert_eq!(finals, expected);
    served.stop();
}

#[test]
fn hotword_rescoring_budget_caps_positions_words_and_long_monologues() {
    let vocab = 32usize;
    // Build 6 hotwords with distinct first tokens 1..=6.
    let hot: Vec<(String, Vec<u32>)> = (1u32..=6)
        .map(|tok| (format!("Hot{tok}"), vec![tok]))
        .collect();

    // 1. Overly long monologue (> HOT_MAX_TOKENS) skips full-tail hotword rescoring altogether.
    let long_out = vec![0u32; HOT_MAX_TOKENS + 1];
    let mut long_row = vec![0.0f32; vocab];
    long_row[0] = 10.0;
    for tok in 1..=6 {
        long_row[tok] = 9.0; // within HOT_MARGIN
    }
    let long_rows = vec![long_row.clone(); long_out.len()];
    assert!(
        select_hotword_candidates(&long_out, &long_rows, &hot).is_empty(),
        "monologue longer than HOT_MAX_TOKENS must skip expensive full-tail rescoring"
    );

    // 2. Normal command with many eligible positions and many hotwords is capped to
    //    HOT_MAX_POSITIONS and HOT_MAX_WORDS_PER_POS, prioritizing smallest logit gaps
    //    and returned in descending position order.
    let n_tokens = 20usize;
    let out = vec![0u32; n_tokens];
    let mut rows = Vec::with_capacity(n_tokens);
    for pos in 0..n_tokens {
        let mut row = vec![-20.0f32; vocab];
        row[0] = 10.0;
        // Make smaller `pos` have larger gap, and larger `pos` have smaller gap so top positions are predictable.
        let base_gap = 0.2 + (n_tokens - 1 - pos) as f32 * 0.2;
        for tok in 1..=6usize {
            let gap = base_gap + (tok as f32 - 1.0) * 0.05;
            if gap <= HOT_MARGIN {
                row[tok] = 10.0 - gap;
            }
        }
        rows.push(row);
    }

    let selected = select_hotword_candidates(&out, &rows, &hot);
    assert_eq!(selected.len(), HOT_MAX_POSITIONS);
    // Positions must be strictly descending (right-to-left rewrite safety).
    for pair in selected.windows(2) {
        assert!(pair[0].0 > pair[1].0);
    }
    // Each position must be capped at HOT_MAX_WORDS_PER_POS and keep the closest hotword indices (0, 1, 2).
    for (pos, indices) in &selected {
        assert!(
            *pos >= n_tokens - HOT_MAX_POSITIONS,
            "expected highest-confidence positions, got {pos}"
        );
        assert_eq!(indices.len(), HOT_MAX_WORDS_PER_POS);
        assert_eq!(indices, &vec![0, 1, 2]);
    }
    assert!(HOT_MAX_SCORES >= HOT_MAX_POSITIONS * 2);
}

#[test]
fn pending_io_classifies_windows_997_without_swallowing_fatal_errors() {
    assert!(gateway::is_pending_io(&io::Error::from(io::ErrorKind::WouldBlock)));
    assert!(gateway::is_pending_io(&io::Error::from(io::ErrorKind::TimedOut)));
    assert!(gateway::is_pending_io(&io::Error::from(io::ErrorKind::Interrupted)));

    #[cfg(windows)]
    {
        let err_997 = io::Error::from_raw_os_error(997);
        assert!(
            gateway::is_pending_io(&err_997),
            "Windows ERROR_IO_PENDING (997) must be treated as transient pending I/O"
        );
    }

    for fatal in [
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::ConnectionAborted,
        io::ErrorKind::BrokenPipe,
        io::ErrorKind::UnexpectedEof,
    ] {
        assert!(
            !gateway::is_pending_io(&io::Error::from(fatal)),
            "fatal I/O error {fatal:?} must never be swallowed"
        );
    }
}
