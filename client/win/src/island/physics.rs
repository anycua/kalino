//! Pure-logic jelly spring deformation, travel-adaptive overshoot damping, voice-energy breathing,
//! 220ms single/double-click coordination, drag velocity tracking with reversal detection,
//! flick momentum projection, omnidirectional multi-monitor magnetic snapping, and relative-offset
//! 2D position spring animation for the Dynamic Island.

use crate::island::spring::{
    Spring1D, SpringPreset, SPRING_JELLY_APPROVAL, SPRING_JELLY_COLLAPSE, SPRING_JELLY_DEFORM,
    SPRING_JELLY_EXPAND, SPRING_JELLY_POSITION, SPRING_JELLY_POSITION_TOP, SPRING_VOICE_BREATH,
};
use crate::island::tokens::{
    SAFE_MAX_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_WIDTH, SAFE_MIN_CAPSULE_HEIGHT,
    SAFE_MIN_CAPSULE_WIDTH,
};
use crate::island::{
    clamp_origin, default_origin, mode_target_size, IslandMode, WorkArea, IDLE_SIZE, TOP_MARGIN,
};
use std::collections::VecDeque;

// ------------------------------------------------------------------ Constants (logical dp / secs)

/// Top-edge snap band in logical dp (snaps to `work_area.top + TOP_MARGIN`).
pub const SNAP_TOP_THRESHOLD: f64 = 28.0;
/// Top-center horizontal magnetic band when inside the top snap band, in logical dp.
pub const SNAP_TOP_CENTER_THRESHOLD: f64 = 36.0;
/// Left / right / bottom edge snap band in logical dp.
pub const SNAP_EDGE_THRESHOLD: f64 = 24.0;
/// Breathing margin preserved along left, right, and bottom edges so all 7 shadow layers stay intact.
pub const EDGE_MARGIN: f64 = 10.0;

/// Sliding window duration for drag release velocity estimation (~80ms).
pub const VELOCITY_WINDOW_SECS: f64 = 0.080;
/// Maximum idle pause before release after which velocity is considered zeroed (user stopped cleanly).
pub const VELOCITY_STALE_SECS: f64 = 0.065;
/// Minimum release speed (dp/s) to engage flick momentum glide.
pub const FLICK_MIN_SPEED: f64 = 140.0;
/// Maximum clamped release velocity (dp/s).
pub const MAX_FLICK_SPEED: f64 = 2400.0;
/// Exponential deceleration constant (1/s) for flick landing projection (`delta = v / FLICK_DECEL`).
pub const FLICK_DECEL: f64 = 6.5;
/// Upper bound on single flick projection distance (dp) so the island stays easy to track.
pub const MAX_FLICK_DISTANCE: f64 = 280.0;
/// Fraction of flick velocity preserved into the 2D position spring on release.
pub const FLICK_VELOCITY_CARRY: f64 = 0.72;

/// Minimum pointer speed (dp/s) before jelly drag stretch engages.
pub const DRAG_STRETCH_DEADZONE: f64 = 45.0;
/// Maximum drag-stretch deformation deltas in logical dp.
pub const MAX_STRETCH_W_POS: f64 = 14.0;
pub const MAX_STRETCH_W_NEG: f64 = -6.0;
pub const MAX_STRETCH_H_POS: f64 = 12.0;
pub const MAX_STRETCH_H_NEG: f64 = -5.0;

/// Subtle press squash ratio (~3.0% instantaneous compression on pointer down for compact pills).
pub const PRESS_SQUASH_RATIO: f64 = -0.030;
/// Hard per-axis cap (in logical dp) on press squash/pop so compact buttons never noticeably shift.
pub const PRESS_SQUASH_MAX_DP: f64 = 3.0;
/// Maximum single-axis overshoot (in logical dp) for travel-adaptive size morphing.
pub const MAX_TRAVEL_OVERSHOOT_DP: f64 = 4.0;

/// Voice-breathing width delta bounds in logical dp (`[-4, +8]`).
pub const VOICE_BREATH_MIN_DP: f64 = -4.0;
pub const VOICE_BREATH_MAX_DP: f64 = 8.0;

/// Dedicated double-click window for custom-positioned body taps (220ms), preventing accidental Hub flash/Quit clicks.
pub const DOUBLE_CLICK_WINDOW_SECS: f64 = 0.220;
pub const DOUBLE_CLICK_WINDOW_MS: u32 = 220;

const DEFORM_POS_EPS: f64 = 0.08;
const DEFORM_VEL_EPS: f64 = 0.45;
const SCALE_POS_EPS: f64 = 0.001;
const SCALE_VEL_EPS: f64 = 0.008;

// ------------------------------------------------------------------ Safe sizing & travel-adaptive jelly presets

/// Clamps any rendered capsule `(width, height)` inside the fixed transparent stage's safe
/// shadow margin so none of the 7 soft shadow layers can ever clip at the window edges.
pub fn clamp_capsule_size(size: (f64, f64)) -> (f64, f64) {
    (
        size.0.clamp(SAFE_MIN_CAPSULE_WIDTH, SAFE_MAX_CAPSULE_WIDTH),
        size.1.clamp(SAFE_MIN_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_HEIGHT),
    )
}

/// Selects the base underdamped Q-bouncy jelly spring preset (`zeta ~= 0.72..=0.76`) for width/height morphing.
pub fn jelly_preset_for(current_size: (f64, f64), next_mode: &IslandMode) -> SpringPreset {
    if matches!(next_mode, IslandMode::Approving { .. }) {
        return SPRING_JELLY_APPROVAL;
    }
    let next_size = mode_target_size(next_mode);
    let cur_area = current_size.0 * current_size.1;
    let next_area = next_size.0 * next_size.1;
    if next_area >= cur_area {
        SPRING_JELLY_EXPAND
    } else {
        SPRING_JELLY_COLLAPSE
    }
}

