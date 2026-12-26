use kalino_desktop::{cua, local_tools};
use serde_json::json;
#[test]
fn overlay_http() {
    use kalino_base::protocol::Show;
    use kalino_desktop::{
        agent::{AgentDesktop, Options},
        drive::Desktop,
    };
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        path::Path,
        time::Duration,
    };
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let desk = AgentDesktop::new(
        &url,
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .as_path(),
        Options {
            overlay: true,
            ..Options::default()
        },
    )
    .unwrap();
    let events = [
        Show {
            status: "Thinking".into(),
            meta: Some(json!({"effort":"low","fast":false,"step":1})),
            ..Show::default()
        },
        Show {
            status: "Stuck".into(),
            label: "confirm".into(),
            ask: Some(
                json!({"kind":"shell","id":"a","why":"test","target":"win","preview":"text"}),
            ),
            ..Show::default()
        },
        Show {
            status: "Listening".into(),
            ask: Some(serde_json::Value::Null),
            ..Show::default()
        },
    ];
    let sender = std::thread::spawn(move || {
        for show in events {
            desk.show(&show).unwrap();
        }
        desk.close();
    });
    server.set_nonblocking(true).unwrap();
    for i in 0..3 {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            if let Ok((stream, _)) = server.accept() {
                break stream;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut lines = reader.by_ref().lines().map(Result::unwrap);
        assert_eq!(lines.next().unwrap(), "POST /show HTTP/1.1");
        let size = lines
            .take_while(|s| !s.is_empty())
            .filter_map(|s| {
                s.strip_prefix("Content-Length: ")
                    .map(|s| s.parse::<usize>().unwrap())
            })
            .last()
            .unwrap();
        let mut body = vec![0; size];
        reader.read_exact(&mut body).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
        let got: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(got["status"].is_string());
        match i {
            0 => {
                assert_eq!(got["state"], "Thinking");
                assert_eq!(got["meta"]["step"], 1);
                assert!(got.get("ask").is_none());
            }
            1 => {
                assert_eq!(got["ask"]["id"], "a");
                assert_eq!(got["label"], "confirm");
            }
            _ => assert_eq!(got.get("ask"), Some(&serde_json::Value::Null)),
        }
    }
    sender.join().unwrap();
}

#[test]
fn background_only() {
    assert!(!cua::available(false));
    let mut tree = json!({"snapshot_id":"a","elements":[{"index":23,"role":"button","frame":[1,2]},{"role":"text","is_password":true,"value":"secret"}]});
    cua::compact(&mut tree, None);
    assert_eq!(tree["elements"][0]["element_token"], "a:23");
    assert!(tree["elements"][0].get("frame").is_none());
    assert!(!tree.to_string().contains("secret"));
    let mut a = json!({"pid":1,"window_id":2,"query":"Title"});
    let (name, p) = cua::request("cua_inspect", &a).unwrap();
    assert_eq!(name, "get_window_state");
    assert_eq!(p["include_screenshot"], false);
    assert_eq!(p["query"], "Title");
    assert_eq!(
        cua::request("cua_browser", &a).unwrap().0,
        "get_browser_state"
    );
    a["steps"] =
        json!([{"op":"click","element_token":"snapshot:4","delivery_mode":"foreground","pid":99}]);
    let (name, p) = cua::request("cua_act", &a).unwrap();
    assert_eq!(name, "run_steps");
    assert_eq!(p["delivery_mode"], "background");
    assert_eq!(p["foreground_fallback"], false);
    assert_eq!(
        p["steps"][0],
        json!({"click":{"element_token":"snapshot:4"}})
    );
    assert_eq!(p["observe"]["include_screenshot"], false);
    a["steps"][0]["op"] = json!("type_text");
    assert!(cua::request("cua_act", &a).is_err());
    a["window_id"] = json!(0);
    assert_eq!(cua::request("cua_inspect", &a).unwrap().0, "list_windows");
}
#[test]
fn driver_output_redacts_passwords_images_and_error_payloads() {
    let v = json!({"content":[{"type":"text","text":"SECRET"}],
        "structuredContent":{"snapshot_id":"s","rows":[{"role":"Edit","index":9,
        "is_password":true,"value":"SECRET","name":"SECRET","children":[{"text":"SECRET"}]},
        {"type":"image","data":"SECRET"}]}});
    let safe = cua::result(&v.to_string()).unwrap();
    assert!(safe.contains("s:9") && !safe.contains("SECRET"));
    for err in [json!({"error":"SECRET"}), json!({"refusal":{"detail":"SECRET"}}),
                json!({"structuredContent":{"ok":false,"text":"SECRET"}})] {
        assert!(!cua::result(&err.to_string()).unwrap_err().contains("SECRET"));
    }
}
#[cfg(windows)]
#[test]
fn powershell_limits() {
    use std::time::Duration;
    for url in ["file:///a", "javascript:evil", "https://", "https://x\nfoo", "ms-msdt:example",
                "shell:AppsFolder", "https://@example.com/", "https://:443/", "https://example.com\0",
                "http://example.com\\a"] {
        assert!(local_tools::execute("open_url", &json!({"url":url})).is_err());
    }
    assert!(
        !local_tools::execute("run_command", &json!({"command":"Get-Date"}))
            .unwrap()
            .is_empty()
    );
    let result = local_tools::execute("run_command", &json!({"command":"'x' * 100000"})).unwrap();
    assert!(result.ends_with("[truncated]"));
    let mut cmd = local_tools::hidden("pwsh.exe");
    cmd.args(["-NoProfile", "-Command", "Start-Sleep 5"]);
    assert!(
        local_tools::bounded(&mut cmd, Duration::from_millis(200), 128)
            .unwrap_err()
            .contains("timeout")
    );

    let mut slow = local_tools::hidden("pwsh.exe");
    slow.args(["-NoProfile", "-Command", "Start-Sleep 10"]);
    let started = std::time::Instant::now();
    let stopper = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(120));
        local_tools::cancel_running();
    });
    let err = local_tools::bounded(&mut slow, Duration::from_secs(5), 128).unwrap_err();
    stopper.join().unwrap();
    assert!(err.contains("stopped while running") && err.contains("verify state"), "err={err}");
    assert!(started.elapsed() < Duration::from_secs(2), "elapsed={:?}", started.elapsed());
}
