//! A key's one name, whatever a model calls it: xdotool's names (Page_Down, Super_L, equal), pyautogui's, a Mac's or
//! a PC's. Every planner reads the model's keys through here, the check on what a shortcut does compares these names,
//! and the agents take them; what key each is on a keyboard is the agent's to know (cmd is Ctrl on a PC, super is
//! Command on a Mac). The port of Python's kalino/base/keys.py.

/// The modifiers, in the order a combo writes them.
pub const MODIFIERS: &[&str] = &["cmd", "super", "ctrl", "alt", "shift"];

/// Other names of each. "backspace" erases to the left and "delete" to the right, on a Mac too; the plus sign is
/// typed with the key "=" (cmd and plus zooms in either way).
const ALSO: &[(&str, &str)] = &[
    ("cmd", "command"), ("super", "super_l super_r meta meta_l meta_r win winleft winright windows"),
    ("ctrl", "control control_l control_r ctrl_l ctrl_r"), ("alt", "option opt alt_l alt_r"), ("shift", "shift_l shift_r"),
    ("enter", "return kp_enter"), ("escape", "esc"), ("backspace", "back_space"), ("delete", "del forwarddelete"),
    ("pageup", "page_up pgup prior"), ("pagedown", "page_down pgdn next"), ("up", "arrowup"), ("down", "arrowdown"),
    ("left", "arrowleft"), ("right", "arrowright"), ("space", "spacebar"), ("insert", "ins"), ("capslock", "caps_lock"),
    ("numlock", "num_lock"), ("scrolllock", "scroll_lock"), ("printscreen", "print print_screen prtsc"),
    ("menu", "apps contextmenu context_menu"),
    ("-", "minus kp_subtract"), ("=", "equal plus kp_add +"), (",", "comma"), (".", "period"), ("/", "slash"),
    ("\\", "backslash"), (";", "semicolon"), ("'", "apostrophe quote"), ("`", "grave"), ("[", "bracketleft"),
    ("]", "bracketright"),
];

/// The one name of a key another name stands for.
pub fn one_name(other: &str) -> Option<&'static str> {
    ALSO.iter().rev().find(|(_, others)| others.split(' ').any(|o| o == other)).map(|(name, _)| *name)
}

/// The keys of a combo as written ("ctrl+Page_Down"), each by its one name, in the order given. A plus at the end is
/// the plus key ("ctrl++").
pub fn names(text: &str) -> Vec<String> {
    let said = text.replace(' ', "").to_lowercase();
    let mut parts: Vec<&str> = said.split('+').filter(|p| !p.is_empty()).collect();
    if said.ends_with('+') {
        parts.push("+");
    }
    parts.into_iter().map(|p| one_name(p).unwrap_or(p).to_string()).collect()
}

/// A combo in one form: its modifiers in a fixed order, then its keys ("Shift+Cmd+K" is "cmd+shift+k").
pub fn combo(text: &str) -> String {
    let keys = names(text);
    let held = MODIFIERS.iter().filter(|m| keys.iter().any(|k| k == *m)).map(|m| m.to_string());
    let rest = keys.iter().filter(|k| !MODIFIERS.contains(&k.as_str())).cloned();
    held.chain(rest).collect::<Vec<_>>().join("+")
}
