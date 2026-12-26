//! Pure-logic Devault micro-ASCII particle art engine for SkyVox:
//! deterministic SDF-dissolving particle borders, ember-to-nebula audio wave particle jets,
//! rotating nebula ASCII thinking vortex, 600ms approval density-block charging bars,
//! dormant stardust ribbons, Control Center ASCII chrome formatters, and WCAG contrast helpers.

use crate::canvas::Rgb;
use crate::island::tokens::{
    ACCENT_DANGER, ACCENT_EMBER, ACCENT_EMBER_GLOW, ACCENT_LISTEN, ACCENT_NEBULA,
    ACCENT_NEBULA_DEEP, ACCENT_NEBULA_SOFT, ACCENT_SHIMMER, TEXT_PRIMARY, TEXT_MUTED,
};

/// Public user-facing brand name.
pub const BRAND_NAME: &str = "SkyVox";
/// Uppercase ASCII banner mark.
pub const BRAND_UPPER: &str = "SKYVOX";

/// Classic 10-step ASCII luminance ramp from void to solid core.
pub const ASCII_RAMP: &[char] = &[' ', '.', ':', '-', '=', '+', '*', '#', '%', '@'];
/// Micro particle dot ladder for delicate edge dissolution.
pub const PARTICLE_GLYPHS: &[char] = &[' ', '·', '∙', '•', '●'];
/// High-density charging block ladder (`░▒▓█`) for destructive 600ms approval fills.
pub const DENSITY_BLOCKS: &[char] = &[' ', '░', '▒', '▓', '█'];

/// Replaces legacy display brand strings with `SkyVox` while preserving localized wording.
pub fn rebrand(text: &str) -> String {
    text.replace("Kalino", BRAND_NAME)
        .replace("KALINO", BRAND_UPPER)
}

/// Maps normalized intensity `0.0..=1.0` (safe against NaN/Inf/out-of-range) onto [`ASCII_RAMP`].
pub fn density_char(intensity: f64) -> char {
    let t = sanitize_unit(intensity);
    let idx = ((t * (ASCII_RAMP.len() - 1) as f64).round() as usize).min(ASCII_RAMP.len() - 1);
    ASCII_RAMP[idx]
}

/// Maps normalized intensity `0.0..=1.0` onto [`PARTICLE_GLYPHS`].
pub fn particle_glyph(intensity: f64) -> char {
    let t = sanitize_unit(intensity);
    let idx = ((t * (PARTICLE_GLYPHS.len() - 1) as f64).round() as usize)
        .min(PARTICLE_GLYPHS.len() - 1);
    PARTICLE_GLYPHS[idx]
}

/// Deterministic 2D hash returning `[0.0, 1.0)` so static particle clouds never jitter and cache cleanly.
pub fn hash2d(x: i32, y: i32, seed: u32) -> f64 {
    let mut h = (x as u32)
        .wrapping_mul(0x9E37_79B1)
        ^ (y as u32).wrapping_mul(0x85EB_CA77)
        ^ seed.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^= h >> 16;
    (h & 0x00FF_FFFF) as f64 / 16_777_216.0
}

fn sanitize_unit(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Linear RGB interpolation between `a` and `b` at `t in 0.0..=1.0`.
pub fn lerp_rgb(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let u = sanitize_unit(t);
    let ch = |x: u8, y: u8| ((x as f64) + (y as f64 - x as f64) * u).round().clamp(0.0, 255.0) as u8;
    (ch(a.0, b.0), ch(a.1, b.1), ch(a.2, b.2))
}

/// Exact signed distance field of a rounded rectangle `[0..w] x [0..h]` with corner radius `rad`.
/// Negative inside, `0` on perimeter, positive outside.
pub fn rounded_rect_sdf(px: f64, py: f64, w: f64, h: f64, rad: f64) -> f64 {
    if !px.is_finite() || !py.is_finite() || w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let hw = w * 0.5;
    let hh = h * 0.5;
    let r = rad.clamp(0.0, hw.min(hh));
    let dx = (px - hw).abs() - (hw - r);
    let dy = (py - hh).abs() - (hh - r);
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - r
}

/// Semantic particle palette role for shell and card borders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPalette {
    Panel,
    Nebula,
    Emerald,
    Listening,
    Approval,
    Offline,
}

