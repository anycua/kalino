use kalino_agent::bubble::{BubbleState, ISLAND_PREVIEW_LINES, PROGRESS_WINDOW};
use kalino_agent::hotkey::{HotkeyAction, HotkeyConfig, HotkeySpec, DEFAULT_QUICK};
use kalino_agent::island::approval::{
    ApprovalCard, ApprovalKind, ApprovalOutcome, ApprovalTracker, ARM_GUARD_SECS,
    HOLD_DURATION_SECS,
};
use kalino_agent::island::hub::{
    action_for_hit, fast_event, reasoning_event, HubAction, HubHit, HubLayout, HubSnapshot,
    ReasoningLevel,
};
use kalino_agent::island::spring::{
    CaptionLayers, Spring1D, Spring2D, TextCrossfade, WaveformBuffer, SPRING_APPROVAL,
    SPRING_COLLAPSE, SPRING_EXPAND,
};
use kalino_agent::island::tokens::{
    capsule_radius, DORMANT_IDLE_SECS, DORMANT_SIZE, HUB_WIDTH, STOP_HIT_SIZE, STOP_VISUAL_SIZE,
};
use kalino_agent::island::{
    derive_mode, hit_test_mode, mode_target_size, spring_preset_for, stop_button_rects,
    DormantPolicy, IslandMode, ModeInputs, StageGeometry, ThinkingMeta, UpgradedHit, WorkArea,
    IDLE_SIZE,
};
use kalino_agent::motion::MouseGuard;
use kalino_agent::settings::Settings;
use serde_json::{json, Value};

#[test]
fn approval_retransmit_replacement_revoke_and_late_dispatch() {
    let make = |time, target: &str| ApprovalCard::from_value(
        &json!({"id":"same", "kind":"delete", "target":target}), time,
    ).unwrap();
    let first = make(1.0, "one");
    let mut live = Some(first.clone());
    let mut tracker = ApprovalTracker::default();
    tracker.set_card(live.clone());
    tracker.start_guard(8.0); // Rendering was delayed, receipt time must not arm the card.
    assert_eq!(tracker.on_confirm_down(8.39), ApprovalOutcome::BlockedByArmGuard);
    assert_eq!(tracker.on_confirm_up(true, 9.1), ApprovalOutcome::None);
    tracker.on_confirm_down(9.2);
    ApprovalCard::update(&mut live, Some(make(9.4, "one")));
    tracker.set_card(live.clone());
    assert!(tracker.is_holding());
    ApprovalCard::update(&mut live, Some(make(9.6, "two")));
    tracker.set_card(live.clone());
    assert!(!tracker.is_holding());
    assert!(!tracker.is_armed(9.9));
    assert_eq!(tracker.tick(10.0), ApprovalOutcome::None);
    assert!(!ApprovalCard::consume(&mut live, &first));
    assert_eq!(live.as_ref().unwrap().target, "two");
    tracker.on_confirm_down(10.2);
    tracker.cancel_press();
    assert_eq!(tracker.tick(11.5), ApprovalOutcome::None);
    assert_eq!(tracker.on_confirm_up(true, 11.5), ApprovalOutcome::None);
    tracker.on_confirm_down(11.6);
    let previous = live.clone().unwrap();
    ApprovalCard::update(&mut live, None);
    assert!(!ApprovalCard::consume(&mut live, &previous));
    ApprovalCard::update(&mut live, Some(make(12.0, "two")));
    tracker.set_card(live.clone()); // null and replacement coalesced into one frame
    assert_eq!(tracker.tick(12.5), ApprovalOutcome::None);
    assert!(!ApprovalCard::consume(&mut live, &previous));
    let current = live.clone().unwrap();
    assert!(ApprovalCard::consume(&mut live, &current));
    assert!(!ApprovalCard::consume(&mut live, &current));
}

