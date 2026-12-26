//! Pure-logic state machine, smooth geometry interpolation, button hit-testing, and screen-work-area
//! clamping for the top Dynamic Island capsule. Kept platform-independent so all layout, animation,
//! and interaction boundaries can be verified in headless unit tests.

pub mod approval;
pub mod ascii;
pub mod hub;
pub mod physics;
pub mod spring;
pub mod tokens;

use crate::bubble::{self, BubbleFrame, ISLAND_PREVIEW_LINES};
use approval::ApprovalCard;
use hub::{HubLayout, HubSnapshot};
use serde_json::Value;
use spring::{SpringPreset, SPRING_APPROVAL, SPRING_COLLAPSE, SPRING_EXPAND};
use tokens::{
    APPROVAL_MAX_HEIGHT, APPROVAL_MIN_HEIGHT, APPROVAL_WIDTH, DORMANT_IDLE_SECS, DORMANT_SIZE,
    DORMANT_WAKE_MARGIN, HUB_WIDTH, REPLY_CARD_HEIGHT, REPLY_CARD_WIDTH, STAGE_HEIGHT,
    STAGE_PAD_TOP, STAGE_WIDTH, STOP_HIT_SIZE, STOP_VISUAL_SIZE,
};

/// Default distance from the top edge of the primary work area, in logical dp.
pub const TOP_MARGIN: f64 = 10.0;

/// Compact capsule sizes in logical dp.
pub const IDLE_SIZE: (f64, f64) = (176.0, 36.0);
pub const ALWAYS_SIZE: (f64, f64) = (210.0, 36.0);
pub const ACTIVE_HEIGHT: f64 = 40.0;
pub const HEADER_HEIGHT: f64 = 36.0;

/// Dynamic width/height bounds in logical dp.
pub const LISTENING_WIDTH: (f64, f64) = (280.0, 440.0);
pub const WORKING_WIDTH: (f64, f64) = (260.0, 440.0);
pub const REPLY_WIDTH: (f64, f64) = (320.0, 460.0);
pub const REPLY_HEIGHT: (f64, f64) = (56.0, 98.0);

/// Display-unit wrap budget per line inside an expanded reply capsule.
pub const REPLY_LINE_UNITS: usize = 36;

/// Loudness threshold above which an always-listening capsule opens up into active `Listening` wave mode.
pub const SPEAKING_THRESHOLD: f64 = 0.08;

/// Button geometry inside the top bar, in logical dp.
pub const BUTTON_SIZE: f64 = 24.0;
pub const BUTTON_GAP: f64 = 4.0;
pub const RIGHT_PAD: f64 = 8.0;
pub const TEXT_BUTTON_GAP: f64 = 8.0;

/// Timer intervals in milliseconds.
pub const FAST_TIMER_MS: u32 = 33;
pub const SLOW_TIMER_MS: u32 = 120;

/// Snap threshold (in logical dp) below which size interpolation settles immediately.
const SNAP_EPS: f64 = 0.35;

/// Screen work area in logical dp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkArea {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// Axis-aligned rectangle in capsule-local logical dp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// Interactive regions inside the Dynamic Island capsule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IslandHit {
    Mic,
    Stop,
    Menu,
    DragArea,
}

/// Exact button rectangles for both painting and pointer hit-testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonRects {
    pub mic: RectF,
    pub stop: Option<RectF>,
    pub menu: RectF,
}

/// Animation timer cadence selected by the current island state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerCadence {
    /// Completely idle: kill timer so idle CPU usage drops to ~0%.
    Off,
    /// Gentle low-frequency cadence for breathing dot or reply countdown check.
    Slow,
    /// Smooth ~30 FPS cadence for size interpolation, audio wave bars, pulse, or reply fade-out.
    Fast,
}

impl TimerCadence {
    pub fn millis(self) -> Option<u32> {
        match self {
            TimerCadence::Off => None,
            TimerCadence::Slow => Some(SLOW_TIMER_MS),
            TimerCadence::Fast => Some(FAST_TIMER_MS),
        }
    }
}

/// Visual state machine of the top Dynamic Island.
#[derive(Clone, Debug, PartialEq)]
pub enum IslandState {
    /// Idle standby (not listening): compact ~176 × 36 dp pill.
    Idle { connected: bool },
    /// Always-listening standby: ~210 × 36 dp pill with breathing cyan-green indicator.
    AlwaysListening { connected: bool },
    /// Active dictation or live subtitle: 280..=440 × 40 dp pill with animated wave bars.
    Listening {
        text: String,
        loudness: f64,
        connected: bool,
    },
    /// Thinking / acting / transient status line: 260..=440 × 40 dp pill with pulse and stop button when acting.
    Working { text: String, acting: bool },
    /// Expanded reply card when the side chat panel is hidden: 320..=460 × 56..=98 dp, up to 3 wrapped lines.
    Replying {
        status: String,
        lines: Vec<String>,
        alpha: f64,
        show_stop: bool,
    },
}

