use kalino_agent::island::physics::{
    allows_press_squash, clamp_capsule_size, compute_snap, drag_origin_from_cursor_px,
    drag_stretch_target, jelly_preset_for, jelly_presets_for_travel, needs_continuous_render,
    normalize_persist_origin, project_flick, resolve_docked_origin, select_monitor_index,
    BodyDownEffect, BodyUpEffect, ClickCoordinator, DockAnchor, DockX, DockY, ImpactEdge,
    JellyDeform, PersistPos, PositionSpring, VelocityTracker, VoiceBreath,
    DOUBLE_CLICK_WINDOW_SECS, EDGE_MARGIN, MAX_FLICK_DISTANCE, MAX_STRETCH_H_NEG,
    MAX_STRETCH_H_POS, MAX_STRETCH_W_NEG, MAX_STRETCH_W_POS, MAX_TRAVEL_OVERSHOOT_DP,
    PRESS_SQUASH_MAX_DP, SNAP_EDGE_THRESHOLD, SNAP_TOP_CENTER_THRESHOLD, SNAP_TOP_THRESHOLD,
    VOICE_BREATH_MAX_DP, VOICE_BREATH_MIN_DP,
};
use kalino_agent::island::spring::{
    Spring1D, Spring2D, SPRING_JELLY_APPROVAL, SPRING_JELLY_COLLAPSE, SPRING_JELLY_DEFORM,
    SPRING_JELLY_EXPAND, SPRING_JELLY_POSITION,
};
use kalino_agent::island::tokens::{
    DORMANT_SIZE, HUB_WIDTH, SAFE_MAX_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_WIDTH,
    SAFE_MIN_CAPSULE_HEIGHT, SAFE_MIN_CAPSULE_WIDTH, SHADOW_LAYERS, STAGE_HEIGHT, STAGE_PAD_TOP,
    STAGE_WIDTH,
};
use kalino_agent::island::{
    default_origin, hit_test_mode, ApprovalLayout, IslandMode, ThinkingMeta, UpgradedHit, WorkArea,
    ALWAYS_SIZE, IDLE_SIZE, TOP_MARGIN,
};

#[test]
fn jelly_springs_have_graceful_underdamped_overshoot_and_respect_less_motion() {
    for preset in [
        SPRING_JELLY_EXPAND,
        SPRING_JELLY_COLLAPSE,
        SPRING_JELLY_APPROVAL,
        SPRING_JELLY_DEFORM,
        SPRING_JELLY_POSITION,
    ] {
        let zeta = preset.damping_ratio();
        assert!(
            (0.71..=0.77).contains(&zeta),
            "expected graceful underdamped zeta in 0.71..=0.77, got {zeta} for {preset:?}"
        );
    }

    // Dormant bar (72x8) -> Hub (460x472): graceful ~2.5-5% overshoot, safely clamped inside stage, settles cleanly
    let mut sp = Spring2D::new(DORMANT_SIZE);
    let hub_target = (HUB_WIDTH, 472.0);
    let preset = jelly_preset_for(DORMANT_SIZE, &IslandMode::Hub);
    assert_eq!(preset, SPRING_JELLY_EXPAND);
    sp.set_target(hub_target, preset);

    let mut max_w = DORMANT_SIZE.0;
    let mut max_h = DORMANT_SIZE.1;
    let mut settled = false;
    for _ in 0..240 {
        let moving = sp.step_clamped(
            1.0 / 120.0,
            false,
            (SAFE_MIN_CAPSULE_WIDTH, SAFE_MAX_CAPSULE_WIDTH),
            (SAFE_MIN_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_HEIGHT),
        );
        let (w, h) = sp.value();
        max_w = max_w.max(w);
        max_h = max_h.max(h);
        assert!(w <= SAFE_MAX_CAPSULE_WIDTH);
        assert!(h <= SAFE_MAX_CAPSULE_HEIGHT);
        if !moving {
            settled = true;
            break;
        }
    }
    assert!(settled, "underdamped jelly spring must converge within 2s");
    assert_eq!(sp.value(), hub_target);
    assert!(
        max_w > hub_target.0 + 4.0 && max_w < hub_target.0 + 28.0,
        "expected graceful width overshoot (~3%), got max_w={max_w} for target {}",
        hub_target.0
    );
    assert!(
        max_h > hub_target.1 + 4.0 && max_h < hub_target.1 + 30.0,
        "expected graceful height overshoot (~3%), got max_h={max_h} for target {}",
        hub_target.1
    );

    // Stage shadow safety invariant: even at SAFE_MAX bounds, all 7 shadow layers remain inside stage
    let cap_x = (STAGE_WIDTH - SAFE_MAX_CAPSULE_WIDTH) * 0.5;
    let cap_y = STAGE_PAD_TOP;
    for (dy, spread, _) in SHADOW_LAYERS {
        assert!(cap_x - spread >= 0.0);
        assert!(cap_x + SAFE_MAX_CAPSULE_WIDTH + spread <= STAGE_WIDTH);
        assert!(cap_y + SAFE_MAX_CAPSULE_HEIGHT + dy + spread * 1.05 <= STAGE_HEIGHT);
    }

    // Approval pop preset selection & overshoot
    let card = kalino_agent::island::approval::ApprovalCard::from_value(
        &serde_json::json!({"id": "a1", "kind": "send", "why": "Send email"}),
        1.0,
    )
    .unwrap();
    let app_mode = IslandMode::Approving {
        card,
        armed: false,
        hold_progress: 0.0,
    };
    assert_eq!(jelly_preset_for(IDLE_SIZE, &app_mode), SPRING_JELLY_APPROVAL);

    // Reduced motion: zero overshoot, immediate snap in 1 step
    let mut reduced = Spring1D::new(72.0, SPRING_JELLY_EXPAND);
    reduced.set_target(460.0, SPRING_JELLY_EXPAND);
    assert!(!reduced.step(1.0 / 120.0, true));
    assert_eq!(reduced.value, 460.0);
    assert_eq!(reduced.velocity, 0.0);
}

