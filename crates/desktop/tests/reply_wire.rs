use kalino_desktop::{agent::{AgentDesktop, Options}, drive::Desktop};
use serde_json::{json, Value};
use std::{io::{BufRead, BufReader, Read, Write}, net::TcpListener, path::Path, time::{Duration, Instant}};

#[test]
fn only_final_replies_are_tagged_in_show() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let desk = AgentDesktop::new(&url, Path::new(env!("CARGO_MANIFEST_DIR")).join("../target").as_path(),
                                 Options { overlay: true, ..Options::default() }).unwrap();
    desk.chat("assistant", "working", "progress", "", "");
    desk.reply("assistant", "finished");
    for expected in [json!({"who":"assistant","text":"working","key":"progress"}),
                     json!({"who":"assistant","text":"finished","kind":"reply"})] {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut stream = loop {
            if let Ok((stream, _)) = listener.accept() { break stream; }
            assert!(Instant::now() < deadline, "missing POST /show");
            std::thread::sleep(Duration::from_millis(5));
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(&stream);
        let mut lines = reader.by_ref().lines().map(Result::unwrap);
        assert_eq!(lines.next().unwrap(), "POST /show HTTP/1.1");
        let length = lines.take_while(|h| !h.is_empty()).filter_map(|h|
            h.strip_prefix("Content-Length: ").map(|s| s.parse::<usize>().unwrap())).last().unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["chat"], expected);
    }
    desk.close();
}
