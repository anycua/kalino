use kalino_agent::hotkey::*;
use kalino_agent::island::hub::*;
use kalino_agent::island::tokens::{HUB_MAX_HEIGHT, HUB_WIDTH};
use kalino_agent::island::{hit_test_mode, IslandMode, UpgradedHit};
use kalino_agent::model_menu::{Act, Entry};
use kalino_agent::motion::MouseGuard;
use kalino_agent::settings::{custom_stt_summary, mask_api_key, AsrBackend, Settings};
use serde_json::json;
use std::sync::Arc;

#[test]
fn always_binding_is_independent_of_legacy_voice_preference() {
    let mut settings = Settings::of(&json!({"always_listen":false,"hotkeys":{"listen":"Alt+,"}}));
    assert!(!settings.hears_always());
    assert_eq!(settings.hotkeys.always_listen, "Ctrl+Alt+L");
    assert_eq!(settings.hotkeys.listen, "Alt+,");
    settings.hotkeys.set(
        HotkeyAction::AlwaysListen,
        &HotkeySpec::parse("Copilot").unwrap(),
    );
    assert_eq!(settings.json()["hotkeys"]["always_listen"], "Copilot");
    assert_eq!(Settings::of(&settings.json()), settings);
    let legacy = Settings::of(&json!({"hotkeys":{"quick":"Ctrl+Alt+L"}}));
    assert_eq!(
        legacy.hotkeys.conflicts(),
        [(HotkeyAction::Quick, HotkeyAction::AlwaysListen)]
    );
    let mut bindings = Bindings::default();
    for a in HotkeyAction::ALL {
        let result = bindings.bind(a, legacy.hotkeys.parsed(a).unwrap());
        if a == HotkeyAction::AlwaysListen {
            assert_eq!(result, Err(HotkeyAction::Quick));
        } else {
            result.unwrap();
        }
    }
    assert!(bindings.get(HotkeyAction::AlwaysListen).is_none());
    assert_eq!(
        bindings.get(HotkeyAction::Quick),
        Some(HotkeyAction::AlwaysListen.default_spec())
    );
}

#[test]
fn physical_and_reserved_keys_roundtrip() {
    let copilot = HotkeySpec::parse("Win+Shift+F23").unwrap();
    assert_eq!(
        copilot,
        HotkeySpec {
            mods: MOD_WIN | MOD_SHIFT,
            vk: VK_F23,
            taps: 1,
        }
    );
    assert_eq!(copilot.format(), "Copilot");
    assert_eq!(HotkeySpec::parse("copilot"), Ok(copilot));
    assert_ne!(copilot, HotkeySpec::parse("F23").unwrap());
    for key in ["F23", "Right Ctrl", "Right Alt", "Apps", "Pause", "Insert"] {
        assert_eq!(HotkeySpec::parse(key).unwrap().format(), key);
    }
    for n in (1..=11).chain(13..=24) {
        let key = format!("F{n}");
        assert_eq!(HotkeySpec::parse(&key).unwrap().format(), key);
    }
    for key in [
        "Ctrl+Alt+Delete",
        "Alt+Tab",
        "Alt+F4",
        "Win+L",
        "Esc",
        "F12",
        "Ctrl+F12",
        "LCtrl",
        "LAlt",
        "LWin",
        "LShift",
    ] {
        assert!(HotkeySpec::parse(key).is_err(), "{key}");
    }
    for vk in [0xa0, 0xa2, 0xa4, 0x5b] {
        assert!(HotkeySpec::new(0, vk).is_err());
    }
}

#[test]
fn oem_and_copilot_dispatch_once_even_if_modifiers_released_first() {
    use HotkeyAction::Listen;
    for (mods, keys) in [
        (&[0xa4][..], "Alt"),
        (&[0xa2][..], "Ctrl"),
        (&[0x5b, 0xa0][..], "Win+Shift"),
    ] {
        for key in [",", "/", "\\", ".", ";", "[", "]", "`", "F23"] {
            let spec = HotkeySpec::parse(&format!("{keys}+{key}")).unwrap();
            let mut bindings = Bindings::default();
            bindings.bind(Listen, spec).unwrap();
            let mut edges = KeyEdges::new();
            for &vk in mods {
                assert_eq!(edges.route(vk, true, false, bindings), Route::Pass);
            }
            assert_eq!(
                edges.route(spec.vk, true, false, bindings),
                Route::Action(Listen, true)
            );
            assert_eq!(edges.route(spec.vk, true, false, bindings), Route::Consume);
            for &vk in mods {
                assert_eq!(edges.route(vk, false, false, bindings), Route::Pass);
            }
            assert_eq!(edges.route(spec.vk, true, false, bindings), Route::Consume);
            assert_eq!(
                edges.route(spec.vk, false, false, Bindings::default()),
                Route::Action(Listen, false)
            );
            assert_eq!(edges.route(spec.vk, false, false, bindings), Route::Pass);
        }
    }
}