impl IslandState {
    /// Whether the red emergency-stop button should be visible on the right.
    pub fn show_stop(&self) -> bool {
        match self {
            IslandState::Working { acting, .. } => *acting,
            IslandState::Replying { show_stop, .. } => *show_stop,
            _ => false,
        }
    }

    /// Whether the capsule is expanded vertically into multi-line reply mode.
    pub fn is_expanded(&self) -> bool {
        matches!(self, IslandState::Replying { .. })
    }
}

/// Raw runtime snapshot fed into [`derive_state`].
#[derive(Clone, Debug)]
pub struct IslandInputs<'a> {
    pub connected: bool,
    pub listening: bool,
    pub always: bool,
    pub acting: bool,
    pub loudness: f64,
    pub line: &'a str,
    pub caption: &'a str,
    pub reply: Option<&'a BubbleFrame>,
}

/// Resolves the active visual state from the live agent & overlay inputs.
pub fn derive_state(inputs: &IslandInputs<'_>) -> IslandState {
    let line = inputs.line.trim();
    let caption = inputs.caption.trim();
    let loudness = inputs.loudness.clamp(0.0, 1.0);

    // Highest priority: actively executing an action with a status line so the user can see progress & Stop.
    if inputs.acting && !line.is_empty() {
        return IslandState::Working {
            text: line.to_string(),
            acting: true,
        };
    }

    // Assistant reply card while the side panel is hidden.
    if let Some(reply) = inputs.reply {
        let lines = bubble::format_lines(&reply.text, REPLY_LINE_UNITS, bubble::MAX_LINES);
        if !lines.is_empty() {
            return IslandState::Replying {
                status: line.to_string(),
                lines,
                alpha: reply.alpha.clamp(0.0, 1.0),
                show_stop: inputs.acting,
            };
        }
    }

    // Active push-to-talk listening, live caption, or voice detected while always-listening.
    let heard_voice = inputs.always && inputs.connected && loudness >= SPEAKING_THRESHOLD;
    if inputs.listening || !caption.is_empty() || heard_voice {
        return IslandState::Listening {
            text: caption.to_string(),
            loudness,
            connected: inputs.connected,
        };
    }

    // Acting without a label yet, or a short transient status line (e.g. Done / Paused / Stuck).
    if inputs.acting || !line.is_empty() {
        return IslandState::Working {
            text: line.to_string(),
            acting: inputs.acting,
        };
    }

    if inputs.always {
        return IslandState::AlwaysListening {
            connected: inputs.connected,
        };
    }

    IslandState::Idle {
        connected: inputs.connected,
    }
}

/// Computes the target `(width, height)` in logical dp for a given visual state.
pub fn target_size(state: &IslandState) -> (f64, f64) {
    match state {
        IslandState::Idle { .. } => IDLE_SIZE,
        IslandState::AlwaysListening { .. } => ALWAYS_SIZE,
        IslandState::Listening { text, .. } => {
            let units = bubble::text_units(text) as f64;
            let width = (138.0 + units * 7.0).clamp(LISTENING_WIDTH.0, LISTENING_WIDTH.1);
            (width, ACTIVE_HEIGHT)
        }
        IslandState::Working { text, acting } => {
            let units = bubble::text_units(text) as f64;
            let chrome = if *acting { 156.0 } else { 128.0 };
            let width = (chrome + units * 7.0).clamp(WORKING_WIDTH.0, WORKING_WIDTH.1);
            (width, ACTIVE_HEIGHT)
        }
        IslandState::Replying { lines, .. } => {
            let max_units = lines
                .iter()
                .map(|l| bubble::text_units(l))
                .max()
                .unwrap_or(0) as f64;
            let width = (36.0 + max_units * 7.2).clamp(REPLY_WIDTH.0, REPLY_WIDTH.1);
            let count = lines.len().clamp(1, bubble::MAX_LINES) as f64;
            let height = (HEADER_HEIGHT + 8.0 + count * 18.0).clamp(REPLY_HEIGHT.0, REPLY_HEIGHT.1);
            (width, height)
        }
    }
}

/// Linear interpolation clamped to `factor in 0.0..=1.0`, snapping to `target` once within sub-pixel epsilon.
pub fn lerp(current: f64, target: f64, factor: f64) -> f64 {
    let f = factor.clamp(0.0, 1.0);
    let next = current + (target - current) * f;
    if (target - next).abs() < SNAP_EPS {
        target
    } else {
        next
    }
}

/// Frame-rate-independent exponential smoothing step toward `target`.
/// Returns `(next_size, still_moving)`.
pub fn step_size(current: (f64, f64), target: (f64, f64), dt: f64) -> ((f64, f64), bool) {
    let dt = dt.clamp(0.0, 0.25);
    let factor = 1.0 - (-dt * 14.0).exp();
    let w = lerp(current.0, target.0, factor);
    let h = lerp(current.1, target.1, factor);
    let moving = (w - target.0).abs() >= SNAP_EPS || (h - target.1).abs() >= SNAP_EPS;
    if moving {
        ((w, h), true)
    } else {
        (target, false)
    }
}

