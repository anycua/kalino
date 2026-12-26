//! Visual design tokens for the Kalino Dynamic Island: obsidian glass surface, semantic accents,
//! 7-layer soft elevation shadow, typography families, and geometry bounds.

use crate::canvas::Rgb;

/// RGBA color in 0.0..=1.0 float space for Direct2D brushes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbaF {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl RgbaF {
    pub const fn from_rgb(rgb: Rgb, alpha: f32) -> Self {
        Self {
            r: rgb.0 as f32 / 255.0,
            g: rgb.1 as f32 / 255.0,
            b: rgb.2 as f32 / 255.0,
            a: alpha,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }
}

// ------------------------------------------------------------------ Color palette

/// Primary obsidian glass surface `#0E0F12` at 94% opacity.
pub const BG_OBSIDIAN: Rgb = (0x0E, 0x0F, 0x12);
pub const BG_ALPHA_ONLINE: f64 = 0.94;
pub const BG_ALPHA_OFFLINE: f64 = 0.88;
/// Translucent opacity when holding `Ctrl` for click-through inspection.
pub const CTRL_PASS_ALPHA: f64 = 0.28;

/// Subtle surface layering without colored strokes.
pub const WHITE: Rgb = (255, 255, 255);
pub const BLACK: Rgb = (0, 0, 0);
pub const CARD_BG_ALPHA: f64 = 0.085;
pub const CARD_HOVER_ALPHA: f64 = 0.115;
pub const CARD_SELECTED_ALPHA: f64 = 0.15;
pub const TOP_GLOW_ALPHA: f64 = 0.075;
pub const BOTTOM_SHADE_ALPHA: f64 = 0.18;
pub const HAIRLINE_ALPHA: f64 = 0.08;

/// Semantic accents (one focus, one accent per state).
pub const ACCENT_LISTEN: Rgb = (0x3D, 0xDC, 0x97); // #3DDC97
pub const ACCENT_THINK: Rgb = (0x5A, 0xA2, 0xFF);  // #5AA2FF
pub const ACCENT_SHIMMER: Rgb = (0x7E, 0x74, 0xFF); // Subtle indigo-violet internal sweep for Thinking
pub const ACCENT_APPROVE: Rgb = (0xFF, 0xB5, 0x47); // #FFB547
pub const ACCENT_DANGER: Rgb = (0xFF, 0x5A, 0x52);  // #FF5A52

/// Typography ink scale.
pub const TEXT_PRIMARY: Rgb = (244, 246, 250);
pub const TEXT_SECONDARY: Rgb = (176, 184, 198);
pub const TEXT_MUTED: Rgb = (128, 136, 152);
pub const DOT_OFFLINE: Rgb = (112, 118, 130);

// ------------------------------------------------------------------ 7-layer soft ambient shadow

/// `(y_offset_dp, spread_dp, alpha)` from outermost soft ambient penumbra to tight contact shadow.
pub const SHADOW_LAYERS: [(f64, f64, f64); 7] = [
    (12.0, 14.0, 0.035),
    (9.0, 10.5, 0.045),
    (6.5, 7.5, 0.055),
    (4.5, 5.2, 0.065),
    (3.0, 3.4, 0.075),
    (1.8, 2.0, 0.085),
    (0.8, 0.9, 0.100),
];

// ------------------------------------------------------------------ Typography

pub const FONT_LATIN: &str = "Segoe UI Variable Text";
pub const FONT_CJK: &str = "Microsoft YaHei UI";
pub const FONT_ICONS: &str = "Segoe Fluent Icons";
pub const FONT_ICONS_FALLBACK: &str = "Segoe MDL2 Assets";

// ------------------------------------------------------------------ Geometry & cadence

/// Fixed transparent layered-window stage size in logical dp (fits Hub 460×560 + shadow margin).
pub const STAGE_WIDTH: f64 = 540.0;
pub const STAGE_HEIGHT: f64 = 620.0;
/// Top padding inside the fixed stage so shadows and subtle upward spring bounce never clip.
pub const STAGE_PAD_TOP: f64 = 12.0;

/// Safe capsule size bounds inside the fixed stage so all 7 shadow layers never clip at edges.
/// Horizontal margin keeps >= 22dp on both sides (`540 - 44 = 496`), vertical keeps >= 30dp below (`620 - 12 - 30 = 578`).
pub const SAFE_MIN_CAPSULE_WIDTH: f64 = 48.0;
pub const SAFE_MAX_CAPSULE_WIDTH: f64 = STAGE_WIDTH - 44.0;
pub const SAFE_MIN_CAPSULE_HEIGHT: f64 = 6.0;
pub const SAFE_MAX_CAPSULE_HEIGHT: f64 = STAGE_HEIGHT - STAGE_PAD_TOP - 30.0;

/// Dormant minimal bar size after `DORMANT_IDLE_SECS` seconds of idle standby.
pub const DORMANT_SIZE: (f64, f64) = (72.0, 8.0);
pub const DORMANT_IDLE_SECS: f64 = 8.0;
/// Pointer proximity radius (in logical dp) around the dormant bar that wakes it back to `IDLE_SIZE`.
pub const DORMANT_WAKE_MARGIN: f64 = 28.0;

/// Emergency stop button: 28dp visual circle, 36dp forgiving hit area.
pub const STOP_VISUAL_SIZE: f64 = 28.0;
pub const STOP_HIT_SIZE: f64 = 36.0;

/// Approval card bounds in logical dp.
pub const APPROVAL_WIDTH: f64 = 400.0;
pub const APPROVAL_MIN_HEIGHT: f64 = 144.0;
pub const APPROVAL_MAX_HEIGHT: f64 = 200.0;

/// Expanded Control Hub bounds in logical dp.
pub const HUB_WIDTH: f64 = 460.0;
pub const HUB_MAX_HEIGHT: f64 = 560.0;

/// Expanded Reply card bounds in logical dp (4 preview lines up to scrollable expanded height).
pub const REPLY_CARD_WIDTH: (f64, f64) = (360.0, 480.0);
pub const REPLY_CARD_HEIGHT: (f64, f64) = (64.0, 280.0);

/// High-refresh cap: 120 FPS (8.33ms minimum frame spacing on 240Hz displays).
pub const MAX_FPS: f64 = 120.0;
pub const MIN_FRAME_INTERVAL: f64 = 1.0 / MAX_FPS;

/// Continuous corner radius `min(height / 2, 26)` so pills morph smoothly into cards.
pub fn capsule_radius(height: f64) -> f64 {
    (height * 0.5).min(26.0).max(2.0)
}