/// Adapts a base jelly spring preset's damping to the travel distance so small transitions remain
/// lively (~3% overshoot) while large Hub expansions/collapses cap peak overshoot to `<= 4.0 dp`.
pub fn adaptive_jelly_preset(base: SpringPreset, travel_dp: f64) -> SpringPreset {
    let travel = travel_dp.abs();
    if travel < 1.0 {
        return base;
    }
    let p = (MAX_TRAVEL_OVERSHOOT_DP / travel).clamp(0.005, 0.05);
    let ln_p = p.ln();
    let zeta = (-ln_p / (std::f64::consts::PI * std::f64::consts::PI + ln_p * ln_p).sqrt())
        .clamp(0.74, 0.90);
    SpringPreset {
        stiffness: base.stiffness,
        damping: 2.0 * zeta * base.stiffness.sqrt(),
    }
}

/// Computes travel-adaptive `(width_preset, height_preset)` for transitioning from `current_size` to `next_mode`.
pub fn jelly_presets_for_travel(
    current_size: (f64, f64),
    next_mode: &IslandMode,
) -> (SpringPreset, SpringPreset) {
    let base = jelly_preset_for(current_size, next_mode);
    let target = mode_target_size(next_mode);
    (
        adaptive_jelly_preset(base, (target.0 - current_size.0).abs()),
        adaptive_jelly_preset(base, (target.1 - current_size.1).abs()),
    )
}

/// Whole-card press squash is ONLY enabled for compact pill modes; large interactive cards
/// (`Hub`, `Approving`, `Replying`) must remain rock-steady so buttons never drift or cancel 600ms holds.
pub fn allows_press_squash(mode: &IslandMode) -> bool {
    !matches!(
        mode,
        IslandMode::Hub | IslandMode::Approving { .. } | IslandMode::Replying { .. }
    )
}

/// Decides whether the dedicated render thread should stay in the 120fps `DwmFlush` loop or block
/// at ~0% CPU. Respects `reduced_motion`: under reduced motion, `Listening`, `Thinking`, and `Working`
/// never spin at 120fps and instead repaint on demand (audio/caption/status events or 1s timer).
#[allow(clippy::too_many_arguments)]
pub fn needs_continuous_render(
    mode: &IslandMode,
    reduced_motion: bool,
    spring_moving: bool,
    deform_moving: bool,
    voice_moving: bool,
    pos_moving: bool,
    fade_moving: bool,
    drag_stretch_pending: bool,
    approval_holding: bool,
    reply_needs_fast_timer: bool,
) -> bool {
    if approval_holding
        || reply_needs_fast_timer
        || matches!(
            mode,
            IslandMode::Replying {
                final_progress: Some(_),
                ..
            }
        )
    {
        return true;
    }
    if reduced_motion {
        return false;
    }
    spring_moving
        || deform_moving
        || voice_moving
        || pos_moving
        || fade_moving
        || drag_stretch_pending
        || matches!(
            mode,
            IslandMode::Listening { .. }
                | IslandMode::Thinking { .. }
                | IslandMode::Working { acting: true, .. }
        )
}

// ------------------------------------------------------------------ Single vs double-click coordinator (P0-1)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyDownEffect {
    None,
    /// Second tap landed within 220ms on a custom-positioned island: immediately fly home, never flash Hub.
    FlyHome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyUpEffect {
    None,
    /// Island is already at top center: open Control Hub immediately with 0ms latency.
    OpenHubNow,
    /// Island is at a custom position: defer Hub open by 220ms so a quick second press flies home cleanly.
    DeferHubOpen,
}

/// Resolves the conflict between single-click (open Hub) and double-click (fly to top center)
/// on the blank body area without ever flashing Hub or misclicking Quit on the second press.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClickCoordinator {
    pending_hub_deadline: Option<f64>,
    last_tap_deadline: Option<f64>,
}

impl ClickCoordinator {
    pub fn cancel(&mut self) {
        self.pending_hub_deadline = None;
        self.last_tap_deadline = None;
    }

    pub fn has_pending_hub(&self) -> bool {
        self.pending_hub_deadline.is_some()
    }

    /// Evaluates a `WM_LBUTTONDOWN` on the blank body area.
    /// If a previous non-drag tap occurred within 220ms while at a custom position, intercepts
    /// immediately on the second **press** to trigger `FlyHome` without flashing Hub.
    pub fn on_body_down(&mut self, now: f64, at_top_center: bool) -> BodyDownEffect {
        if !at_top_center {
            if let Some(deadline) = self.pending_hub_deadline {
                if now <= deadline {
                    self.cancel();
                    return BodyDownEffect::FlyHome;
                }
            }
            if let Some(deadline) = self.last_tap_deadline {
                if now <= deadline {
                    self.cancel();
                    return BodyDownEffect::FlyHome;
                }
            }
        }
        self.pending_hub_deadline = None;
        BodyDownEffect::None
    }

    /// Evaluates a non-drag `WM_LBUTTONUP` on the blank body area.
    pub fn on_body_tap_up(
        &mut self,
        now: f64,
        at_top_center: bool,
        can_open_hub: bool,
    ) -> BodyUpEffect {
        if at_top_center {
            self.cancel();
            return if can_open_hub {
                BodyUpEffect::OpenHubNow
            } else {
                BodyUpEffect::None
            };
        }
        let deadline = now + DOUBLE_CLICK_WINDOW_SECS;
        self.last_tap_deadline = Some(deadline);
        if can_open_hub {
            self.pending_hub_deadline = Some(deadline);
            BodyUpEffect::DeferHubOpen
        } else {
            self.pending_hub_deadline = None;
            BodyUpEffect::None
        }
    }