/// Computes the right-side button rectangles (`[Mic] [Stop?] [Menu]`) vertically centred in the top bar.
pub fn button_rects(width: f64, height: f64, show_stop: bool) -> ButtonRects {
    let bar_h = if height > ACTIVE_HEIGHT + 4.0 {
        HEADER_HEIGHT
    } else {
        height
    };
    let y = ((bar_h - BUTTON_SIZE) * 0.5).max(0.0);
    let menu_x = (width - RIGHT_PAD - BUTTON_SIZE).max(0.0);
    let menu = RectF {
        x: menu_x,
        y,
        w: BUTTON_SIZE,
        h: BUTTON_SIZE,
    };

    if show_stop {
        let stop_x = (menu_x - BUTTON_GAP - BUTTON_SIZE).max(0.0);
        let mic_x = (stop_x - BUTTON_GAP - BUTTON_SIZE).max(0.0);
        ButtonRects {
            mic: RectF {
                x: mic_x,
                y,
                w: BUTTON_SIZE,
                h: BUTTON_SIZE,
            },
            stop: Some(RectF {
                x: stop_x,
                y,
                w: BUTTON_SIZE,
                h: BUTTON_SIZE,
            }),
            menu,
        }
    } else {
        let mic_x = (menu_x - BUTTON_GAP - BUTTON_SIZE).max(0.0);
        ButtonRects {
            mic: RectF {
                x: mic_x,
                y,
                w: BUTTON_SIZE,
                h: BUTTON_SIZE,
            },
            stop: None,
            menu,
        }
    }
}

/// Hit-tests a capsule-local point `(x, y)` in logical dp against right-side buttons and the drag area.
pub fn hit_test(x: f64, y: f64, width: f64, height: f64, show_stop: bool) -> IslandHit {
    let rects = button_rects(width, height, show_stop);
    if rects.menu.contains(x, y) {
        return IslandHit::Menu;
    }
    if let Some(stop) = rects.stop {
        if stop.contains(x, y) {
            return IslandHit::Stop;
        }
    }
    if rects.mic.contains(x, y) {
        return IslandHit::Mic;
    }
    IslandHit::DragArea
}

/// Right boundary (in logical dp) available to single-line top-bar text so it never overlaps buttons.
pub fn text_right_edge(width: f64, height: f64, show_stop: bool) -> f64 {
    let rects = button_rects(width, height, show_stop);
    (rects.mic.x - TEXT_BUTTON_GAP).max(0.0)
}

/// Default origin: horizontally centred at the top of `work_area`, offset down by [`TOP_MARGIN`].
pub fn default_origin(width: f64, height: f64, work_area: WorkArea) -> (f64, f64) {
    let x = work_area.left + (work_area.width - width) * 0.5;
    let y = work_area.top + TOP_MARGIN;
    clamp_origin(x, y, width, height, work_area)
}

