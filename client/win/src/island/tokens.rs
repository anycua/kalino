//! Shared SkyVox surfaces, ink and signal colors, type families and geometry bounds.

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

pub const BG_OBSIDIAN: Rgb = (6, 6, 8);
pub const BG_OBSIDIAN_CARD: Rgb = (18, 18, 22);
/// Slightly lifted surface for hovered controls.
pub const BG_OBSIDIAN_RAISED: Rgb = (32, 32, 37);
pub const BG_ALPHA_ONLINE: f64 = 0.98;
pub const BG_ALPHA_OFFLINE: f64 = 0.97;
/// Translucent opacity when holding `Ctrl` for click-through inspection.
pub const CTRL_PASS_ALPHA: f64 = 0.28;

/// Neutral helpers and subtle surface layering.
pub const WHITE: Rgb = (255, 255, 255);
pub const BLACK: Rgb = (0, 0, 0);
pub const CARD_BG_ALPHA: f64 = 0.88;
pub const CARD_HOVER_ALPHA: f64 = 0.08;
pub const CARD_SELECTED_ALPHA: f64 = 0.14;
pub const TOP_GLOW_ALPHA: f64 = 0.055;
pub const BOTTOM_SHADE_ALPHA: f64 = 0.26;
pub const HAIRLINE_ALPHA: f64 = 0.16;

pub const ACCENT_NEBULA: Rgb = (126, 149, 166);
pub const ACCENT_NEBULA_SOFT: Rgb = (205, 220, 229);
pub const ACCENT_NEBULA_DEEP: Rgb = (74, 74, 84);

/// Fiery ember orange energy family (listening particle jet, active pulse, approval warning, Fast badge).
pub const ACCENT_EMBER: Rgb = (0xFF, 0x6B, 0x2B);       // #FF6B2B
pub const ACCENT_EMBER_GLOW: Rgb = (0xFF, 0x9E, 0x44);  // #FF9E44

pub const ACCENT_LISTEN: Rgb = (0x52, 0xE2, 0xB0);
pub const ACCENT_THINK: Rgb = (0x7A, 0xCC, 0xFF);
pub const ACCENT_SHIMMER: Rgb = (0x79, 0xE7, 0xF5);
pub const ACCENT_APPROVE: Rgb = ACCENT_EMBER_GLOW;  // #FF9E44 Fiery amber approval / Fast badge
pub const ACCENT_DANGER: Rgb = (0xFF, 0x5A, 0x52);  // #FF5A52 Coral red emergency stop

/// Ice-silver high-contrast typography ink scale.
pub const TEXT_PRIMARY: Rgb = WHITE;
pub const TEXT_SECONDARY: Rgb = (214, 214, 223);
pub const TEXT_MUTED: Rgb = (167, 171, 181);
pub const DOT_OFFLINE: Rgb = TEXT_MUTED;

/// Lower luminance for persistent reading surfaces. Transient signals use the vivid ink above.
pub mod reading {
    use super::Rgb;
    pub const BG_OBSIDIAN: Rgb = (13, 14, 18);
    pub const BG_OBSIDIAN_CARD: Rgb = (21, 23, 31);
    pub const BG_OBSIDIAN_RAISED: Rgb = (32, 35, 44);
    pub const TEXT_PRIMARY: Rgb = (232, 235, 242);
    pub const TEXT_SECONDARY: Rgb = (169, 177, 193);
    pub const TEXT_MUTED: Rgb = (154, 161, 178);
    pub const RULE: Rgb = (90, 97, 115);
    pub const ACCENT_SHIMMER: Rgb = (136, 174, 212);
    pub const ACCENT_LISTEN: Rgb = (107, 194, 155);
    pub const ACCENT_EMBER_GLOW: Rgb = (226, 156, 107);
    pub const ACCENT_DANGER: Rgb = (220, 120, 107);
}

// ------------------------------------------------------------------ 7-layer soft ambient shadow

/// `(y_offset_dp, spread_dp, alpha)` from outermost soft ambient penumbra to tight contact shadow.
pub const SHADOW_LAYERS: [(f64, f64, f64); 7] = [
    (5.0, 9.0, 0.012),
    (4.0, 7.0, 0.017),
    (3.0, 5.5, 0.023),
    (2.5, 4.0, 0.032),
    (2.0, 3.0, 0.046),
    (1.5, 2.0, 0.060),
    (0.8, 1.0, 0.090),
];

// ------------------------------------------------------------------ Typography

pub const FONT_LATIN: &str = "Segoe UI Variable Text";
pub const FONT_CJK: &str = "Microsoft YaHei UI";
pub const FONT_MONO: &str = "Cascadia Mono";
pub const FONT_MONO_FALLBACK: &str = "Consolas";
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

/// Continuous corner radius `min(height / 2, 30)` so compact pills stay full-round while cards open into generous 30dp corners.
pub fn capsule_radius(height: f64) -> f64 {
    (height * 0.5).min(30.0).max(2.0)
}