#[test]
fn rounded_hits_match_stage_origin_at_fractional_and_negative_coordinates() {
    let wa = WorkArea { left: -1800.0, top: -950.0, width: 1800.0, height: 900.0 };
    for scale in [1.0, 1.25, 1.5, 2.0] {
        for size in [DORMANT_SIZE, IDLE_SIZE, (400.0, 178.0), (460.0, 470.0)] {
            let st = StageGeometry::compute(Some([-1199.3, -765.4]), size, wa);
            let (l,t,r,b) = st.capsule_pixel_rect(scale);
            let hit = |x,y| st.contains_screen_pixel(x, y, scale, true, false);
            assert!(!hit(l,t));
            assert!(!hit(r-1,b-1));
            assert!(!hit((l+r)/2,t-1));
            assert!(hit((l+r)/2,t));
            assert!(!hit(r,(t+b)/2));
            assert!(hit(r-1,(t+b)/2));
        }
    }
}

#[test]
fn reply_copy_never_overlaps_stop_and_offline_hub_cannot_change_model() {
    let layout = kalino_agent::island::ReplyLayout::compute(400.0, 220.0, 4, 32, true);
    let copy = layout.copy_rect(true);
    let (_, stop) = stop_button_rects(400.0, 220.0);
    assert!(copy.x + copy.w <= stop.x);
    assert!(layout.max_scroll > 0.0);
    let hub = HubLayout::compute(HUB_WIDTH);
    let fast = hub.fast_btn;
    let mut snap = HubSnapshot::default();
    let hit = |s: &HubSnapshot| hit_test_mode(fast.x + 4.0, fast.y + 4.0, HUB_WIDTH, hub.height, &IslandMode::Hub, s);
    assert_eq!(hit(&snap), UpgradedHit::Body);
    snap.connected = true;
    assert_eq!(hit(&snap), UpgradedHit::Body);
    snap.supports_brain_tuning = true;
    assert_eq!(hit(&snap), UpgradedHit::Hub(HubHit::FastToggle));
}

#[test]
fn spring_physics_preserves_velocity_and_respects_less_motion() {
    for preset in [SPRING_EXPAND, SPRING_COLLAPSE, SPRING_APPROVAL] {
        assert!((preset.damping - 2.0 * preset.stiffness.sqrt()).abs() < 1e-10);
        for hz in [60.0, 120.0, 240.0] {
            let mut sp = Spring1D::new(8.0, preset);
            sp.set_target(470.0, preset);
            for _ in 0..(hz * 2.0) as usize {
                sp.step(1.0 / hz, false);
                assert!(sp.value <= 470.0);
            }
            assert!(sp.is_settled());
        }
    }
    // 1. Critically-damped expansion settles smoothly from IDLE_SIZE to HUB size
    let mut sp = Spring2D::new(IDLE_SIZE);
    sp.set_target((HUB_WIDTH, 420.0), SPRING_EXPAND);
    for _ in 0..20 {
        sp.step(1.0 / 120.0, false);
    }
    let (vw_before, vh_before) = sp.velocity();
    assert!(vw_before > 50.0, "expanding spring should accumulate positive width velocity");
    assert!(vh_before > 50.0, "expanding spring should accumulate positive height velocity");

    // 2. Interrupting mid-flight toward collapse MUST preserve current velocity
    sp.set_target(DORMANT_SIZE, SPRING_COLLAPSE);
    assert_eq!(sp.velocity(), (vw_before, vh_before));

    // Runs to convergence within 1.5 seconds at 120fps
    let mut settled = false;
    for _ in 0..240 {
        if !sp.step(1.0 / 120.0, false) {
            settled = true;
            break;
        }
    }
    assert!(settled, "spring must settle cleanly after interruption");
    assert_eq!(sp.value(), DORMANT_SIZE);
    assert_eq!(sp.velocity(), (0.0, 0.0));

    // 3. Approval pop preset converges rapidly
    let mut s1 = Spring1D::new(36.0, SPRING_APPROVAL);
    s1.set_target(160.0, SPRING_APPROVAL);
    let mut frames = 0;
    while s1.step(1.0 / 120.0, false) && frames < 180 {
        frames += 1;
    }
    assert!(s1.is_settled());
    assert_eq!(s1.value, 160.0);

    // 4. Reduced motion (`less_motion = true`) snaps immediately in 1 call
    let mut reduced = Spring2D::new(IDLE_SIZE);
    reduced.set_target((400.0, 150.0), SPRING_APPROVAL);
    assert!(!reduced.step(1.0 / 120.0, true));
    assert_eq!(reduced.value(), (400.0, 150.0));
    assert_eq!(reduced.velocity(), (0.0, 0.0));

    // Continuous corner radius clamps at 30dp for cards and stays h/2 for pills
    assert_eq!(capsule_radius(8.0), 4.0);
    assert_eq!(capsule_radius(44.0), 22.0);
    assert_eq!(capsule_radius(180.0), 30.0);
}

