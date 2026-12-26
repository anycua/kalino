use kalino_agent::hotkey::{
    format_modifiers, is_modifier_vk, HotkeyAction, HotkeyConfig, HotkeyError, HotkeySpec,
    DEFAULT_LISTEN, DEFAULT_PANEL, DEFAULT_STOP, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
    VK_ESCAPE, VK_F1, VK_F11, VK_F12, VK_INSERT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5,
    VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_SPACE,
};
use kalino_agent::keys::Modifier;
use kalino_agent::settings::Settings;
use serde_json::json;

#[test]
fn parses_and_formats_default_hotkeys_roundtrip() {
    let listen = HotkeySpec::parse(DEFAULT_LISTEN).unwrap();
    assert_eq!(listen.mods, MOD_CONTROL | MOD_ALT);
    assert_eq!(listen.vk, VK_SPACE);
    assert_eq!(listen.format(), "Ctrl+Alt+Space");

    let stop = HotkeySpec::parse(DEFAULT_STOP).unwrap();
    assert_eq!(stop.mods, MOD_CONTROL | MOD_ALT);
    assert_eq!(stop.vk, VK_ESCAPE);
    assert_eq!(stop.format(), "Ctrl+Alt+Esc");

    let panel = HotkeySpec::parse(DEFAULT_PANEL).unwrap();
    assert_eq!(panel.mods, MOD_CONTROL | MOD_ALT);
    assert_eq!(panel.vk, 'K' as u32);
    assert_eq!(panel.format(), "Ctrl+Alt+K");

    // Case-insensitive & alias normalization
    let alias = HotkeySpec::parse("  shift + control + option + escape ").unwrap();
    assert_eq!(alias.mods, MOD_CONTROL | MOD_ALT | MOD_SHIFT);
    assert_eq!(alias.vk, VK_ESCAPE);
    assert_eq!(alias.format(), "Ctrl+Alt+Shift+Esc");
    assert_eq!(HotkeySpec::parse(&alias.format()).unwrap(), alias);
}

#[test]
fn rejects_bare_esc_bare_modifiers_and_blacklisted_keys() {
    assert_eq!(HotkeySpec::parse(""), Err(HotkeyError::Empty));
    assert_eq!(HotkeySpec::parse("   "), Err(HotkeyError::Empty));

    // Bare Esc
    assert_eq!(HotkeySpec::parse("Esc"), Err(HotkeyError::BareEscape));
    assert_eq!(HotkeySpec::parse("escape"), Err(HotkeyError::BareEscape));
    assert_eq!(HotkeySpec::new(0, VK_ESCAPE), Err(HotkeyError::BareEscape));

    // Bare modifiers
    assert_eq!(HotkeySpec::parse("Ctrl"), Err(HotkeyError::ModifierOnly));
    assert_eq!(HotkeySpec::parse("Ctrl+Alt"), Err(HotkeyError::ModifierOnly));
    assert_eq!(HotkeySpec::parse("Win+Shift"), Err(HotkeyError::ModifierOnly));
    assert_eq!(HotkeySpec::new(MOD_CONTROL, 0x11), Err(HotkeyError::ModifierOnly));

    // Reserved F12 (bare or modified)
    assert!(matches!(HotkeySpec::parse("F12"), Err(HotkeyError::ReservedKey(_))));
    assert!(matches!(HotkeySpec::parse("Ctrl+Alt+F12"), Err(HotkeyError::ReservedKey(_))));
    assert!(matches!(HotkeySpec::new(MOD_CONTROL, VK_F12), Err(HotkeyError::ReservedKey(_))));

    // System reserved combinations
    assert!(matches!(HotkeySpec::parse("Ctrl+Alt+Delete"), Err(HotkeyError::ReservedKey(_))));
    assert!(matches!(HotkeySpec::parse("Alt+Tab"), Err(HotkeyError::ReservedKey(_))));
    assert!(matches!(HotkeySpec::parse("Alt+F4"), Err(HotkeyError::ReservedKey(_))));
    assert!(matches!(HotkeySpec::parse("Win+L"), Err(HotkeyError::ReservedKey(_))));

    // Needs Ctrl / Alt / Win (bare keys or Shift-only rejected)
    assert_eq!(HotkeySpec::parse("K"), Err(HotkeyError::NeedsModifier));
    assert_eq!(HotkeySpec::parse("Shift+K"), Err(HotkeyError::NeedsModifier));
    assert_eq!(HotkeySpec::parse("Space"), Err(HotkeyError::NeedsModifier));

    // Multiple non-modifier keys or unknown tokens
    assert_eq!(HotkeySpec::parse("Ctrl+A+B"), Err(HotkeyError::MultipleKeys));
    assert!(matches!(HotkeySpec::parse("Ctrl+Alt+NotAKey"), Err(HotkeyError::UnknownToken(_))));
}