#[test]
fn drag_stretch_press_squash_and_voice_breathing_clamp_and_recover() {
    // 1. Horizontal fast drag elongates width (+4..14dp) and subtly flattens height (-2..5dp)
    let (dw_h, dh_h) = drag_stretch_target(900.0, 0.0);
    assert!((4.0..=MAX_STRETCH_W_POS).contains(&dw_h), "got dw={dw_h}");
    assert!((MAX_STRETCH_H_NEG..=-2.0).contains(&dh_h), "got dh={dh_h}");

    // Vertical fast drag elongates height and subtly narrows width
    let (dw_v, dh_v) = drag_stretch_target(0.0, 950.0);
    assert!((4.0..=MAX_STRETCH_H_POS).contains(&dh_v), "got dh={dh_v}");
    assert!((MAX_STRETCH_W_NEG..=-2.0).contains(&dw_v), "got dw={dw_v}");

    // Drive JellyDeform during drag, then release and verify elastic rebound back to (0, 0)
    let mut deform = JellyDeform::default();
    deform.set_drag_velocity(1200.0, 0.0, false);
    for _ in 0..25 {
        deform.step(1.0 / 120.0, false);
    }
    let (stretched_w, stretched_h) = deform.delta();
    assert!(stretched_w > 5.0 && stretched_w <= 16.0);
    assert!(stretched_h < -1.5 && stretched_h >= -8.0);

    // Applied size never breaks stage bounds or collapses dormant bar
    let clamped_big = deform.apply_to_size((SAFE_MAX_CAPSULE_WIDTH, SAFE_MAX_CAPSULE_HEIGHT), 8.0);
    assert_eq!(clamped_big, clamp_capsule_size(clamped_big));
    assert!(clamped_big.0 <= SAFE_MAX_CAPSULE_WIDTH && clamped_big.1 <= SAFE_MAX_CAPSULE_HEIGHT);
    let clamped_tiny = deform.apply_to_size(DORMANT_SIZE, 0.0);
    assert!(clamped_tiny.1 >= SAFE_MIN_CAPSULE_HEIGHT);

    // Release -> rebounds past 0 slightly then settles cleanly at (0, 0)
    deform.release_drag(false);
    let mut saw_negative_rebound = false;
    let mut settled = false;
    for _ in 0..240 {
        let moving = deform.step(1.0 / 120.0, false);
        if deform.dw.value < -0.15 {
            saw_negative_rebound = true;
        }
        if !moving {
            settled = true;
            break;
        }
    }
    assert!(saw_negative_rebound, "drag stretch release should have a crisp jelly rebound");
    assert!(settled && deform.is_settled());
    assert_eq!(deform.delta(), (0.0, 0.0));

    // 2. Press squash (~3%) & release pop rebound
    deform.press_down(false);
    for _ in 0..18 {
        deform.step(1.0 / 120.0, false);
    }
    assert!(
        deform.press_scale.value < -0.020 && deform.press_scale.value > -0.045,
        "press squash should compress ~2.5-3.5%, got {}",
        deform.press_scale.value
    );
    deform.press_release(true, false);
    let mut max_pop = 0.0f64;
    for _ in 0..200 {
        let moving = deform.step(1.0 / 120.0, false);
        max_pop = max_pop.max(deform.press_scale.value);
        if !moving {
            break;
        }
    }
    assert!(
        max_pop > 0.003 && max_pop < 0.022,
        "press release should bounce gracefully past neutral (~0.8%), got max_pop={max_pop}"
    );
    assert!(deform.is_settled());

    // 3. Voice energy breathing stays within [-4, +8] dp and settles to 0 outside Listening
    let mut breath = VoiceBreath::default();
    let mut max_dw = 0.0f64;
    for i in 0..60 {
        breath.step(true, 0.85, i as f64 * 0.05, 1.0 / 60.0, false);
        let d = breath.width_delta();
        assert!((VOICE_BREATH_MIN_DP..=VOICE_BREATH_MAX_DP).contains(&d));
        max_dw = max_dw.max(d);
    }
    assert!(max_dw > 4.0, "loud speech should breathe width gently, got {max_dw}");
    for _ in 0..180 {
        if !breath.step(false, 0.0, 0.0, 1.0 / 60.0, false) {
            break;
        }
    }
    assert!(breath.is_settled());
    assert_eq!(breath.width_delta(), 0.0);

    // Reduced motion zeroes voice breath immediately
    assert!(!breath.step(true, 1.0, 1.0, 1.0 / 60.0, true));
    assert_eq!(breath.width_delta(), 0.0);
}

