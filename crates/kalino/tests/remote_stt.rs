use kalino::{cli, providers, stt::{Config, OpenAiSttTake}};
use kalino_voice::{asr::Failed, endpoint::{Judge, WINDOW}, gateway::{self, Ears, Take}, onnx::ExecutionBackend};
use serde_json::{json, Value};
use std::{fs, io::{BufRead, BufReader, Read, Write}, net::{TcpListener, TcpStream}, path::Path,
          sync::{Arc, mpsc}, thread, time::{Duration, Instant}};
use tungstenite::Message;

const WAIT: Duration = Duration::from_secs(4);

fn mock(reply: bool) -> (Config, mpsc::Receiver<(String, Vec<u8>)>, thread::JoinHandle<()>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).unwrap() > 0);
        }
        let len = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().parse().unwrap();
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        tx.send((head, body)).unwrap();
        if reply {
            let json = r#"{"text":"done"}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len()).unwrap();
        } else {
            match socket.read(&mut [0]) {
                Ok(0) => (),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => (),
                other => panic!("socket was not cancelled: {other:?}"),
            }
        }
    });
    (Config { url, model: "local".into(), ..Config::default() }, rx, worker)
}

struct Loud;
impl Judge for Loud {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> { Ok(if window[0] == 0 { 0.0 } else { 1.0 }) }
    fn done(&mut self, _: &[u8]) -> Result<f64, String> { Ok(1.0) }
}

#[test]
fn gateway_rejects_excess_context_and_incomplete_audio_before_upload() {
    let ears = Arc::new(Ears {
        judges: Box::new(|| Box::new(Loud)),
        recognizer: Some(Box::new(|prompt, lang| {
            assert!(prompt.is_empty());
            let cfg = Config { url: "http://127.0.0.1:1".into(), ..Config::default() };
            Ok(Arc::new(OpenAiSttTake::new(&cfg, prompt, lang)?))
        })),
    });
    let gateway = gateway::start(0, ears).unwrap();
    for (context, expected) in [("西".repeat(1400), "too long"), (String::new(), "incomplete PCM16")] {
        let tcp = TcpStream::connect(("127.0.0.1", gateway.port)).unwrap();
        tcp.set_read_timeout(Some(WAIT)).unwrap();
        let (mut ws, _) = tungstenite::client(format!("ws://127.0.0.1:{}/ws", gateway.port), tcp).unwrap();
        ws.send(Message::text(json!({"type":"start","context":context}).to_string())).unwrap();
        if context.is_empty() {
            assert!(ws.read().unwrap().to_text().unwrap().contains("ready"));
            ws.send(Message::binary(vec![0])).unwrap();
            ws.send(Message::text(r#"{"type":"finish"}"#)).unwrap();
        }
        let error: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(error["type"], "error");
        assert!(error["message"].as_str().unwrap().contains(expected));
    }
}

#[test]
fn gateway_only_posts_after_over() {
    let (cfg, rx, server) = mock(true);
    let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = opened.clone();
    let ears = Arc::new(Ears {
        judges: Box::new(|| Box::new(Loud)),
        recognizer: Some(Box::new(move |prompt, language| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Arc::new(OpenAiSttTake::new(&cfg, prompt, language)?))
        })),
    });
    let gateway = gateway::start(0, ears).unwrap();
    let tcp = TcpStream::connect(("127.0.0.1", gateway.port)).unwrap();
    tcp.set_read_timeout(Some(WAIT)).unwrap();
    let (mut ws, _) = tungstenite::client(format!("ws://127.0.0.1:{}/ws", gateway.port), tcp).unwrap();
    ws.send(Message::text(json!({"type":"start","turns":true,"hotwords":["SkyVox","西电"]}).to_string())).unwrap();
    let read = |ws: &mut tungstenite::WebSocket<TcpStream>| -> Value {
        serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap()
    };
    assert_eq!(read(&mut ws)["type"], "ready");
    let audio = |n| Message::binary(vec![n; WINDOW*2]);
    for n in [1, 1, 1, 0, 0, 0] { ws.send(audio(n)).unwrap(); }
    assert_eq!(read(&mut ws)["type"], "began");
    assert!(matches!(rx.recv_timeout(Duration::from_millis(250)), Err(mpsc::RecvTimeoutError::Timeout)));
    for n in [2, 0, 0, 0, 0, 0, 0] { ws.send(audio(n)).unwrap(); }
    assert_eq!(read(&mut ws)["type"], "over");
    let (head, body) = rx.recv_timeout(WAIT).unwrap();
    assert!(head.starts_with("POST /v1/audio/transcriptions HTTP/1.1"));
    assert!(!head.to_lowercase().contains("authorization:"));
    let boundary = head.lines().find_map(|l| l.strip_prefix("Content-Type: multipart/form-data; boundary=")).unwrap();
    assert!(body.ends_with(format!("\r\n--{boundary}--\r\n").as_bytes()));
    let wav = body.windows(4).position(|s| s == b"RIFF").unwrap();
    let fields = std::str::from_utf8(&body[..wav]).unwrap();
    for s in ["name=\"model\"\r\n\r\nlocal", "name=\"language\"\r\n\r\nzh", "name=\"prompt\"", "SkyVox, 西电",
              "name=\"file\"; filename=\"speech.wav\"", "Content-Type: audio/wav"] {
        assert!(fields.contains(s), "{fields}");
    }
    let bytes = &body[wav..];
    let len = (13 * WINDOW * 2) as u32;
    assert_eq!(&bytes[4..8], &(36 + len).to_le_bytes());
    assert_eq!(&bytes[8..40], b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data");
    assert_eq!(&bytes[40..44], &len.to_le_bytes());
    assert_eq!(bytes[44 + 6 * WINDOW * 2], 2);
    let final_msg = read(&mut ws);
    assert_eq!(final_msg["type"], "final");
    assert_eq!(final_msg["text"], "done");
    assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 1);
    ws.close(None).unwrap();
    server.join().unwrap();
}