    /// Called when the 220ms deferred-click timer fires. Returns `true` if Hub should now open.
    pub fn on_timer(&mut self, now: f64) -> bool {
        if let Some(deadline) = self.pending_hub_deadline {
            if now + 0.002 >= deadline {
                self.pending_hub_deadline = None;
                return true;
            }
        }
        false
    }
}

// ------------------------------------------------------------------ Voice energy breathing

/// Calm, organic width breathing driven by live microphone loudness while in `Listening` mode.
#[derive(Clone, Copy, Debug)]
pub struct VoiceBreath {
    spring: Spring1D,
}

impl Default for VoiceBreath {
    fn default() -> Self {
        Self {
            spring: Spring1D::new(0.0, SPRING_VOICE_BREATH),
        }
    }
}

impl VoiceBreath {
    /// Updates the voice-breathing spring. Returns `true` if still animating.
    pub fn step(
        &mut self,
        listening: bool,
        loudness: f64,
        phase: f64,
        dt: f64,
        less_motion: bool,
    ) -> bool {
        if less_motion {
            self.spring.snap(0.0);
            return false;
        }
        let target = if listening {
            let energy = loudness.clamp(0.0, 1.0).powf(0.75);
            let gentle_ripple = (phase * 3.2).sin() * 1.6;
            (energy * 9.5 + gentle_ripple - 1.5).clamp(VOICE_BREATH_MIN_DP, VOICE_BREATH_MAX_DP)
        } else {
            0.0
        };
        self.spring.set_target(target, SPRING_VOICE_BREATH);
        self.spring
            .step_with_eps(dt, false, DEFORM_POS_EPS, DEFORM_VEL_EPS)
    }

    pub fn width_delta(&self) -> f64 {
        self.spring
            .value
            .clamp(VOICE_BREATH_MIN_DP, VOICE_BREATH_MAX_DP)
    }

    pub fn is_settled(&self) -> bool {
        self.spring.is_settled_within(DEFORM_POS_EPS, DEFORM_VEL_EPS)
    }
}

// ------------------------------------------------------------------ Edge / dock enums & multi-monitor helpers

/// Screen work-area boundary for magnetic snap or wall impact squash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImpactEdge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DockX {
    #[default]
    Free,
    Center,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DockY {
    #[default]
    Free,
    Top,
    Bottom,
}

/// Semantic docking relationship relative to the current monitor's work area so expanding
/// into Hub/Reply near an edge clamps cleanly inside the screen and collapses back neatly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DockAnchor {
    pub x: DockX,
    pub y: DockY,
}

impl DockAnchor {
    pub const TOP_CENTER: Self = Self {
        x: DockX::Center,
        y: DockY::Top,
    };

    pub fn is_top_center(self) -> bool {
        self.x == DockX::Center && self.y == DockY::Top
    }

    pub fn from_snap(snap: &SnapResult) -> Self {
        let y = match snap.snapped_y {
            Some(ImpactEdge::Top) => DockY::Top,
            Some(ImpactEdge::Bottom) => DockY::Bottom,
            _ => DockY::Free,
        };
        let x = if snap.is_top_center {
            DockX::Center
        } else {
            match snap.snapped_x {
                Some(ImpactEdge::Left) => DockX::Left,
                Some(ImpactEdge::Right) => DockX::Right,
                _ => DockX::Free,
            }
        };
        Self { x, y }
    }

    /// Infers docking from an already-persisted position on startup (evaluated in the destination
    /// monitor's own logical dp space with `IDLE_SIZE` reference).
    pub fn infer(custom_pos: Option<[f64; 2]>, size: (f64, f64), wa: WorkArea) -> Self {
        let Some([x, y]) = custom_pos else {
            return Self::TOP_CENTER;
        };
        let (cx, cy) = clamp_origin(x, y, size.0, size.1, wa);
        let dist_top = cy - wa.top;
        let dist_bottom = (wa.top + wa.height) - (cy + size.1);
        let dist_left = cx - wa.left;
        let dist_right = (wa.left + wa.width) - (cx + size.0);

        let dy = if (dist_top - TOP_MARGIN).abs() <= 2.5 {
            DockY::Top
        } else if (dist_bottom - EDGE_MARGIN).abs() <= 2.5 {
            DockY::Bottom
        } else {
            DockY::Free
        };
        let center_delta = ((cx + size.0 * 0.5) - (wa.left + wa.width * 0.5)).abs();
        let dx = if dy == DockY::Top && center_delta <= 2.5 {
            DockX::Center
        } else if (dist_left - EDGE_MARGIN).abs() <= 2.5 {
            DockX::Left
        } else if (dist_right - EDGE_MARGIN).abs() <= 2.5 {
            DockX::Right
        } else {
            DockX::Free
        };
        Self { x: dx, y: dy }
    }
}

/// Resolves the capsule origin while honoring edge docking during size transitions (e.g. Hub expand/collapse),
/// shrinking symmetrically around centre when freely placed into `Dormant`, and clamping strictly inside `wa`.
pub fn resolve_docked_origin(
    custom_pos: Option<[f64; 2]>,
    dock: DockAnchor,
    size: (f64, f64),
    wa: WorkArea,
) -> (f64, f64) {
    let Some([saved_x, saved_y]) = custom_pos else {
        return default_origin(size.0, size.1, wa);
    };
    let x = match dock.x {
        DockX::Center => wa.left + (wa.width - size.0) * 0.5,
        DockX::Left => wa.left + EDGE_MARGIN,
        DockX::Right => wa.left + wa.width - size.0 - EDGE_MARGIN,
        DockX::Free => {
            if size.0 < IDLE_SIZE.0 {
                saved_x + (IDLE_SIZE.0 - size.0) * 0.5
            } else {
                saved_x
            }
        }
    };
    let y = match dock.y {
        DockY::Top => wa.top + TOP_MARGIN,
        DockY::Bottom => wa.top + wa.height - size.1 - EDGE_MARGIN,
        DockY::Free => {
            if size.1 < IDLE_SIZE.1 {
                saved_y + (IDLE_SIZE.1 - size.1) * 0.5
            } else {
                saved_y
            }
        }
    };
    clamp_origin(x, y, size.0, size.1, wa)
}

