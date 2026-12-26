#[test]
fn only_calls_after_reasoning_are_executable() {
    let call = super::tool_call_text("computer_use", &[("action".into(), "scroll".into())].into_iter().collect());
    let (action, calls) = super::parse_calls(&format!("<think>{call}</think>Action: scroll\n{call}"));
    assert_eq!(action, "scroll");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["action"], "scroll");
}