#[test]
fn waveform_fast_attack_slow_release_and_caption_layers() {
    let mut wf = WaveformBuffer::default();
    wf.update(0.95, 1.0 / 60.0, 0.1);
    let attacked = wf.envelope();
    assert!(attacked > 0.60, "fast attack (0.7) should respond quickly, got {attacked}");

    wf.update(0.0, 1.0 / 60.0, 0.2);
    let after_release = wf.envelope();
    assert!(
        after_release > attacked * 0.70,
        "slow release (0.15) should decay gently, got {after_release} from {attacked}"
    );

    // Stable prefix / changing live tail layering (CJK UTF-8 safe)
    let mut caps = CaptionLayers::default();
    assert_eq!(caps.split("帮我打开"), ("", "帮我打开"));
    assert_eq!(caps.split("帮我打开系统设置"), ("帮我打开", "系统设置"));
    assert_eq!(caps.split("帮我打开系统设置并切换深色"), ("帮我打开系统设置", "并切换深色"));

    // Text crossfade timing (90ms out, 60ms delay, 140ms in)
    let mut cf = TextCrossfade::default();
    cf.set_text("Ready", false);
    cf.set_text("Thinking", false);
    assert!(cf.is_animating());
    cf.step(0.045, false);
    let (out, (_, in_a)) = cf.layers();
    assert!(out.is_some());
    assert_eq!(in_a, 0.0, "incoming text stays hidden during 60ms delay");
    for _ in 0..10 {
        cf.step(0.03, false);
    }
    assert!(!cf.is_animating());
    assert_eq!(cf.layers().1, ("Thinking", 1.0));
}