/// Normalizes a docked origin to `IDLE_SIZE` inside the destination monitor's logical `work_area`
/// before persisting to disk, ensuring restarts (even across mixed DPIs or while expanded) preserve docking.
pub fn normalize_persist_origin(
    target_mon_dp: (f64, f64),
    dock: DockAnchor,
    wa_mon_dp: WorkArea,
) -> (f64, f64) {
    resolve_docked_origin(
        Some([target_mon_dp.0, target_mon_dp.1]),
        dock,
        IDLE_SIZE,
        wa_mon_dp,
    )
}

/// Pure-logic helper matching monitor selection by the stable small-capsule reference centre
/// (`IDLE_SIZE`) rather than an expanded Hub size so right/bottom-docked cards never jump displays.
pub fn select_monitor_index(
    origin_primary: (f64, f64),
    ref_size_primary: (f64, f64),
    monitors_primary: &[WorkArea],
) -> usize {
    if monitors_primary.is_empty() {
        return 0;
    }
    let cx = origin_primary.0 + ref_size_primary.0 * 0.5;
    let cy = origin_primary.1 + ref_size_primary.1 * 0.5;
    if let Some((idx, _)) = monitors_primary.iter().enumerate().find(|(_, wa)| {
        cx >= wa.left && cx < wa.left + wa.width && cy >= wa.top && cy < wa.top + wa.height
    }) {
        return idx;
    }
    monitors_primary
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let da = dist_sq_to_rect(cx, cy, **a);
            let db = dist_sq_to_rect(cx, cy, **b);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map_or(0, |(idx, _)| idx)
}

fn dist_sq_to_rect(px: f64, py: f64, r: WorkArea) -> f64 {
    let nx = px.clamp(r.left, r.left + r.width);
    let ny = py.clamp(r.top, r.top + r.height);
    let dx = px - nx;
    let dy = py - ny;
    dx * dx + dy * dy
}

/// Computes `(unclamped_origin_px, clamped_origin_px)` during a live cross-monitor drag using the
/// relative pointer grab ratio `(grab_ratio_x, grab_ratio_y)` and destination monitor scale,
/// clamping only to the outer virtual-desktop bounds so there is no invisible seam wall between monitors.
pub fn drag_origin_from_cursor_px(
    cursor_px: (f64, f64),
    grab_ratio: (f64, f64),
    cap_dp: (f64, f64),
    dest_monitor_scale: f64,
    virtual_desktop_px: WorkArea,
) -> ((f64, f64), (f64, f64)) {
    let w_px = (cap_dp.0 * dest_monitor_scale).max(1.0);
    let h_px = (cap_dp.1 * dest_monitor_scale).max(1.0);
    let raw_x = cursor_px.0 - grab_ratio.0.clamp(0.0, 1.0) * w_px;
    let raw_y = cursor_px.1 - grab_ratio.1.clamp(0.0, 1.0) * h_px;
    let clamped = clamp_origin(raw_x, raw_y, w_px, h_px, virtual_desktop_px);
    ((raw_x, raw_y), clamped)
}

// ------------------------------------------------------------------ Jelly deformation (stretch + press + wall impact)

/// Computes target `(delta_w, delta_h)` in logical dp from instantaneous drag velocity `(vx, vy)` (dp/s).
/// Fast horizontal drags elongate width `+4..14 dp` and compress height `-2..5 dp` (volume-conserving jelly feel);
/// fast vertical drags elongate height and subtly narrow width.
pub fn drag_stretch_target(vx_dp_s: f64, vy_dp_s: f64) -> (f64, f64) {
    let sx = (vx_dp_s.abs() - DRAG_STRETCH_DEADZONE).max(0.0);
    let sy = (vy_dp_s.abs() - DRAG_STRETCH_DEADZONE).max(0.0);
    if sx <= 0.0 && sy <= 0.0 {
        return (0.0, 0.0);
    }
    let nx = (sx / 620.0).tanh();
    let ny = (sy / 620.0).tanh();
    let dw = (nx * MAX_STRETCH_W_POS - ny * 4.5).clamp(MAX_STRETCH_W_NEG, MAX_STRETCH_W_POS);
    let dh = (ny * MAX_STRETCH_H_POS - nx * 4.5).clamp(MAX_STRETCH_H_NEG, MAX_STRETCH_H_POS);
    (dw, dh)
}

/// Independent jelly deformation springs for drag stretch, pointer press squash-and-stretch,
/// and magnetic edge / wall-collision squash bounce.
#[derive(Clone, Copy, Debug)]
pub struct JellyDeform {
    pub dw: Spring1D,
    pub dh: Spring1D,
    pub press_scale: Spring1D,
}

impl Default for JellyDeform {
    fn default() -> Self {
        Self {
            dw: Spring1D::new(0.0, SPRING_JELLY_DEFORM),
            dh: Spring1D::new(0.0, SPRING_JELLY_DEFORM),
            press_scale: Spring1D::new(0.0, SPRING_JELLY_DEFORM),
        }
    }
}

impl JellyDeform {
    pub fn snap_zero(&mut self) {
        self.dw.snap(0.0);
        self.dh.snap(0.0);
        self.press_scale.snap(0.0);
    }

