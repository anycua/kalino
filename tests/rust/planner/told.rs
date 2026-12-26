#[test]
fn unnamed_click_requires_both_coordinates_in_draft() {
    let reply = [serde_json::json!({
        "type": "function_call", "name": "click", "arguments": r#"{"x":128,"y":72}"#
    })];
    assert!(!super::clear_target(&reply, "x=128"));
    assert!(super::clear_target(&reply, "at (128,72)"));
}