#[test]
fn recording_wins_and_only_solo_right_modifiers_commit_on_release() {
    let mut keys = KeyEdges::new();
    let mut bindings = Bindings::default();
    let copilot = HotkeySpec::parse("Copilot").unwrap();
    bindings.bind(HotkeyAction::Panel, copilot).unwrap();
    for vk in [0x5b, 0xa0] {
        assert!(matches!(
            keys.route(vk, true, true, bindings),
            Route::Record(_)
        ));
    }
    assert_eq!(
        keys.route(VK_F23, true, true, bindings),
        Route::Record(copilot)
    );
    for vk in [VK_F23, 0xa0, 0x5b] {
        assert_eq!(keys.route(vk, false, false, bindings), Route::Consume);
    }
    for (vk, flag) in [(VK_RCONTROL, MOD_CONTROL), (VK_RMENU, MOD_ALT)] {
        let solo = HotkeySpec::new(0, vk).unwrap();
        bindings.bind(HotkeyAction::Listen, solo).unwrap();
        keys.route(vk, true, true, bindings);
        assert_eq!(keys.route(vk, false, true, bindings), Route::Record(solo));
        keys.route(vk, true, true, bindings);
        assert_eq!(
            keys.route(VK_OEM_COMMA, true, true, bindings),
            Route::Record(HotkeySpec::new(flag, VK_OEM_COMMA).unwrap())
        );
        assert_eq!(
            keys.route(VK_OEM_COMMA, false, true, bindings),
            Route::Consume
        );
        assert_eq!(keys.route(vk, false, true, bindings), Route::Consume);
        assert_eq!(
            keys.route(vk, true, false, bindings),
            Route::Action(HotkeyAction::Listen, true)
        );
        assert_eq!(
            keys.route(vk, false, false, bindings),
            Route::Action(HotkeyAction::Listen, false)
        );
    }
}

#[test]
fn talk_press_boundary_wrap_and_interrupted_holds() {
    use TalkEffect::*;
    let mut press = TalkPress::default();
    for ms in [0, 100, 279, 280, 281, 2000] {
        let t = u32::MAX - 120;
        assert_eq!(press.edge(true, t, false, false), Start);
        assert_eq!(press.edge(true, t, false, true), None);
        assert_eq!(
            press.edge(false, t.wrapping_add(ms), false, true),
            if ms >= 280 { Stop } else { None }
        );
        assert_eq!(press.edge(false, 400, false, true), None);
        assert_eq!(press.edge(true, t, true, false), ConfirmAlways);
        assert_eq!(
            press.edge(false, t.wrapping_add(ms), true, false),
            if ms < 280 { DisableAlways } else { None }
        );
    }
    assert_eq!(press.edge(true, 0, false, true), Stop);
    assert_eq!(press.edge(false, 300, false, false), None);
    assert_eq!(press.edge(true, 0, false, false), Start);
    assert_eq!(press.edge(false, 300, true, false), None);
    assert_eq!(press.edge(true, 0, true, false), ConfirmAlways);
    press.cancel();
    assert_eq!(press.edge(false, 80, true, false), None);
}