    pub fn has_target_stretch(&self) -> bool {
        self.dw.target.abs() > DEFORM_POS_EPS || self.dh.target.abs() > DEFORM_POS_EPS
    }

    /// Drives live drag-stretch target from current drag velocity in logical dp/s.
    pub fn set_drag_velocity(&mut self, vx_dp_s: f64, vy_dp_s: f64, less_motion: bool) {
        if less_motion {
            self.snap_zero();
            return;
        }
        let (tw, th) = drag_stretch_target(vx_dp_s, vy_dp_s);
        self.dw.set_target(tw, SPRING_JELLY_DEFORM);
        self.dh.set_target(th, SPRING_JELLY_DEFORM);
    }

    /// Releases drag stretch back to `(0, 0)` so the capsule snaps back with a crisp jelly bounce.
    pub fn release_drag(&mut self, less_motion: bool) {
        if less_motion {
            self.dw.snap(0.0);
            self.dh.snap(0.0);
            return;
        }
        self.dw.set_target(0.0, SPRING_JELLY_DEFORM);
        self.dh.set_target(0.0, SPRING_JELLY_DEFORM);
    }

    /// Engages a subtle ~3% squash compression when the user presses down on a compact pill.
    pub fn press_down(&mut self, less_motion: bool) {
        if less_motion {
            self.press_scale.snap(0.0);
            return;
        }
        self.press_scale
            .set_target(PRESS_SQUASH_RATIO, SPRING_JELLY_DEFORM);
        self.press_scale.impulse(-0.08);
    }

    /// Releases the press squash; when `pop` is true, adds a gentle outward bounce impulse.
    pub fn press_release(&mut self, pop: bool, less_motion: bool) {
        if less_motion {
            self.press_scale.snap(0.0);
            return;
        }
        self.press_scale.set_target(0.0, SPRING_JELLY_DEFORM);
        if pop {
            self.press_scale.impulse(0.75);
        }
    }

    /// Applies a speed-graded squash impulse perpendicular to `edge`:
    /// gentle magnetic dock (~1.5–2 dp cushion) vs hard flick wall impact (~5.5–6 dp solid jelly squash),
    /// plus subtle orthogonal volume-conserving expansion, then rebounds elastically to `(0, 0)`.
    pub fn impact_edge(&mut self, edge: ImpactEdge, impact_speed_dp_s: f64, less_motion: bool) {
        if less_motion {
            self.snap_zero();
            return;
        }
        // Calibrated for SPRING_JELLY_DEFORM (k=380, c=28.2): peak_dp ~= v0 * 0.0231.
        // Gentle dock (~100-220 dp/s) -> ~1.5-2.0 dp; hard flick (~1500 dp/s) -> ~5.5-5.9 dp.
        let speed_norm = (impact_speed_dp_s.abs() / 1600.0).clamp(0.0, 1.0);
        let squash_v = 48.0 + speed_norm.powf(0.85) * 206.0;
        let bulge_v = squash_v * 0.40;
        self.dw.set_target(0.0, SPRING_JELLY_DEFORM);
        self.dh.set_target(0.0, SPRING_JELLY_DEFORM);
        match edge {
            ImpactEdge::Left | ImpactEdge::Right => {
                self.dw.impulse(-squash_v);
                self.dh.impulse(bulge_v);
            }
            ImpactEdge::Top | ImpactEdge::Bottom => {
                self.dh.impulse(-squash_v);
                self.dw.impulse(bulge_v);
            }
        }
    }

    /// Advances all deformation springs by `dt`. Returns `true` if still animating.
    pub fn step(&mut self, dt: f64, less_motion: bool) -> bool {
        if less_motion {
            self.snap_zero();
            return false;
        }
        let mw = self
            .dw
            .step_with_eps(dt, false, DEFORM_POS_EPS, DEFORM_VEL_EPS);
        let mh = self
            .dh
            .step_with_eps(dt, false, DEFORM_POS_EPS, DEFORM_VEL_EPS);
        let ms = self
            .press_scale
            .step_with_eps(dt, false, SCALE_POS_EPS, SCALE_VEL_EPS);
        self.dw.value = self.dw.value.clamp(-10.0, 16.0);
        self.dh.value = self.dh.value.clamp(-8.0, 14.0);
        self.press_scale.value = self.press_scale.value.clamp(-0.06, 0.04);
        mw || mh || ms
    }

    pub fn is_settled(&self) -> bool {
        self.dw.is_settled_within(DEFORM_POS_EPS, DEFORM_VEL_EPS)
            && self.dh.is_settled_within(DEFORM_POS_EPS, DEFORM_VEL_EPS)
            && self
                .press_scale
                .is_settled_within(SCALE_POS_EPS, SCALE_VEL_EPS)
    }

    /// Current deformation deltas `(dw, dh)` in logical dp.
    pub fn delta(&self) -> (f64, f64) {
        (self.dw.value, self.dh.value)
    }

    /// Applies press scale (capped to `<= 3.0 dp` per axis), jelly stretch/squash, and voice breathing
    /// to a base `(w, h)` size, protecting thin shapes and clamping safely within the fixed stage.
    pub fn apply_to_size(&self, base: (f64, f64), voice_dw: f64) -> (f64, f64) {
        let press_dw = (base.0 * self.press_scale.value).clamp(-PRESS_SQUASH_MAX_DP, PRESS_SQUASH_MAX_DP);
        let press_dh = (base.1 * self.press_scale.value).clamp(-PRESS_SQUASH_MAX_DP, PRESS_SQUASH_MAX_DP);
        // Limit negative compression proportionally so thin bars (e.g. 8dp dormant) never collapse.
        let min_dw = -(base.0 * 0.16).min(10.0);
        let min_dh = -(base.1 * 0.22).min(8.0);
        let eff_dw = self.dw.value.clamp(min_dw, 16.0);
        let eff_dh = self.dh.value.clamp(min_dh, 14.0);
        let w = base.0 + press_dw + eff_dw + voice_dw;
        let h = base.1 + press_dh + eff_dh;
        clamp_capsule_size((w, h))
    }
}