#[test]
fn matches_injected_combos_and_held_keys_to_prevent_self_trigger() {
    let stop = HotkeySpec::parse("Ctrl+Alt+Esc").unwrap();
    assert!(stop.matches_combo(&[Modifier::Control, Modifier::Alt], &[0x1B]));
    assert!(!stop.matches_combo(&[Modifier::Control], &[0x1B]));
    assert!(!stop.matches_combo(&[Modifier::Control, Modifier::Alt, Modifier::Shift], &[0x1B]));
    assert!(!stop.matches_combo(&[Modifier::Control, Modifier::Alt], &[0x20]));

    // Individual key_down sequence with held modifiers
    assert!(stop.matches_vk_with_held(&[0x11, 0x12], 0x1B));
    assert!(stop.matches_vk_with_held(&[0xA2, 0xA5], 0x1B)); // left ctrl + right alt
    assert!(!stop.matches_vk_with_held(&[0x11], 0x1B));

    let win_hk = HotkeySpec::parse("Win+Alt+F9").unwrap();
    assert_eq!(win_hk.mods, MOD_WIN | MOD_ALT);
    assert!(win_hk.matches_combo(&[Modifier::Win, Modifier::Alt], &[0x78]));
}

#[test]
fn settings_hotkeys_backward_compatible_and_detects_conflicts() {
    // Legacy settings without `hotkeys` field get safe defaults
    let legacy = Settings::of(&json!({"panel": false}));
    assert_eq!(legacy.hotkeys, HotkeyConfig::default());
    assert_eq!(legacy.panel, Some(false));
    assert!(!legacy.shows_panel());

    // Missing `panel` defaults to hidden (pure Dynamic Island mode)
    let fresh = Settings::of(&json!({}));
    assert_eq!(fresh.panel, None);
    assert!(!fresh.shows_panel());

    // Invalid entry falls back to default while valid custom entries are preserved & normalized
    let custom = Settings::of(&json!({
        "hotkeys": {
            "listen": "ctrl + shift + f8",
            "stop": "F12",
            "panel": "alt+win+p"
        }
    }));
    assert_eq!(custom.hotkeys.listen, "Ctrl+Shift+F8");
    assert_eq!(custom.hotkeys.stop, DEFAULT_STOP);
    assert_eq!(custom.hotkeys.panel, "Alt+Win+P");

    let serialized = custom.json();
    let reloaded = Settings::of(&serialized);
    assert_eq!(reloaded.hotkeys, custom.hotkeys);

    // Duplicate detection
    let dup = HotkeyConfig {
        listen: "Ctrl+Alt+K".into(),
        stop: DEFAULT_STOP.into(),
        panel: "Ctrl+Alt+K".into(),
        quick: kalino_agent::hotkey::DEFAULT_QUICK.into(),
        ..HotkeyConfig::default()
    };
    assert_eq!(dup.conflicts(), vec![(HotkeyAction::Listen, HotkeyAction::Panel)]);
}

