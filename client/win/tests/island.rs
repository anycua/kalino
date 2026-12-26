use kalino_agent::bubble::{BubbleFrame, BubbleState, FADE_DURATION, MAX_HOLD, MAX_LINES, MIN_HOLD};
use kalino_agent::island::{
    button_rects, clamp_origin, default_origin, derive_state, hit_test, lerp, pulse, resolve_origin,
    step_size, target_size, text_right_edge, timer_cadence, truncate_head, truncate_tail, wave_bars,
    IslandHit, IslandInputs, IslandState, TimerCadence, WorkArea, ACTIVE_HEIGHT, ALWAYS_SIZE,
    IDLE_SIZE, LISTENING_WIDTH, REPLY_HEIGHT, REPLY_WIDTH, SPEAKING_THRESHOLD, TOP_MARGIN,
    WORKING_WIDTH,
};
use kalino_agent::settings::Settings;
use serde_json::json;

fn base_inputs<'a>() -> IslandInputs<'a> {
    IslandInputs {
        connected: true,
        listening: false,
        always: false,
        acting: false,
        loudness: 0.0,
        line: "",
        caption: "",
        reply: None,
    }
}

#[test]
fn state_transitions_and_target_sizes() {
    // 1. Idle (compact ~176 x 36)
    let idle = derive_state(&base_inputs());
    assert_eq!(idle, IslandState::Idle { connected: true });
    assert_eq!(target_size(&idle), IDLE_SIZE);
    assert!(!idle.show_stop());

    // 2. AlwaysListening (~210 x 36)
    let mut inp = base_inputs();
    inp.always = true;
    let always = derive_state(&inp);
    assert_eq!(always, IslandState::AlwaysListening { connected: true });
    assert_eq!(target_size(&always), ALWAYS_SIZE);
    assert!(!always.show_stop());

    // 3a. AlwaysListening + speaking loudness wakes into Listening (280..=440 x 40)
    inp.loudness = SPEAKING_THRESHOLD + 0.25;
    let speaking = derive_state(&inp);
    assert!(matches!(speaking, IslandState::Listening { .. }));
    let (sw, sh) = target_size(&speaking);
    assert!((LISTENING_WIDTH.0..=LISTENING_WIDTH.1).contains(&sw));
    assert_eq!(sh, ACTIVE_HEIGHT);

    // 3b. Active dictation with long live caption widens up to LISTENING_WIDTH.1
    let mut cap_inp = base_inputs();
    cap_inp.listening = true;
    cap_inp.caption = "帮我打开系统设置并且把深色模式切换为浅色，然后截一张图发给我确认一下";
    let cap_state = derive_state(&cap_inp);
    let (cw, ch) = target_size(&cap_state);
    assert!((LISTENING_WIDTH.0..=LISTENING_WIDTH.1).contains(&cw));
    assert!(cw > sw, "longer caption should widen the capsule");
    assert_eq!(ch, ACTIVE_HEIGHT);

    // 4. Working (acting = true shows Stop button, 260..=440 x 40)
    let mut work_inp = base_inputs();
    work_inp.acting = true;
    work_inp.line = "Acting: Click “Save”";
    let work = derive_state(&work_inp);
    assert_eq!(
        work,
        IslandState::Working {
            text: "Acting: Click “Save”".into(),
            acting: true,
        }
    );
    assert!(work.show_stop());
    let (ww, wh) = target_size(&work);
    assert!((WORKING_WIDTH.0..=WORKING_WIDTH.1).contains(&ww));
    assert_eq!(wh, ACTIVE_HEIGHT);

    // 5. Replying expands vertically (320..=460 x 56..=98)
    let reply_frame = BubbleFrame {
        text: "第一行回复内容\n第二行补充说明\n第三行收尾提示".into(),
        full_text: "第一行回复内容\n第二行补充说明\n第三行收尾提示".into(),
        alpha: 1.0,
        fading: false,
        remaining: 4.0,
        final_progress: None,
        paused: false,
    };
    let mut rep_inp = base_inputs();
    rep_inp.reply = Some(&reply_frame);
    let rep = derive_state(&rep_inp);
    assert!(rep.is_expanded());
    let (rw, rh) = target_size(&rep);
    assert!((REPLY_WIDTH.0..=REPLY_WIDTH.1).contains(&rw));
    assert!((REPLY_HEIGHT.0..=REPLY_HEIGHT.1).contains(&rh));
}