// ------------------------------------------------------------------ Sliding-window velocity tracker (with reversal cut)

#[derive(Clone, Copy, Debug)]
struct VelSample {
    x: f64,
    y: f64,
    t: f64,
}

/// Tracks unclamped pointer-intent samples over a ~80ms sliding window with direction-reversal
/// truncation so sharp V-turns and edge flicks respond crisply without lag.
#[derive(Clone, Debug, Default)]
pub struct VelocityTracker {
    samples: VecDeque<VelSample>,
    smoothed: (f64, f64),
    last_t: Option<f64>,
}

impl VelocityTracker {
    pub fn reset(&mut self) {
        self.samples.clear();
        self.smoothed = (0.0, 0.0);
        self.last_t = None;
    }

    /// Records a new unclamped sample `(x, y)` at monotonic timestamp `t` (secs).
    /// Returns the smoothed instantaneous velocity `(vx, vy)`.
    pub fn push(&mut self, x: f64, y: f64, t: f64) -> (f64, f64) {
        if let Some(prev) = self.samples.back().copied() {
            let dt = t - prev.t;
            if dt >= 0.001 {
                let dx = x - prev.x;
                let dy = y - prev.y;
                let raw_vx = (dx / dt).clamp(-MAX_FLICK_SPEED, MAX_FLICK_SPEED);
                let raw_vy = (dy / dt).clamp(-MAX_FLICK_SPEED, MAX_FLICK_SPEED);

                // Detect sharp direction reversal: truncate stale opposite-direction samples.
                let rev_x = dx.abs() > 2.0 && self.smoothed.0.abs() > 60.0 && dx * self.smoothed.0 < 0.0;
                let rev_y = dy.abs() > 2.0 && self.smoothed.1.abs() > 60.0 && dy * self.smoothed.1 < 0.0;
                if rev_x || rev_y {
                    self.samples.clear();
                    self.samples.push_back(prev);
                    if rev_x {
                        self.smoothed.0 = raw_vx;
                    }
                    if rev_y {
                        self.smoothed.1 = raw_vy;
                    }
                } else {
                    let alpha = (1.0 - (-dt * 28.0).exp()).clamp(0.18, 0.78);
                    self.smoothed.0 += (raw_vx - self.smoothed.0) * alpha;
                    self.smoothed.1 += (raw_vy - self.smoothed.1) * alpha;
                }
            }
        }
        self.samples.push_back(VelSample { x, y, t });
        self.last_t = Some(t);
        self.prune(t);
        self.smoothed
    }

    fn prune(&mut self, now: f64) {
        while self.samples.len() > 2 {
            if let Some(front) = self.samples.front() {
                if now - front.t > VELOCITY_WINDOW_SECS {
                    self.samples.pop_front();
                    continue;
                }
            }
            break;
        }
        if self.samples.len() > 32 {
            let drop_n = self.samples.len() - 32;
            self.samples.drain(..drop_n);
        }
    }

    /// Time elapsed since the last pointer sample, used to decay drag stretch when the user pauses mid-drag.
    pub fn idle_since_last(&self, now: f64) -> f64 {
        self.last_t.map_or(f64::INFINITY, |t| (now - t).max(0.0))
    }

    /// Computes release flick velocity `(vx, vy)` blending trailing ~80ms window displacement
    /// with smoothed velocity. Returns `(0, 0)` if the pointer rested before release.
    pub fn release_velocity(&mut self, now: f64) -> (f64, f64) {
        self.prune(now);
        let Some(last) = self.samples.back().copied() else {
            return (0.0, 0.0);
        };
        if now - last.t > VELOCITY_STALE_SECS {
            return (0.0, 0.0);
        }
        let Some(first) = self.samples.front().copied() else {
            return (0.0, 0.0);
        };
        let dt = last.t - first.t;
        if dt < 0.004 {
            return (0.0, 0.0);
        }
        let win_vx = ((last.x - first.x) / dt).clamp(-MAX_FLICK_SPEED, MAX_FLICK_SPEED);
        let win_vy = ((last.y - first.y) / dt).clamp(-MAX_FLICK_SPEED, MAX_FLICK_SPEED);
        // Blend window mean (55%) with live smoothed velocity (45%) for crisp yet jitter-free flicks.
        let vx = (win_vx * 0.55 + self.smoothed.0 * 0.45).clamp(-MAX_FLICK_SPEED, MAX_FLICK_SPEED);
        let vy = (win_vy * 0.55 + self.smoothed.1 * 0.45).clamp(-MAX_FLICK_SPEED, MAX_FLICK_SPEED);
        (vx, vy)
    }
}

// ------------------------------------------------------------------ Flick projection & omnidirectional snapping

/// Output of omnidirectional magnetic edge + top-center snapping with flick prediction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapResult {
    /// Final target top-left origin in the target monitor's logical dp space.
    pub target: (f64, f64),
    /// Horizontal snapped edge (`Left` or `Right`), if any.
    pub snapped_x: Option<ImpactEdge>,
    /// Vertical snapped edge (`Top` or `Bottom`), if any.
    pub snapped_y: Option<ImpactEdge>,
    /// Whether flick momentum projected past a horizontal boundary.
    pub hit_wall_x: bool,
    /// Whether flick momentum projected past a vertical boundary.
    pub hit_wall_y: bool,
    /// True when snapped to the top-center magnetic anchor of the work area.
    pub is_top_center: bool,
}