/// Clamps the top-left `(x, y)` so the entire `(width, height)` capsule remains inside `work_area`.
pub fn clamp_origin(x: f64, y: f64, width: f64, height: f64, work_area: WorkArea) -> (f64, f64) {
    let min_x = work_area.left;
    let min_y = work_area.top;
    let max_x = (work_area.left + work_area.width - width).max(min_x);
    let max_y = (work_area.top + work_area.height - height).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// Resolves the capsule's top-left origin from an optional persisted custom position, clamped to `work_area`.
pub fn resolve_origin(custom_pos: Option<[f64; 2]>, width: f64, height: f64, work_area: WorkArea) -> (f64, f64) {
    match custom_pos {
        Some([x, y]) => clamp_origin(x, y, width, height, work_area),
        None => default_origin(width, height, work_area),
    }
}

/// Four animated sound-wave bar heights normalised to `0.18..=1.0`, driven by live `loudness` and `phase`.
pub fn wave_bars(loudness: f64, phase: f64) -> [f64; 4] {
    let amp = loudness.clamp(0.0, 1.0);
    let weights = [0.72, 1.0, 0.88, 0.64];
    let offsets = [0.0, 1.35, 2.7, 4.05];
    let mut out = [0.18; 4];
    for i in 0..4 {
        let wave = 0.5 + 0.5 * (phase * 7.5 + offsets[i]).sin();
        let idle_ripple = 0.16 + 0.14 * wave;
        let voice_boost = amp * weights[i] * (0.45 + 0.55 * wave);
        out[i] = (idle_ripple + voice_boost).clamp(0.18, 1.0);
    }
    out
}

/// Smooth breathing/pulse intensity in `0.0..=1.0`.
pub fn pulse(phase: f64) -> f64 {
    let t = 0.5 + 0.5 * (phase * 2.8).sin();
    t * t * (3.0 - 2.0 * t)
}

/// Selects the animation timer cadence so idle capsules stop the timer completely.
pub fn timer_cadence(state: &IslandState, size_moving: bool, reply_needs_fast_timer: bool) -> TimerCadence {
    if size_moving {
        return TimerCadence::Fast;
    }
    match state {
        IslandState::Idle { .. } => TimerCadence::Off,
        IslandState::AlwaysListening { .. } => TimerCadence::Slow,
        IslandState::Listening { .. } | IslandState::Working { .. } => TimerCadence::Fast,
        IslandState::Replying { alpha, .. } => {
            if reply_needs_fast_timer || *alpha < 0.999 {
                TimerCadence::Fast
            } else {
                TimerCadence::Slow
            }
        }
    }
}

/// Truncates a single-line status string from the tail, appending `"…"` if it exceeds `max_units`.
pub fn truncate_tail(text: &str, max_units: usize) -> String {
    if max_units == 0 {
        return String::new();
    }
    let clean = text.trim();
    if bubble::text_units(clean) <= max_units {
        return clean.to_string();
    }
    let budget = max_units.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in clean.chars() {
        let u = bubble::char_units(ch);
        if used + u > budget {
            break;
        }
        out.push(ch);
        used += u;
    }
    let mut res = out.trim_end().to_string();
    res.push('…');
    res
}

/// Truncates a live dictation caption from the head so the user always sees the latest spoken words (`"…tail"`).
pub fn truncate_head(text: &str, max_units: usize) -> String {
    if max_units == 0 {
        return String::new();
    }
    let clean = text.trim();
    if bubble::text_units(clean) <= max_units {
        return clean.to_string();
    }
    let budget = max_units.saturating_sub(1);
    let mut rev_chars = Vec::new();
    let mut used = 0usize;
    for ch in clean.chars().rev() {
        let u = bubble::char_units(ch);
        if used + u > budget {
            break;
        }
        rev_chars.push(ch);
        used += u;
    }
    rev_chars.reverse();
    let tail: String = rev_chars.into_iter().collect();
    format!("…{}", tail.trim_start())
}

// ------------------------------------------------------------------ Upgraded 120fps / 6-mode extensions

/// Structured metadata sent alongside `{"state": "Thinking", "meta": {...}}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThinkingMeta {
    pub effort: String,
    pub fast: bool,
    pub step: usize,
}

impl ThinkingMeta {
    pub fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let effort = obj
            .get("effort")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let fast = obj.get("fast").and_then(Value::as_bool).unwrap_or(false);
        let step = obj.get("step").and_then(Value::as_u64).unwrap_or(0) as usize;
        Some(Self { effort, fast, step })
    }
}

/// Full lifecycle visual state of the upgraded Dynamic Island.
#[derive(Clone, Debug, PartialEq)]
pub enum IslandMode {
    /// Minimal 72×8 bar after 8 seconds of idle standby (green dot = always listening, grey = offline/idle).
    Dormant { connected: bool, always: bool },
    /// Standby 176×36 pill.
    Idle { connected: bool },
    /// Always-listening 210×36 pill.
    AlwaysListening { connected: bool },
    /// Active listening / live speech caption with rolling waveform (`280..=460 × 44`).
    Listening {
        text: String,
        loudness: f64,
        connected: bool,
        elapsed_secs: f64,
    },
    /// Model reasoning / planning state (`300..=460 × 44`) with rotating light arc, effort/fast badges, and step count.
    Thinking {
        text: String,
        meta: ThinkingMeta,
    },
    /// Executing action or transient status (`300..=460 × 44`).
    Working {
        text: String,
        acting: bool,
        step: usize,
    },
    /// Inline approval card (`400 × ~148..200`) — never auto-dismisses, 400ms arm guard, hold-to-confirm for destructive actions.
    Approving {
        card: ApprovalCard,
        armed: bool,
        hold_progress: f64,
    },
    /// Assistant reply card (`360..=480 × 64..=280`): 4 lines default, expandable scrollable full text, one-click copy, final 1s progress hairline.
    Replying {
        status: String,
        preview_lines: Vec<String>,
        all_lines: Vec<String>,
        full_text: String,
        alpha: f64,
        final_progress: Option<f64>,
        expanded: bool,
        scroll_y: f64,
        copied: bool,
        show_stop: bool,
    },
    /// Expanded dark Control Hub (`460 × ~470`, opened on click only).
    Hub,
}

impl IslandMode {
    pub fn is_active_work(&self) -> bool {
        matches!(
            self,
            IslandMode::Approving { .. }
                | IslandMode::Thinking { .. }
                | IslandMode::Working { acting: true, .. }
        )
    }

    pub fn is_dormant(&self) -> bool {
        matches!(self, IslandMode::Dormant { .. })
    }

    pub fn show_stop(&self) -> bool {
        match self {
            IslandMode::Thinking { .. } => true,
            IslandMode::Working { acting, .. } => *acting,
            IslandMode::Replying { show_stop, .. } => *show_stop,
            _ => false,
        }
    }

