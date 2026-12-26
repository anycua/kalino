use kalino_agent::hotkey::{
    HotkeyAction, HotkeyConfig, HotkeyError, HotkeySpec, DEFAULT_LISTEN, DEFAULT_PANEL, DEFAULT_STOP,
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_ESCAPE, VK_F12, VK_SPACE,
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
    assert!(!legacy.panel);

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
    };
    assert_eq!(dup.conflicts(), vec![(HotkeyAction::Listen, HotkeyAction::Panel)]);
}