#[test]
fn main_guard_hints_and_five_distinct_recorders_fit() {
    let l = HubLayout::compute(HUB_WIDTH);
    let hints = [
        MouseGuard::Relaxed,
        MouseGuard::ClickOnly,
        MouseGuard::Strict,
    ]
    .map(guard_description);
    assert!(hints.iter().all(|s| !s.is_empty() && !s.contains('\n')));
    assert!(hints[0] != hints[1] && hints[1] != hints[2] && hints[0] != hints[2]);
    let last = l.guard_segs[2].1;
    assert!(last.y + last.h < l.guard_hint.y);
    assert!(l.guard_hint.y + l.guard_hint.h < l.hotkey_hint.y);
    assert!(l.hotkey_hint.y + l.hotkey_hint.h < l.hotkey_rows[0].1.y);
    assert!(l.hotkey_rows[3].1.y + l.hotkey_rows[3].1.h < l.quick_btn.y);
    assert!(l.always_toggle.x + l.always_toggle.w < l.always_key.x);
    for (a, r) in l
        .hotkey_rows
        .into_iter()
        .chain([(HotkeyAction::AlwaysListen, l.always_key)])
    {
        assert_eq!(
            l.hit_test(r.x + r.w / 2.0, r.y + r.h / 2.0),
            Some(HubHit::Hotkey(a))
        );
    }
}

#[test]
fn more_and_nested_model_navigation_scroll_clip_and_return() {
    let w = HUB_WIDTH;
    let h = HubLayout::compute(w).height;
    let mut snap = HubSnapshot::default();
    let mut entries = vec![Entry::Header("Providers".into()), Entry::Separator];
    for n in 0..20 {
        entries.push(Entry::Sub {
            title: format!("Service {n}"),
            checked: false,
            entries: vec![
                Entry::Item {
                    title: "Disabled".into(),
                    checked: false,
                    act: None,
                },
                Entry::Item {
                    title: "Switch".into(),
                    checked: true,
                    act: Some(Act::Post(
                        json!({"provider": n}).as_object().unwrap().clone(),
                    )),
                },
            ],
        });
    }
    snap.models = Arc::new(entries);
    snap.navigate(HubHit::MoreMenu);
    assert_eq!(snap.nav.page, HubPage::More);
    let layout = SettingsLayout::compute(w, h, &snap);
    assert_eq!(layout.max_scroll, 0.0);
    assert_eq!(
        layout
            .rows
            .iter()
            .filter(|r| matches!(r.hit, Some(HubHit::Hotkey(_))))
            .count(),
        5
    );
    for row in &layout.rows {
        let r = row.rect;
        assert!(r.y + r.h <= h - 14.0);
        if let Some(hit) = row.hit {
            assert_eq!(
                hit_test_mode(r.x + 10.0, r.y + r.h / 2.0, w, h, &IslandMode::Hub, &snap),
                UpgradedHit::Hub(hit)
            );
        }
    }
    let small = SettingsLayout::compute(w, 320.0, &snap);
    assert!(small.max_scroll > 0.0);
    snap.navigate(HubHit::Models);
    assert_eq!(snap.nav.page, HubPage::Models);
    let layout = SettingsLayout::compute(w, h, &snap);
    assert!(layout.max_scroll > 0.0);
    snap.nav.scroll = layout.max_scroll;
    let layout = SettingsLayout::compute(w, h, &snap);
    assert_eq!(layout.hit_test(20.0, 20.0), Some(HubHit::Back));
    assert_eq!(layout.hit_test(w - 28.0, 20.0), Some(HubHit::Close));
    assert_eq!(layout.hit_test(200.0, 30.0), None);
    let last = layout.hit_test(180.0, h - 25.0).unwrap();
    snap.navigate(last);
    assert_eq!(snap.title(), "Service 19");
    assert!(snap.navigate(HubHit::Model(0)).is_none());
    assert!(matches!(snap.navigate(HubHit::Model(1)),Some(Act::Post(ref j)) if j["provider"]==19));
    snap.navigate(HubHit::Back);
    assert_eq!(snap.nav.scroll, layout.max_scroll);
    snap.navigate(HubHit::Back);
    assert_eq!(snap.nav.page, HubPage::More);
    snap.navigate(HubHit::Back);
    assert_eq!(snap.nav.page, HubPage::Main);
}