    /// True when the island must stay visible even over a fullscreen application.
    /// Includes active listening, hotkey status captions, replies, thinking, working, approvals, and Hub.
    pub fn overrides_fullscreen(&self) -> bool {
        matches!(
            self,
            IslandMode::Approving { .. }
                | IslandMode::Thinking { .. }
                | IslandMode::Working { .. }
                | IslandMode::Listening { .. }
                | IslandMode::Replying { .. }
                | IslandMode::Hub
        )
    }
}

/// Complete inputs for [`derive_mode`].
#[derive(Clone, Debug)]
pub struct ModeInputs<'a> {
    pub connected: bool,
    pub listening: bool,
    pub always: bool,
    pub acting: bool,
    pub thinking: bool,
    pub thinking_meta: Option<&'a ThinkingMeta>,
    pub loudness: f64,
    pub listen_elapsed: f64,
    pub line: &'a str,
    pub caption: &'a str,
    pub reply: Option<&'a BubbleFrame>,
    pub reply_expanded: bool,
    pub reply_scroll_y: f64,
    pub reply_copied: bool,
    pub approval: Option<&'a ApprovalCard>,
    pub approval_armed: bool,
    pub approval_hold_progress: f64,
    pub hub_open: bool,
    pub dormant: bool,
}

/// Resolves the active upgraded Dynamic Island mode with strict priority:
/// Approving > Hub > Thinking/Acting > Replying > Listening > Transient Working > Dormant > Standby.
pub fn derive_mode(inp: &ModeInputs<'_>) -> IslandMode {
    if let Some(card) = inp.approval {
        return IslandMode::Approving {
            card: card.clone(),
            armed: inp.approval_armed,
            hold_progress: inp.approval_hold_progress.clamp(0.0, 1.0),
        };
    }

    if inp.hub_open {
        return IslandMode::Hub;
    }

    let line = inp.line.trim();
    let caption = inp.caption.trim();
    let loudness = inp.loudness.clamp(0.0, 1.0);

    if inp.thinking {
        return IslandMode::Thinking {
            text: line.to_string(),
            meta: inp.thinking_meta.cloned().unwrap_or_default(),
        };
    }

    if inp.acting && !line.is_empty() {
        return IslandMode::Working {
            text: line.to_string(),
            acting: true,
            step: inp.thinking_meta.map_or(0, |m| m.step),
        };
    }

    if let Some(reply) = inp.reply {
        let source = if reply.full_text.is_empty() {
            reply.text.as_str()
        } else {
            reply.full_text.as_str()
        };
        let preview_lines = bubble::format_lines(source, 44, ISLAND_PREVIEW_LINES);
        let all_lines = bubble::wrap_all_lines(source, 44);
        if !preview_lines.is_empty() {
            return IslandMode::Replying {
                status: line.to_string(),
                preview_lines,
                all_lines,
                full_text: source.to_string(),
                alpha: reply.alpha.clamp(0.0, 1.0),
                final_progress: reply.final_progress,
                expanded: inp.reply_expanded,
                scroll_y: inp.reply_scroll_y.max(0.0),
                copied: inp.reply_copied,
                show_stop: inp.acting,
            };
        }
    }

    let heard_voice = inp.always && inp.connected && loudness >= SPEAKING_THRESHOLD;
    if inp.listening || !caption.is_empty() || heard_voice {
        return IslandMode::Listening {
            text: caption.to_string(),
            loudness,
            connected: inp.connected,
            elapsed_secs: inp.listen_elapsed.max(0.0),
        };
    }

    if inp.acting || !line.is_empty() {
        return IslandMode::Working {
            text: line.to_string(),
            acting: inp.acting,
            step: inp.thinking_meta.map_or(0, |m| m.step),
        };
    }

    if inp.dormant {
        return IslandMode::Dormant {
            connected: inp.connected,
            always: inp.always,
        };
    }

    if inp.always {
        return IslandMode::AlwaysListening {
            connected: inp.connected,
        };
    }

    IslandMode::Idle {
        connected: inp.connected,
    }
}

