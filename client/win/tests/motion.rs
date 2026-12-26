use kalino_agent::motion::{
    MotionGuard, MotionOutcome, MouseGuard, MOVE_THROTTLE, RELAXED_DEADZONE, SELF_ACTION_GRACE,
    STRICT_DEADZONE,
};
use kalino_agent::settings::Settings;
use serde_json::json;

#[test]
fn initial_move_establishes_anchor_without_false_trigger() {
    // Regression test for legacy (-1e9, -1e9) initial coordinate causing first deadzone miss.
    let mut g = MotionGuard::new(MouseGuard::Relaxed);
    assert_eq!(g.anchor(), None);
    assert_eq!(g.on_move((500.0, 300.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((500.0, 300.0)));

    let mut strict = MotionGuard::new(MouseGuard::Strict);
    assert_eq!(strict.on_move((120.0, 240.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(strict.anchor(), Some((120.0, 240.0)));
}

#[test]
fn relaxed_euclidean_deadzone_keeps_fixed_anchor_without_drift() {
    let mut g = MotionGuard::new(MouseGuard::Relaxed);
    g.set_anchor((100.0, 100.0));

    // Repeated 4-pixel nudges back and forth inside the 10 DIP radius must never drift anchor or fire.
    for i in 0..20 {
        let t = 1.0 + i as f64 * 0.1;
        let offset = if i % 2 == 0 { 6.0 } else { -6.0 };
        assert_eq!(g.on_move((100.0 + offset, 100.0 + offset), t), MotionOutcome::Ignore);
        assert_eq!(g.anchor(), Some((100.0, 100.0)));
    }

    // Diagonal point (7, 7) has Euclidean distance ~9.899 <= 10.0 -> still ignored.
    assert!((7.0_f64).hypot(7.0) <= RELAXED_DEADZONE);
    assert_eq!(g.on_move((107.0, 107.0), 5.0), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((100.0, 100.0)));

    // Diagonal point (8, 7) has Euclidean distance ~10.63 > 10.0 -> triggers PointerMove and updates anchor.
    assert!((8.0_f64).hypot(7.0) > RELAXED_DEADZONE);
    assert_eq!(g.on_move((108.0, 107.0), 5.1), MotionOutcome::PointerMove);
    assert_eq!(g.anchor(), Some((108.0, 107.0)));
}

#[test]
fn throttle_does_not_drop_displacement_or_drift_anchor() {
    let mut g = MotionGuard::new(MouseGuard::Relaxed);
    g.set_anchor((100.0, 100.0));

    assert_eq!(g.on_move((120.0, 100.0), 1.0), MotionOutcome::PointerMove);
    assert_eq!(g.anchor(), Some((120.0, 100.0)));

    // Within MOVE_THROTTLE: ignored and anchor remains at (120, 100).
    assert_eq!(g.on_move((150.0, 100.0), 1.0 + MOVE_THROTTLE * 0.5), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((120.0, 100.0)));

    // After MOVE_THROTTLE: still evaluated against (120, 100), so it fires cleanly.
    assert_eq!(g.on_move((150.0, 100.0), 1.0 + MOVE_THROTTLE + 0.01), MotionOutcome::PointerMove);
    assert_eq!(g.anchor(), Some((150.0, 100.0)));
}

#[test]
fn click_only_ignores_all_moves_but_takes_over_on_click() {
    let mut g = MotionGuard::new(MouseGuard::ClickOnly);
    g.set_anchor((100.0, 100.0));

    assert_eq!(g.on_move((900.0, 900.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(g.on_move((0.0, 0.0), 2.0), MotionOutcome::Ignore);

    // Click or wheel immediately takes over even in ClickOnly mode.
    assert_eq!(g.on_press(Some((400.0, 400.0)), 2.5), MotionOutcome::Takeover);
    assert_eq!(g.anchor(), Some((400.0, 400.0)));
}

#[test]
fn strict_uses_legacy_3_dip_deadzone() {
    let mut g = MotionGuard::new(MouseGuard::Strict);
    g.set_anchor((200.0, 200.0));

    assert_eq!(STRICT_DEADZONE, 3.0);
    assert_eq!(g.on_move((202.0, 202.0), 1.0), MotionOutcome::Ignore); // hypot = 2.828 <= 3.0
    assert_eq!(g.on_move((203.0, 201.0), 1.1), MotionOutcome::PointerMove); // hypot = 3.162 > 3.0
}

#[test]
fn self_action_grace_suppresses_stray_moves_but_never_clicks() {
    let mut g = MotionGuard::new(MouseGuard::Strict);
    g.set_anchor((50.0, 50.0));

    g.begin_action(10.0);
    // During an active agent action, stray unmarked moves are ignored.
    assert_eq!(g.on_move((80.0, 80.0), 10.05), MotionOutcome::Ignore);
    // User clicks during an active action MUST still trigger Takeover immediately.
    assert_eq!(g.on_press(Some((80.0, 80.0)), 10.06), MotionOutcome::Takeover);

    g.end_action(Some((300.0, 300.0)), 10.1);
    assert_eq!(g.anchor(), Some((300.0, 300.0)));

    // Within grace window after end_action, stray moves are ignored.
    assert_eq!(
        g.on_move((320.0, 320.0), 10.1 + SELF_ACTION_GRACE * 0.5),
        MotionOutcome::Ignore
    );
    // After grace window expires, user moves are detected normally.
    assert_eq!(
        g.on_move((320.0, 320.0), 10.1 + SELF_ACTION_GRACE + 0.05),
        MotionOutcome::PointerMove
    );
}

#[test]
fn settings_persists_mouse_guard_with_relaxed_default() {
    let default_s = Settings::of(&json!({}));
    assert_eq!(default_s.mouse_guard, MouseGuard::Relaxed);

    for (raw, expected) in [
        ("relaxed", MouseGuard::Relaxed),
        ("click_only", MouseGuard::ClickOnly),
        ("strict", MouseGuard::Strict),
        ("unknown_value", MouseGuard::Relaxed),
    ] {
        let s = Settings::of(&json!({"mouse_guard": raw}));
        assert_eq!(s.mouse_guard, expected);
        let roundtrip = Settings::of(&s.json());
        assert_eq!(roundtrip.mouse_guard, expected);
    }
}
