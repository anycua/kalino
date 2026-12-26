use kalino_models::chatgpt::{verify_with, ChatGPTClient, Sockets, Tokens, LIMIT, UNSUPPORTED};
use kalino_models::reply::{Asked, Client, Error};
use serde_json::{json, Value};
use std::{net::TcpListener, sync::Arc, thread, time::Duration};
use tungstenite::Message;

#[test]
fn clock_skew_applies_only_to_iat() {
    // Two offline RS256 tokens issued at 1000, expiring at 1200, nbf 900 and 1001.
    let fixture: Value = serde_json::from_str(include_str!("oauth_fixture.json")).unwrap();
    let verify = |key: &str, now| verify_with(fixture[key].as_str().unwrap(), "test", "ok", &fixture, now);
    for now in [997.8, 970.0] { verify("valid", now).unwrap(); }
    assert!(verify("valid", 965.0).unwrap_err().to_string().contains("iat"));
    assert!(verify("valid", 1200.0).unwrap_err().to_string().contains("expired"));
    assert!(verify("future", 1000.0).unwrap_err().to_string().contains("nbf"));
}

struct Grant;
impl Tokens for Grant {
    fn token(&self) -> Result<String, Error> { Ok("mock".into()) }
    fn refresh(&self, _: &str) -> Result<String, Error> { panic!("unexpected refresh") }
}

fn mock(script: Vec<Vec<Value>>) -> (ChatGPTClient, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut received = vec![];
        for events in script {
            let msg = ws.read().unwrap();
            received.push(serde_json::from_str(msg.to_text().unwrap()).unwrap());
            for e in events { ws.send(Message::text(e.to_string())).unwrap(); }
        }
        received
    });
    let mut client = ChatGPTClient::new("test", Arc::new(Grant), Arc::new(Sockets::new(&url, 1)));
    client.timeout = 2.0;
    (client, server)
}

fn fast() -> Asked { Asked::from_iter([("service_tier".into(), json!("priority"))]) }
fn done() -> Vec<Value> { vec![json!({"type":"response.completed","response":{"status":"completed"}})] }

#[test]
fn tier_falls_back_once_and_is_remembered() {
    for error in [json!({"param":"service_tier"}), json!({"code":UNSUPPORTED,"message":"unsupported service_tier"})] {
        let (client, server) = mock(vec![vec![json!({"type":"error","status":400,"error":error})], done(), done()]);
        for _ in 0..2 { client.send(&fast(), None, None).unwrap(); }
        let requests = server.join().unwrap();
        assert_eq!(requests[0]["service_tier"], "priority");
        assert!(requests[1..].iter().all(|r| r.get("service_tier").is_none()));
    }
}

#[test]
fn ordinary_auxiliary_and_compaction_requests_stay_standard() {
    // Auxiliary requests deliberately open another socket to preserve the warm foreground one.
    for mode in ["ordinary", "aside", "compact"] {
        let (client, server) = mock(vec![done()]);
        let mut aside = fast();
        aside.insert("apart".into(), json!(true));
        match mode {
            "ordinary" => { client.send(&Asked::new(), None, None).unwrap(); }
            "aside" => { client.send(&aside, None, None).unwrap(); }
            _ => { client.compact(&fast()).unwrap(); }
        }
        assert!(server.join().unwrap()[0].get("service_tier").is_none());
    }
}

#[test]
fn unauthorized_tier_is_not_downgraded_or_refreshed() {
    let (client, server) = mock(vec![vec![json!({"type":"error","status":401,"error":{"param":"service_tier"}})]]);
    let err = client.send(&fast(), None, None).unwrap_err();
    assert!(matches!(err, Error::Api(kalino_models::api::Error::Api(e)) if e.status == 401));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn logout_interrupts_an_active_connection_and_retires_the_pool() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut client = ChatGPTClient::new("test", Arc::new(Grant), Arc::new(Sockets::new(&url, 1)));
    client.timeout = 5.0;
    let client = Arc::new(client);
    let worker = client.clone();
    let request = thread::spawn(move || worker.send(&fast(), None, None));
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut ws = tungstenite::accept(stream).unwrap();
    ws.read().unwrap();
    // Keep the peer open, and let the worker enter recv before logout.
    thread::sleep(Duration::from_millis(60));
    let began = std::time::Instant::now();
    client.disconnect();
    assert!(matches!(request.join().unwrap(), Err(Error::SignIn(_))));
    assert!(began.elapsed() < Duration::from_secs(1), "logout took {:?}", began.elapsed());
    assert!(ws.read().is_err());
    assert_eq!(client.sockets.counts(), (0, 0));
    assert!(matches!(client.send(&fast(), None, None), Err(Error::SignIn(_))));
}

#[test]
fn logout_interrupts_tls_and_websocket_handshakes() {
    use std::io::Read;
    for scheme in ["wss", "ws"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("{scheme}://{}/", listener.local_addr().unwrap());
        let mut client = ChatGPTClient::new("test", Arc::new(Grant), Arc::new(Sockets::new(&url, 1)));
        client.timeout = 5.0;
        let client = Arc::new(client);
        let worker = client.clone();
        let request = thread::spawn(move || worker.send(&fast(), None, None));
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        // Withhold ServerHello or the HTTP upgrade, keeping the peer connected.
        assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
        thread::sleep(Duration::from_millis(60));
        let began = std::time::Instant::now();
        client.disconnect();
        assert!(matches!(request.join().unwrap(), Err(Error::SignIn(_))));
        assert!(began.elapsed() < Duration::from_secs(1), "{scheme} logout took {:?}", began.elapsed());
        assert_eq!(client.sockets.counts(), (0, 0));
    }
}

#[test]
fn never_replay_output_or_downgrade_access_and_quota_errors() {
    for (status, code, piece) in [(403, "", ""), (429, "", ""), (400, LIMIT, ""), (400, "insufficient_quota", ""),
        (400, "", "response.output_text.delta"), (400, "", "response.function_call_arguments.delta")] {
        let mut events = vec![];
        if !piece.is_empty() { events.push(json!({"type":piece,"delta":"x"})); }
        events.push(json!({"type":"error","status":status,"error":{"param":"service_tier","code":code,"message":"refused"}}));
        let (client, server) = mock(vec![events, done()]);
        assert!(client.send(&fast(), None, None).is_err());
        client.send(&fast(), None, None).unwrap();
        assert_eq!(server.join().unwrap()[1]["service_tier"], "priority");
    }
}
