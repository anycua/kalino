//! Expanded dark Control Hub (opened on click, never on hover): pure-logic state snapshot,
//! geometry layout, hit-testing, and inbox event builders for Brain & Controls sections.

use crate::hotkey::{HotkeyAction, HotkeyConfig};
use crate::island::RectF;
use crate::lang;
use crate::model_menu::{Act, Entry};
use std::sync::Arc;
use crate::motion::MouseGuard;
use crate::wire::Json;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningLevel {
    Off,
    Low,
    Medium,
    XHigh,
}

impl ReasoningLevel {
    pub const ALL: [ReasoningLevel; 4] = [
        ReasoningLevel::Off,
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::XHigh,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ReasoningLevel::Off => "off",
            ReasoningLevel::Low => "low",
            ReasoningLevel::Medium => "medium",
            ReasoningLevel::XHigh => "xhigh",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "" => ReasoningLevel::Off,
            "low" | "minimal" => ReasoningLevel::Low,
            "medium" | "mid" => ReasoningLevel::Medium,
            "xhigh" | "high" | "max" => ReasoningLevel::XHigh,
            _ => ReasoningLevel::Low,
        }
    }

    pub fn short_label(self) -> String {
        match self {
            ReasoningLevel::Off => lang::tr("Off", &[]),
            ReasoningLevel::Low => lang::tr("Low", &[]),
            ReasoningLevel::Medium => lang::tr("Medium", &[]),
            ReasoningLevel::XHigh => lang::tr("Extra high", &[]),
        }
    }
}

/// Snapshot of runtime & provider state rendered inside the Expanded Hub.
#[derive(Clone)]
pub struct HubSnapshot {
    pub nav: HubNav,
    pub models: Arc<Vec<Entry>>,
    pub island_shown: bool,
    pub available: [bool; 5],
    pub connected: bool,
    pub model_name: String,
    pub provider_id: String,
    pub account_note: String,
    pub reasoning: ReasoningLevel,
    pub fast: bool,
    pub supports_brain_tuning: bool,
    pub always: bool,
    pub listening: bool,
    pub mouse_guard: MouseGuard,
    pub hotkeys: HotkeyConfig,
    pub panel_shown: bool,
}

impl Default for HubSnapshot {
    fn default() -> Self {
        Self {
            nav: HubNav::default(),
            models: Arc::default(),
            island_shown: true,
            available: [true; 5],
            connected: false,
            model_name: String::new(),
            provider_id: String::new(),
            account_note: String::new(),
            reasoning: ReasoningLevel::Low,
            fast: false,
            supports_brain_tuning: false,
            always: true,
            listening: false,
            mouse_guard: MouseGuard::Relaxed,
            hotkeys: HotkeyConfig::default(),
            panel_shown: false,
        }
    }
}

impl HubSnapshot {
    /// Derives the hub snapshot from core's `providers` status JSON plus local agent state.
    pub fn from_providers(
        providers: &Json,
        connected: bool,
        always: bool,
        listening: bool,
        mouse_guard: MouseGuard,
        hotkeys: HotkeyConfig,
        panel_shown: bool,
    ) -> Self {
        let mut snap = Self::from_cached(
            providers, Arc::new(crate::model_menu::entries(providers)), connected,
            always, listening, mouse_guard, hotkeys, panel_shown,
        );
        let mut seen = crate::hotkey::Bindings::default();
        snap.available = HotkeyAction::ALL.map(|a| {
            snap.hotkeys.parsed(a).is_ok_and(|spec| seen.bind(a, spec).is_ok())
        });
        snap
    }