impl ShellPalette {
    /// Returns `(core_rgb, soft_rgb, highlight_rgb)` for a given shell state.
    pub const fn colors(self) -> (Rgb, Rgb, Rgb) {
        match self {
            ShellPalette::Panel => (ACCENT_NEBULA_DEEP, super::tokens::reading::RULE, TEXT_MUTED),
            ShellPalette::Nebula => (ACCENT_NEBULA, ACCENT_NEBULA_SOFT, TEXT_PRIMARY),
            ShellPalette::Emerald => (ACCENT_LISTEN, ACCENT_NEBULA_SOFT, TEXT_PRIMARY),
            ShellPalette::Listening => (ACCENT_EMBER, ACCENT_EMBER_GLOW, TEXT_PRIMARY),
            ShellPalette::Approval => (ACCENT_EMBER, ACCENT_EMBER_GLOW, ACCENT_DANGER),
            ShellPalette::Offline => (ACCENT_NEBULA_DEEP, ACCENT_NEBULA, TEXT_MUTED),
        }
    }
}

/// Single micro-particle emitted along an SDF perimeter or outer stardust drift band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorderParticle {
    /// Local offset relative to capsule/card top-left (may extend slightly outside `0..w`, `0..h`).
    pub x: f64,
    pub y: f64,
    /// Visual radius in logical dp (`0.65..=1.25` => `1.3..=2.5dp` diameter).
    pub radius: f64,
    /// Opacity in `0.0..=1.0`.
    pub alpha: f64,
    /// Color blend factor `0.0` = core accent, `0.6` = soft accent, `1.0` = bright highlight.
    pub tone: f64,
}

/// Generates a deterministic Devault-style `style=particle` perimeter cloud + outer splash/drift
/// stardust around a capsule or card of size `(w, h)` and corner radius `rad`.
///
/// Outer drift is strictly bounded to `<= 8.0 dp` (and `<= 6.0 dp` above top edge) so particles
/// never clip against `STAGE_PAD_TOP` (12dp) or `dirty_rect_for_capsule` margins.
pub fn generate_shell_particles(
    w: f64,
    h: f64,
    rad: f64,
    seed: u32,
    outer_drift: bool,
) -> Vec<BorderParticle> {
    let mut out = Vec::new();
    fill_shell(&mut out, w, h, rad, seed, outer_drift);
    out
}

/// One independent geometry slot per rim. Position, palette and opacity are applied at paint time.
#[derive(Default)]
pub struct ParticleRim {
    key: Option<(f64, f64, f64, u32, bool)>,
    points: Vec<BorderParticle>,
}

impl ParticleRim {
    pub fn points(&mut self, w: f64, h: f64, rad: f64, seed: u32, drift: bool) -> &[BorderParticle] {
        let key = (w, h, rad, seed, drift);
        if self.key != Some(key) {
            fill_shell(&mut self.points, w, h, rad, seed, drift);
            self.key = Some(key);
        }
        &self.points
    }
}