#[test]
fn dormant_ctrl_passthrough_fullscreen_and_stage_hit_rect() {
    let mut policy = DormantPolicy::default();
    // Enters dormant bar after exactly 8.0s of idle standby
    assert!(!policy.evaluate_dormant(true, 10.0));
    assert!(!policy.evaluate_dormant(true, 10.0 + DORMANT_IDLE_SECS - 0.1));
    assert!(policy.evaluate_dormant(true, 10.0 + DORMANT_IDLE_SECS));

    // Pointer proximity wakes immediately
    policy.pointer_near = true;
    assert!(!policy.evaluate_dormant(true, 20.0));

    // Fullscreen hides Idle/Dormant/AlwaysListening, but NEVER hides Approving or Thinking/Acting
    policy.fullscreen_app = true;
    assert!(policy.hidden_by_fullscreen(&IslandMode::Idle { connected: true }));
    assert!(policy.hidden_by_fullscreen(&IslandMode::Dormant {
        connected: true,
        always: true
    }));
    let card = ApprovalCard::from_value(
        &json!({"id": "a1", "kind": "delete", "why": "Delete file", "target": "doc.txt", "preview": "{}"}),
        50.0,
    )
    .unwrap();
    assert!(!policy.hidden_by_fullscreen(&IslandMode::Approving {
        card,
        armed: true,
        hold_progress: 0.0
    }));
    assert!(!policy.hidden_by_fullscreen(&IslandMode::Thinking {
        text: "Thinking".into(),
        meta: ThinkingMeta::default()
    }));
    assert!(!policy.hidden_by_fullscreen(&IslandMode::Working {
        text: "Click".into(),
        acting: true,
        step: 2
    }));
    // Active listening / hotkey status toast (e.g. toggling always-listen over maximized/fullscreen apps)
    // and replies MUST surface over fullscreen so the user always sees immediate status feedback.
    assert!(!policy.hidden_by_fullscreen(&IslandMode::Listening {
        text: "Always listening: on".into(),
        loudness: 0.0,
        connected: true,
        elapsed_secs: 0.0,
    }));
    assert!(!policy.hidden_by_fullscreen(&IslandMode::Replying {
        status: String::new(),
        preview_lines: vec!["Done".into()],
        all_lines: vec!["Done".into()],
        full_text: "Done".into(),
        alpha: 1.0,
        final_progress: None,
        expanded: false,
        scroll_y: 0.0,
        copied: false,
        show_stop: false,
    }));

    // Fixed stage hit-testing: ONLY real visual capsule pixels match, transparent stage pixels return false!
    let wa = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let stage = StageGeometry::compute(None, IDLE_SIZE, wa);
    let scale = 1.5;
    let center_x = ((stage.capsule_screen.x + stage.capsule_screen.w * 0.5) * scale) as i32;
    let center_y = ((stage.capsule_screen.y + stage.capsule_screen.h * 0.5) * scale) as i32;
    assert!(stage.contains_screen_pixel(center_x, center_y, scale, true, false));
    // Point inside the 540×620 transparent stage but below the 36dp capsule MUST NOT match!
    let below_capsule_y = ((stage.capsule_screen.y + stage.capsule_screen.h + 40.0) * scale) as i32;
    assert!(!stage.contains_screen_pixel(center_x, below_capsule_y, scale, true, false));
    // Holding Ctrl makes even the capsule centre pass-through!
    assert!(!stage.contains_screen_pixel(center_x, center_y, scale, true, true));
    // Hidden island never intercepts clicks
    assert!(!stage.contains_screen_pixel(center_x, center_y, scale, false, false));

    // Stop button: 28dp visual, 36dp forgiving hit area
    let (vis, hit) = stop_button_rects(360.0, 44.0);
    assert_eq!(vis.w, STOP_VISUAL_SIZE);
    assert_eq!(hit.w, STOP_HIT_SIZE);
    assert!(hit.w > vis.w);
}

#[test]
fn approval_arm_guard_single_click_send_and_600ms_hold_destructive() {
    // 1. `send`: single-click confirm after 400ms arm guard
    let send_card = ApprovalCard::from_value(
        &json!({"id": "send-1", "kind": "send", "why": "Send message", "target": "WeChat", "preview": "{\"text\":\"hello\"}"}),
        100.0,
    )
    .unwrap();
    assert!(!send_card.requires_hold());
    assert_eq!(send_card.kind, ApprovalKind::Send);
    assert_eq!(
        Value::Object(send_card.answer_event(true)),
        json!({"kind": "answer", "id": "send-1", "yes": true})
    );
    assert_eq!(
        Value::Object(send_card.answer_event(false)),
        json!({"kind": "answer", "id": "send-1", "yes": false})
    );

    let mut tracker = ApprovalTracker::default();
    tracker.set_card(Some(send_card));

    // Inside 400ms guard -> strictly blocked
    assert!(!tracker.is_armed(100.20));
    assert_eq!(tracker.on_confirm_down(100.20), ApprovalOutcome::BlockedByArmGuard);
    assert_eq!(tracker.on_deny_click(100.39), ApprovalOutcome::BlockedByArmGuard);
    assert!(tracker.is_active(), "blocked click must not clear approval card");

    // After 400ms -> single click confirms immediately
    assert!(tracker.is_armed(100.0 + ARM_GUARD_SECS));
    assert_eq!(tracker.on_confirm_down(100.45), ApprovalOutcome::None);
    assert_eq!(
        tracker.on_confirm_up(true, 100.50),
        ApprovalOutcome::Confirmed("send-1".into())
    );
    assert!(!tracker.is_active());

    // 2. Destructive kinds (`delete`, `pay`, `shell`) require 600ms continuous hold
    for kind in ["delete", "pay", "shell"] {
        let card = ApprovalCard::from_value(
            &json!({"id": format!("id-{kind}"), "kind": kind, "why": "Danger", "target": "System", "preview": "{}"}),
            200.0,
        )
        .unwrap();
        assert!(card.requires_hold(), "{kind} must require 600ms hold");
        tracker.set_card(Some(card));

        // Releasing early at 350ms does NOT confirm
        assert_eq!(tracker.on_confirm_down(200.5), ApprovalOutcome::None);
        assert!(tracker.is_holding());
        assert!((tracker.hold_progress(200.8) - 0.5).abs() < 1e-6);
        assert_eq!(tracker.on_confirm_up(true, 200.85), ApprovalOutcome::None);
        assert!(!tracker.is_holding());
        assert!(tracker.is_active());

        // Holding full 600ms auto-fires confirmation on tick
        assert_eq!(tracker.on_confirm_down(201.0), ApprovalOutcome::None);
        assert_eq!(tracker.tick(201.0 + HOLD_DURATION_SECS * 0.9), ApprovalOutcome::None);
        assert_eq!(
            tracker.tick(201.0 + HOLD_DURATION_SECS + 0.01),
            ApprovalOutcome::Confirmed(format!("id-{kind}"))
        );
        assert!(!tracker.is_active());
    }

    // 3. `ask: null` parses to None and clears tracker
    assert!(ApprovalCard::from_value(&Value::Null, 300.0).is_none());
}