#[test]
fn smooth_lerp_and_size_animation_converge_and_stop_timer() {
    assert_eq!(lerp(100.0, 200.0, 0.5), 150.0);
    assert_eq!(lerp(199.8, 200.0, 0.2), 200.0); // snaps within sub-pixel epsilon

    let mut cur = IDLE_SIZE;
    let target = (380.0, 88.0);
    let mut steps = 0;
    let mut still_moving = true;
    while still_moving && steps < 100 {
        let (next, moving) = step_size(cur, target, 0.033);
        assert!(next.0 >= cur.0 && next.0 <= target.0);
        assert!(next.1 >= cur.1 && next.1 <= target.1);
        cur = next;
        still_moving = moving;
        steps += 1;
    }
    assert!(!still_moving, "animation should settle within 100 frames");
    assert_eq!(cur, target);

    // Timer cadence drops completely to Off when Idle & settled
    let idle = IslandState::Idle { connected: true };
    assert_eq!(timer_cadence(&idle, true, false), TimerCadence::Fast);
    assert_eq!(timer_cadence(&idle, false, false), TimerCadence::Off);
    assert_eq!(timer_cadence(&idle, false, false).millis(), None);

    // AlwaysListening uses low-frequency Slow cadence when size is settled
    let always = IslandState::AlwaysListening { connected: true };
    assert_eq!(timer_cadence(&always, false, false), TimerCadence::Slow);

    // Listening / Working run Fast cadence for audio waves & pulse
    let listen = IslandState::Listening {
        text: "hi".into(),
        loudness: 0.4,
        connected: true,
    };
    assert_eq!(timer_cadence(&listen, false, false), TimerCadence::Fast);

    // Wave bars and pulse stay within normalised bounds
    let bars = wave_bars(0.75, 1.2);
    for b in bars {
        assert!((0.18..=1.0).contains(&b));
    }
    assert!((0.0..=1.0).contains(&pulse(2.3)));
}

