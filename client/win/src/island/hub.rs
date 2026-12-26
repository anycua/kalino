//! Expanded dark Control Hub (opened on click, never on hover): pure-logic state snapshot,
//! geometry layout, hit-testing, and inbox event builders for Brain & Controls sections.

use crate::hotkey::{HotkeyAction, HotkeyConfig};
use crate::island::RectF;
use crate::lang;
use crate::model_menu::{Act, Entry};
use std::sync::Arc;
use crate::motion::MouseGuard;
use crate::settings::{custom_stt_summary, AsrBackend, QwenIdlePolicy, DEFAULT_QWEN_IDLE_MINS};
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
#[derive(Clone, PartialEq)]
pub struct HubSnapshot {
    pub nav: HubNav,
    pub models: Arc<Vec<Entry>>,
    pub island_shown: bool,
    pub available: [bool; 5],
    pub available_alt: [bool; 5],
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
    pub asr_backend: AsrBackend,
    pub custom_stt_url: String,
    pub custom_stt_model: String,
    pub custom_stt_key: String,
    pub qwen_idle_policy: QwenIdlePolicy,
    pub qwen_directml: bool,
    pub qwen_idle_mins: u16,
    pub update_available: Option<String>,
}

impl Default for HubSnapshot {
    fn default() -> Self {
        Self {
            nav: HubNav::default(),
            models: Arc::default(),
            island_shown: true,
            available: [true; 5],
            available_alt: [true; 5],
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
            asr_backend: AsrBackend::default(),
            custom_stt_url: String::new(),
            custom_stt_model: String::new(),
            custom_stt_key: String::new(),
            qwen_idle_policy: QwenIdlePolicy::default(),
            qwen_directml: false,
            qwen_idle_mins: DEFAULT_QWEN_IDLE_MINS,
            update_available: None,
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
            snap.hotkeys
                .parsed(a)
                .is_ok_and(|spec| seen.bind_slot(a, crate::hotkey::HotkeySlot::Primary, spec).is_ok())
        });
        snap.available_alt = HotkeyAction::ALL.map(|a| {
            match snap.hotkeys.parsed_slot(a, crate::hotkey::HotkeySlot::Secondary) {
                None => true,
                Some(Ok(spec)) => seen.bind_slot(a, crate::hotkey::HotkeySlot::Secondary, spec).is_ok(),
                Some(Err(_)) => false,
            }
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
            available_alt: [true; 5],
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
            asr_backend: AsrBackend::default(),
            custom_stt_url: String::new(),
            custom_stt_model: String::new(),
            custom_stt_key: String::new(),
            qwen_idle_policy: QwenIdlePolicy::default(),
            qwen_directml: false,
            qwen_idle_mins: DEFAULT_QWEN_IDLE_MINS,
            update_available: None,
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

#[derive(Default, Clone, PartialEq)]
pub struct HubNav {
    pub page: HubPage,
    pub scroll: f64,
    path: Vec<(usize, String, f64)>,
    more_scroll: f64,
}

impl HubNav {
    pub fn current_title(&self) -> Option<&str> {
        self.path.last().map(|p| p.1.as_str())
    }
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
            HubPage::Main => {
                if lang::code() == "zh" {
                    "SkyVox 控制中心".into()
                } else {
                    "SkyVox Control Center".into()
                }
            }
            HubPage::More => lang::tr("More settings", &[]),
            HubPage::Models => self.nav.current_title().map(str::to_owned)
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
    pub is_note: bool,
}

pub struct SettingsLayout {
    pub back: RectF,
    pub close: RectF,
    pub viewport: RectF,
    pub asr_segs: Option<[(AsrBackend, RectF); 4]>,
    pub qwen_idle_segs: Option<[(QwenIdlePolicy, RectF); 3]>,
    pub hotkey_alt_btns: Option<[(HotkeyAction, RectF); 5]>,
    pub rows: Vec<SettingRow>,
    pub max_scroll: f64,
    pub offset: f64,
}

const HOTKEY_ALT_W: f64 = 126.0;
const HOTKEY_ALT_GAP: f64 = 6.0;

pub fn shortcut_text(raw: &str) -> String {
    if raw.len() <= 17 { return raw.into(); }
    raw.replace("Backspace", "Bksp").replace("PageDown", "PgDn")
        .replace("PageUp", "PgUp").replace("Delete", "Del").replace("Insert", "Ins")
        .replace("Ctrl+", "C+").replace("Alt+", "A+").replace("Shift+", "S+").replace("Win+", "W+")
}

pub fn secondary_label(raw: &str, zh: bool, warn: bool) -> String {
    if raw.is_empty() {
        return if zh { "+ 副键".into() } else { "+ Secondary".into() };
    }
    if warn {
        return if zh { "⚠ 副键不可用".into() } else { "⚠ Unavailable".into() };
    }
    shortcut_text(raw)
}

impl SettingsLayout {
    pub fn compute(width: f64, height: f64, snap: &HubSnapshot) -> Self {
        let back = RectF { x: 16.0, y: 9.0, w: 76.0, h: 28.0 };
        let close = HubLayout::compute(width).close_btn;
        let viewport = RectF { x: 16.0, y: 46.0, w: (width - 32.0).max(1.0), h: (height - 60.0).max(0.0) };
        let mut rows = Vec::new();
        let mut asr_segs = None;
        let mut qwen_idle_segs = None;
        let mut hotkey_alt_btns = None;
        let mut y = viewport.y;
        let add = |rows: &mut Vec<SettingRow>, y: &mut f64, hit, title: String, detail: String, checked, warning, is_note, h, gap| {
            let rect = RectF { x: viewport.x, y: *y, w: viewport.w, h };
            rows.push(SettingRow { rect, hit, title, detail, checked, warning, is_note });
            *y += h + gap;
        };
        use HubHit::*;
        match snap.nav.page {
            HubPage::More => {
                let zh = lang::code() == "zh";
                add(&mut rows, &mut y, Some(Models), lang::tr("Models and providers", &[]),
                    format!("{}  ›", snap.display_model()), false, false, false, 32.0, 3.0);
                add(&mut rows, &mut y, None, if zh { "语音识别后端".into() } else { "Speech recognition backend".into() },
                    String::new(), false, false, false, 19.0, 2.0);
                let seg_w = viewport.w / 4.0;
                let seg_h = 28.0;
                asr_segs = Some([
                    (crate::settings::AsrBackend::XAsrOffline, RectF { x: viewport.x, y, w: seg_w, h: seg_h }),
                    (crate::settings::AsrBackend::XAsrStream, RectF { x: viewport.x + seg_w, y, w: seg_w, h: seg_h }),
                    (crate::settings::AsrBackend::Qwen3Torch, RectF { x: viewport.x + seg_w * 2.0, y, w: seg_w, h: seg_h }),
                    (crate::settings::AsrBackend::CustomApi, RectF { x: viewport.x + seg_w * 3.0, y, w: seg_w, h: seg_h }),
                ]);
                y += seg_h + 3.0;
                let (asr_info, asr_cta) = if snap.asr_backend == crate::settings::AsrBackend::CustomApi {
                    (
                        custom_stt_summary(&snap.custom_stt_url, &snap.custom_stt_model, &snap.custom_stt_key),
                        if zh { "配置 ›".into() } else { "Configure ›".into() },
                    )
                } else {
                    (
                        snap.asr_backend.description().to_string(),
                        if zh { "自定义 API ›".into() } else { "Custom API ›".into() },
                    )
                };
                let qwen = snap.asr_backend == crate::settings::AsrBackend::Qwen3Torch && !snap.qwen_directml;
                let asr_info = if qwen {
                    if zh { "Qwen3 空闲显存".into() } else { "Qwen3 idle VRAM".into() }
                } else if snap.asr_backend == crate::settings::AsrBackend::Qwen3Torch {
                    if zh { "DirectML · 显存管理仅适用于 PyTorch".into() }
                    else { "DirectML · Idle controls require PyTorch".into() }
                } else { asr_info };
                add(&mut rows, &mut y, Some(ConfigureCustomStt), asr_info, asr_cta, false, false, true, 24.0, 4.0);
                if qwen {
                    let q_seg_w = viewport.w / 3.0;
                    qwen_idle_segs = Some([
                        (crate::settings::QwenIdlePolicy::KeepInVram, RectF { x: viewport.x, y, w: q_seg_w, h: seg_h }),
                        (crate::settings::QwenIdlePolicy::OffloadToRam, RectF { x: viewport.x + q_seg_w, y, w: q_seg_w, h: seg_h }),
                        (crate::settings::QwenIdlePolicy::FullUnload, RectF { x: viewport.x + q_seg_w * 2.0, y, w: q_seg_w, h: seg_h }),
                    ]);
                    y += seg_h + 3.0;
                    let mins_cta = if snap.qwen_idle_policy == crate::settings::QwenIdlePolicy::KeepInVram {
                        if zh { "不自动卸载".into() } else { "Always on".into() }
                    } else if zh {
                        format!("空闲 {} 分钟 ↻", snap.qwen_idle_mins)
                    } else {
                        format!("Idle {} min ↻", snap.qwen_idle_mins)
                    };
                    add(
                        &mut rows,
                        &mut y,
                        (snap.qwen_idle_policy != crate::settings::QwenIdlePolicy::KeepInVram).then_some(CycleQwenIdleMins),
                        snap.qwen_idle_policy.description(snap.qwen_idle_mins),
                        mins_cta,
                        false,
                        false,
                        true,
                        24.0,
                        4.0,
                    );
                }
                add(&mut rows, &mut y, None, lang::tr("Global hotkeys", &[]), String::new(), false, false, false, 19.0, 2.0);
                let hk_order = [
                    HotkeyAction::Listen,
                    HotkeyAction::AlwaysListen,
                    HotkeyAction::Stop,
                    HotkeyAction::Quick,
                    HotkeyAction::Panel,
                ];
                let primary_w = (viewport.w - HOTKEY_ALT_W - HOTKEY_ALT_GAP).max(120.0);
                let mut alt_rects = [(HotkeyAction::Listen, RectF { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }); 5];
                for (idx, action) in hk_order.into_iter().enumerate() {
                    let ok = snap.available[action as usize];
                    let state = if ok { lang::tr("Available", &[]) }
                        else if snap.hotkeys.parsed(action).ok().and_then(|spec| snap.hotkeys.conflict_for(action, spec)).is_some() {
                            lang::tr("Conflict", &[])
                        } else { lang::tr("Unavailable", &[]) };
                    let row_y = y;
                    let row_h = 24.0;
                    rows.push(SettingRow {
                        rect: RectF { x: viewport.x, y: row_y, w: primary_w, h: row_h },
                        hit: Some(Hotkey(action)),
                        title: hotkey_label(action),
                        detail: if ok {
                            crate::island::ascii::hotkey_badge(&shortcut_text(snap.hotkeys.get(action)))
                        } else {
                            format!("[ ! ] {state}")
                        },
                        checked: false,
                        warning: !ok,
                        is_note: false,
                    });
                    alt_rects[idx] = (
                        action,
                        RectF {
                            x: viewport.x + primary_w + HOTKEY_ALT_GAP,
                            y: row_y,
                            w: HOTKEY_ALT_W,
                            h: row_h,
                        },
                    );
                    y += row_h + 3.0;
                }
                hotkey_alt_btns = Some(alt_rects);
                add(&mut rows, &mut y, Some(ResetHotkeys), lang::tr("Reset global hotkeys to defaults", &[]),
                    "↺".into(), false, false, false, 24.0, 4.0);
                add(&mut rows, &mut y, None, lang::tr("Island and workspace", &[]), String::new(), false, false, false, 19.0, 2.0);
                let workspace_y = y;
                add(&mut rows, &mut y, Some(ToggleIsland), lang::tr("Show top island", &[]), String::new(), snap.island_shown, false, false, 25.0, 3.0);
                if qwen { y = workspace_y; }
                add(&mut rows, &mut y, Some(TogglePanel), lang::tr("Show chat history", &[]), String::new(), snap.panel_shown, false, false, 25.0, 3.0);
                add(&mut rows, &mut y, Some(ResetPosition), lang::tr("Move island to top center", &[]), "↑".into(), false, false, false, 25.0, 3.0);
                let (upd_title, upd_detail) = match &snap.update_available {
                    Some(ver) => (
                        if zh { format!("发现新版本 {ver}") } else { format!("Update available: {ver}") },
                        if zh { "一键升级  ›".into() } else { "Update now  ›".into() },
                    ),
                    None => (
                        if zh { "检查更新".into() } else { "Check for updates".into() },
                        format!("v{}  ›", env!("CARGO_PKG_VERSION")),
                    ),
                };
                if qwen { y = workspace_y + 28.0; }
                add(&mut rows, &mut y, Some(CheckUpdate), upd_title, upd_detail, false, false, false, 25.0, 3.0);
            }
            HubPage::Models => {
                let entries = snap.entries().unwrap_or_default();
                if entries.is_empty() {
                    add(&mut rows, &mut y, None, snap.display_model(), String::new(), false, false, false, 32.0, 4.0);
                }
                for (i, entry) in entries.iter().enumerate() {
                    match entry {
                        Entry::Sub { title, checked, .. } =>
                            add(&mut rows, &mut y, Some(Model(i)), crate::island::ascii::rebrand(title), "›".into(), *checked, false, false, 36.0, 4.0),
                        Entry::Item { title, checked, act } =>
                            add(&mut rows, &mut y, act.as_ref().map(|_| Model(i)), crate::island::ascii::rebrand(title), String::new(), *checked, false, false, 34.0, 4.0),
                        Entry::Header(t) | Entry::Text { text: t, .. } =>
                            add(&mut rows, &mut y, None, crate::island::ascii::rebrand(t), String::new(), false, false, false, 26.0, 4.0),
                        Entry::Separator => add(&mut rows, &mut y, None, String::new(), String::new(), false, false, false, 6.0, 4.0),
                    }
                }
            }
            HubPage::Main => {}
        }
        let mut layout = Self { back, close, viewport, asr_segs, qwen_idle_segs, hotkey_alt_btns, rows, max_scroll: 0.0, offset: 0.0 };
        layout.resize(width, height, snap.nav.scroll);
        layout
    }

    /// During spring transitions only geometry changes. Keep translated rows intact.
    pub fn resize(&mut self, width: f64, height: f64, scroll: f64) {
        self.close = HubLayout::compute(width).close_btn;
        self.viewport.w = (width - 32.0).max(1.0);
        self.viewport.h = (height - 60.0).max(0.0);
        let content = self.rows.last().map_or(0.0, |r| r.rect.y + r.rect.h + self.offset - self.viewport.y);
        self.max_scroll = (content - self.viewport.h).max(0.0);
        let offset = scroll.clamp(0.0, self.max_scroll);
        let dy = self.offset - offset;
        let primary_w = (self.viewport.w - HOTKEY_ALT_W - HOTKEY_ALT_GAP).max(120.0);
        for row in &mut self.rows {
            row.rect.y += dy;
            row.rect.w = if self.qwen_idle_segs.is_some()
                && matches!(row.hit, Some(HubHit::ToggleIsland | HubHit::TogglePanel | HubHit::ResetPosition | HubHit::CheckUpdate)) {
                let half = (self.viewport.w - HOTKEY_ALT_GAP).max(2.0) / 2.0;
                if matches!(row.hit, Some(HubHit::TogglePanel | HubHit::CheckUpdate)) {
                    row.rect.x = self.viewport.x + half + HOTKEY_ALT_GAP;
                }
                half
            } else if matches!(row.hit, Some(HubHit::Hotkey(_))) && self.hotkey_alt_btns.is_some() {
                primary_w
            } else {
                self.viewport.w
            };
        }
        if let Some(btns) = &mut self.hotkey_alt_btns {
            for (_, r) in btns.iter_mut() {
                r.x = self.viewport.x + primary_w + HOTKEY_ALT_GAP;
                r.y += dy;
                r.w = HOTKEY_ALT_W;
            }
        }
        if let Some(segs) = &mut self.asr_segs {
            let seg_w = self.viewport.w / 4.0;
            for (idx, (_, r)) in segs.iter_mut().enumerate() {
                r.x = self.viewport.x + seg_w * idx as f64;
                r.y += dy;
                r.w = seg_w;
            }
        }
        if let Some(segs) = &mut self.qwen_idle_segs {
            let seg_w = self.viewport.w / 3.0;
            for (idx, (_, r)) in segs.iter_mut().enumerate() {
                r.x = self.viewport.x + seg_w * idx as f64;
                r.y += dy;
                r.w = seg_w;
            }
        }
        self.offset = offset;
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<HubHit> {
        if self.back.contains(x, y) { return Some(HubHit::Back); }
        if self.close.contains(x, y) { return Some(HubHit::Close); }
        if !self.viewport.contains(x, y) { return None; }
        if let Some(segs) = &self.asr_segs {
            for (backend, r) in segs {
                if r.contains(x, y) {
                    return Some(HubHit::AsrBackend(*backend));
                }
            }
        }
        if let Some(segs) = &self.qwen_idle_segs {
            for (policy, r) in segs {
                if r.contains(x, y) {
                    return Some(HubHit::QwenIdlePolicy(*policy));
                }
            }
        }
        if let Some(btns) = &self.hotkey_alt_btns {
            for (action, r) in btns {
                if r.contains(x, y) {
                    return Some(HubHit::HotkeyAlt(*action));
                }
            }
        }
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
    AsrBackend(AsrBackend),
    ConfigureCustomStt,
    QwenIdlePolicy(QwenIdlePolicy),
    CycleQwenIdleMins,
    ResetHotkeys,
    ToggleIsland,
    ResetPosition,
    CheckUpdate,
    Reasoning(ReasoningLevel),
    FastToggle,
    AlwaysToggle,
    MouseGuard(MouseGuard),
    Hotkey(HotkeyAction),
    HotkeyAlt(HotkeyAction),
    QuickInput,
    TogglePanel,
    Quit,
}

/// Concrete actions dispatched from the Hub back to `ui.rs`.
#[derive(Clone, Debug, PartialEq)]
pub enum HubAction {
    Close,
    Navigate(HubHit),
    SetAsrBackend(AsrBackend),
    ConfigureCustomStt,
    SetQwenIdlePolicy(QwenIdlePolicy),
    CycleQwenIdleMins,
    ResetHotkeys,
    ToggleIsland,
    ResetPosition,
    CheckUpdate,
    PostInbox(Json),
    ToggleAlways,
    SetMouseGuard(MouseGuard),
    EditHotkey(HotkeyAction),
    EditHotkeyAlt(HotkeyAction),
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
        HubHit::AsrBackend(backend) => HubAction::SetAsrBackend(backend),
        HubHit::ConfigureCustomStt => HubAction::ConfigureCustomStt,
        HubHit::QwenIdlePolicy(policy) => HubAction::SetQwenIdlePolicy(policy),
        HubHit::CycleQwenIdleMins => HubAction::CycleQwenIdleMins,
        HubHit::ResetHotkeys => HubAction::ResetHotkeys,
        HubHit::ToggleIsland => HubAction::ToggleIsland,
        HubHit::ResetPosition => HubAction::ResetPosition,
        HubHit::CheckUpdate => HubAction::CheckUpdate,
        HubHit::Reasoning(level) => HubAction::PostInbox(reasoning_event(&snap.provider_id, level)),
        HubHit::FastToggle => HubAction::PostInbox(fast_event(&snap.provider_id, !snap.fast)),
        HubHit::AlwaysToggle => HubAction::ToggleAlways,
        HubHit::MouseGuard(mode) => HubAction::SetMouseGuard(mode),
        HubHit::Hotkey(action) => HubAction::EditHotkey(action),
        HubHit::HotkeyAlt(action) => HubAction::EditHotkeyAlt(action),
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
        let brain_h = 126.0;
        let brain_card = RectF {
            x: pad,
            y: brain_y,
            w: inner_w,
            h: brain_h,
        };
        let card_pad = 12.0;
        let seg_y = brain_y + 80.0;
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

        let guard_y = ctrl_y + 76.0;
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
        let hotkey_hint = RectF { y: guard_hint.y + 28.0, ..guard_hint };
        let hk_y0 = hotkey_hint.y + 26.0;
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