fn fill_shell(out: &mut Vec<BorderParticle>, w: f64, h: f64, rad: f64, seed: u32, outer_drift: bool) {
    out.clear();
    if !w.is_finite() || !h.is_finite() || !rad.is_finite() || w < 8.0 || h < 4.0 {
        return;
    }
    let rad = rad.clamp(1.0, (w * 0.5).min(h * 0.5));
    let perimeter = 2.0 * (w + h - 4.0 * rad) + std::f64::consts::TAU * rad;
    // Adaptive pitch keeps small pills crisp and large Control Center cards lightweight.
    let step = if perimeter > 1400.0 {
        4.4
    } else if perimeter > 750.0 {
        3.8
    } else if h <= 14.0 {
        3.0
    } else {
        3.2
    };
    let count = ((perimeter / step).round() as usize).clamp(24, 520);
    out.reserve(count * if outer_drift { 3 } else { 2 });

    for i in 0..count {
        let u = i as f64 / count as f64;
        let (bx, by, nx, ny) = sample_rounded_perimeter(w, h, rad, u);
        let h0 = hash2d(i as i32, 1, seed);
        let h1 = hash2d(i as i32, 2, seed);
        let h2 = hash2d(i as i32, 3, seed);

        // 1. High-density core rim particle (1.2-2.0dp diameter) with micro jitter
        let jitter_t = (h0 - 0.5) * 0.35;
        let jitter_n = (h1 - 0.5) * 0.42;
        let tx = -ny;
        let ty = nx;
        let cx = bx + tx * jitter_t + nx * jitter_n;
        let cy = by + ty * jitter_t + ny * jitter_n;

        // Emphasize top-left / corner sheen and subtle rhythm like Devault particle renders
        let corner_weight = (nx.abs() * ny.abs() * 2.0).clamp(0.0, 1.0);
        // Bias the sheen toward the upper left without moving the particles during a pulse.
        let top_sheen = (-ny).max(0.0) * (0.29 - 0.11 * bx / w);
        let base_alpha = (0.34 + 0.34 * h2 + 0.20 * corner_weight + top_sheen).clamp(0.18, 0.92);
        let radius = if i % 5 == 0 { 1.05 } else { 0.65 } + 0.10 * corner_weight;

        out.push(BorderParticle {
            x: cx,
            y: cy,
            radius,
            alpha: base_alpha,
            tone: (h2 * 0.72 + corner_weight * 0.28).clamp(0.0, 1.0),
        });

        // 2. Inner soft dissolution bead (-1.6..-3.4dp inside edge) for rich volumetric edge
        if h0 > 0.42 && h >= 24.0 {
            let inward = 1.5 + h1 * 2.1;
            out.push(BorderParticle {
                x: bx - nx * inward + tx * (h2 - 0.5) * 1.6,
                y: by - ny * inward + ty * (h2 - 0.5) * 1.6,
                radius: 0.52 + 0.28 * h0,
                alpha: 0.13 + 0.17 * (1.0 - h1),
                tone: 0.25 * h2,
            });
        }

        // 3. Outer splash/drift stardust (4-8dp falloff, biased gently rightward/downward like reference)
        if outer_drift && h >= 18.0 {
            let right_bottom_bias = if nx > 0.2 || ny > 0.2 { 0.48 } else { 0.70 };
            if h2 > right_bottom_bias {
                let h3 = hash2d(i as i32, 4, seed);
                let max_drift = if ny < -0.5 { 5.2 } else { 7.8 };
                let dist = 1.8 + h3.powf(1.35) * (max_drift - 1.8);
                let fade = (1.0 - dist / (max_drift + 0.8)).clamp(0.0, 1.0);
                let drift_alpha = (0.44 * fade * fade * (0.55 + 0.45 * h0)).clamp(0.05, 0.42);
                out.push(BorderParticle {
                    x: bx + nx * dist + tx * (h1 - 0.5) * 2.4,
                    y: by + ny * dist + ty * (h1 - 0.5) * 2.4,
                    radius: 0.46 + 0.34 * fade,
                    alpha: drift_alpha,
                    tone: (0.45 + 0.55 * h3).clamp(0.0, 1.0),
                });
            }
        }
    }

}

