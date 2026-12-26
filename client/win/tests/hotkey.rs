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