#[test]
fn allows_standalone_function_keys_pause_insert_and_shift_fn_keys() {
    for n in 1..=11 {
        let name = format!("F{n}");
        let spec = HotkeySpec::parse(&name).unwrap();
        assert_eq!(spec.mods, 0);
        assert_eq!(spec.vk, VK_F1 + (n - 1));
        assert_eq!(spec.format(), name);

        let shifted_name = format!("Shift+F{n}");
        let shifted = HotkeySpec::parse(&shifted_name).unwrap();
        assert_eq!(shifted.mods, MOD_SHIFT);
        assert_eq!(shifted.vk, VK_F1 + (n - 1));
        assert_eq!(shifted.format(), shifted_name);
    }

    let pause = HotkeySpec::parse("Pause").unwrap();
    assert_eq!(pause.mods, 0);
    assert_eq!(pause.vk, VK_PAUSE);
    assert_eq!(pause.format(), "Pause");
    assert_eq!(HotkeySpec::parse("pausebreak").unwrap(), pause);

    let insert = HotkeySpec::parse("Insert").unwrap();
    assert_eq!(insert.mods, 0);
    assert_eq!(insert.vk, VK_INSERT);
    assert_eq!(insert.format(), "Insert");
    assert_eq!(HotkeySpec::parse("ins").unwrap(), insert);

    // Standalone function keys still match self-trigger guards cleanly.
    let f8 = HotkeySpec::parse("F8").unwrap();
    assert!(f8.matches_combo(&[], &[0x77]));
    assert!(!f8.matches_combo(&[Modifier::Control], &[0x77]));
    assert!(f8.matches_vk_with_held(&[], 0x77));
    assert!(!f8.matches_vk_with_held(&[0x11], 0x77));

    // Persisted settings accept and preserve standalone bindings.
    let loaded = Settings::of(&json!({
        "hotkeys": {
            "listen": "f8",
            "stop": "pause",
            "panel": "shift+f9"
        }
    }));
    assert_eq!(loaded.hotkeys.listen, "F8");
    assert_eq!(loaded.hotkeys.stop, "Pause");
    assert_eq!(loaded.hotkeys.panel, "Shift+F9");
}

#[test]
fn allows_oem_symbol_combos_and_rejects_unsafe_bare_or_shift_keys() {
    let oem_cases = [
        ("Ctrl+`", MOD_CONTROL, VK_OEM_3),
        ("Alt+-", MOD_ALT, VK_OEM_MINUS),
        ("Ctrl+=", MOD_CONTROL, VK_OEM_PLUS),
        ("Ctrl+Shift+[", MOD_CONTROL | MOD_SHIFT, VK_OEM_4),
        ("Alt+]", MOD_ALT, VK_OEM_6),
        ("Ctrl+;", MOD_CONTROL, VK_OEM_1),
        ("Alt+'", MOD_ALT, VK_OEM_7),
        ("Ctrl+,", MOD_CONTROL, VK_OEM_COMMA),
        ("Win+.", MOD_WIN, VK_OEM_PERIOD),
        ("Alt+/", MOD_ALT, VK_OEM_2),
        ("Ctrl+\\", MOD_CONTROL, VK_OEM_5),
    ];
    for (text, mods, vk) in oem_cases {
        let spec = HotkeySpec::parse(text).unwrap_or_else(|e| panic!("failed to parse {text}: {e}"));
        assert_eq!(spec.mods, mods);
        assert_eq!(spec.vk, vk);
        assert_eq!(spec.format(), text);
        assert_eq!(HotkeySpec::parse(&spec.format()).unwrap(), spec);
    }

    // Bare typing/OEM/navigation keys and Shift + typing/OEM/Insert/Esc remain rejected.
    for rejected in [
        "A",
        "0",
        "Space",
        "`",
        "-",
        "=",
        "[",
        "Shift+A",
        "Shift+0",
        "Shift+Space",
        "Shift+`",
        "Shift+Insert",
        "Shift+Esc",
    ] {
        assert_eq!(
            HotkeySpec::parse(rejected),
            Err(HotkeyError::NeedsModifier),
            "expected NeedsModifier for {rejected}"
        );
    }

    // F12 remains strictly forbidden even with Shift.
    assert!(matches!(HotkeySpec::parse("Shift+F12"), Err(HotkeyError::ReservedKey(_))));
}