    pub(crate) fn from_cached(
        st: &Json,
        models: Arc<Vec<Entry>>,
        connected: bool,
        always: bool,
        listening: bool,
        mouse_guard: MouseGuard,
        hotkeys: HotkeyConfig,
        panel_shown: bool,
    ) -> Self {
        let model_name = st
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let provider_id = st
            .get("use")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let signed_in = st
            .get("account")
            .and_then(|a| a.get("signed_in"))
            .and_then(Value::as_bool)
            == Some(true);
        let account_note = if signed_in {
            st.get("account")
                .and_then(|a| a.get("email"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            st.get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let reasoning_raw = st.get("reasoning").and_then(Value::as_str).unwrap_or("low");
        let fast = st.get("speed").and_then(Value::as_str) == Some("priority");
        // Show interactive tuning whenever ChatGPT is active & signed in, or provider exposes reasoning.
        let supports_brain_tuning =
            (provider_id == "chatgpt" && signed_in) || st.get("reasoning").is_some();

        Self {
            nav: HubNav::default(),
            models,
            island_shown: true,
            available: [true; 5],
            connected,
            model_name,
            provider_id,
            account_note,
            reasoning: ReasoningLevel::parse(reasoning_raw),
            fast,
            supports_brain_tuning,
            always,
            listening,
            mouse_guard,
            hotkeys,
            panel_shown,
        }
    }

    pub fn display_model(&self) -> String {
        if !self.model_name.is_empty() {
            self.model_name.clone()
        } else if self.connected {
            lang::tr("No model selected", &[])
        } else {
            lang::tr("Core not connected", &[])
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HubPage {
    #[default]
    Main,
    More,
    Models,
}

#[derive(Default, Clone)]
pub struct HubNav {
    pub page: HubPage,
    pub scroll: f64,
    path: Vec<(usize, String, f64)>,
    more_scroll: f64,
}

pub fn guard_description(mode: MouseGuard) -> String {
    match mode {
        MouseGuard::Relaxed => lang::tr("Small bumps are ignored. Move farther or click to take over.", &[]),
        MouseGuard::ClickOnly => lang::tr("Movement is ignored. Click or press a key to take over.", &[]),
        MouseGuard::Strict => lang::tr("Any mouse movement pauses the agent and returns control.", &[]),
    }
}

pub fn hotkey_label(action: HotkeyAction) -> String {
    match action {
        HotkeyAction::Listen => lang::tr("Talk", &[]),
        HotkeyAction::AlwaysListen => lang::tr("Always listen", &[]),
        HotkeyAction::Stop => lang::tr("Stop", &[]),
        HotkeyAction::Panel => lang::tr("Chat panel", &[]),
        HotkeyAction::Quick => lang::tr("Text input", &[]),
    }
}

pub fn talk_hint() -> String {
    lang::tr("Tap to toggle or hold to talk · Click a shortcut to record", &[])
}

impl HubSnapshot {
    pub fn entries(&self) -> Option<&[Entry]> {
        let mut entries = self.models.as_slice();
        for (index, name, _) in &self.nav.path {
            match entries.get(*index) {
                Some(Entry::Sub { entries: child, title, .. }) if name == title => entries = child,
                _ => return None,
            }
        }
        Some(entries)
    }

    pub fn refresh_from(&mut self, mut fresh: Self) -> bool {
        let changed = !Arc::ptr_eq(&self.models, &fresh.models);
        fresh.nav = std::mem::take(&mut self.nav);
        if changed && fresh.entries().is_none() {
            fresh.nav.path.clear();
            fresh.nav.scroll = 0.0;
        }
        *self = fresh;
        changed
    }

    pub fn title(&self) -> String {
        match self.nav.page {
            HubPage::Main => lang::tr("Kalino Control Center", &[]),
            HubPage::More => lang::tr("More settings", &[]),
            HubPage::Models => self.nav.path.last().map(|p| p.1.clone())
                .unwrap_or_else(|| lang::tr("Models and providers", &[])),
        }
    }

    pub fn navigate(&mut self, hit: HubHit) -> Option<Act> {
        use HubPage::*;
        let mut offset = 0.0;
        match (self.nav.page, hit) {
            (Main, HubHit::MoreMenu) => self.nav.page = More,
            (More, HubHit::Back) => self.nav.page = Main,
            (More, HubHit::Models) => {
                self.nav.more_scroll = self.nav.scroll;
                self.nav.page = Models;
            }
            (Models, HubHit::Back) => {
                if let Some((_, _, scroll)) = self.nav.path.pop() {
                    offset = scroll;
                } else {
                    self.nav.page = More;
                    offset = self.nav.more_scroll;
                }
            }
            (Models, HubHit::Model(i)) => match self.entries()?.get(i)? {
                Entry::Sub { title, .. } => self.nav.path.push((i, title.clone(), self.nav.scroll)),
                Entry::Item { act, .. } => return act.clone(),
                _ => return None,
            },
            _ => return None,
        }
        self.nav.scroll = offset;
        None
    }
}

#[derive(Clone, Debug)]
pub struct SettingRow {
    pub rect: RectF,
    pub hit: Option<HubHit>,
    pub title: String,
    pub detail: String,
    pub checked: bool,
    pub warning: bool,
}

pub struct SettingsLayout {
    pub back: RectF,
    pub close: RectF,
    pub viewport: RectF,
    pub rows: Vec<SettingRow>,
    pub max_scroll: f64,
    pub offset: f64,
}

impl SettingsLayout {
    pub fn compute(width: f64, height: f64, snap: &HubSnapshot) -> Self {
        let back = RectF { x: 16.0, y: 9.0, w: 76.0, h: 28.0 };
        let close = HubLayout::compute(width).close_btn;
        let viewport = RectF { x: 16.0, y: 46.0, w: (width - 32.0).max(1.0), h: (height - 60.0).max(0.0) };
        let mut rows = Vec::new();
        let mut y = viewport.y;
        let mut add = |hit, title: String, detail: String, checked, warning, h| {
            let rect = RectF { x: viewport.x, y, w: viewport.w, h };
            rows.push(SettingRow { rect, hit, title, detail, checked, warning });
            y += h + 4.0;
        };
        use HubHit::*;
        match snap.nav.page {
            HubPage::More => {
                add(Some(Models), lang::tr("Models and providers", &[]),
                    format!("{}  ›", snap.display_model()), false, false, 38.0);
                add(None, lang::tr("Global hotkeys", &[]), String::new(), false, false, 21.0);
                for action in [HotkeyAction::Listen, HotkeyAction::AlwaysListen, HotkeyAction::Stop,
                    HotkeyAction::Quick, HotkeyAction::Panel] {
                    let ok = snap.available[action as usize];
                    let state = if ok { lang::tr("Available", &[]) }
                        else if snap.hotkeys.parsed(action).ok().and_then(|spec| snap.hotkeys.conflict_for(action, spec)).is_some() {
                            lang::tr("Conflict", &[])
                        } else { lang::tr("Unavailable", &[]) };
                    add(Some(Hotkey(action)), hotkey_label(action),
                        format!("{}    {}", snap.hotkeys.get(action), state), false, !ok, 29.0);
                }
                add(Some(ResetHotkeys), lang::tr("Reset global hotkeys to defaults", &[]),
                    "↺".into(), false, false, 29.0);
                add(None, lang::tr("Island and workspace", &[]), String::new(), false, false, 21.0);
                add(Some(ToggleIsland), lang::tr("Show top island", &[]), String::new(), snap.island_shown, false, 30.0);
                add(Some(TogglePanel), lang::tr("Show chat history", &[]), String::new(), snap.panel_shown, false, 30.0);
                add(Some(ResetPosition), lang::tr("Move island to top center", &[]), "↑".into(), false, false, 30.0);
            }
            HubPage::Models => {
                let entries = snap.entries().unwrap_or_default();
                if entries.is_empty() {
                    add(None, snap.display_model(), String::new(), false, false, 32.0);
                }
                for (i, entry) in entries.iter().enumerate() {
                    match entry {
                        Entry::Sub { title, checked, .. } =>
                            add(Some(Model(i)), title.clone(), "›".into(), *checked, false, 36.0),
                        Entry::Item { title, checked, act } =>
                            add(act.as_ref().map(|_| Model(i)), title.clone(), String::new(), *checked, false, 34.0),
                        Entry::Header(t) | Entry::Text { text: t, .. } =>
                            add(None, t.clone(), String::new(), false, false, 26.0),
                        Entry::Separator => add(None, String::new(), String::new(), false, false, 6.0),
                    }
                }
            }
            HubPage::Main => {}
        }
        let max_scroll = (y - 4.0 - viewport.y - viewport.h).max(0.0);
        let offset = snap.nav.scroll.clamp(0.0, max_scroll);
        for row in &mut rows { row.rect.y -= offset; }
        Self { back, close, viewport, rows, max_scroll, offset }
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<HubHit> {
        if self.back.contains(x, y) { return Some(HubHit::Back); }
        if self.close.contains(x, y) { return Some(HubHit::Close); }
        if !self.viewport.contains(x, y) { return None; }
        self.rows.iter().find(|r| r.rect.contains(x, y)).and_then(|r| r.hit)
    }
}

/// Interactive controls inside the Expanded Hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubHit {
    Close,
    MoreMenu,
    Back,
    Models,
    Model(usize),
    ResetHotkeys,
    ToggleIsland,
    ResetPosition,
    Reasoning(ReasoningLevel),
    FastToggle,
    AlwaysToggle,
    MouseGuard(MouseGuard),
    Hotkey(HotkeyAction),
    QuickInput,
    TogglePanel,
    Quit,
}

/// Concrete actions dispatched from the Hub back to `ui.rs`.
#[derive(Clone, Debug, PartialEq)]
pub enum HubAction {
    Close,
    Navigate(HubHit),
    ResetHotkeys,
    ToggleIsland,
    ResetPosition,
    PostInbox(Json),
    ToggleAlways,
    SetMouseGuard(MouseGuard),
    EditHotkey(HotkeyAction),
    OpenQuickInput,
    TogglePanel,
    Quit,
}

/// Builds the inbox event to set reasoning effort on the active provider.
pub fn reasoning_event(provider: &str, level: ReasoningLevel) -> Json {
    let prov = if provider.is_empty() { "chatgpt" } else { provider };
    match json!({
        "kind": "set",
        "provider": prov,
        "set": { "reasoning": level.as_str() }
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Builds the inbox event to toggle Fast (priority) speed on the active provider.
pub fn fast_event(provider: &str, enable: bool) -> Json {
    let prov = if provider.is_empty() { "chatgpt" } else { provider };
    match json!({
        "kind": "set",
        "provider": prov,
        "set": { "speed": if enable { "priority" } else { "" } }
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Translates a `HubHit` click into a concrete `HubAction`.
pub fn action_for_hit(hit: HubHit, snap: &HubSnapshot) -> HubAction {
    match hit {
        HubHit::Close => HubAction::Close,
        HubHit::MoreMenu | HubHit::Back | HubHit::Models | HubHit::Model(_) => HubAction::Navigate(hit),
        HubHit::ResetHotkeys => HubAction::ResetHotkeys,
        HubHit::ToggleIsland => HubAction::ToggleIsland,
        HubHit::ResetPosition => HubAction::ResetPosition,
        HubHit::Reasoning(level) => HubAction::PostInbox(reasoning_event(&snap.provider_id, level)),
        HubHit::FastToggle => HubAction::PostInbox(fast_event(&snap.provider_id, !snap.fast)),
        HubHit::AlwaysToggle => HubAction::ToggleAlways,
        HubHit::MouseGuard(mode) => HubAction::SetMouseGuard(mode),
        HubHit::Hotkey(action) => HubAction::EditHotkey(action),
        HubHit::QuickInput => HubAction::OpenQuickInput,
        HubHit::TogglePanel => HubAction::TogglePanel,
        HubHit::Quit => HubAction::Quit,
    }
}

/// Computed layout rectangles (capsule-local logical dp) for the Expanded Control Hub.
#[derive(Clone, Debug, PartialEq)]
pub struct HubLayout {
    pub width: f64,
    pub height: f64,
    pub close_btn: RectF,
    pub more_btn: RectF,
    pub brain_card: RectF,
    pub reasoning_segs: [(ReasoningLevel, RectF); 4],
    pub fast_btn: RectF,
    pub control_card: RectF,
    pub always_toggle: RectF,
    pub always_key: RectF,
    pub guard_hint: RectF,
    pub hotkey_hint: RectF,
    pub guard_segs: [(MouseGuard, RectF); 3],
    pub hotkey_rows: [(HotkeyAction, RectF); 4],
    pub quick_btn: RectF,
    pub panel_btn: RectF,
    pub quit_btn: RectF,
}

impl HubLayout {
    pub fn compute(width: f64) -> Self {
        let pad = 16.0;
        let inner_w = (width - pad * 2.0).max(240.0);

        // Header bar (0..44)
        let close_btn = RectF {
            x: width - pad - 28.0,
            y: 8.0,
            w: 28.0,
            h: 28.0,
        };
        let more_btn = RectF {
            x: close_btn.x - 6.0 - 74.0,
            y: 9.0,
            w: 74.0,
            h: 26.0,
        };

        // Section 1: Brain card
        let brain_y = 48.0;
        let brain_h = 118.0;
        let brain_card = RectF {
            x: pad,
            y: brain_y,
            w: inner_w,
            h: brain_h,
        };
        let card_pad = 12.0;
        let seg_y = brain_y + 72.0;
        let seg_h = 30.0;
        let fast_w = 82.0;
        let seg_gap = 8.0;
        let seg_total_w = inner_w - card_pad * 2.0 - fast_w - seg_gap;
        let seg_w = seg_total_w / 4.0;
        let reasoning_segs = [
            (
                ReasoningLevel::Off,
                RectF {
                    x: pad + card_pad,
                    y: seg_y,
                    w: seg_w,
                    h: seg_h,
                },
            ),
            (
                ReasoningLevel::Low,
                RectF {
                    x: pad + card_pad + seg_w,
                    y: seg_y,
                    w: seg_w,
                    h: seg_h,
                },
            ),
            (
                ReasoningLevel::Medium,
                RectF {
                    x: pad + card_pad + seg_w * 2.0,
                    y: seg_y,
                    w: seg_w,
                    h: seg_h,
                },
            ),
            (
                ReasoningLevel::XHigh,
                RectF {
                    x: pad + card_pad + seg_w * 3.0,
                    y: seg_y,
                    w: seg_w,
                    h: seg_h,
                },
            ),
        ];
        let fast_btn = RectF {
            x: pad + inner_w - card_pad - fast_w,
            y: seg_y,
            w: fast_w,
            h: seg_h,
        };

        // Section 2: Controls card (Always-listening + Mouse guard + 4 Hotkey recorder rows)
        let ctrl_y = brain_y + brain_h + 10.0;
        let always_toggle = RectF {
            x: pad + card_pad,
            y: ctrl_y + 10.0,
            w: (inner_w - card_pad * 2.0 - 8.0) * 0.5,
            h: 32.0,
        };
        let always_key = RectF { x: always_toggle.x + always_toggle.w + 8.0, ..always_toggle };

        let guard_y = ctrl_y + 70.0;
        let guard_w = (inner_w - card_pad * 2.0) / 3.0;
        let guard_segs = [
            (
                MouseGuard::Relaxed,
                RectF {
                    x: pad + card_pad,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
            (
                MouseGuard::ClickOnly,
                RectF {
                    x: pad + card_pad + guard_w,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
            (
                MouseGuard::Strict,
                RectF {
                    x: pad + card_pad + guard_w * 2.0,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
        ];

        // 2x2 grid of hotkey recorder pills
        let guard_hint = RectF { x: pad + card_pad, y: guard_y + 32.0, w: guard_w * 3.0, h: 18.0 };
        let hotkey_hint = RectF { y: guard_hint.y + 25.0, ..guard_hint };
        let hk_y0 = hotkey_hint.y + 23.0;
        let hk_gap_x = 8.0;
        let hk_gap_y = 8.0;
        let hk_col_w = (inner_w - card_pad * 2.0 - hk_gap_x) * 0.5;
        let hk_row_h = 32.0;
        let hotkey_rows = [
            (
                HotkeyAction::Listen,
                RectF {
                    x: pad + card_pad,
                    y: hk_y0,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
            (
                HotkeyAction::Stop,
                RectF {
                    x: pad + card_pad + hk_col_w + hk_gap_x,
                    y: hk_y0,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
            (
                HotkeyAction::Quick,
                RectF {
                    x: pad + card_pad,
                    y: hk_y0 + hk_row_h + hk_gap_y,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
            (
                HotkeyAction::Panel,
                RectF {
                    x: pad + card_pad + hk_col_w + hk_gap_x,
                    y: hk_y0 + hk_row_h + hk_gap_y,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
        ];
        let ctrl_h = (hk_y0 + hk_row_h * 2.0 + hk_gap_y + 12.0) - ctrl_y;
        let control_card = RectF {
            x: pad,
            y: ctrl_y,
            w: inner_w,
            h: ctrl_h,
        };

        // Footer quick actions row
        let foot_y = ctrl_y + ctrl_h + 12.0;
        let foot_h = 34.0;
        let foot_gap = 8.0;
        let quit_w = 78.0;
        let rem_w = (inner_w - quit_w - foot_gap * 2.0) * 0.5;
        let quick_btn = RectF {
            x: pad,
            y: foot_y,
            w: rem_w,
            h: foot_h,
        };
        let panel_btn = RectF {
            x: pad + rem_w + foot_gap,
            y: foot_y,
            w: rem_w,
            h: foot_h,
        };
        let quit_btn = RectF {
            x: pad + inner_w - quit_w,
            y: foot_y,
            w: quit_w,
            h: foot_h,
        };

        let height = foot_y + foot_h + 16.0;
        Self {
            width,
            height,
            close_btn,
            more_btn,
            brain_card,
            reasoning_segs,
            fast_btn,
            control_card,
            always_toggle,
            always_key,
            guard_hint,
            hotkey_hint,
            guard_segs,
            hotkey_rows,
            quick_btn,
            panel_btn,
            quit_btn,
        }
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<HubHit> {
        if self.close_btn.contains(x, y) {
            return Some(HubHit::Close);
        }
        if self.more_btn.contains(x, y) {
            return Some(HubHit::MoreMenu);
        }
        for (lvl, r) in self.reasoning_segs {
            if r.contains(x, y) {
                return Some(HubHit::Reasoning(lvl));
            }
        }
        if self.fast_btn.contains(x, y) {
            return Some(HubHit::FastToggle);
        }
        if self.always_toggle.contains(x, y) {
            return Some(HubHit::AlwaysToggle);
        }
        if self.always_key.contains(x, y) {
            return Some(HubHit::Hotkey(HotkeyAction::AlwaysListen));
        }
        for (mode, r) in self.guard_segs {
            if r.contains(x, y) {
                return Some(HubHit::MouseGuard(mode));
            }
        }
        for (act, r) in self.hotkey_rows {
            if r.contains(x, y) {
                return Some(HubHit::Hotkey(act));
            }
        }
        if self.quick_btn.contains(x, y) {
            return Some(HubHit::QuickInput);
        }
        if self.panel_btn.contains(x, y) {
            return Some(HubHit::TogglePanel);
        }
        if self.quit_btn.contains(x, y) {
            return Some(HubHit::Quit);
        }
        None
    }
}