#[test]
fn omnidirectional_magnetic_snapping_corners_and_multi_monitor_negative_coords() {
    let primary = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let sz = IDLE_SIZE; // 176x36

    // 1. Top edge snap (<= 28dp) outside top-center band
    let top_snap = compute_snap((300.0, SNAP_TOP_THRESHOLD - 1.0), (0.0, 0.0), sz, primary);
    assert_eq!(top_snap.target, (300.0, TOP_MARGIN));
    assert_eq!(top_snap.snapped_y, Some(ImpactEdge::Top));
    assert!(!top_snap.is_top_center);

    // Beyond 28dp does NOT snap to top
    let no_top = compute_snap((300.0, SNAP_TOP_THRESHOLD + 6.0), (0.0, 0.0), sz, primary);
    assert_eq!(no_top.snapped_y, None);
    assert_eq!(no_top.target.1, SNAP_TOP_THRESHOLD + 6.0);

    // 2. Top-center magnetic snap (within top band AND |cap_center - wa_center| <= 36dp)
    let center_x = (primary.width - sz.0) * 0.5;
    let tc_snap = compute_snap(
        (center_x + SNAP_TOP_CENTER_THRESHOLD - 4.0, 22.0),
        (0.0, 0.0),
        sz,
        primary,
    );
    assert!(tc_snap.is_top_center);
    assert_eq!(tc_snap.snapped_y, Some(ImpactEdge::Top));
    assert_eq!(tc_snap.target, (center_x, TOP_MARGIN));
    assert_eq!(tc_snap.dock_anchor(), DockAnchor::TOP_CENTER);

    // Outside 36dp horizontal center band -> snaps top only, keeps x
    let off_center = compute_snap(
        (center_x + SNAP_TOP_CENTER_THRESHOLD + 10.0, 18.0),
        (0.0, 0.0),
        sz,
        primary,
    );
    assert!(!off_center.is_top_center);
    assert_eq!(off_center.target.0, center_x + SNAP_TOP_CENTER_THRESHOLD + 10.0);
    assert_eq!(off_center.target.1, TOP_MARGIN);

    // 3. Left / Right / Bottom edge snap (<= 24dp) preserving 10dp breathing margin
    let left_snap = compute_snap((SNAP_EDGE_THRESHOLD - 2.0, 400.0), (0.0, 0.0), sz, primary);
    assert_eq!(left_snap.snapped_x, Some(ImpactEdge::Left));
    assert_eq!(left_snap.target, (EDGE_MARGIN, 400.0));

    let right_x = primary.width - sz.0 - (SNAP_EDGE_THRESHOLD - 1.0);
    let right_snap = compute_snap((right_x, 400.0), (0.0, 0.0), sz, primary);
    assert_eq!(right_snap.snapped_x, Some(ImpactEdge::Right));
    assert_eq!(right_snap.target, (primary.width - sz.0 - EDGE_MARGIN, 400.0));

    let bottom_y = primary.height - sz.1 - (SNAP_EDGE_THRESHOLD - 1.0);
    let bottom_snap = compute_snap((500.0, bottom_y), (0.0, 0.0), sz, primary);
    assert_eq!(bottom_snap.snapped_y, Some(ImpactEdge::Bottom));
    assert_eq!(bottom_snap.target, (500.0, primary.height - sz.1 - EDGE_MARGIN));

    // 4. Corner merging: top-right & bottom-left
    let tr = compute_snap((primary.width - sz.0 - 10.0, 15.0), (0.0, 0.0), sz, primary);
    assert_eq!(tr.snapped_x, Some(ImpactEdge::Right));
    assert_eq!(tr.snapped_y, Some(ImpactEdge::Top));
    assert_eq!(tr.target, (primary.width - sz.0 - EDGE_MARGIN, TOP_MARGIN));
    assert_eq!(tr.dock_anchor(), DockAnchor { x: DockX::Right, y: DockY::Top });

    let bl = compute_snap((12.0, primary.height - sz.1 - 14.0), (0.0, 0.0), sz, primary);
    assert_eq!(bl.snapped_x, Some(ImpactEdge::Left));
    assert_eq!(bl.snapped_y, Some(ImpactEdge::Bottom));
    assert_eq!(bl.target, (EDGE_MARGIN, primary.height - sz.1 - EDGE_MARGIN));

    // 5. Expanding near right/bottom corner clamps inside work area, collapsing returns to original docked edge
    let br_dock = DockAnchor { x: DockX::Right, y: DockY::Bottom };
    let saved_br = Some([primary.width - sz.0 - EDGE_MARGIN, primary.height - sz.1 - EDGE_MARGIN]);
    let hub_sz = (HUB_WIDTH, 472.0);
    let expanded_origin = resolve_docked_origin(saved_br, br_dock, hub_sz, primary);
    assert_eq!(
        expanded_origin,
        (primary.width - hub_sz.0 - EDGE_MARGIN, primary.height - hub_sz.1 - EDGE_MARGIN)
    );
    let collapsed_origin = resolve_docked_origin(saved_br, br_dock, sz, primary);
    assert_eq!(collapsed_origin, (saved_br.unwrap()[0], saved_br.unwrap()[1]));

    // 6. Secondary monitor with negative coordinates (e.g. left display at -1920..-0, top = -120)
    let left_mon = WorkArea {
        left: -1920.0,
        top: -120.0,
        width: 1920.0,
        height: 1040.0,
    };
    let sec_center_x = left_mon.left + (left_mon.width - sz.0) * 0.5;
    let sec_tc = compute_snap((sec_center_x - 20.0, left_mon.top + 20.0), (0.0, 0.0), sz, left_mon);
    assert!(sec_tc.is_top_center);
    assert_eq!(sec_tc.target, (sec_center_x, left_mon.top + TOP_MARGIN));

    let sec_left = compute_snap((left_mon.left + 14.0, 200.0), (0.0, 0.0), sz, left_mon);
    assert_eq!(sec_left.snapped_x, Some(ImpactEdge::Left));
    assert_eq!(sec_left.target, (left_mon.left + EDGE_MARGIN, 200.0));

    let sec_br = compute_snap(
        (left_mon.left + left_mon.width - sz.0 - 15.0, left_mon.top + left_mon.height - sz.1 - 15.0),
        (0.0, 0.0),
        sz,
        left_mon,
    );
    assert_eq!(sec_br.snapped_x, Some(ImpactEdge::Right));
    assert_eq!(sec_br.snapped_y, Some(ImpactEdge::Bottom));
    assert_eq!(
        sec_br.target,
        (
            left_mon.left + left_mon.width - sz.0 - EDGE_MARGIN,
            left_mon.top + left_mon.height - sz.1 - EDGE_MARGIN,
        )
    );
}