/// Computes target `(width, height)` in logical dp for each upgraded mode.
pub fn mode_target_size(mode: &IslandMode) -> (f64, f64) {
    match mode {
        IslandMode::Dormant { .. } => DORMANT_SIZE,
        IslandMode::Idle { .. } => IDLE_SIZE,
        IslandMode::AlwaysListening { .. } => ALWAYS_SIZE,
        IslandMode::Listening { text, .. } => {
            let units = bubble::text_units(text) as f64;
            let width = (214.0 + units * 8.3).clamp(354.0, 460.0);
            (width, 44.0)
        }
        IslandMode::Thinking { text, meta } => {
            let units = bubble::text_units(text) as f64;
            let badge_w = if meta.fast { 76.0 } else { 0.0 }
                + if !meta.effort.is_empty() { 54.0 } else { 0.0 }
                + if meta.step > 0 { 42.0 } else { 0.0 };
            let width = (168.0 + badge_w + units * 7.8).clamp(316.0, 460.0);
            (width, 44.0)
        }
        IslandMode::Working { text, acting, .. } => {
            let units = bubble::text_units(text) as f64;
            let chrome = if *acting { 212.0 } else { 158.0 };
            let width = (chrome + units * 7.8).clamp(300.0, 460.0);
            (width, 44.0)
        }
        IslandMode::Approving { card, .. } => {
            let detail = card.detail_line();
            let extra = if detail.is_empty() { 0.0 } else { 22.0 };
            let why_lines = bubble::format_lines(&card.why, 42, 3).len().max(1) as f64;
            let h = (120.0 + why_lines.max(2.0) * 21.0 + extra)
                .clamp(APPROVAL_MIN_HEIGHT, APPROVAL_MAX_HEIGHT);
            (APPROVAL_WIDTH, h)
        }
        IslandMode::Replying {
            preview_lines,
            all_lines,
            expanded,
            ..
        } => {
            let shown = if *expanded { all_lines } else { preview_lines };
            let max_units = shown.iter().map(|l| bubble::text_units(l)).max().unwrap_or(0) as f64;
            let width = (52.0 + max_units * 8.0).clamp(REPLY_CARD_WIDTH.0, REPLY_CARD_WIDTH.1);
            let line_h = 20.0;
            let content_h = (shown.len().max(1) as f64) * line_h;
            let footer_h = if all_lines.len() > preview_lines.len() || *expanded {
                32.0
            } else {
                12.0
            };
            let height = (HEADER_HEIGHT + 16.0 + content_h + footer_h)
                .clamp(REPLY_CARD_HEIGHT.0, REPLY_CARD_HEIGHT.1);
            (width, height)
        }
        IslandMode::Hub => {
            let layout = HubLayout::compute(HUB_WIDTH);
            (layout.width, layout.height)
        }
    }
}

/// Chooses the appropriate spring physics preset for transitioning from `current_size` to `next_mode`.
pub fn spring_preset_for(current_size: (f64, f64), next_mode: &IslandMode) -> SpringPreset {
    if matches!(next_mode, IslandMode::Approving { .. }) {
        return SPRING_APPROVAL;
    }
    let next_size = mode_target_size(next_mode);
    let cur_area = current_size.0 * current_size.1;
    let next_area = next_size.0 * next_size.1;
    if next_area >= cur_area {
        SPRING_EXPAND
    } else {
        SPRING_COLLAPSE
    }
}

/// Dormancy, Ctrl click-through, and fullscreen hiding policy.
#[derive(Clone, Debug)]
pub struct DormantPolicy {
    pub idle_since: Option<f64>,
    pub pointer_near: bool,
    pub ctrl_held: bool,
    pub fullscreen_app: bool,
}

impl Default for DormantPolicy {
    fn default() -> Self {
        Self {
            idle_since: None,
            pointer_near: false,
            ctrl_held: false,
            fullscreen_app: false,
        }
    }
}

impl DormantPolicy {
    /// Updates standby idle timer and returns whether the island should currently collapse into the 72×8 dormant bar.
    pub fn evaluate_dormant(&mut self, standby: bool, now: f64) -> bool {
        if !standby || self.pointer_near {
            self.idle_since = None;
            return false;
        }
        let since = *self.idle_since.get_or_insert(now);
        now - since >= DORMANT_IDLE_SECS
    }

    /// Seconds remaining until entering dormant state, if counting down.
    pub fn seconds_until_dormant(&self, now: f64) -> Option<f64> {
        let since = self.idle_since?;
        let left = DORMANT_IDLE_SECS - (now - since);
        (left > 0.0).then_some(left)
    }

    /// Whether the island should be hidden right now because a fullscreen app covers the monitor.
    pub fn hidden_by_fullscreen(&self, mode: &IslandMode) -> bool {
        self.fullscreen_app && !mode.overrides_fullscreen()
    }

    /// Whether mouse clicks should pass completely through the island (`Ctrl` held).
    pub fn is_click_through(&self) -> bool {
        self.ctrl_held
    }

    /// Manually wakes the island out of dormancy (e.g., tray click or hover).
    pub fn wake(&mut self, now: f64) {
        self.idle_since = Some(now);
    }
}

/// Fixed transparent stage geometry mapping capsule coordinates to screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageGeometry {
    pub stage_origin_dp: (f64, f64),
    pub stage_size_dp: (f64, f64),
    /// Capsule rectangle in stage-local logical dp.
    pub capsule_local: RectF,
    /// Capsule rectangle in screen logical dp.
    pub capsule_screen: RectF,
}