#[test]
fn stuck_modifiers_self_heal_via_physical_state_and_win_alt_hotkeys_request_menu_suppress() {
    let mut bindings = Bindings::default();
    let copilot = HotkeySpec::parse("Copilot").unwrap(); // Win+Shift+F23
    let alt_comma = HotkeySpec::parse("Alt+,").unwrap();
    let ctrl_alt_l = HotkeySpec::parse("Ctrl+Alt+L").unwrap();
    let f9 = HotkeySpec::parse("F9").unwrap();
    let rctrl = HotkeySpec::parse("Right Ctrl").unwrap();
    bindings.bind(HotkeyAction::Listen, alt_comma).unwrap();
    bindings.bind(HotkeyAction::Quick, copilot).unwrap();
    bindings.bind(HotkeyAction::AlwaysListen, ctrl_alt_l).unwrap();
    bindings.bind(HotkeyAction::Stop, f9).unwrap();
    bindings.bind(HotkeyAction::Panel, rctrl).unwrap();

    // 1. Win/Alt combinations request menu suppression on press (not release); pure Ctrl/F-keys do not
    assert!(needs_menu_suppress(HotkeyAction::Quick, true, bindings));
    assert!(!needs_menu_suppress(HotkeyAction::Quick, false, bindings));
    assert!(needs_menu_suppress(HotkeyAction::Listen, true, bindings));
    assert!(needs_menu_suppress(HotkeyAction::AlwaysListen, true, bindings));
    assert!(!needs_menu_suppress(HotkeyAction::Stop, true, bindings));
    assert!(!needs_menu_suppress(HotkeyAction::Panel, true, bindings));

    // 2. Missed KEYUP across lock screen / UAC leaves LCtrl (0xA2) and Listen (Alt+,) stuck
    let mut edges = KeyEdges::new();
    assert_eq!(edges.route(0xA2, true, false, bindings), Route::Pass);
    assert_ne!(edges.modifiers() & MOD_CONTROL, 0);
    assert_eq!(edges.route(0xA4, true, false, bindings), Route::Pass);
    // Clear LCtrl only logically? Keep both LCtrl and LAlt stuck, also bind Listen via LAlt+,
    let mut edges2 = KeyEdges::new();
    assert_eq!(edges2.route(0xA4, true, false, bindings), Route::Pass);
    assert_eq!(
        edges2.route(VK_OEM_COMMA, true, false, bindings),
        Route::Action(HotkeyAction::Listen, true)
    );
    // Simulate lock screen / UAC swallowing all KEYUPs: physical state says nothing is down
    let healed_mods = edges.reconcile_physical(0x41, |_| false);
    assert!(healed_mods.is_empty());
    assert_eq!(
        edges.modifiers(),
        0,
        "stale LCtrl/LAlt modifiers must self-heal to 0 when physical keys are up"
    );

    let healed_listen = edges2.reconcile_physical(0x41, |_| false);
    assert_eq!(healed_listen, vec![HotkeyAction::Listen]);
    assert_eq!(edges2.modifiers(), 0);
    // Subsequent Alt+, hotkey works cleanly after self-healing
    assert_eq!(edges2.route(0xA4, true, false, bindings), Route::Pass);
    assert_eq!(
        edges2.route(VK_OEM_COMMA, true, false, bindings),
        Route::Action(HotkeyAction::Listen, true)
    );
}