#[test]
fn button_hit_testing_with_and_without_stop() {
    // Compact mode without Stop button: [DragArea ...][Mic][Menu]
    let (w, h) = ALWAYS_SIZE;
    let rects = button_rects(w, h, false);
    assert!(rects.stop.is_none());
    assert!(rects.mic.x + rects.mic.w < rects.menu.x);

    let center = |r: kalino_agent::island::RectF| (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let (mx, my) = center(rects.mic);
    let (ux, uy) = center(rects.menu);
    assert_eq!(hit_test(mx, my, w, h, false), IslandHit::Mic);
    assert_eq!(hit_test(ux, uy, w, h, false), IslandHit::Menu);
    assert_eq!(hit_test(20.0, h * 0.5, w, h, false), IslandHit::DragArea);
    assert!(text_right_edge(w, h, false) <= rects.mic.x);

    // Working mode with Stop button: [DragArea ...][Mic][Stop][Menu]
    let (ww, wh) = (340.0, ACTIVE_HEIGHT);
    let rects_w = button_rects(ww, wh, true);
    let stop = rects_w.stop.expect("stop button must exist when show_stop is true");
    assert!(rects_w.mic.x + rects_w.mic.w < stop.x);
    assert!(stop.x + stop.w < rects_w.menu.x);

    let (sx, sy) = center(stop);
    let (mwx, mwy) = center(rects_w.mic);
    let (uwx, uwy) = center(rects_w.menu);
    assert_eq!(hit_test(mwx, mwy, ww, wh, true), IslandHit::Mic);
    assert_eq!(hit_test(sx, sy, ww, wh, true), IslandHit::Stop);
    assert_eq!(hit_test(uwx, uwy, ww, wh, true), IslandHit::Menu);
    assert_eq!(hit_test(40.0, wh * 0.5, ww, wh, true), IslandHit::DragArea);
    assert!(text_right_edge(ww, wh, true) <= rects_w.mic.x);

    // Expanded reply card: clicking below top header hits DragArea, top-right still hits buttons
    let (rw, rh) = (400.0, 96.0);
    let rects_r = button_rects(rw, rh, false);
    let (rux, ruy) = center(rects_r.menu);
    assert_eq!(hit_test(rux, ruy, rw, rh, false), IslandHit::Menu);
    assert_eq!(hit_test(rux, rh - 10.0, rw, rh, false), IslandHit::DragArea);
}

#[test]
fn reply_truncation_adaptive_hold_and_auto_collapse() {
    let long_reply = "我已经为你整理好了全部桌面文件，按文档、图片、压缩包分别归档，并且把临时缓存目录清理完毕，现在可以继续下一步操作了。";
    let mut bubble = BubbleState::default();
    bubble.show(long_reply, 100.0);
    let until = bubble.until().unwrap();
    let hold = until - 100.0;
    assert!((MIN_HOLD..=MAX_HOLD).contains(&hold));

    // Solid display phase -> Replying with <= 3 lines and trailing ellipsis
    let frame = bubble.sample(101.0).unwrap();
    let mut inp = base_inputs();
    inp.always = true;
    inp.reply = Some(&frame);
    let state = derive_state(&inp);
    match &state {
        IslandState::Replying { lines, alpha, .. } => {
            assert!(lines.len() <= MAX_LINES);
            assert_eq!(lines.len(), MAX_LINES);
            assert!(lines.last().unwrap().ends_with('…'));
            assert_eq!(*alpha, 1.0);
        }
        other => panic!("expected Replying, got {other:?}"),
    }
    assert_eq!(timer_cadence(&state, false, bubble.needs_fast_timer(101.0)), TimerCadence::Slow);

    // Fade phase switches to Fast 33ms cadence
    let fade_t = until - FADE_DURATION * 0.5;
    let fade_frame = bubble.sample(fade_t).unwrap();
    inp.reply = Some(&fade_frame);
    let fading_state = derive_state(&inp);
    assert_eq!(
        timer_cadence(&fading_state, false, bubble.needs_fast_timer(fade_t)),
        TimerCadence::Fast
    );

    // After expiry -> bubble clears -> island collapses back to AlwaysListening
    let expired = bubble.sample(until + 0.01);
    assert!(expired.is_none());
    inp.reply = None;
    assert_eq!(derive_state(&inp), IslandState::AlwaysListening { connected: true });

    // Single-line head & tail truncation helpers
    assert_eq!(truncate_tail("Kalino", 20), "Kalino");
    let tail_cut = truncate_tail("这是一段特别长的执行状态说明文字", 10);
    assert!(tail_cut.ends_with('…'));
    let head_cut = truncate_head("这是一段特别长的实时语音识别字幕最新内容", 12);
    assert!(head_cut.starts_with('…'));
}

#[test]
fn screen_work_area_default_and_clamping() {
    let wa = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let (w, h) = IDLE_SIZE;

    // Default: horizontally centred, TOP_MARGIN (10dp) from top
    let (dx, dy) = default_origin(w, h, wa);
    assert!((dx - (1920.0 - w) * 0.5).abs() < 1e-6);
    assert!((dy - TOP_MARGIN).abs() < 1e-6);

    // Clamps outside all 4 edges
    assert_eq!(clamp_origin(-50.0, -20.0, w, h, wa), (0.0, 0.0));
    assert_eq!(clamp_origin(2500.0, 1500.0, w, h, wa), (1920.0 - w, 1040.0 - h));

    // Secondary monitor with negative coordinates
    let left_mon = WorkArea {
        left: -1280.0,
        top: 0.0,
        width: 1280.0,
        height: 720.0,
    };
    assert_eq!(
        clamp_origin(-1400.0, 800.0, w, h, left_mon),
        (-1280.0, 720.0 - h)
    );

    // resolve_origin falls back to default when None, clamps when Some
    assert_eq!(resolve_origin(None, w, h, wa), (dx, dy));
    assert_eq!(resolve_origin(Some([2000.0, 24.0]), w, h, wa), (1920.0 - w, 24.0));
}

#[test]
fn settings_backward_compatibility_and_roundtrip() {
    // Legacy settings.json without `island` or `island_pos`: defaults to enabled & unset in JSON
    let legacy_json = json!({
        "trigger": [163],
        "panel": true,
        "always_listen": true
    });
    let legacy = Settings::of(&legacy_json);
    assert_eq!(legacy.island, None);
    assert!(legacy.shows_island(), "island should default to true");
    assert_eq!(legacy.island_pos, None);
    let dumped = legacy.json();
    assert!(dumped.get("island").is_none());
    assert!(dumped.get("island_pos").is_none());

    // Explicit settings roundtrip
    let mut custom = legacy.clone();
    custom.island = Some(false);
    custom.island_pos = Some([420.5, 18.0]);
    let saved = custom.json();
    assert_eq!(saved["island"], json!(false));
    assert_eq!(saved["island_pos"], json!([420.5, 18.0]));

    let reloaded = Settings::of(&saved);
    assert_eq!(reloaded.island, Some(false));
    assert!(!reloaded.shows_island());
    assert_eq!(reloaded.island_pos, Some([420.5, 18.0]));

    // Malformed island_pos safely ignored
    let bad_pos = Settings::of(&json!({ "island_pos": [100.0] }));
    assert_eq!(bad_pos.island_pos, None);
}