impl SnapResult {
    pub fn dock_anchor(&self) -> DockAnchor {
        DockAnchor::from_snap(self)
    }
}

/// Projects an exponential-decay flick landing position from `origin` and `velocity` (dp/s).
pub fn project_flick(origin: (f64, f64), velocity: (f64, f64)) -> (f64, f64) {
    let speed = velocity.0.hypot(velocity.1);
    if speed < FLICK_MIN_SPEED {
        return origin;
    }
    let mut dx = velocity.0 / FLICK_DECEL;
    let mut dy = velocity.1 / FLICK_DECEL;
    let dist = dx.hypot(dy);
    if dist > MAX_FLICK_DISTANCE && dist > 0.0 {
        let s = MAX_FLICK_DISTANCE / dist;
        dx *= s;
        dy *= s;
    }
    (origin.0 + dx, origin.1 + dy)
}

/// Computes the omnidirectional magnetic snap target for a capsule of `size` released at `origin`
/// with `velocity` inside `work_area` (all in the destination monitor's logical dp).
pub fn compute_snap(
    origin: (f64, f64),
    velocity: (f64, f64),
    size: (f64, f64),
    work_area: WorkArea,
) -> SnapResult {
    let projected = project_flick(origin, velocity);
    let min_x = work_area.left;
    let min_y = work_area.top;
    let max_x = (work_area.left + work_area.width - size.0).max(min_x);
    let max_y = (work_area.top + work_area.height - size.1).max(min_y);

    let hit_wall_x = (projected.0 <= min_x + EDGE_MARGIN && velocity.0 < -FLICK_MIN_SPEED * 0.5)
        || (projected.0 >= max_x - EDGE_MARGIN && velocity.0 > FLICK_MIN_SPEED * 0.5);
    let hit_wall_y = (projected.1 <= min_y + TOP_MARGIN && velocity.1 < -FLICK_MIN_SPEED * 0.5)
        || (projected.1 >= max_y - EDGE_MARGIN && velocity.1 > FLICK_MIN_SPEED * 0.5);

    let (cx, cy) = clamp_origin(projected.0, projected.1, size.0, size.1, work_area);

    let dist_top = cy - work_area.top;
    let dist_bottom = (work_area.top + work_area.height) - (cy + size.1);
    let dist_left = cx - work_area.left;
    let dist_right = (work_area.left + work_area.width) - (cx + size.0);

    // 1. Vertical snapping: top (<= 28dp) takes precedence over bottom (<= 24dp).
    let (target_y, snapped_y) = if dist_top <= SNAP_TOP_THRESHOLD {
        ((work_area.top + TOP_MARGIN).min(max_y), Some(ImpactEdge::Top))
    } else if dist_bottom <= SNAP_EDGE_THRESHOLD {
        (
            (work_area.top + work_area.height - size.1 - EDGE_MARGIN).max(min_y),
            Some(ImpactEdge::Bottom),
        )
    } else {
        (cy, None)
    };

    // 2. Horizontal snapping: top-center (<= 36dp when inside top band) > left/right (<= 24dp with 10dp margin).
    let wa_center_x = work_area.left + work_area.width * 0.5;
    let cap_center_x = cx + size.0 * 0.5;
    let (target_x, snapped_x, is_top_center) = if snapped_y == Some(ImpactEdge::Top)
        && (cap_center_x - wa_center_x).abs() <= SNAP_TOP_CENTER_THRESHOLD
    {
        (
            (work_area.left + (work_area.width - size.0) * 0.5).clamp(min_x, max_x),
            None,
            true,
        )
    } else if dist_left <= SNAP_EDGE_THRESHOLD {
        ((work_area.left + EDGE_MARGIN).min(max_x), Some(ImpactEdge::Left), false)
    } else if dist_right <= SNAP_EDGE_THRESHOLD {
        (
            (work_area.left + work_area.width - size.0 - EDGE_MARGIN).max(min_x),
            Some(ImpactEdge::Right),
            false,
        )
    } else {
        (cx, None, false)
    };

    let target = clamp_origin(target_x, target_y, size.0, size.1, work_area);
    SnapResult {
        target,
        snapped_x,
        snapped_y,
        hit_wall_x,
        hit_wall_y,
        is_top_center,
    }
}

// ------------------------------------------------------------------ 2D relative-offset position spring

/// Persistence action emitted once when the 2D position spring settles completely.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PersistPos {
    /// Persist `None` (primary monitor top-center default).
    TopCenter,
    /// Persist custom primary-DIP origin `[x, y]`.
    Custom([f64; 2]),
}

/// Step outcome of [`PositionSpring`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionStep {
    pub pos: (f64, f64),
    pub moving: bool,
    pub settled_persist: Option<PersistPos>,
}

/// 2D Q-bouncy position spring expressed as a relative offset `(offset_x, offset_y) -> (0, 0)`
/// around a live destination anchor. Tracking a live anchor eliminates landing jumps when
/// capsule width changes mid-flight (e.g. closing Hub into AlwaysListening while flying home).
#[derive(Clone, Copy, Debug)]
pub struct PositionSpring {
    anchor: (f64, f64),
    pub offset_x: Spring1D,
    pub offset_y: Spring1D,
    active: bool,
    impact_x: Option<(ImpactEdge, f64)>,
    impact_y: Option<(ImpactEdge, f64)>,
    pending_persist: Option<PersistPos>,
}

impl Default for PositionSpring {
    fn default() -> Self {
        Self {
            anchor: (0.0, 0.0),
            offset_x: Spring1D::new(0.0, SPRING_JELLY_POSITION),
            offset_y: Spring1D::new(0.0, SPRING_JELLY_POSITION),
            active: false,
            impact_x: None,
            impact_y: None,
            pending_persist: None,
        }
    }
}