impl StageGeometry {
    /// Computes fixed stage origin and exact capsule rectangle inside the stage.
    /// The capsule stays horizontally centred around the anchor centre (or clamped to `work_area`).
    pub fn compute(
        custom_pos: Option<[f64; 2]>,
        cap_size: (f64, f64),
        work_area: WorkArea,
    ) -> Self {
        let (cap_x, cap_y) = match custom_pos {
            Some([cx, cy]) => {
                // Treat custom_pos as the top-centre anchor `[center_x, top_y]` or clamped top-left;
                // keep legacy compatibility: clamp top-left directly.
                clamp_origin(cx, cy, cap_size.0, cap_size.1, work_area)
            }
            None => default_origin(cap_size.0, cap_size.1, work_area),
        };
        let stage_w = STAGE_WIDTH;
        let stage_h = STAGE_HEIGHT;
        let cap_local_x = (stage_w - cap_size.0) * 0.5;
        let cap_local_y = STAGE_PAD_TOP;
        let stage_x = cap_x - cap_local_x;
        let stage_y = cap_y - cap_local_y;
        Self {
            stage_origin_dp: (stage_x, stage_y),
            stage_size_dp: (stage_w, stage_h),
            capsule_local: RectF {
                x: cap_local_x,
                y: cap_local_y,
                w: cap_size.0,
                h: cap_size.1,
            },
            capsule_screen: RectF {
                x: cap_x,
                y: cap_y,
                w: cap_size.0,
                h: cap_size.1,
            },
        }
    }

    /// True ONLY when screen pixel point `(px, py)` falls inside the capsule's real visual rectangle
    /// (excluding transparent stage areas and outer shadows), and the island is visible & not click-through.
    pub fn contains_screen_pixel(
        &self,
        px: i32,
        py: i32,
        scale: f64,
        visible: bool,
        ctrl_pass_through: bool,
    ) -> bool {
        if !visible || ctrl_pass_through || scale <= 0.0 {
            return false;
        }
        let (l, t, r, b) = self.capsule_pixel_rect(scale);
        capsule_contains((px-l) as f64, (py-t) as f64, (r-l) as f64, (b-t) as f64, scale)
    }

    /// True when screen pixel point `(px, py)` is within `DORMANT_WAKE_MARGIN` dp of the capsule.
    pub fn pointer_near_capsule(&self, px: i32, py: i32, scale: f64) -> bool {
        if scale <= 0.0 {
            return false;
        }
        let lx = px as f64 / scale;
        let ly = py as f64 / scale;
        let m = DORMANT_WAKE_MARGIN;
        lx >= self.capsule_screen.x - m
            && lx <= self.capsule_screen.x + self.capsule_screen.w + m
            && ly >= self.capsule_screen.y - m
            && ly <= self.capsule_screen.y + self.capsule_screen.h + m
    }

    /// Screen pixel bounding box of the capsule (for external hit-testing without locks).
    pub fn capsule_pixel_rect(&self, scale: f64) -> (i32, i32, i32, i32) {
        let x = (self.stage_origin_dp.0 * scale).round();
        let y = (self.stage_origin_dp.1 * scale).round();
        let cap = self.capsule_local;
        let l = (x + cap.x * scale).ceil() as i32;
        let t = (y + cap.y * scale).ceil() as i32;
        let r = (x + (cap.x + cap.w) * scale).ceil() as i32;
        let b = (y + (cap.y + cap.h) * scale).ceil() as i32;
        (l, t, r, b)
    }
}

pub fn capsule_contains(x: f64, y: f64, w: f64, h: f64, scale: f64) -> bool {
    if x < 0.0 || y < 0.0 || x >= w || y >= h || scale <= 0.0 {
        return false;
    }
    let radius = (tokens::capsule_radius(h / scale) * scale).min(w * 0.5);
    let dx = (radius - x.min(w - x)).max(0.0);
    let dy = (radius - y.min(h - y)).max(0.0);
    dx * dx + dy * dy <= radius * radius
}

/// Interactive elements inside the upgraded capsule header / cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradedHit {
    None,
    Body,
    Mic,
    Stop,
    Menu,
    ReplyCopy,
    ReplyToggleExpand,
    ApproveConfirm,
    ApproveDeny,
    Hub(hub::HubHit),
}

/// Emergency stop button visual (28dp) and forgiving hit (36dp) rectangles inside a compact 44dp bar.
pub fn stop_button_rects(width: f64, height: f64) -> (RectF, RectF) {
    let bar_h = if height > 48.0 { HEADER_HEIGHT } else { height };
    let cx = width - 10.0 - STOP_VISUAL_SIZE * 0.5;
    let cy = bar_h * 0.5;
    let visual = RectF {
        x: cx - STOP_VISUAL_SIZE * 0.5,
        y: cy - STOP_VISUAL_SIZE * 0.5,
        w: STOP_VISUAL_SIZE,
        h: STOP_VISUAL_SIZE,
    };
    let hit = RectF {
        x: cx - STOP_HIT_SIZE * 0.5,
        y: cy - STOP_HIT_SIZE * 0.5,
        w: STOP_HIT_SIZE,
        h: STOP_HIT_SIZE,
    };
    (visual, hit)
}

/// Button rectangles for the inline approval card (capsule-local logical dp).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ApprovalLayout {
    pub deny: RectF,
    pub confirm: RectF,
}