/// Evaluates point `(x, y)` and unit outward normal `(nx, ny)` at normalized arc position `u in [0, 1)`
/// clockwise around a rounded rectangle `[0..w] x [0..h]` with corner radius `r`.
fn sample_rounded_perimeter(w: f64, h: f64, r: f64, u: f64) -> (f64, f64, f64, f64) {
    let top_len = (w - 2.0 * r).max(0.0);
    let side_len = (h - 2.0 * r).max(0.0);
    let arc_len = std::f64::consts::FRAC_PI_2 * r;
    let total = 2.0 * (top_len + side_len) + 4.0 * arc_len;
    let mut d = (u.rem_euclid(1.0)) * total;

    // Top edge (left -> right)
    if d <= top_len {
        return (r + d, 0.0, 0.0, -1.0);
    }
    d -= top_len;

    // Top-right arc (-PI/2 -> 0)
    if d <= arc_len && r > 0.0 {
        let ang = -std::f64::consts::FRAC_PI_2 + (d / arc_len) * std::f64::consts::FRAC_PI_2;
        let (c, s) = (ang.cos(), ang.sin());
        return (w - r + r * c, r + r * s, c, s);
    }
    d -= arc_len;

    // Right edge (top -> bottom)
    if d <= side_len {
        return (w, r + d, 1.0, 0.0);
    }
    d -= side_len;

    // Bottom-right arc (0 -> PI/2)
    if d <= arc_len && r > 0.0 {
        let ang = (d / arc_len) * std::f64::consts::FRAC_PI_2;
        let (c, s) = (ang.cos(), ang.sin());
        return (w - r + r * c, h - r + r * s, c, s);
    }
    d -= arc_len;

    // Bottom edge (right -> left)
    if d <= top_len {
        return (w - r - d, h, 0.0, 1.0);
    }
    d -= top_len;

    // Bottom-left arc (PI/2 -> PI)
    if d <= arc_len && r > 0.0 {
        let ang = std::f64::consts::FRAC_PI_2 + (d / arc_len) * std::f64::consts::FRAC_PI_2;
        let (c, s) = (ang.cos(), ang.sin());
        return (r + r * c, h - r + r * s, c, s);
    }
    d -= arc_len;

    // Left edge (bottom -> top)
    if d <= side_len {
        return (0.0, h - r - d, -1.0, 0.0);
    }
    d -= side_len;

    // Top-left arc (PI -> 3PI/2)
    let frac = if arc_len > 0.0 { (d / arc_len).clamp(0.0, 1.0) } else { 0.0 };
    let ang = std::f64::consts::PI + frac * std::f64::consts::FRAC_PI_2;
    let (c, s) = (ang.cos(), ang.sin());
    (r + r * c, r + r * s, c, s)
}

// ------------------------------------------------------------------ 5-State ASCII Visual Generators

/// Generates the dormant micro-ASCII stardust ribbon (`· . : = * = : . ·`) for the 72×8 bar.
pub fn dormant_stardust(phase: f64, connected: bool, always: bool, reduced_motion: bool) -> &'static str {
    if !connected {
        return "· . : . ·";
    }
    let breath = if reduced_motion {
        0.5
    } else {
        0.5 + 0.5 * (phase * 1.8).sin()
    };
    if always {
        if breath > 0.65 {
            "⠂⠆⠶⠿⣿⠿⠶⠆⠂"
        } else {
            "⠂⠂⠆⠶⠿⠶⠆⠂⠂"
        }
    } else {
        "·:─=+=─:·"
    }
}

/// One cell of the multi-column ember-to-nebula ASCII particle audio wave jet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveParticleCell {
    pub col: usize,
    /// `0` = bottom hot core, increasing upward toward drifting stardust.
    pub row: usize,
    pub ch: char,
    /// Energy at this height, from a cool base to a hot peak.
    pub energy: f64,
    pub alpha: f64,
    /// True for sparse floating dust particles just above the active column peak.
    pub is_dust: bool,
}

/// Generates multi-column ASCII particle jet cells driven by live waveform bar heights (`0.0..=1.0`).
pub fn generate_wave_jet(bars: &[f64], phase: f64, max_rows: usize) -> Vec<WaveParticleCell> {
    let mut cells = Vec::with_capacity(bars.len() * max_rows.min(12));
    visit_wave_jet(bars, phase, max_rows, |cell| cells.push(cell));
    cells
}