#[test]
fn from_key_event_builds_validates_and_checks_conflicts() {
    // Standalone F8 / Pause / Insert
    let f8 = HotkeySpec::from_key_event(VK_F1 + 7, false, false, false, false).unwrap();
    assert_eq!(f8.format(), "F8");

    let f11 = HotkeySpec::from_key_event(VK_F11, false, false, true, false).unwrap();
    assert_eq!(f11.format(), "Shift+F11");

    let pause = HotkeySpec::from_key_event(VK_PAUSE, false, false, false, false).unwrap();
    assert_eq!(pause.format(), "Pause");

    let ins = HotkeySpec::from_key_event(VK_INSERT, false, false, false, false).unwrap();
    assert_eq!(ins.format(), "Insert");

    // Modified combos including OEM and Alt+Q / Ctrl+Shift+Space
    let alt_q = HotkeySpec::from_key_event('Q' as u32, false, true, false, false).unwrap();
    assert_eq!(alt_q.format(), "Alt+Q");

    let ctrl_shift_space = HotkeySpec::from_key_event(VK_SPACE, true, false, true, false).unwrap();
    assert_eq!(ctrl_shift_space.format(), "Ctrl+Shift+Space");

    let ctrl_backtick = HotkeySpec::from_key_event(VK_OEM_3, true, false, false, false).unwrap();
    assert_eq!(ctrl_backtick.format(), "Ctrl+`");

    let ctrl_alt_esc = HotkeySpec::from_key_event(VK_ESCAPE, true, true, false, false).unwrap();
    assert_eq!(ctrl_alt_esc.format(), "Ctrl+Alt+Esc");

    // Rejected key events
    assert_eq!(
        HotkeySpec::from_key_event(VK_ESCAPE, false, false, false, false),
        Err(HotkeyError::BareEscape)
    );
    assert!(matches!(
        HotkeySpec::from_key_event(VK_F12, false, false, false, false),
        Err(HotkeyError::ReservedKey(_))
    ));
    assert!(matches!(
        HotkeySpec::from_key_event(VK_F12, true, false, false, false),
        Err(HotkeyError::ReservedKey(_))
    ));
    assert_eq!(
        HotkeySpec::from_key_event('A' as u32, false, false, false, false),
        Err(HotkeyError::NeedsModifier)
    );
    assert_eq!(
        HotkeySpec::from_key_event('A' as u32, false, false, true, false),
        Err(HotkeyError::NeedsModifier)
    );
    assert_eq!(
        HotkeySpec::from_key_event(0x11, true, false, false, false),
        Err(HotkeyError::ModifierOnly)
    );
    assert_eq!(
        HotkeySpec::from_key_event(0x5B, false, false, false, true),
        Err(HotkeyError::ModifierOnly)
    );
    // Unsupported virtual key (CapsLock 0x14)
    assert!(matches!(
        HotkeySpec::from_key_event(0x14, true, false, false, false),
        Err(HotkeyError::UnknownToken(_))
    ));

    // Modifier helpers
    assert!(is_modifier_vk(0x11));
    assert!(is_modifier_vk(0xA4));
    assert!(!is_modifier_vk(VK_F1));
    assert_eq!(format_modifiers(true, true, false, false), "Ctrl+Alt");
    assert_eq!(format_modifiers(false, false, true, true), "Shift+Win");

    // Conflict detection against sibling actions (never conflicts with self)
    let cfg = HotkeyConfig {
        listen: "F8".into(),
        stop: "Pause".into(),
        panel: "Alt+Q".into(),
        quick: "Ctrl+Alt+Enter".into(),
        ..HotkeyConfig::default()
    };
    assert_eq!(cfg.conflict_for(HotkeyAction::Listen, f8), None);
    assert_eq!(cfg.conflict_for(HotkeyAction::Panel, f8), Some(HotkeyAction::Listen));
    assert_eq!(cfg.conflict_for(HotkeyAction::Listen, pause), Some(HotkeyAction::Stop));
    assert_eq!(cfg.conflict_for(HotkeyAction::Stop, alt_q), Some(HotkeyAction::Panel));
    assert_eq!(cfg.conflict_for(HotkeyAction::Stop, ins), None);
}

