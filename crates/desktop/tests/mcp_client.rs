use kalino_desktop::mcp::Client;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

fn client(config: Value) -> Client {
    Client::parse(json!({"mcpServers":{"test":config}}).to_string().as_bytes()).unwrap()
}

fn list(c: &Client, query: &str) -> Result<String, String> {
    c.execute("mcp_list", &json!({"server":"test","query":query}))
}

fn call(c: &Client, name: &str) -> Result<String, String> {
    c.execute(
        "mcp_call",
        &json!({"server":"test","tool":name,"arguments":{"key":42}}),
    )
}

#[test]
fn config_and_lazy_discovery() {
    let absent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/no-such-server/mcp.json");
    assert!(Client::load(&absent).names().is_empty());
    assert!(Client::parse(b"   ").unwrap().names().is_empty());
    assert!(Client::parse(b"{").is_err());
    assert!(Client::parse(br#"{"mcpServers":{"x":{"disabled":"false","command":"no"}}}"#).is_err());
    let c = Client::parse(
        br#"{"mcpServers":{
        "off":{"disabled":true},
        "test":{"serverUrl":"http://127.0.0.1:1/mcp","readonly_tools":["read"]},
        "unused":{"command":"must-never-launch"}
    }}"#,
    )
    .unwrap();
    assert_eq!(c.names(), ["test", "unused"]);
    assert!(c.readonly("test", "read"));
    assert!(!c.readonly("test", "Read") && !c.readonly("unused", "read"));
    assert_eq!(
        c.execute("mcp_list", &json!({"server":"","query":""}))
            .unwrap(),
        r#"["test","unused"]"#
    );
    assert!(c
        .execute(
            "mcp_call",
            &json!({"server":"off","tool":"read","arguments":{}})
        )
        .is_err());
    assert!(c
        .execute(
            "mcp_call",
            &json!({"server":"test","tool":"read","arguments":null})
        )
        .is_err());
}

fn message(r: &mut impl BufRead) -> Value {
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    if let Some(n) = line.strip_prefix("Content-Length: ") {
        let mut data = vec![0; n.trim().parse().unwrap()];
        line.clear();
        r.read_line(&mut line).unwrap();
        assert_eq!(line, "\r\n");
        r.read_exact(&mut data).unwrap();
        serde_json::from_slice(&data).unwrap()
    } else {
        serde_json::from_str(&line).unwrap()
    }
}

// Run the integration test executable itself as the server. An open listener
// held only by this process makes teardown observable without platform APIs.
#[test]
fn mock_stdio() {
    let Ok(mode) = std::env::var("KALINO_TEST_MCP_PIPE") else {
        return;
    };
    println!();
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut r = io::stdin().lock();
    let mut ready = false;
    loop {
        let v = message(&mut r);
        assert_eq!(v["jsonrpc"], "2.0");
        let result = match v["method"].as_str().unwrap() {
            "initialize" => {
                assert!(!ready);
                assert_eq!(v["params"]["protocolVersion"], "2024-11-05");
                json!({"protocolVersion":"2024-11-05","capabilities":{"tools":{}}})
            }
            "notifications/initialized" => {
                assert!(!ready && v.get("id").is_none());
                ready = true;
                if mode == "blocked" {
                    thread::sleep(Duration::from_secs(40));
                }
                continue;
            }
            "tools/list" if ready => {
                let mut rows = vec![json!({"name":"inspect","description":"Window status",
                    "inputSchema":{"properties":{"key":{"type":"integer"}},"required":["key"]}})];
                rows.extend((0..32).map(|n| json!({"name":format!("other{n}")})));
                json!({"tools":rows})
            }
            "tools/call" if ready => {
                assert_eq!(v["params"]["arguments"]["key"], 42);
                match v["params"]["name"].as_str().unwrap() {
                    "hang" => {
                        thread::sleep(Duration::from_secs(40));
                        unreachable!()
                    }
                    "exit" => std::process::exit(1),
                    "port" => {
                        json!({"structuredContent":{"addr":held.local_addr().unwrap().to_string()}})
                    }
                    "failed" => {
                        json!({"isError":true,"content":[{"type":"text","text":"refused"}]})
                    }
                    _ => json!({"content":[
                        {"type":"image","data":"private-image","mimeType":"image/png"},
                        {"type":"audio","data":"private-audio","mimeType":"audio/wav"},
                        {"type":"text","text":"{\"api_key\":\"private-key\"}"},
                        {"is_password":true,"value":"private-password"},
                        {"type":"text","text":"界".repeat(5000)}
                    ]}),
                }
            }
            _ => panic!("unexpected method"),
        };
        println!(
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/progress"})
        );
        println!(
            "{}",
            json!({"jsonrpc":"2.0","id":987,"result":"irrelevant"})
        );
        let response = json!({"jsonrpc":"2.0","id":v["id"],"result":result}).to_string();
        if mode == "framed" {
            print!(
                "Content-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
                response.len(),
                response
            );
        } else {
            println!("{response}")
        }
        io::stdout().flush().unwrap();
    }
}