#[test]
fn flick_momentum_wall_impact_squash_and_double_click_fly_home() {
    let wa = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let sz = IDLE_SIZE;

    // 1. Velocity tracker measures trailing ~80ms flick speed and zeros out if user rested before release
    let mut tracker = VelocityTracker::default();
    tracker.push(500.0, 300.0, 1.000);
    tracker.push(540.0, 300.0, 1.030);
    tracker.push(600.0, 300.0, 1.060);
    let (vx, vy) = tracker.release_velocity(1.070);
    assert!(vx > 1200.0, "expected strong rightward flick velocity, got {vx}");
    assert!(vy.abs() < 1.0);

    // Stale pause (>65ms) zeroes velocity so deliberate placement never slips away
    let (stale_vx, stale_vy) = tracker.release_velocity(1.200);
    assert_eq!((stale_vx, stale_vy), (0.0, 0.0));

    // 2. Flick projection glides in velocity direction and clamps to MAX_FLICK_DISTANCE
    let projected = project_flick((500.0, 300.0), (2400.0, 0.0));
    assert!((projected.0 - (500.0 + MAX_FLICK_DISTANCE)).abs() < 1e-6);

    // 3. Flicking toward the right edge predicts wall hit, snaps to right edge with 10dp margin,
    // triggers horizontal squash impulse (~4-6dp), and emits persistence ONCE only upon full settle!
    let start = (1620.0, 300.0);
    let vel = (1400.0, 0.0);
    let snap = compute_snap(start, vel, sz, wa);
    assert!(snap.hit_wall_x);
    assert_eq!(snap.snapped_x, Some(ImpactEdge::Right));
    assert_eq!(snap.target, (wa.width - sz.0 - EDGE_MARGIN, 300.0));

    let mut pos_sp = PositionSpring::default();
    let mut deform = JellyDeform::default();
    pos_sp.start_glide(
        start,
        snap.target,
        vel,
        snap.snapped_x.map(|e| (e, vel.0.abs())),
        snap.snapped_y.map(|e| (e, vel.1.abs())),
        Some(PersistPos::Custom([snap.target.0, snap.target.1])),
        false,
    );

    let mut min_dw = 0.0f64;
    let mut persist_events = Vec::new();
    for _ in 0..300 {
        let pstep = pos_sp.step(1.0 / 120.0, false, &mut deform);
        deform.step(1.0 / 120.0, false);
        min_dw = min_dw.min(deform.dw.value);
        if let Some(p) = pstep.settled_persist {
            persist_events.push(p);
        }
        if !pstep.moving && deform.is_settled() {
            break;
        }
    }
    assert!(
        min_dw <= -3.5 && min_dw >= -7.5,
        "wall impact should trigger ~4-6dp horizontal squash before rebounding, got min_dw={min_dw}"
    );
    assert!(deform.is_settled());
    assert_eq!(
        persist_events,
        vec![PersistPos::Custom([snap.target.0, snap.target.1])],
        "position must be persisted exactly once after settling"
    );

    // 4. Double-click fly back to top center: smooth overshoot glide, persists TopCenter once
    let top_center = default_origin(sz.0, sz.1, wa);
    let mut fly_sp = PositionSpring::default();
    let mut fly_deform = JellyDeform::default();
    fly_sp.fly_to_top_center((1500.0, 720.0), top_center, false);

    let mut min_y_seen = 720.0f64;
    let mut fly_persists = Vec::new();
    for _ in 0..300 {
        let step = fly_sp.step(1.0 / 120.0, false, &mut fly_deform);
        fly_deform.step(1.0 / 120.0, false);
        min_y_seen = min_y_seen.min(step.pos.1);
        if let Some(p) = step.settled_persist {
            fly_persists.push(p);
        }
        if !step.moving && fly_deform.is_settled() {
            break;
        }
    }
    assert!(!fly_sp.is_active());
    assert_eq!(fly_sp.value(), top_center);
    assert!(
        min_y_seen < top_center.1 - 1.0,
        "double-click fly-home should have subtle Q-bouncy overshoot past top_center"
    );
    assert_eq!(fly_persists, vec![PersistPos::TopCenter]);

    // Reduced-motion double-click snaps immediately in 1 step with zero overshoot
    let mut rm_sp = PositionSpring::default();
    let mut rm_deform = JellyDeform::default();
    rm_sp.fly_to_top_center((1500.0, 720.0), top_center, true);
    let rm_step = rm_sp.step(1.0 / 120.0, true, &mut rm_deform);
    assert!(!rm_step.moving);
    assert_eq!(rm_step.pos, top_center);
    assert_eq!(rm_step.settled_persist, Some(PersistPos::TopCenter));
    assert!(rm_deform.is_settled());
}