#[test]
fn dual_hotkeys_and_multitap_parse_route_and_persist() {
    use kalino_agent::hotkey::{
        needs_menu_suppress, Bindings, HotkeySlot, KeyEdges, Route, VK_LCONTROL, VK_LMENU,
        VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
    };

    // 1. Multi-tap parsing, validation, and formatting (2x / 3x on all 8 physical modifiers & combos)
    for (raw, expected_vk, expected_taps, canonical) in [
        ("2x Left Ctrl", VK_LCONTROL, 2, "2x Left Ctrl"),
        ("double rctrl", VK_RCONTROL, 2, "2x Right Ctrl"),
        ("2× Left Shift", VK_LSHIFT, 2, "2x Left Shift"),
        ("3x Right Shift", VK_RSHIFT, 3, "3x Right Shift"),
        ("2x Left Alt", VK_LMENU, 2, "2x Left Alt"),
        ("3x Right Alt", VK_RMENU, 3, "3x Right Alt"),
        ("2x Left Win", VK_LWIN, 2, "2x Left Win"),
        ("2x Right Win", VK_RWIN, 2, "2x Right Win"),
        ("2x F8", 0x77, 2, "2x F8"),
        ("3x Alt+,", VK_OEM_COMMA, 3, "3x Alt+,"),
    ] {
        let spec = HotkeySpec::parse(raw).unwrap_or_else(|e| panic!("failed to parse {raw}: {e}"));
        assert_eq!(spec.vk, expected_vk);
        assert_eq!(spec.taps, expected_taps);
        assert_eq!(spec.format(), canonical);
        assert_eq!(HotkeySpec::parse(&spec.format()).unwrap(), spec);
    }
    // Single-tap left modifiers remain rejected, and bare typing letters remain rejected even on 2x
    assert_eq!(HotkeySpec::parse("Left Ctrl"), Err(HotkeyError::ModifierOnly));
    assert_eq!(HotkeySpec::parse("Left Shift"), Err(HotkeyError::ModifierOnly));
    assert_eq!(HotkeySpec::parse("2x A"), Err(HotkeyError::NeedsModifier));
    assert!(matches!(HotkeySpec::parse("2x F12"), Err(HotkeyError::ReservedKey(_))));

    // 2. Dual-slot settings persistence (both hotkeys_alt map and array syntax) + cross-slot conflicts
    let s = Settings::of(&json!({
        "hotkeys": {
            "listen": "Ctrl+Alt+Space",
            "quick": ["Ctrl+Alt+Enter", "2x Left Shift"]
        },
        "hotkeys_alt": {
            "listen": "2x Right Ctrl",
            "stop": "3x Left Ctrl"
        }
    }));
    assert_eq!(s.hotkeys.get_slot(HotkeyAction::Listen, HotkeySlot::Primary), "Ctrl+Alt+Space");
    assert_eq!(s.hotkeys.get_slot(HotkeyAction::Listen, HotkeySlot::Secondary), "2x Right Ctrl");
    assert_eq!(s.hotkeys.get_slot(HotkeyAction::Quick, HotkeySlot::Secondary), "2x Left Shift");
    assert_eq!(s.hotkeys.get_slot(HotkeyAction::Stop, HotkeySlot::Secondary), "3x Left Ctrl");
    let reloaded = Settings::of(&s.json());
    assert_eq!(reloaded.hotkeys, s.hotkeys);

    let dbl_rctrl = HotkeySpec::parse("2x Right Ctrl").unwrap();
    assert_eq!(
        s.hotkeys.conflict_for_slot(HotkeyAction::Panel, HotkeySlot::Primary, dbl_rctrl),
        Some((HotkeyAction::Listen, HotkeySlot::Secondary))
    );
    assert_eq!(
        s.hotkeys.conflict_for_slot(HotkeyAction::Listen, HotkeySlot::Primary, dbl_rctrl),
        Some((HotkeyAction::Listen, HotkeySlot::Secondary))
    );

    // 3. Bindings 10-slot atomic pack/unpack & dual-trigger routing
    let mut b = Bindings::default();
    b.bind_slot(HotkeyAction::Listen, HotkeySlot::Primary, HotkeySpec::parse("Alt+,").unwrap()).unwrap();
    b.bind_slot(HotkeyAction::Listen, HotkeySlot::Secondary, dbl_rctrl).unwrap();
    b.bind_slot(HotkeyAction::Stop, HotkeySlot::Secondary, HotkeySpec::parse("3x Left Ctrl").unwrap()).unwrap();
    b.bind_slot(HotkeyAction::Panel, HotkeySlot::Secondary, HotkeySpec::parse("2x Left Alt").unwrap()).unwrap();
    let unpacked = Bindings::unpack(b.pack());
    assert_eq!(unpacked, b);
    assert!(needs_menu_suppress(HotkeyAction::Panel, true, unpacked));

    // 4. KeyEdges multi-tap state machine: normal Ctrl+C never triggers; 2x within 380ms triggers; >380ms resets
    let mut edges = KeyEdges::new();
    // Normal Left Ctrl + C chord must pass cleanly and never count as a tap
    assert_eq!(edges.route_at(VK_LCONTROL, true, 1000, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at('C' as u32, true, 1040, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at('C' as u32, false, 1080, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_LCONTROL, false, 1120, false, unpacked), Route::Pass);
    // Single tap + slow second tap (>380ms) must not trigger 2x Right Ctrl
    assert_eq!(edges.route_at(VK_RCONTROL, true, 2000, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_RCONTROL, false, 2060, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_RCONTROL, true, 2500, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_RCONTROL, false, 2560, false, unpacked), Route::Pass);
    // Forward the physical modifier; only commit a hold after the chord grace period.
    assert_eq!(edges.route_at(VK_RCONTROL, true, 3000, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_RCONTROL, false, 3050, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_RCONTROL, true, 3220, false, unpacked), Route::Pass);
    assert_eq!(edges.pending_listen(), Some((VK_RCONTROL, 3220)));
    assert_eq!(edges.begin_hold(true), Some(3220));
    assert_eq!(edges.route_at(VK_RCONTROL, false, 3550, false, unpacked), Route::ModifierReleased(HotkeyAction::Listen));
    // Primary Alt+, still triggers Listen independently
    assert_eq!(edges.route_at(VK_LMENU, true, 4000, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_OEM_COMMA, true, 4030, false, unpacked), Route::Action(HotkeyAction::Listen, true));
    assert_eq!(edges.route_at(VK_OEM_COMMA, false, 4100, false, unpacked), Route::Action(HotkeyAction::Listen, false));
    assert_eq!(edges.route_at(VK_LMENU, false, 4120, false, unpacked), Route::Pass);
    // Quick triple-tap Left Ctrl triggers Stop on the third clean release.
    assert_eq!(edges.route_at(VK_LCONTROL, true, 5000, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_LCONTROL, false, 5050, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_LCONTROL, true, 5180, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_LCONTROL, false, 5230, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_LCONTROL, true, 5360, false, unpacked), Route::Pass);
    assert_eq!(edges.route_at(VK_LCONTROL, false, 5410, false, unpacked), Route::ModifierTap(HotkeyAction::Stop, 5360));
}

#[test]
fn multi_tap_prefixes_and_modifier_chords_are_exclusive() {
    use kalino_agent::hotkey::*;
    let mut b = Bindings::default();
    let dbl = HotkeySpec::parse("2x Right Ctrl").unwrap();
    b.bind(HotkeyAction::Listen, dbl).unwrap();
    for key in ["Right Ctrl", "3x Right Ctrl"] {
        let spec = HotkeySpec::parse(key).unwrap();
        assert_eq!(b.bind(HotkeyAction::Stop, spec), Err(HotkeyAction::Listen));
        let cfg = HotkeyConfig { listen_alt: key.into(), ..Default::default() };
        assert_eq!(cfg.conflict_for(HotkeyAction::Quick, dbl), Some(HotkeyAction::Listen));
    }
    let mut keys = KeyEdges::new();
    for (vk, down, t) in [(VK_RCONTROL,true,1), (VK_RCONTROL,false,2), (VK_RCONTROL,true,3),
        (0x43,true,4), (0x43,false,5), (VK_RCONTROL,false,6)] {
        assert_eq!(keys.route_at(vk,down,t,false,b), Route::Pass);
    }
    assert_eq!(keys.begin_hold(true), None);
    for vk in PHYSICAL_MODIFIER_VKS {
        let mut b = Bindings::default();
        b.bind(HotkeyAction::Listen, HotkeySpec::new_taps(0, vk, 2).unwrap()).unwrap();
        let mut keys = KeyEdges::new();
        for (down, t) in [(true,u32::MAX-100), (true,u32::MAX-60), (false,u32::MAX-20), (true,10)] {
            assert_eq!(keys.route_at(vk,down,t,false,b), Route::Pass);
        }
        assert_eq!(keys.route_at(vk,false,60,false,b), Route::ModifierTap(HotkeyAction::Listen,10));
        assert_eq!(keys.begin_hold(true), None);
    }
}

#[test]
fn triple_chord_and_capture_use_the_same_up_to_down_window() {
    use kalino_agent::hotkey::*;
    let mut b = Bindings::default();
    let spec = HotkeySpec::parse("3x Ctrl+F8").unwrap();
    b.bind(HotkeyAction::Quick, spec).unwrap();
    for recording in [true, false] {
        let mut keys = KeyEdges::new();
        for n in 0..3 {
            let t = n * 480;
            keys.route_at(VK_LCONTROL,true,t,recording,b);
            let press = keys.route_at(spec.vk,true,t+10,recording,b);
            if recording {
                assert_eq!(press, Route::Record(HotkeySpec { taps: n as u8+1, ..spec }));
            } else if n == 2 {
                assert_eq!(press, Route::Action(HotkeyAction::Quick,true));
            } else {
                assert_eq!(press, Route::Pass);
            }
            keys.route_at(spec.vk,false,t+110,recording,b);
            keys.route_at(VK_LCONTROL,false,t+120,recording,b);
        }
    }
    assert!(suppress_for_key(VK_LWIN,0));
    assert!(!suppress_for_key(VK_RCONTROL,0));
}

#[test]
fn overlapping_slots_and_lost_releases_do_not_leave_listening_on() {
    use kalino_agent::hotkey::*;
    let mut b = Bindings::default();
    b.bind(HotkeyAction::Listen, HotkeySpec::parse("F8").unwrap()).unwrap();
    b.bind_slot(HotkeyAction::Listen, HotkeySlot::Secondary, HotkeySpec::parse("F9").unwrap()).unwrap();
    let mut keys = KeyEdges::new();
    assert_eq!(keys.route(0x77, true, false, b), Route::Action(HotkeyAction::Listen, true));
    assert_eq!(keys.route(0x78, true, false, b), Route::Consume);
    assert_eq!(keys.route(0x78, false, false, b), Route::Consume);
    assert_eq!(keys.route(0x77, false, false, b), Route::Action(HotkeyAction::Listen, false));
    let mut press = TalkPress::default();
    assert_eq!(press.edge(true, 42, false, false), TalkEffect::Start);
    assert!(press.lost_release());
    assert!(!press.lost_release());
    assert_eq!(press.edge(true, 99, true, false), TalkEffect::ConfirmAlways);
    assert!(!press.lost_release());
}

#[test]
fn held_intermediate_and_lost_modifier_edges_reset_taps() {
    use kalino_agent::hotkey::*;
    let mut keys = KeyEdges::new();
    let mut b = Bindings::default();
    b.bind(HotkeyAction::Listen, HotkeySpec::parse("2x Left Ctrl").unwrap()).unwrap();
    for (t, down) in [(0,true), (451,false), (480,true), (510,false), (550,true)] {
        assert_eq!(keys.route_at(VK_LCONTROL,down,t,false,b), Route::Pass);
        if t == 480 { assert_eq!(keys.pending_listen(), None); }
    }
    assert_eq!(keys.pending_listen(), Some((VK_LCONTROL,550)));
    assert!(keys.reconcile_physical(0x41, |_| false).is_empty());
    assert_eq!(keys.pending_listen(), None);
    assert_eq!(keys.route_at(VK_LCONTROL,true,560,false,b), Route::Pass);
    assert_eq!(keys.pending_listen(), None);
}