#[test]
fn asr_backend_settings_roundtrip_legacy_compat_and_hit_testing() {
    // Legacy settings.json without asr_backend or custom_stt_* fields defaults safely to XAsrOffline
    let legacy = Settings::of(&json!({"always_listen": true}));
    assert_eq!(legacy.asr_backend, AsrBackend::XAsrOffline);
    assert_eq!(legacy.asr_backend.cli_mode(), "xasr-offline");
    assert_eq!(legacy.qwen_idle_policy, kalino_agent::settings::QwenIdlePolicy::OffloadToRam);
    assert_eq!(legacy.qwen_idle_mins, 5);
    assert!(legacy.custom_stt_url.is_empty());
    assert!(legacy.custom_stt_model.is_empty());
    assert!(legacy.custom_stt_key.is_empty());

    // Qwen idle policy & timeout minutes roundtrip cleanly
    for (policy, expected) in [
        (kalino_agent::settings::QwenIdlePolicy::KeepInVram, "keep"),
        (kalino_agent::settings::QwenIdlePolicy::OffloadToRam, "ram"),
        (kalino_agent::settings::QwenIdlePolicy::FullUnload, "unload"),
    ] {
        let mut s = legacy.clone();
        s.qwen_idle_policy = policy;
        s.qwen_idle_mins = 10;
        let encoded = s.json();
        assert_eq!(encoded["qwen_idle_policy"], expected);
        assert_eq!(encoded["qwen_idle_mins"], 10);
        let decoded = Settings::of(&encoded);
        assert_eq!(decoded.qwen_idle_policy, policy);
        assert_eq!(decoded.qwen_idle_mins, 10);
    }
    assert_eq!(kalino_agent::settings::next_qwen_idle_mins(3), 5);
    assert_eq!(kalino_agent::settings::next_qwen_idle_mins(5), 10);
    assert_eq!(kalino_agent::settings::next_qwen_idle_mins(10), 3);

    // When Qwen3 GPU is not selected, Qwen idle VRAM controls stay hidden
    let mut off_snap = HubSnapshot::default();
    off_snap.nav.page = HubPage::More;
    off_snap.asr_backend = AsrBackend::XAsrOffline;
    let off_layout = SettingsLayout::compute(HUB_WIDTH, HUB_MAX_HEIGHT, &off_snap);
    assert!(off_layout.qwen_idle_segs.is_none());
    assert!(off_layout.rows.iter().all(|r| r.hit != Some(HubHit::CycleQwenIdleMins)));

    // When Qwen3 GPU is selected in More settings, Qwen idle VRAM controls appear and hit-test cleanly
    let mut q_snap = HubSnapshot::default();
    q_snap.nav.page = HubPage::More;
    q_snap.asr_backend = AsrBackend::Qwen3Torch;
    let q_layout = SettingsLayout::compute(HUB_WIDTH, HUB_MAX_HEIGHT, &q_snap);
    let regular = SettingsLayout::compute(HUB_WIDTH, HubLayout::compute(HUB_WIDTH).height, &q_snap);
    assert_eq!(regular.max_scroll, 0.0);
    for row in &regular.rows {
        if let Some(hit) = row.hit {
            let r = row.rect;
            assert_eq!(regular.hit_test(r.x + r.w / 2.0, r.y + r.h / 2.0), Some(hit));
        }
    }
    assert_eq!(secondary_label("2x Right Shift", false, false), "2x Right Shift");
    assert!(secondary_label("3x Ctrl+Alt+Shift+Win+Backspace", false, false).len() <= 17);
    let q_segs = q_layout.qwen_idle_segs.expect("Qwen idle VRAM picker visible when Qwen3 selected");
    for (policy, r) in q_segs {
        let hit = q_layout.hit_test(r.x + r.w * 0.5, r.y + r.h * 0.5);
        assert_eq!(hit, Some(HubHit::QwenIdlePolicy(policy)));
        assert_eq!(action_for_hit(hit.unwrap(), &q_snap), HubAction::SetQwenIdlePolicy(policy));
    }
    let mins_row = q_layout.rows.iter().find(|r| r.hit == Some(HubHit::CycleQwenIdleMins)).expect("idle mins row");
    assert_eq!(
        q_layout.hit_test(mins_row.rect.x + 12.0, mins_row.rect.y + mins_row.rect.h * 0.5),
        Some(HubHit::CycleQwenIdleMins)
    );

    // All 4 ASR backends roundtrip cleanly through JSON
    for (backend, expected) in [
        (AsrBackend::XAsrStream, "xasr-stream"),
        (AsrBackend::XAsrOffline, "xasr-offline"),
        (AsrBackend::Qwen3Torch, "qwen3-torch"),
        (AsrBackend::CustomApi, "custom-api"),
    ] {
        let mut s = legacy.clone();
        s.asr_backend = backend;
        let encoded = s.json();
        assert_eq!(encoded["asr_backend"], expected);
        assert_eq!(Settings::of(&encoded).asr_backend, backend);
    }

    // Custom STT API fields serialize, roundtrip, and mask secrets for UI display
    let mut custom = legacy.clone();
    custom.asr_backend = AsrBackend::CustomApi;
    custom.custom_stt_url = "https://api.openai.com/v1".into();
    custom.custom_stt_model = "whisper-1".into();
    custom.custom_stt_key = "sk-super-secret-token-123456".into();
    let encoded = custom.json();
    let decoded = Settings::of(&encoded);
    assert_eq!(decoded, custom);
    let masked = mask_api_key(&decoded.custom_stt_key);
    assert!(!masked.contains("super-secret"), "API key must never leak in UI: {masked}");
    assert!(masked.starts_with("sk-"), "masked key should keep short prefix: {masked}");
    let summary = custom_stt_summary(
        &decoded.custom_stt_url,
        &decoded.custom_stt_model,
        &decoded.custom_stt_key,
    );
    assert!(summary.contains("api.openai.com/v1"));
    assert!(summary.contains("whisper-1"));
    assert!(!summary.contains("super-secret"));

    // Control Center More page renders 4-segment ASR picker + ConfigureCustomStt hit row
    let w = HUB_WIDTH;
    let h = HubLayout::compute(w).height;
    let mut snap = HubSnapshot::default();
    snap.asr_backend = AsrBackend::CustomApi;
    snap.custom_stt_url = decoded.custom_stt_url;
    snap.custom_stt_model = decoded.custom_stt_model;
    snap.custom_stt_key = decoded.custom_stt_key;
    snap.navigate(HubHit::MoreMenu);
    let layout = SettingsLayout::compute(w, h, &snap);
    let segs = layout.asr_segs.expect("More page must expose 4 ASR backend segments");
    assert_eq!(segs.len(), 4);
    for (backend, r) in segs {
        let hit = hit_test_mode(r.x + r.w * 0.5, r.y + r.h * 0.5, w, h, &IslandMode::Hub, &snap);
        assert_eq!(hit, UpgradedHit::Hub(HubHit::AsrBackend(backend)));
        assert_eq!(
            action_for_hit(HubHit::AsrBackend(backend), &snap),
            HubAction::SetAsrBackend(backend)
        );
    }
    let cfg_row = layout
        .rows
        .iter()
        .find(|row| row.hit == Some(HubHit::ConfigureCustomStt))
        .expect("More page must include ConfigureCustomStt row");
    assert!(!cfg_row.title.contains("super-secret"));
    let cfg_hit = hit_test_mode(
        cfg_row.rect.x + cfg_row.rect.w * 0.5,
        cfg_row.rect.y + cfg_row.rect.h * 0.5,
        w,
        h,
        &IslandMode::Hub,
        &snap,
    );
    assert_eq!(cfg_hit, UpgradedHit::Hub(HubHit::ConfigureCustomStt));
    assert_eq!(
        action_for_hit(HubHit::ConfigureCustomStt, &snap),
        HubAction::ConfigureCustomStt
    );

    // Every global hotkey row exposes a separate secondary-hotkey capsule beside the primary row
    let alt_btns = layout
        .hotkey_alt_btns
        .expect("More page must include secondary hotkey buttons");
    assert_eq!(alt_btns.len(), 5);
    for (act, alt_rect) in alt_btns {
        let primary_row = layout
            .rows
            .iter()
            .find(|r| r.hit == Some(HubHit::Hotkey(act)))
            .expect("primary hotkey row");
        assert!(
            primary_row.rect.x + primary_row.rect.w < alt_rect.x,
            "primary row must not overlap secondary capsule"
        );
        assert_eq!(
            layout.hit_test(alt_rect.x + alt_rect.w * 0.5, alt_rect.y + alt_rect.h * 0.5),
            Some(HubHit::HotkeyAlt(act))
        );
        assert_eq!(
            action_for_hit(HubHit::HotkeyAlt(act), &snap),
            HubAction::EditHotkeyAlt(act)
        );
    }
}

#[test]
fn place_migrates_legacy_settings_non_destructively() {
    let base = std::env::temp_dir().join(format!("skyvox-migrate-test-{}", std::process::id()));
    let legacy = base.join("Kalino");
    let target = base.join("SkyVox");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&legacy).unwrap();
    let legacy_file = legacy.join("settings.json");
    std::fs::write(&legacy_file, br#"{"always_listen":false,"mouse_guard":"strict"}"#).unwrap();

    assert!(kalino_agent::place::migrate_legacy_settings(&target, &legacy));
    assert!(legacy_file.is_file(), "legacy settings.json must never be deleted");
    let migrated = Settings::load(&target.join("settings.json"));
    assert_eq!(migrated.always, Some(false));
    assert_eq!(migrated.mouse_guard, MouseGuard::Strict);
    // Second run is a no-op and never overwrites newer target settings
    assert!(!kalino_agent::place::migrate_legacy_settings(&target, &legacy));
    let _ = std::fs::remove_dir_all(&base);
}