fn pipe(mode: &str) -> Client {
    client(
        json!({"command":std::env::current_exe().unwrap(),"args":["--exact","mock_stdio","--nocapture"],
        "env":{"KALINO_TEST_MCP_PIPE":mode},"timeout_secs":2}),
    )
}

fn address(c: &Client) -> String {
    let parsed: Value = serde_json::from_str(&call(c, "port").unwrap()).unwrap();
    parsed["addr"].as_str().unwrap().into()
}

#[test]
fn stdio_handshake_reuse_and_compaction() {
    for mode in ["lines", "framed"] {
        let c = pipe(mode);
        let filtered: Value = serde_json::from_str(&list(&c, "WINDOW").unwrap()).unwrap();
        assert_eq!(
            filtered,
            json!([{"name":"inspect","description":"Window status","params":["key"],"required":["key"]}])
        );
        assert_eq!(
            serde_json::from_str::<Vec<Value>>(&list(&c, "").unwrap())
                .unwrap()
                .len(),
            24
        );
        let addr = address(&c);
        assert_eq!(address(&c), addr);
        assert!(TcpListener::bind(&addr).is_err());
        let out = call(&c, "test").unwrap();
        assert!(
            out.contains("[binary content omitted: image/png]")
                && out.contains("[binary content omitted: audio/wav]")
        );
        assert!(!out.contains("private-") && out.contains("[redacted]"));
        assert!(out.len() <= 8192 && out.ends_with("[truncated]"));
        assert!(call(&c, "failed").unwrap_err().contains("refused"));
        if mode == "lines" {
            c.close()
        } else {
            drop(c)
        }
        TcpListener::bind(addr).unwrap();
    }
}