pub fn visit_wave_jet(bars: &[f64], phase: f64, max_rows: usize, mut emit: impl FnMut(WaveParticleCell)) {
    if max_rows == 0 { return; }
    let rows = max_rows.min(12);
    let safe_phase = if phase.is_finite() { phase } else { 0.0 };

    for (col, &raw_lvl) in bars.iter().enumerate() {
        let lvl = sanitize_unit(raw_lvl);
        let active_rows = ((lvl * rows as f64).ceil() as usize).clamp(1, rows);
        for row in 0..active_rows {
            let height_frac = if rows <= 1 {
                0.0
            } else {
                row as f64 / (rows - 1) as f64
            };
            let energy = (lvl * 0.52 + height_frac * 0.48).clamp(0.0, 1.0);
            let shimmer = 0.08 * (safe_phase * 9.0 + col as f64 * 1.1 + row as f64 * 0.7).sin();
            let ch = if row == 0 {
                ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][(lvl * 7.0).round() as usize]
            } else {
                density_char((energy + shimmer).clamp(0.20, 1.0))
            };
            let alpha = 0.84 + height_frac * 0.16;
            emit(WaveParticleCell {
                col,
                row,
                ch,
                energy,
                alpha,
                is_dust: false,
            });
        }
        // Subtle drifting stardust spark above energetic columns
        if active_rows < rows && lvl >= 0.28 {
            let drift = (0.5 + 0.5 * (safe_phase * 5.2 + col as f64 * 1.7).sin()) * lvl;
            if drift > 0.22 {
                emit(WaveParticleCell {
                    col,
                    row: active_rows,
                    ch: if drift > 0.55 { '∙' } else { '·' },
                    energy: lvl,
                    alpha: (0.28 + 0.40 * drift).clamp(0.20, 0.72),
                    is_dust: true,
                });
            }
        }
    }
}

/// Cool base, silver mids, gold and orange peaks.
pub fn wave_cell_color(cell: &WaveParticleCell, connected: bool) -> Rgb {
    if !connected {
        return lerp_rgb(TEXT_MUTED, TEXT_PRIMARY, cell.energy);
    }
    if cell.is_dust {
        return lerp_rgb(ACCENT_NEBULA_SOFT, TEXT_PRIMARY, 0.45);
    }
    if cell.energy < 0.55 {
        lerp_rgb(ACCENT_SHIMMER, TEXT_PRIMARY, cell.energy / 0.55)
    } else if cell.energy < 0.78 {
        lerp_rgb(TEXT_PRIMARY, (255, 193, 82), (cell.energy - 0.55) / 0.23)
    } else {
        lerp_rgb((255, 193, 82), ACCENT_EMBER, (cell.energy - 0.78) / 0.22)
    }
}

/// Single particle in the rotating nebula ASCII vortex used in `Thinking` / `Working` modes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VortexParticle {
    pub x: f64,
    pub y: f64,
    pub ch: char,
    pub radius: f64,
    pub alpha: f64,
    pub highlight: bool,
}

