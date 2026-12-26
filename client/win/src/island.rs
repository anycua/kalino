//! Pure-logic state machine, smooth geometry interpolation, button hit-testing, and screen-work-area
//! clamping for the top Dynamic Island capsule. Kept platform-independent so all layout, animation,
//! and interaction boundaries can be verified in headless unit tests.

use crate::bubble::{self, BubbleFrame};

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
    (0.5 + 0.5 * (phase * 2.8).sin()).clamp(0.0, 1.0)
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