#[test]
fn blocked_stdin_cannot_hold_the_session() {
    let c = pipe("blocked");
    let started = Instant::now();
    let err = c
        .execute(
            "mcp_call",
            &json!({"server":"test","tool":"stuck","arguments":{"data":"x".repeat(512*1024)}}),
        )
        .unwrap_err();
    assert!(err.contains("timeout"));
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn stdio_timeout_exit_and_reconnect() {
    let c = pipe("lines");
    let addr = address(&c);
    let started = Instant::now();
    assert!(call(&c, "hang").unwrap_err().contains("timeout"));
    assert!(started.elapsed() < Duration::from_secs(8));
    let _released = TcpListener::bind(addr).unwrap();
    assert!(list(&c, "window").is_ok());
    assert!(call(&c, "exit").is_err());
    assert!(list(&c, "window").is_ok());
}

fn request(listener: &TcpListener) -> (TcpStream, String, Value) {
    let end = Instant::now() + Duration::from_secs(6);
    listener.set_nonblocking(true).unwrap();
    let socket = loop {
        if let Ok((s, _)) = listener.accept() {
            break s;
        }
        assert!(Instant::now() < end, "missing MCP request");
        thread::sleep(Duration::from_millis(5));
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut r = BufReader::new(&socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(r.read_line(&mut headers).unwrap() > 0);
    }
    let n = headers
        .lines()
        .find_map(|s| s.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut data = vec![0; n];
    r.read_exact(&mut data).unwrap();
    (socket, headers, serde_json::from_slice(&data).unwrap())
}

fn json_response(s: &mut TcpStream, id: &Value, result: Value) {
    let body = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
    write!(s,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: SID\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
}

#[test]
fn http_json_chunked_events_and_session() {
    for status in [200, 202, 204] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = client(
            json!({"serverUrl":format!("http://localhost:{}/mcp?x=1",listener.local_addr().unwrap().port()),
            "headers":{"X-Test":"ok"},"timeout_secs":5}),
        );
        let task = thread::spawn(move || {
            for method in [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
            ] {
                let (mut socket, h, v) = request(&listener);
                assert!(
                    h.starts_with("POST /mcp?x=1 HTTP/1.1\r\n") && h.contains("X-Test: ok\r\n")
                );
                assert!(h.contains("Accept: application/json, text/event-stream\r\n"));
                assert_eq!(v["method"], method);
                assert_eq!(
                    h.contains("Mcp-Session-Id: SID\r\n"),
                    method != "initialize"
                );
                assert_eq!(
                    h.contains("MCP-Protocol-Version: 2025-03-26\r\n"),
                    method != "initialize"
                );
                match method {
                    "initialize" => json_response(
                        &mut socket,
                        &v["id"],
                        json!({"protocolVersion":"2025-03-26"}),
                    ),
                    "notifications/initialized" => {
                        write!(socket, "HTTP/1.1 {status} OK\r\nContent-Length: 0\r\n\r\n").unwrap()
                    }
                    "tools/list" => {
                        let answer = json!({"jsonrpc":"2.0","id":v["id"],"result":{"tools":[{"name":"http_tool"}]}});
                        let data = format!(": ping\n\ndata: {{\"jsonrpc\":\"2.0\",\"id\":99}}\n\nevent: message\r\ndata: {answer}\r\n\r\n");
                        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
                        for chunk in data.as_bytes().chunks(13) {
                            write!(socket, "{:x};ext=1\r\n", chunk.len()).unwrap();
                            socket.write_all(chunk).unwrap();
                            socket.write_all(b"\r\n").unwrap();
                        }
                        // A successful response must not wait for EOF or another SSE event.
                        let mut buf = [0];
                        assert_eq!(socket.read(&mut buf).unwrap(), 0);
                    }
                    _ => json_response(
                        &mut socket,
                        &v["id"],
                        json!({"content":[{"type":"text","text":"ok"}]}),
                    ),
                }
            }
        });
        assert!(list(&c, "").unwrap().contains("http_tool"));
        assert!(call(&c, "http_tool").unwrap().contains("ok"));
        task.join().unwrap();
    }
}

#[test]
fn invalid_urls_and_headers() {
    for (url, why) in [
        ("https://localhost/mcp", "proxy"),
        ("http://user:pw@localhost:8080", "credentials"),
        ("http://localhost/\r\nX:1", "URL"),
        ("http://[::1]:invalid/", "authority"),
        ("http://[::1]/", "header"),
    ] {
        let c = client(json!({"url":url,"headers":{"X-Test":"bad\r\n"}}));
        assert!(list(&c, "").unwrap_err().contains(why));
    }
}

#[test]
fn http_refuses_redirects_and_oversized_bodies() {
    for (response, why) in [
        (
            "302 Found\r\nLocation: http://127.0.0.1:1/".to_string(),
            "302",
        ),
        ("200 OK\r\nContent-Length: 1048577".to_string(), "1 MiB"),
        (
            format!(
                "200 OK\r\nTransfer-Encoding: chunked\r\n\r\n100001\r\n{}\r\n0",
                "x".repeat(1048577)
            ),
            "1 MiB",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = client(
            json!({"url":format!("http://{}",listener.local_addr().unwrap()),"timeout_secs":3}),
        );
        let task = thread::spawn(move || {
            let (mut socket, _, _) = request(&listener);
            let _ = write!(socket, "HTTP/1.1 {response}\r\n\r\n");
        });
        assert!(list(&c, "").unwrap_err().contains(why));
        task.join().unwrap();
    }
}

#[test]
fn http_tools_list_paginates_next_cursor_and_stops_on_cycle() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = client(json!({"url":format!("http://{}",listener.local_addr().unwrap()),"timeout_secs":5}));
    let task = thread::spawn(move || {
        for _ in 0..4 {
            let (mut socket, _, v) = request(&listener);
            match v["method"].as_str().unwrap() {
                "initialize" => json_response(
                    &mut socket,
                    &v["id"],
                    json!({"protocolVersion":"2024-11-05"}),
                ),
                "notifications/initialized" => {
                    let _ = write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n");
                }
                "tools/list" => match v["params"].get("cursor").and_then(Value::as_str) {
                    None => json_response(
                        &mut socket,
                        &v["id"],
                        json!({"tools":[{"name":"page1_tool","description":"first"}],"nextCursor":"c2"}),
                    ),
                    Some("c2") => json_response(
                        &mut socket,
                        &v["id"],
                        json!({"tools":[{"name":"page2_secret_tool","description":"second"}],"nextCursor":"c2"}),
                    ),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            }
        }
    });
    let found = list(&c, "secret").unwrap();
    assert!(found.contains("page2_secret_tool"), "found={found}");
    assert!(!found.contains("page1_tool"));
    task.join().unwrap();
}

#[test]
#[ignore = "requires local anode binary installed on host"]
fn live_anode_mcp_handshake() {
    let c = Client::parse(
        br#"{"mcpServers":{"anode":{"command":"anode","args":["mcp"],"timeout_secs":20,"readonly_tools":["seat_status"]}}}"#,
    )
    .unwrap();
    assert!(c.readonly("anode", "seat_status"));
    let tools = c
        .execute("mcp_list", &json!({"server":"anode","query":"seat"}))
        .expect("anode tools/list should succeed");
    assert!(tools.contains("seat_status"), "tools={tools}");
    let status = c
        .execute("mcp_call", &json!({"server":"anode","tool":"seat_status","arguments":{}}))
        .expect("anode seat_status should succeed");
    assert!(!status.is_empty());
    println!("LIVE ANODE TOOLS SAMPLE: {}", &tools[..tools.len().min(300)]);
    println!("LIVE ANODE STATUS: {status}");
    c.close();
}
