use kalino_agent::bubble::{
    format_lines, hold_duration, reply_text, BubbleState, FADE_DURATION, FAST_TIMER_LEAD, MAX_HOLD,
    MAX_LINES, MIN_HOLD,
};
use serde_json::{json, Map, Value};

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

#[test]
fn reply_text_filters_kind_and_legacy_fallback() {
    // Explicit kind == "reply" activates bubble
    let reply = obj(json!({"who": "assistant", "kind": "reply", "text": "Done!"}));
    assert_eq!(reply_text(&reply), Some("Done!".into()));

    // Explicit non-reply kind does NOT activate bubble
    let progress = obj(json!({"who": "assistant", "kind": "progress", "text": "Clicking..."}));
    assert_eq!(reply_text(&progress), None);

    // Legacy fallback: no `kind`, who == "assistant", no `key` -> activates bubble
    let legacy = obj(json!({"who": "assistant", "text": "I saved the file."}));
    assert_eq!(reply_text(&legacy), Some("I saved the file.".into()));

    // Legacy assistant progress line WITH non-empty `key` -> does NOT activate bubble
    let legacy_keyed = obj(json!({"who": "assistant", "key": "step-1", "text": "Working..."}));
    assert_eq!(reply_text(&legacy_keyed), None);

    // User or note lines without kind == "reply" -> ignored
    let user = obj(json!({"who": "user", "text": "hello"}));
    let note = obj(json!({"who": "note", "text": "connected"}));
    assert_eq!(reply_text(&user), None);
    assert_eq!(reply_text(&note), None);

    // Whitespace-only text -> ignored
    let blank = obj(json!({"who": "assistant", "kind": "reply", "text": "   \n  "}));
    assert_eq!(reply_text(&blank), None);
}

#[test]
fn wraps_and_truncates_to_at_most_three_lines_with_ellipsis() {
    let short = format_lines("Short reply.", 30, MAX_LINES);
    assert_eq!(short, vec!["Short reply."]);

    let long_en = "This is a much longer assistant response that should wrap neatly across multiple lines and truncate with an ellipsis once it exceeds three lines.";
    let lines = format_lines(long_en, 24, MAX_LINES);
    assert_eq!(lines.len(), 3);
    assert!(lines[2].ends_with('…'), "expected trailing ellipsis, got {:?}", lines);

    // CJK wide-character wrapping & truncation
    let long_zh = "这是一段比较长的中文回复内容，用来测试在隐藏对话窗时最多显示三行并在超出三行时自动加上省略号截断的效果。";
    let zh_lines = format_lines(long_zh, 20, MAX_LINES);
    assert_eq!(zh_lines.len(), 3);
    assert!(zh_lines[2].ends_with('…'), "expected trailing ellipsis, got {:?}", zh_lines);

    // Explicit newlines respected and truncated past 3 lines
    let multi = format_lines("Line 1\nLine 2\nLine 3\nLine 4", 30, MAX_LINES);
    assert_eq!(multi.len(), 3);
    assert!(multi[2].ends_with('…'));
}

#[test]
fn adaptive_hold_duration_is_clamped_and_monotonic() {
    let short = hold_duration("OK");
    let medium = hold_duration("I opened Settings and enabled dark mode for you.");
    let long = hold_duration(&"这是一段非常长的结果说明。".repeat(20));

    assert!((MIN_HOLD..=MAX_HOLD).contains(&short));
    assert!((MIN_HOLD..=MAX_HOLD).contains(&medium));
    assert!((MIN_HOLD..=MAX_HOLD).contains(&long));
    assert_eq!(short, MIN_HOLD);
    assert!(medium >= short && medium <= long);
    assert_eq!(long, MAX_HOLD);
}

#[test]
fn bubble_lifecycle_fade_curve_timer_cadence_and_clear() {
    let mut b = BubbleState::default();
    assert!(!b.is_active());
    assert_eq!(b.sample(0.0), None);

    b.show("Finished exporting the report.", 10.0);
    assert!(b.is_active());
    let until = b.until().unwrap();
    let hold = until - 10.0;
    assert!((MIN_HOLD..=MAX_HOLD).contains(&hold));

    // Solid phase before fade-out
    let solid = b.sample(11.0).unwrap();
    assert_eq!(solid.alpha, 1.0);
    assert!(!solid.fading);
    assert!(!b.needs_fast_timer(11.0));

    // Approaching fade-out switches timer to 33ms cadence
    assert!(b.needs_fast_timer(until - FADE_DURATION - FAST_TIMER_LEAD * 0.5));

    // Inside final 0.35s fade-out: alpha monotonically decreases from ~1 to ~0
    let early_fade = b.sample(until - FADE_DURATION * 0.75).unwrap();
    let mid_fade = b.sample(until - FADE_DURATION * 0.50).unwrap();
    let late_fade = b.sample(until - FADE_DURATION * 0.10).unwrap();
    assert!(early_fade.fading && mid_fade.fading && late_fade.fading);
    assert!(early_fade.alpha > mid_fade.alpha && mid_fade.alpha > late_fade.alpha);
    assert!((mid_fade.alpha - 0.5).abs() < 1e-6);
    assert!(b.needs_fast_timer(until - FADE_DURATION * 0.50));

    // At or past expiry: clears automatically and drops fast timer
    assert_eq!(b.sample(until), None);
    assert!(!b.is_active());
    assert!(!b.needs_fast_timer(until));

    // Manual clear (e.g., when panel re-opens) immediately dismisses bubble
    b.show("Another reply", 20.0);
    assert!(b.is_active());
    b.clear();
    assert!(!b.is_active());
    assert_eq!(b.sample(20.1), None);
}