#[test]
fn right_bottom_docked_hub_expansion_never_jumps_to_adjacent_monitor() {
    let primary = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let right_mon = WorkArea {
        left: 1920.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let bottom_mon = WorkArea {
        left: 0.0,
        top: 1040.0,
        width: 1920.0,
        height: 1040.0,
    };
    let monitors = [primary, right_mon, bottom_mon];

    // Saved at bottom-right docked IDLE_SIZE on primary monitor
    let br_dock = DockAnchor {
        x: DockX::Right,
        y: DockY::Bottom,
    };
    let saved_origin = (
        primary.width - IDLE_SIZE.0 - EDGE_MARGIN,
        primary.height - IDLE_SIZE.1 - EDGE_MARGIN,
    );
    // Monitor selection using stable IDLE_SIZE reference stays strictly on primary (index 0),
    // whereas naively feeding an expanded Hub (460x472) centred from saved_origin would spill out!
    assert_eq!(select_monitor_index(saved_origin, IDLE_SIZE, &monitors), 0);

    let hub_sz = (HUB_WIDTH, 472.0);
    let expanded = resolve_docked_origin(Some([saved_origin.0, saved_origin.1]), br_dock, hub_sz, primary);
    assert!(expanded.0 >= primary.left && expanded.0 + hub_sz.0 <= primary.left + primary.width);
    assert!(expanded.1 >= primary.top && expanded.1 + hub_sz.1 <= primary.top + primary.height);
}

#[test]
fn custom_pos_double_click_flies_home_on_second_press_without_flashing_hub_or_quit() {
    let mut coord = ClickCoordinator::default();

    // 1. At top center: single click opens Hub immediately with 0ms latency
    assert_eq!(coord.on_body_down(10.0, true), BodyDownEffect::None);
    assert_eq!(coord.on_body_tap_up(10.05, true, true), BodyUpEffect::OpenHubNow);
    assert!(!coord.has_pending_hub());

    // 2. At bottom-right custom position: first tap defers Hub open by 220ms (never flashes Hub!)
    assert_eq!(coord.on_body_down(20.0, false), BodyDownEffect::None);
    assert_eq!(coord.on_body_tap_up(20.04, false, true), BodyUpEffect::DeferHubOpen);
    assert!(coord.has_pending_hub());

    // Second press lands 110ms later -> intercepts immediately on DOWN to FlyHome and cancels pending Hub
    assert_eq!(coord.on_body_down(20.15, false), BodyDownEffect::FlyHome);
    assert!(!coord.has_pending_hub());
    // Deferred timer firing later must NOT open Hub
    assert!(!coord.on_timer(20.50));

    // 3. Single click at custom position with no second press opens Hub cleanly once 220ms elapses
    assert_eq!(coord.on_body_down(30.0, false), BodyDownEffect::None);
    assert_eq!(coord.on_body_tap_up(30.04, false, true), BodyUpEffect::DeferHubOpen);
    assert!(!coord.on_timer(30.04 + DOUBLE_CLICK_WINDOW_SECS * 0.5));
    assert!(coord.on_timer(30.04 + DOUBLE_CLICK_WINDOW_SECS));
    assert!(!coord.has_pending_hub());
}

#[test]
fn large_cards_disable_whole_card_squash_and_preserve_600ms_hold_hit_target() {
    let card = kalino_agent::island::approval::ApprovalCard::from_value(
        &serde_json::json!({"id": "del-1", "kind": "delete", "why": "Delete folder", "target": "tmp"}),
        1.0,
    )
    .unwrap();
    let approving = IslandMode::Approving {
        card,
        armed: true,
        hold_progress: 0.5,
    };
    let replying = IslandMode::Replying {
        status: "Kalino".into(),
        preview_lines: vec!["hello".into()],
        all_lines: vec!["hello".into()],
        full_text: "hello".into(),
        alpha: 1.0,
        final_progress: None,
        expanded: false,
        scroll_y: 0.0,
        copied: false,
        show_stop: false,
    };

    assert!(!allows_press_squash(&IslandMode::Hub));
    assert!(!allows_press_squash(&approving));
    assert!(!allows_press_squash(&replying));
    assert!(allows_press_squash(&IslandMode::Idle { connected: true }));
    assert!(allows_press_squash(&IslandMode::Dormant {
        connected: true,
        always: true
    }));
    assert!(allows_press_squash(&IslandMode::Thinking {
        text: "Thinking".into(),
        meta: ThinkingMeta::default(),
    }));

    // Even on wide compact pills (440x44), press squash is strictly capped to <= 3.0dp per axis
    let mut deform = JellyDeform::default();
    deform.press_down(false);
    for _ in 0..20 {
        deform.step(1.0 / 120.0, false);
    }
    let squashed = deform.apply_to_size((440.0, 44.0), 0.0);
    assert!((440.0 - squashed.0) <= PRESS_SQUASH_MAX_DP + 1e-6);
    assert!((44.0 - squashed.1) <= PRESS_SQUASH_MAX_DP + 1e-6);

    // Approving card confirm-button edge stays hit-valid with zero drift because press squash is disabled
    let card_sz = (400.0, 176.0);
    let layout = ApprovalLayout::compute(card_sz.0, card_sz.1);
    let edge_x = layout.confirm.x + 1.0;
    let edge_y = layout.confirm.y + 1.0;
    let steady = JellyDeform::default().apply_to_size(card_sz, 0.0);
    assert_eq!(steady, card_sz);
    assert_eq!(
        hit_test_mode(
            edge_x,
            edge_y,
            steady.0,
            steady.1,
            &approving,
            &kalino_agent::island::hub::HubSnapshot::default()
        ),
        UpgradedHit::ApproveConfirm
    );
}

#[test]
fn mid_glide_grab_cancel_hide_flush_and_dynamic_size_tracking_never_jump() {
    let wa = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };

    // 1. Mid-glide catch retains live intermediate coordinates (never snaps back to old origin)
    let mut sp = PositionSpring::default();
    let mut deform = JellyDeform::default();
    sp.start_glide(
        (200.0, 600.0),
        (1734.0, 600.0),
        (900.0, 0.0),
        Some((ImpactEdge::Right, 900.0)),
        None,
        Some(PersistPos::Custom([1734.0, 600.0])),
        false,
    );
    for _ in 0..10 {
        sp.step(1.0 / 120.0, false, &mut deform);
    }
    let mid_pos = sp.value();
    assert!(mid_pos.0 > 350.0 && mid_pos.0 < 1700.0);

    // Hide/destroy flush extracts pending persist cleanly before cancelling
    let flushed = sp.take_pending_persist();
    assert_eq!(flushed, Some(PersistPos::Custom([1734.0, 600.0])));
    sp.cancel();
    assert!(!sp.is_active());
    assert_eq!(sp.value(), mid_pos);

    // 2. Flying home while shrinking from Hub (460x472) -> AlwaysListening (210x36) tracks live centre
    // with 0dp landing jump and never clips above y = 0.0!
    let mut fly = PositionSpring::default();
    let mut fly_deform = JellyDeform::default();
    let mut size_sp = Spring2D::new((HUB_WIDTH, 472.0));
    let (pw, ph) = jelly_presets_for_travel(
        (HUB_WIDTH, 472.0),
        &IslandMode::AlwaysListening { connected: true },
    );
    size_sp.set_target_per_axis(ALWAYS_SIZE, pw, ph);

    let start_hub_origin = (1450.0, 550.0);
    let initial_target = default_origin(HUB_WIDTH, 472.0, wa);
    fly.fly_to_top_center(start_hub_origin, initial_target, false);

    let mut min_y = f64::INFINITY;
    let mut last_pos = start_hub_origin;
    for _ in 0..300 {
        size_sp.step_clamped(
            1.0 / 120.0,
            false,
            (SAFE_MIN_CAPSULE_WIDTH, SAFE_MAX_CAPSULE_WIDTH),
            (SAFE_MIN_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_HEIGHT),
        );
        let cur_sz = size_sp.value();
        let live_dest = default_origin(cur_sz.0, cur_sz.1, wa);
        let step = fly.step_tracking(1.0 / 120.0, false, live_dest, &mut fly_deform);
        fly_deform.step(1.0 / 120.0, false);
        min_y = min_y.min(step.pos.1);
        last_pos = step.pos;
        if !step.moving && size_sp.is_settled() {
            break;
        }
    }
    let expected_always_center = default_origin(ALWAYS_SIZE.0, ALWAYS_SIZE.1, wa);
    assert!(
        (last_pos.0 - expected_always_center.0).abs() < 0.25
            && (last_pos.1 - expected_always_center.1).abs() < 0.25,
        "expected 0dp jump at AlwaysListening top center {expected_always_center:?}, got {last_pos:?}"
    );
    assert!(
        min_y >= 0.0,
        "top-edge damped flight must not clip flat above y = 0, got min_y={min_y}"
    );
}

