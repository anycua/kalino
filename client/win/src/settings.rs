//! What the user has set, kept in a file from one start to the next: the key they tap to be
//! heard, whether they are heard all the time, whether the conversation panel shows, and where they put it.

use crate::hand::RIGHT_CTRL;
use crate::hotkey::{HotkeyAction, HotkeyConfig};
use crate::motion::MouseGuard;
use crate::wire::Json;
use serde_json::{json, Value};
use std::path::Path;

/// A left, a top, a width and a height, in logical units.
pub type Place = [f64; 4];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub trigger: Vec<u16>,
    /// Heard all the time or not, as the user chose; None until they have.
    pub always: Option<bool>,
    /// Whether the right-side conversation panel shows; None defaults to false (pure island mode).
    pub panel: Option<bool>,
    /// Where the user put the panel and how big they made it; None until they have.
    pub place: Option<Place>,
    /// Global shortcuts. The always_listen binding is independent of the root boolean.
    pub hotkeys: HotkeyConfig,
    /// Mouse guard sensitivity policy: `"relaxed"` (default), `"click_only"`, or `"strict"`.
    pub mouse_guard: MouseGuard,
    /// Whether the top Dynamic Island capsule is shown; None defaults to true.
    pub island: Option<bool>,
    /// Optional user-dragged top-left origin `[x, y]` in logical units; None means centred at the top.
    pub island_pos: Option<[f64; 2]>,
}

impl Settings {
    /// The settings a file holds; what it lacks is as at the first start.
    pub fn of(v: &Value) -> Settings {
        let trigger: Vec<u16> = v["trigger"].as_array().map_or(vec![], |a| {
            a.iter().filter_map(|k| k.as_u64()).filter_map(|k| u16::try_from(k).ok()).collect()
        });
        let place: Vec<f64> = v["place"].as_array().map_or(vec![], |a| a.iter().filter_map(Value::as_f64).collect());
        let island_pos: Vec<f64> = v["island_pos"]
            .as_array()
            .map_or(vec![], |a| a.iter().filter_map(Value::as_f64).filter(|n| n.is_finite()).collect());
        let hk = &v["hotkeys"];
        let hotkeys = HotkeyConfig {
            listen: HotkeyConfig::normalized_or_default(HotkeyAction::Listen, hk["listen"].as_str()),
            always_listen: HotkeyConfig::normalized_or_default(HotkeyAction::AlwaysListen, hk["always_listen"].as_str()),
            stop: HotkeyConfig::normalized_or_default(HotkeyAction::Stop, hk["stop"].as_str()),
            panel: HotkeyConfig::normalized_or_default(HotkeyAction::Panel, hk["panel"].as_str()),
            quick: HotkeyConfig::normalized_or_default(HotkeyAction::Quick, hk["quick"].as_str()),
        };
        let mouse_guard = v["mouse_guard"]
            .as_str()
            .map(MouseGuard::from_str_or_default)
            .unwrap_or_default();
        Settings {
            trigger: if trigger.is_empty() { vec![RIGHT_CTRL] } else { trigger },
            always: v["always_listen"].as_bool(),
            panel: v["panel"].as_bool(),
            place: Place::try_from(place).ok(),
            hotkeys,
            mouse_guard,
            island: v["island"].as_bool(),
            island_pos: <[f64; 2]>::try_from(island_pos).ok(),
        }
    }

    /// The settings as the file holds them. A choice the user has not made is left out: written down with the others,
    /// it would read as theirs from then on, whatever the first start comes to be ("always", an older agent's, was
    /// written so, and is not read).
    pub fn json(&self) -> Value {
        let mut out = Json::new();
        out.insert("trigger".into(), json!(self.trigger));
        if let Some(panel) = self.panel {
            out.insert("panel".into(), json!(panel));
        }
        if let Some(always) = self.always {
            out.insert("always_listen".into(), json!(always));
        }
        if let Some(place) = self.place {
            out.insert("place".into(), json!(place));
        }
        if let Some(island) = self.island {
            out.insert("island".into(), json!(island));
        }
        if let Some(pos) = self.island_pos {
            out.insert("island_pos".into(), json!(pos));
        }
        out.insert(
            "hotkeys".into(),
            json!({
                "listen": self.hotkeys.listen,
                "always_listen": self.hotkeys.always_listen,
                "stop": self.hotkeys.stop,
                "panel": self.hotkeys.panel,
                "quick": self.hotkeys.quick,
            }),
        );
        out.insert("mouse_guard".into(), json!(self.mouse_guard.as_str()));
        Value::Object(out)
    }

    /// Heard all the time, unless the user has turned it off: an agent just started is one to speak to.
    pub fn hears_always(&self) -> bool {
        self.always.unwrap_or(true)
    }

    /// Whether the right-side conversation panel is enabled (defaults to false for pure Dynamic Island mode).
    pub fn shows_panel(&self) -> bool {
        self.panel.unwrap_or(false)
    }

    /// Whether the top Dynamic Island capsule is enabled (defaults to true until hidden by the user).
    pub fn shows_island(&self) -> bool {
        self.island.unwrap_or(true)
    }

    pub fn load(file: &Path) -> Settings {
        let held = std::fs::read(file).ok();
        Settings::of(&held.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null))
    }

    pub fn save(&self, file: &Path) {
        if let Some(folder) = file.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let _ = std::fs::write(file, serde_json::to_vec_pretty(&self.json()).unwrap_or_default());
    }
}
