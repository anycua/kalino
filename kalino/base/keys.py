"""A key's one name, whatever a model calls it: xdotool's names (Page_Down, Super_L, equal), pyautogui's, a Mac's or a
PC's. Every planner reads the model's keys through here, the check on what a shortcut does compares these names, and
the agents take them; what key each is on a keyboard is the agent's to know (cmd is Ctrl on a PC, super is Command on
a Mac)."""
from __future__ import annotations

MODIFIERS = ("cmd", "super", "ctrl", "alt", "shift")
# Other names of each. "backspace" erases to the left and "delete" to the right, on a Mac too; the plus sign is typed
# with the key "=" (cmd and plus zooms in either way).
_ALSO = {
    "cmd": "command", "super": "super_l super_r meta meta_l meta_r win winleft winright windows",
    "ctrl": "control control_l control_r ctrl_l ctrl_r", "alt": "option opt alt_l alt_r", "shift": "shift_l shift_r",
    "enter": "return kp_enter", "escape": "esc", "backspace": "back_space", "delete": "del forwarddelete",
    "pageup": "page_up pgup prior", "pagedown": "page_down pgdn next", "up": "arrowup", "down": "arrowdown",
    "left": "arrowleft", "right": "arrowright", "space": "spacebar", "insert": "ins", "capslock": "caps_lock",
    "numlock": "num_lock", "scrolllock": "scroll_lock", "printscreen": "print print_screen prtsc",
    "menu": "apps contextmenu context_menu",
    "-": "minus kp_subtract", "=": "equal plus kp_add +", ",": "comma", ".": "period", "/": "slash", "\\": "backslash",
    ";": "semicolon", "'": "apostrophe quote", "`": "grave", "[": "bracketleft", "]": "bracketright",
}
ONE_NAME = {other: name for name, others in _ALSO.items() for other in others.split()}


def names(text: str) -> list[str]:
    """The keys of a combo as written ("ctrl+Page_Down"), each by its one name, in the order given. A plus at the end
    is the plus key ("ctrl++")."""
    said = text.replace(" ", "").lower()
    parts = [p for p in said.split("+") if p] + (["+"] if said.endswith("+") else [])
    return [ONE_NAME.get(p, p) for p in parts]


def combo(text: str) -> str:
    """A combo in one form: its modifiers in a fixed order, then its keys ("Shift+Cmd+K" is "cmd+shift+k")."""
    keys = names(text)
    return "+".join([m for m in MODIFIERS if m in keys] + [k for k in keys if k not in MODIFIERS])