#[test]
fn transcription_model_fields_and_large_upload() {
    let (mut cfg, rx, server) = mock(true);
    cfg.model = "gpt-transcribe".into();
    let take = OpenAiSttTake::new(&cfg, "西电", "Chinese").unwrap();
    take.add(&vec![0; 120 * 32000]);
    assert_eq!(take.decode(1, true).unwrap(), "done");
    let (_, body) = rx.recv_timeout(WAIT).unwrap();
    let fields = String::from_utf8_lossy(&body[..512]);
    assert!(fields.contains("name=\"languages[]\"\r\n\r\nzh"));
    assert!(!fields.contains("name=\"language\""));
    assert!(fields.contains("西电"));
    assert!(body.len() > 120 * 32000);
    server.join().unwrap();
}

#[test]
fn rejects_oversize_and_redirect_without_replaying_audio() {
    for redirect in [true, false] {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let cfg = Config { url: format!("http://{}", server.local_addr().unwrap()), ..Default::default() };
        let take = OpenAiSttTake::new(&cfg, "", "").unwrap().with_timeout(WAIT);
        take.add(&[0, 0]);
        let worker = thread::spawn(move || take.decode(1, true));
        let (mut conn, _) = server.accept().unwrap();
        conn.set_read_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&mut conn);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") { assert!(reader.read_line(&mut head).unwrap() > 0); }
        let n = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().parse().unwrap();
        reader.read_exact(&mut vec![0; n]).unwrap();
        if redirect {
            write!(conn, "HTTP/1.1 307 Redirect\r\nLocation: /other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        } else {
            write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\nConnection: close\r\n\r\n").unwrap();
            conn.write_all(&vec![b' '; 1048577]).unwrap();
        }
        let msg = if redirect { "307" } else { "1 MiB" };
        assert!(matches!(worker.join().unwrap(), Err(Failed::Error(e)) if e.contains(msg)));
        server.set_nonblocking(true).unwrap();
        assert_eq!(server.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}

#[test]
fn timeout_and_cancellation_close_socket() {
    for cancel in [true, false] {
        let (cfg, rx, server) = mock(false);
        let limit = if cancel { WAIT } else { Duration::from_millis(400) };
        let take = Arc::new(OpenAiSttTake::new(&cfg, "", "").unwrap().with_timeout(limit));
        take.add(&[0, 0]);
        assert!(!take.on_lull() && !take.due());
        assert_eq!(take.decode(1, false).unwrap(), "");
        let t = take.clone();
        let worker = thread::spawn(move || t.decode(2, true));
        rx.recv_timeout(WAIT).unwrap();
        let start = Instant::now();
        if cancel { take.cancel(2); }
        let result = worker.join().unwrap();
        if cancel { assert!(matches!(result, Err(Failed::Cancelled))); }
        else { assert!(matches!(result, Err(Failed::Error(s)) if s.contains("timeout"))); }
        assert!(start.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
    }
}

#[test]
fn bearer_and_single_submission() {
    let (mut cfg, rx, server) = mock(true);
    cfg.key_env = "KALINO_STT_TEST_FAKE_TOKEN".into();
    std::env::set_var(&cfg.key_env, "mock-token");
    let take = OpenAiSttTake::new(&cfg, "", "").unwrap();
    take.add(&[1, 0]);
    assert_eq!(take.decode(1, true).unwrap(), "done");
    assert!(matches!(take.decode(2, true), Err(Failed::Cancelled)));
    let (head, body) = rx.recv_timeout(WAIT).unwrap();
    assert!(head.contains("Authorization: Bearer mock-token\r\n"));
    assert!(!String::from_utf8_lossy(&body).contains("name=\"language\""));
    server.join().unwrap();
}

#[test]
fn cancelled_before_decode_and_buffer_limit() {
    let cfg = Config { url: "http://127.0.0.1:1/v1".into(), ..Default::default() };
    let take = OpenAiSttTake::new(&cfg, "", "").unwrap();
    take.cancel(1);
    assert!(matches!(take.decode(1, true), Err(Failed::Cancelled)));
    take.add(&vec![0; 120 * 32000 + 2]);
    assert!(matches!(take.decode(2, true), Err(Failed::Error(e)) if e.contains("120")));
}

#[test]
fn switches_and_saved_stt() {
    let store = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../target/stt-{}.json", std::process::id()));
    fs::write(&store, r#"{"stt":{"url":"http://localhost:9000/v1","model":"saved","key_env":"SAVED","language":"auto"}}"#).unwrap();
    let saved = providers::stt(&store, &Config::default()).unwrap();
    assert_eq!(saved.endpoint().unwrap(), "http://localhost:9000/v1/audio/transcriptions");
    assert_eq!(saved.model, "saved");
    assert_eq!(saved.key_env, "SAVED");
    let (catalog, warnings) = providers::defined(&store).unwrap();
    assert!(catalog.is_empty() && warnings.is_empty());
    for cmd in ["start", "live"] {
        let args = [cmd, "--voice-device", "directml", "--voice-decoder-device", "cuda", "--voice-model-dir", "dir",
                    "--stt-url", "http://localhost:1234/v1/audio/transcriptions", "--stt-model", "mock", "--stt-key-env", "TEST"];
        let cli::Read::Run(_, ns) = cli::read_for(&args.map(String::from), Path::new(".")) else { panic!("parse failed") };
        let o = if cmd == "start" { cli::asked(&ns).session } else { cli::options(&ns) };
        assert_eq!(o.local_asr.encoder_backend, ExecutionBackend::DirectMl { device: 0 });
        assert_eq!(o.local_asr.decoder_backend, ExecutionBackend::Cuda { device: 0 });
        assert_eq!(o.local_asr.model_dir.as_deref(), Some(Path::new("dir")));
        assert_eq!(o.stt.model, "mock");
        assert_eq!(o.stt.key_env, "TEST");
        assert_eq!(o.stt.endpoint().unwrap(), o.stt.url);
        assert_eq!(providers::stt(&store, &o.stt).unwrap(), o.stt);
    }
}