#[test]
fn mixed_dpi_cross_monitor_drag_has_no_seam_wall_and_preserves_dock_across_restart() {
    // Primary 150% (0..2880 px) + Left secondary 100% (-1920..0 px)
    let primary_scale = 1.5;
    let sec_scale = 1.0;
    let vdesk_px = WorkArea {
        left: -1920.0,
        top: 0.0,
        width: 1920.0 + 2880.0,
        height: 1620.0,
    };
    let grab_ratio = (0.5, 0.5);

    // Crossing the 0px seam from primary (150%) into secondary (100%) stays strictly monotonic & anchored under pointer
    let (_, pos_right_of_seam) =
        drag_origin_from_cursor_px((20.0, 200.0), grab_ratio, IDLE_SIZE, primary_scale, vdesk_px);
    let (_, pos_left_of_seam) =
        drag_origin_from_cursor_px((-20.0, 200.0), grab_ratio, IDLE_SIZE, sec_scale, vdesk_px);
    // Capsule spans the seam freely without being blocked at x=0
    assert!(pos_right_of_seam.0 < 0.0 && pos_right_of_seam.0 + IDLE_SIZE.0 * primary_scale > 0.0);
    // Pointer stays exactly at grab_ratio (50%) of capsule on the 100% secondary monitor (no DPI oscillation!)
    assert!(((pos_left_of_seam.0 + IDLE_SIZE.0 * sec_scale * 0.5) - (-20.0)).abs() < 1e-6);

    // Right-docked while expanded on 100% secondary monitor -> normalize & persist in primary DIP -> restart infers DockX::Right!
    let sec_wa_dp = WorkArea {
        left: -1920.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let dock = DockAnchor {
        x: DockX::Right,
        y: DockY::Bottom,
    };
    let expanded_br = (
        sec_wa_dp.left + sec_wa_dp.width - HUB_WIDTH - EDGE_MARGIN,
        sec_wa_dp.top + sec_wa_dp.height - 472.0 - EDGE_MARGIN,
    );
    let normalized_sec = normalize_persist_origin(expanded_br, dock, sec_wa_dp);
    let persisted_primary = [
        normalized_sec.0 * sec_scale / primary_scale,
        normalized_sec.1 * sec_scale / primary_scale,
    ];
    // Simulate process restart on mixed DPI: convert saved primary DIP back to secondary monitor scale
    let restored_sec = [
        persisted_primary[0] * primary_scale / sec_scale,
        persisted_primary[1] * primary_scale / sec_scale,
    ];
    let inferred = DockAnchor::infer(Some(restored_sec), IDLE_SIZE, sec_wa_dp);
    assert_eq!(inferred, dock);

    // Sharp V-turn reversal truncates stale positive-direction samples immediately
    let mut vt = VelocityTracker::default();
    vt.push(100.0, 200.0, 1.000);
    vt.push(130.0, 200.0, 1.020);
    vt.push(160.0, 200.0, 1.040);
    // Sudden reversal to the left
    vt.push(135.0, 200.0, 1.055);
    vt.push(105.0, 200.0, 1.070);
    let (vx, _) = vt.release_velocity(1.075);
    assert!(vx < -1000.0, "sharp V-turn left must produce immediate negative velocity, got {vx}");
}

#[test]
fn hub_collapse_caps_overshoot_within_4dp_and_reduced_motion_stops_120fps_spin() {
    // 1. Hub (460x472) -> Idle (176x36): travel-adaptive damping caps overshoot <= 4.0dp (never squashes 36dp to 23dp!)
    let mut sp = Spring2D::new((HUB_WIDTH, 472.0));
    let (pw, ph) = jelly_presets_for_travel((HUB_WIDTH, 472.0), &IslandMode::Idle { connected: true });
    sp.set_target_per_axis(IDLE_SIZE, pw, ph);

    let mut min_w = HUB_WIDTH;
    let mut min_h = 472.0_f64;
    for _ in 0..300 {
        let moving = sp.step_clamped(
            1.0 / 120.0,
            false,
            (SAFE_MIN_CAPSULE_WIDTH, SAFE_MAX_CAPSULE_WIDTH),
            (SAFE_MIN_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_HEIGHT),
        );
        min_w = min_w.min(sp.w.value);
        min_h = min_h.min(sp.h.value);
        if !moving {
            break;
        }
    }
    assert!(
        IDLE_SIZE.0 - min_w <= MAX_TRAVEL_OVERSHOOT_DP + 0.5,
        "Hub->Idle width overshoot must stay <= ~4dp, got min_w={min_w}"
    );
    assert!(
        IDLE_SIZE.1 - min_h <= MAX_TRAVEL_OVERSHOOT_DP + 0.5,
        "Hub->Idle height overshoot must stay <= ~4dp (never crushing 36dp), got min_h={min_h}"
    );

    // 2. Speed-graded wall impact: gentle dock (~1.5-2.2dp) vs hard flick (~4.5-6.5dp)
    let measure_peak = |speed: f64| {
        let mut d = JellyDeform::default();
        d.impact_edge(ImpactEdge::Right, speed, false);
        let mut min_dw = 0.0f64;
        for _ in 0..120 {
            d.step(1.0 / 120.0, false);
            min_dw = min_dw.min(d.dw.value);
        }
        -min_dw
    };
    let gentle = measure_peak(120.0);
    let hard = measure_peak(1500.0);
    assert!((1.2..=2.5).contains(&gentle), "gentle dock cushion expected ~1.5-2dp, got {gentle}");
    assert!((4.5..=6.5).contains(&hard), "hard flick squash expected ~5.5-6dp, got {hard}");
    assert!(hard > gentle * 2.2);

    // 3. DockX::Free Dormant collapse shrinks symmetrically around centre instead of top-left
    let wa = WorkArea {
        left: 0.0,
        top: 0.0,
        width: 1920.0,
        height: 1040.0,
    };
    let free_pos = Some([600.0, 400.0]);
    let dormant_origin = resolve_docked_origin(free_pos, DockAnchor::default(), DORMANT_SIZE, wa);
    let idle_center_x = 600.0 + IDLE_SIZE.0 * 0.5;
    let dormant_center_x = dormant_origin.0 + DORMANT_SIZE.0 * 0.5;
    assert!((dormant_center_x - idle_center_x).abs() < 1e-6);

    // 4. Reduced motion disables continuous 120fps spin for Thinking, Listening, and Working
    let thinking = IslandMode::Thinking {
        text: "Thinking".into(),
        meta: ThinkingMeta::default(),
    };
    let listening = IslandMode::Listening {
        text: "hi".into(),
        loudness: 0.5,
        connected: true,
        elapsed_secs: 2.0,
    };
    let working = IslandMode::Working {
        text: "Clicking".into(),
        acting: true,
        step: 1,
    };
    for m in [&thinking, &listening, &working] {
        assert!(needs_continuous_render(m, false, false, false, false, false, false, false, false, false));
        assert!(!needs_continuous_render(m, true, false, false, false, false, false, false, false, false));
    }
    // Interactive 600ms approval hold still animates smoothly even under reduced motion
    assert!(needs_continuous_render(&thinking, true, false, false, false, false, false, false, true, false));
}