/// Generates a rotating nebula-violet ASCII character vortex centered at `(cx, cy)`.
pub fn generate_thinking_vortex(
    cx: f64,
    cy: f64,
    radius: f64,
    phase: f64,
    reduced_motion: bool,
) -> [VortexParticle; 14] {
    let r = if radius.is_finite() && radius > 0.5 { radius } else { 8.0 };
    let t = if reduced_motion || !phase.is_finite() { 0.4 } else { phase };
    let outer_n = 10usize;
    let inner_n = 4usize;
    let spiral_chars = ['·', ':', '-', '=', '+', '*', '#', '+', '=', ':'];

    std::array::from_fn(|i| {
        if i >= outer_n {
            let j = i - outer_n;
            let ang = -t * 4.4 + j as f64 / inner_n as f64 * std::f64::consts::TAU;
            let (s, c) = ang.sin_cos();
            return VortexParticle {
                x: cx + r * 0.42 * c,
                y: cy + r * 0.42 * s,
                ch: if j % 2 == 0 { '*' } else { '•' },
                radius: 0.85,
                alpha: 0.88,
                highlight: j == 0,
            };
        }
        let frac = i as f64 / outer_n as f64;
        let ang = t * 3.1 + frac * std::f64::consts::TAU;
        let wave_r = r * (0.86 + 0.16 * (ang * 2.0 - t * 2.0).sin());
        let tail_glow = (0.5 + 0.5 * (frac * std::f64::consts::TAU - t * 1.5).cos()).powf(0.75);
        let (s, c) = ang.sin_cos();
        VortexParticle {
            x: cx + wave_r * c,
            y: cy + wave_r * s,
            ch: spiral_chars[i],
            radius: 0.75 + 0.45 * tail_glow,
            alpha: (0.28 + 0.70 * tail_glow).clamp(0.22, 0.98),
            highlight: tail_glow > 0.78,
        }
    })
}

/// Builds a smooth `░▒▓█` density-block charging string for the 600ms destructive approval hold.
pub fn approval_hold_blocks(progress: f64, cells: usize) -> String {
    hold_glyphs(progress, cells).collect()
}

pub fn hold_glyphs(progress: f64, cells: usize) -> impl Iterator<Item = char> {
    let p = sanitize_unit(progress);
    let scaled = p * cells as f64;
    (0..cells).map(move |i| {
        let cell_fill = (scaled - i as f64).clamp(0.0, 1.0);
        if cell_fill >= 0.88 {
            '█'
        } else if cell_fill >= 0.62 {
            '▓'
        } else if cell_fill >= 0.34 {
            '▒'
        } else if cell_fill >= 0.08 {
            '░'
        } else {
            '·'
        }
    })
}

/// Builds an ASCII hairline progress bar (`━━━━····`) for reply final countdown.
pub fn ascii_progress_bar(progress: f64, width: usize) -> String {
    progress_glyphs(progress, width).collect()
}

pub fn progress_glyphs(progress: f64, width: usize) -> impl Iterator<Item = char> {
    let p = sanitize_unit(progress);
    let filled = (p * width as f64).round() as usize;
    (0..width).map(move |i| if i < filled { '━' } else { '·' })
}

// ------------------------------------------------------------------ Control Center ASCII Chrome Formatters

/// Formats an ASCII section header like `":: BRAIN ────────────"` or `":: CONTROLS ········"`.
pub fn section_header(tag: &str, rule_char: char, rule_count: usize) -> String {
    let mut out = format!(":: {}", tag.trim());
    if rule_count > 0 {
        out.push(' ');
        for _ in 0..rule_count {
            out.push(rule_char);
        }
    }
    out
}

/// Formats an ASCII geek toggle switch state.
pub fn toggle_badge(on: bool) -> &'static str {
    if on {
        "[■ ON ]"
    } else {
        "[□ OFF]"
    }
}

/// Formats a segmented option label, wrapping the active selection in crisp brackets `[ label ]`.
pub fn segment_label(label: &str, selected: bool) -> String {
    if selected {
        format!("[ {label} ]")
    } else {
        label.to_string()
    }
}

/// Formats a hotkey binding inside geek ASCII brackets `[ Ctrl+Alt+Space ]`.
pub fn hotkey_badge(keys: &str) -> String {
    format!("[ {} ]", keys.trim())
}

// ------------------------------------------------------------------ WCAG Contrast Helpers

/// Computes relative luminance per WCAG 2.1 (`0.0..=1.0`).
pub fn relative_luminance(rgb: Rgb) -> f64 {
    fn channel(c: u8) -> f64 {
        let s = c as f64 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb.0) + 0.7152 * channel(rgb.1) + 0.0722 * channel(rgb.2)
}

/// Computes WCAG 2.1 contrast ratio (`1.0..=21.0`).
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}