impl PositionSpring {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn value(&self) -> (f64, f64) {
        (self.anchor.0 + self.offset_x.value, self.anchor.1 + self.offset_y.value)
    }

    /// Extracts any unpersisted landing target (used when hiding or destroying the island mid-glide).
    pub fn take_pending_persist(&mut self) -> Option<PersistPos> {
        self.pending_persist.take()
    }

    /// Cancels any active glide (e.g. when the user grabs the capsule mid-flight).
    pub fn cancel(&mut self) {
        self.active = false;
        self.impact_x = None;
        self.impact_y = None;
        self.pending_persist = None;
        self.offset_x.velocity = 0.0;
        self.offset_y.velocity = 0.0;
    }

    /// Starts a smooth spring glide from `start` to `target` with initial `velocity`,
    /// optional edge-arrival squash impulses, and a one-shot persistence callback on settle.
    #[allow(clippy::too_many_arguments)]
    pub fn start_glide(
        &mut self,
        start: (f64, f64),
        target: (f64, f64),
        velocity: (f64, f64),
        impact_x: Option<(ImpactEdge, f64)>,
        impact_y: Option<(ImpactEdge, f64)>,
        persist: Option<PersistPos>,
        less_motion: bool,
    ) {
        self.anchor = target;
        let preset_y = if matches!(impact_y, Some((ImpactEdge::Top, _))) {
            SPRING_JELLY_POSITION_TOP
        } else {
            SPRING_JELLY_POSITION
        };
        self.offset_x.snap(start.0 - target.0);
        self.offset_y.snap(start.1 - target.1);
        self.offset_x.set_target(0.0, SPRING_JELLY_POSITION);
        self.offset_y.set_target(0.0, preset_y);
        if !less_motion {
            // Preserve 72% of release flick velocity so gliding feels fluid without brake stutter.
            self.offset_x.velocity = (velocity.0 * FLICK_VELOCITY_CARRY).clamp(-1200.0, 1200.0);
            self.offset_y.velocity = (velocity.1 * FLICK_VELOCITY_CARRY).clamp(-1200.0, 1200.0);
        }
        self.impact_x = if less_motion { None } else { impact_x };
        self.impact_y = if less_motion { None } else { impact_y };
        self.pending_persist = persist;
        self.active = true;
    }

    /// Starts an animated fly-back from `start` to top center `target`, using high top-edge damping
    /// (`zeta ~= 0.86`) so large upward flights never clip flat at `y = 0`, converting arrival into
    /// a gentle vertical jelly cushion, and clearing persisted position once settled.
    pub fn fly_to_top_center(&mut self, start: (f64, f64), target: (f64, f64), less_motion: bool) {
        self.start_glide(
            start,
            target,
            (0.0, 0.0),
            None,
            Some((ImpactEdge::Top, 220.0)),
            Some(PersistPos::TopCenter),
            less_motion,
        );
    }

    /// Advances the 2D position spring around its fixed `anchor`.
    pub fn step(&mut self, dt: f64, less_motion: bool, deform: &mut JellyDeform) -> PositionStep {
        let anchor = self.anchor;
        self.step_tracking(dt, less_motion, anchor, deform)
    }

    /// Advances the 2D position spring while dynamically tracking `live_target` (e.g. a docked anchor
    /// whose coordinates shift smoothly as the capsule shrinks from Hub to AlwaysListening).
    pub fn step_tracking(
        &mut self,
        dt: f64,
        less_motion: bool,
        live_target: (f64, f64),
        deform: &mut JellyDeform,
    ) -> PositionStep {
        self.anchor = live_target;
        if !self.active {
            return PositionStep {
                pos: self.value(),
                moving: false,
                settled_persist: None,
            };
        }
        if less_motion {
            self.offset_x.snap(0.0);
            self.offset_y.snap(0.0);
            self.active = false;
            self.impact_x = None;
            self.impact_y = None;
            let persist = self.pending_persist.take();
            return PositionStep {
                pos: self.value(),
                moving: false,
                settled_persist: persist,
            };
        }

        let prev_ox = self.offset_x.value;
        let prev_oy = self.offset_y.value;

        let mx = self.offset_x.step(dt, false);
        let my = self.offset_y.step(dt, false);

        let cur_ox = self.offset_x.value;
        let cur_oy = self.offset_y.value;

        if let Some((edge, spd)) = self.impact_x {
            let arrived = cur_ox.abs() <= 3.5 || (prev_ox * cur_ox <= 0.0 && prev_ox.abs() > 0.5);
            if arrived {
                deform.impact_edge(edge, spd.max(self.offset_x.velocity.abs()), false);
                self.impact_x = None;
            }
        }
        if let Some((edge, spd)) = self.impact_y {
            let arrived = cur_oy.abs() <= 3.5 || (prev_oy * cur_oy <= 0.0 && prev_oy.abs() > 0.5);
            if arrived {
                deform.impact_edge(edge, spd.max(self.offset_y.velocity.abs()), false);
                self.impact_y = None;
            }
        }

        let moving = mx || my;
        if !moving {
            if let Some((edge, spd)) = self.impact_x.take() {
                deform.impact_edge(edge, spd, false);
            }
            if let Some((edge, spd)) = self.impact_y.take() {
                deform.impact_edge(edge, spd, false);
            }
            self.active = false;
            let persist = self.pending_persist.take();
            return PositionStep {
                pos: self.value(),
                moving: false,
                settled_persist: persist,
            };
        }

        PositionStep {
            pos: self.value(),
            moving: true,
            settled_persist: None,
        }
    }
}