#[test]
fn hub_state_inbox_events_layout_and_default_hidden_panel() {
    // Pure Dynamic Island default: panel = None => hidden
    let s_default = Settings::of(&json!({}));
    assert_eq!(s_default.panel, None);
    assert!(!s_default.shows_panel());
    assert!(s_default.shows_island());
    assert_eq!(s_default.hotkeys.quick, DEFAULT_QUICK);

    // Providers parsing -> HubSnapshot -> inbox events
    let providers = match json!({
        "name": "gpt-5.4",
        "use": "chatgpt",
        "reasoning": "medium",
        "speed": "priority",
        "account": {"signed_in": true, "email": "user@example.com"}
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    };
    let snap = HubSnapshot::from_providers(
        &providers,
        true,
        true,
        false,
        MouseGuard::Relaxed,
        HotkeyConfig::default(),
        false,
    );
    assert_eq!(snap.model_name, "gpt-5.4");
    assert_eq!(snap.reasoning, ReasoningLevel::Medium);
    assert!(snap.fast);
    assert!(snap.supports_brain_tuning);

    // Reasoning & Fast inbox payloads match crates/agent/src/model_menu.rs
    assert_eq!(
        Value::Object(reasoning_event("chatgpt", ReasoningLevel::XHigh)),
        json!({"kind": "set", "provider": "chatgpt", "set": {"reasoning": "xhigh"}})
    );
    assert_eq!(
        Value::Object(fast_event("chatgpt", false)),
        json!({"kind": "set", "provider": "chatgpt", "set": {"speed": ""}})
    );
    assert_eq!(
        Value::Object(fast_event("chatgpt", true)),
        json!({"kind": "set", "provider": "chatgpt", "set": {"speed": "priority"}})
    );

    // Hub layout hit-testing reaches every control accurately
    let layout = HubLayout::compute(HUB_WIDTH);
    assert!(layout.height <= 560.0);
    let mid = |r: kalino_agent::island::RectF| (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let (fx, fy) = mid(layout.fast_btn);
    assert_eq!(layout.hit_test(fx, fy), Some(HubHit::FastToggle));
    assert_eq!(
        action_for_hit(HubHit::FastToggle, &snap),
        HubAction::PostInbox(fast_event("chatgpt", false))
    );
    let (qx, qy) = mid(layout.quick_btn);
    assert_eq!(layout.hit_test(qx, qy), Some(HubHit::QuickInput));
    let (px, py) = mid(layout.panel_btn);
    assert_eq!(layout.hit_test(px, py), Some(HubHit::TogglePanel));
    let (kx, ky) = mid(layout.hotkey_rows[2].1);
    assert_eq!(layout.hit_test(kx, ky), Some(HubHit::Hotkey(HotkeyAction::Quick)));
}

#[test]
fn thinking_meta_reply_pause_progress_and_quick_hotkey() {
    // Thinking metadata parsing & mode derivation
    let meta = ThinkingMeta::from_value(&json!({"effort": "xhigh", "fast": true, "step": 3})).unwrap();
    assert_eq!(meta.effort, "xhigh");
    assert!(meta.fast);
    assert_eq!(meta.step, 3);

    let mode = derive_mode(&ModeInputs {
        connected: true,
        listening: false,
        always: true,
        acting: false,
        thinking: true,
        thinking_meta: Some(&meta),
        loudness: 0.0,
        listen_elapsed: 0.0,
        line: "Thinking",
        caption: "",
        reply: None,
        reply_expanded: false,
        reply_scroll_y: 0.0,
        reply_copied: false,
        approval: None,
        approval_armed: false,
        approval_hold_progress: 0.0,
        hub_open: false,
        dormant: false,
    });
    assert!(matches!(mode, IslandMode::Thinking { .. }));
    assert!(mode.show_stop());
    let (tw, th) = mode_target_size(&mode);
    assert!((300.0..=460.0).contains(&tw));
    assert_eq!(th, 44.0);
    assert_eq!(spring_preset_for(IDLE_SIZE, &mode), SPRING_EXPAND);

    // Stop button hit inside Thinking mode uses 36dp forgiving hit region
    let (_, stop_hit) = stop_button_rects(tw, th);
    assert_eq!(
        hit_test_mode(
            stop_hit.x + 2.0,
            stop_hit.y + stop_hit.h * 0.5,
            tw,
            th,
            &mode,
            &HubSnapshot::default()
        ),
        UpgradedHit::Stop
    );

    // Reply card: full text preserved, hover pauses countdown, final 1s progress bar activates
    let long_reply = "第一行完整内容\n第二行详细解释\n第三行补充说明\n第四行汇总\n第五行展开可见的尾部内容";
    let mut b = BubbleState::default();
    b.show_with_limits(long_reply, 10.0, 44, ISLAND_PREVIEW_LINES);
    assert_eq!(b.full_text(), long_reply);
    let until_orig = b.until().unwrap();

    // Hover pauses countdown for 3 seconds -> extends deadline by 3 seconds
    b.set_paused(true, 11.0);
    let paused_frame = b.sample(13.5).unwrap();
    assert!(paused_frame.paused);
    assert_eq!(paused_frame.final_progress, None);
    b.set_paused(false, 14.0);
    assert!((b.until().unwrap() - (until_orig + 3.0)).abs() < 1e-6);

    // Final 1s countdown produces progress hairline value in 0..=1
    let end_t = b.until().unwrap();
    let final_frame = b.sample(end_t - PROGRESS_WINDOW * 0.5).unwrap();
    assert!((final_frame.final_progress.unwrap() - 0.5).abs() < 1e-6);

    // Quick text input default hotkey `Ctrl+Alt+Enter` roundtrip & conflict check
    let quick_spec = HotkeySpec::parse(DEFAULT_QUICK).unwrap();
    assert!(quick_spec.matches_combo_with_held(&[0xA2], &[kalino_agent::keys::Modifier::Alt], &[0x0D]));
    assert!(quick_spec.matches_combo_with_held(&[0xA3, 0xA4], &[], &[0x0D]));
    assert!(!quick_spec.matches_combo_with_held(&[0xA3], &[], &[0x0D]));
    assert_eq!(quick_spec.format(), "Ctrl+Alt+Enter");
    let cfg = HotkeyConfig::default();
    assert_eq!(cfg.conflicts(), vec![]);
    assert_eq!(cfg.conflict_for(HotkeyAction::Panel, quick_spec), Some(HotkeyAction::Quick));
}