impl ApprovalLayout {
    pub fn compute(width: f64, height: f64) -> Self {
        let pad = 16.0;
        let gap = 10.0;
        let btn_h = 34.0;
        let y = (height - pad - btn_h).max(40.0);
        let deny_w = 96.0;
        let confirm_w = (width - pad * 2.0 - gap - deny_w).max(120.0);
        Self {
            deny: RectF {
                x: pad,
                y,
                w: deny_w,
                h: btn_h,
            },
            confirm: RectF {
                x: pad + deny_w + gap,
                y,
                w: confirm_w,
                h: btn_h,
            },
        }
    }
}

/// Interactive button rectangles for the Reply card (capsule-local logical dp).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplyLayout {
    pub copy: RectF,
    pub expand: Option<RectF>,
    pub body_viewport: RectF,
    pub max_scroll: f64,
}

impl ReplyLayout {
    pub fn copy_rect(&self, show_stop: bool) -> RectF {
        RectF { x: self.copy.x - if show_stop { 40.0 } else { 0.0 }, ..self.copy }
    }

    pub fn compute(
        width: f64,
        height: f64,
        preview_count: usize,
        all_count: usize,
        expanded: bool,
    ) -> Self {
        let pad = 14.0;
        let copy = RectF {
            x: width - pad - 54.0,
            y: 7.0,
            w: 54.0,
            h: 22.0,
        };
        let has_more = all_count > preview_count || expanded;
        let footer_h = if has_more { 30.0 } else { 10.0 };
        let expand = has_more.then_some(RectF {
            x: pad,
            y: (height - 28.0).max(HEADER_HEIGHT + 4.0),
            w: 96.0,
            h: 22.0,
        });
        let body_top = HEADER_HEIGHT + 8.0;
        let body_h = (height - body_top - footer_h).max(20.0);
        let content_h = (if expanded { all_count } else { preview_count }) as f64 * 20.0;
        let max_scroll = if expanded {
            (content_h - body_h).max(0.0)
        } else {
            0.0
        };
        Self {
            copy,
            expand,
            body_viewport: RectF {
                x: pad,
                y: body_top,
                w: (width - pad * 2.0).max(80.0),
                h: body_h,
            },
            max_scroll,
        }
    }
}

/// Full mode-aware hit testing in capsule-local logical dp coordinates.
pub fn hit_test_mode(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    mode: &IslandMode,
    hub_snap: &HubSnapshot,
) -> UpgradedHit {
    if !capsule_contains(x, y, width, height, 1.0) {
        return UpgradedHit::None;
    }
    match mode {
        IslandMode::Dormant { .. } => UpgradedHit::Body,
        IslandMode::Hub => {
            if hub_snap.nav.page != hub::HubPage::Main {
                return hub::SettingsLayout::compute(width, height, hub_snap).hit_test(x, y)
                    .map_or(UpgradedHit::Body, UpgradedHit::Hub);
            }
            let layout = HubLayout::compute(width);
            match layout.hit_test(x, y) {
                Some(hub::HubHit::Reasoning(_) | hub::HubHit::FastToggle)
                    if !hub_snap.supports_brain_tuning || !hub_snap.connected => UpgradedHit::Body,
                Some(hit) => UpgradedHit::Hub(hit),
                None => UpgradedHit::Body,
            }
        }
        IslandMode::Approving { .. } => {
            let layout = ApprovalLayout::compute(width, height);
            if layout.confirm.contains(x, y) {
                UpgradedHit::ApproveConfirm
            } else if layout.deny.contains(x, y) {
                UpgradedHit::ApproveDeny
            } else {
                UpgradedHit::Body
            }
        }
        IslandMode::Thinking { .. } | IslandMode::Working { acting: true, .. } => {
            let (_, stop_hit) = stop_button_rects(width, height);
            if stop_hit.contains(x, y) {
                return UpgradedHit::Stop;
            }
            UpgradedHit::Body
        }
        IslandMode::Replying {
            preview_lines,
            all_lines,
            expanded,
            show_stop,
            ..
        } => {
            if *show_stop {
                let (_, stop_hit) = stop_button_rects(width, height);
                if stop_hit.contains(x, y) {
                    return UpgradedHit::Stop;
                }
            }
            let layout =
                ReplyLayout::compute(width, height, preview_lines.len(), all_lines.len(), *expanded);
            if layout.copy_rect(*show_stop).contains(x, y) {
                return UpgradedHit::ReplyCopy;
            }
            if let Some(exp) = layout.expand {
                if exp.contains(x, y) {
                    return UpgradedHit::ReplyToggleExpand;
                }
            }
            UpgradedHit::Body
        }
        IslandMode::Idle { .. }
        | IslandMode::AlwaysListening { .. }
        | IslandMode::Listening { .. }
        | IslandMode::Working { acting: false, .. } => {
            let rects = button_rects(width, height, false);
            if rects.menu.contains(x, y) {
                UpgradedHit::Menu
            } else if rects.mic.contains(x, y) {
                UpgradedHit::Mic
            } else {
                UpgradedHit::Body
            }
        }
    }
}

