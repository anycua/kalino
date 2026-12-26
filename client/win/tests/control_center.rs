use kalino_agent::hotkey::*;
use kalino_agent::island::hub::*;
use kalino_agent::island::tokens::HUB_WIDTH;
use kalino_agent::island::{hit_test_mode, IslandMode, UpgradedHit};
use kalino_agent::model_menu::{Act, Entry};
use kalino_agent::motion::MouseGuard;
use kalino_agent::settings::Settings;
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
            vk: VK_F23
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
