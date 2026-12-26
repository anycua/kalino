#[test]
fn plain_replies_never_dispatch_actions() {
    let decide = |words| super::decided("test", words, &[], |_| panic!("unexpected dispatch"));
    assert!(decide("").is_err());
    let reply = decide("已暂停").unwrap();
    assert_eq!(reply.kind, "say");
    assert_eq!(reply.text, "已暂停");
}
