//! Direct2D (`ID2D1DCRenderTarget`) + DirectWrite renderer for the SkyVox Dynamic Island.
//! Neutral graphite surfaces and semantic signal colors, with grayscale text AA.
//! - SDF-dissolving micro-particle perimeter clouds & outer stardust drift (`style=particle`) cached
//!   into an offscreen `ID2D1Bitmap` whenever capsule size stabilizes, keeping 120fps fluid and
//!   settled states at 0 frames / 0% idle CPU.

use super::surface::{IslandSurface, RenderContext};
use crate::canvas::Rgb;
use crate::hotkey::HotkeyAction;
use crate::island::ascii::{
    hold_glyphs, progress_glyphs, dormant_stardust, ParticleRim,
    generate_thinking_vortex, visit_wave_jet, hotkey_badge, lerp_rgb, rebrand,
    segment_label, toggle_badge, wave_cell_color, ShellPalette, BRAND_NAME, BRAND_UPPER,
};
use crate::island::hub::{
    guard_description, hotkey_label, talk_hint, HubHit, HubLayout, HubPage, ReasoningLevel,
    SettingsLayout,
};
use crate::island::tokens::{
    reading,
    capsule_radius, RgbaF, ACCENT_DANGER, ACCENT_EMBER, ACCENT_EMBER_GLOW, ACCENT_LISTEN,
    ACCENT_NEBULA, ACCENT_NEBULA_DEEP, ACCENT_NEBULA_SOFT, ACCENT_SHIMMER, BG_ALPHA_OFFLINE,
    BG_ALPHA_ONLINE, BG_OBSIDIAN, BG_OBSIDIAN_CARD, BG_OBSIDIAN_RAISED, BLACK, BOTTOM_SHADE_ALPHA,
    CARD_HOVER_ALPHA, CARD_SELECTED_ALPHA, DOT_OFFLINE, FONT_CJK, FONT_LATIN, FONT_MONO,
    FONT_MONO_FALLBACK, SHADOW_LAYERS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TOP_GLOW_ALPHA,
    WHITE,
};
use crate::island::{
    button_rects, pulse, stop_button_rects, text_right_edge, truncate_tail,
    ApprovalLayout, IslandMode, RectF, ReplyLayout, UpgradedHit, HEADER_HEIGHT,
};
use crate::lang;
use crate::motion::MouseGuard;
use crate::win::screen::Dib;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1LinearGradientBrush,
    ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD, IDWriteTextLayout, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};
use std::cell::{Ref, RefCell};
use crate::island::{approval::ApprovalCard, hub::HubSnapshot};

// Each call site has one immutable localized label. The agent chooses its language once.
macro_rules! label {
    ($expr:expr) => {{
        static LABEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        LABEL.get_or_init(|| $expr).as_str()
    }};
}

#[derive(Default)]
struct CachedText {
    input: String,
    variant: Option<usize>,
    output: String,
}

impl CachedText {
    fn get(&mut self, input: &str, variant: usize, build: impl FnOnce() -> String) -> &str {
        if self.variant != Some(variant) || self.input != input {
            input.clone_into(&mut self.input);
            self.variant = Some(variant);
            self.output = build();
        }
        &self.output
    }
}

const CACHE_PAD_L: f64 = 18.0;
const CACHE_PAD_T: f64 = 11.0;
const CACHE_PAD_R: f64 = 18.0;
const CACHE_PAD_B: f64 = 26.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShellCacheKey {
    w_q: i32,
    h_q: i32,
    scale_q: i32,
    online: bool,
    palette: u8,
}

impl ShellCacheKey {
    fn new(cap: RectF, scale: f64, online: bool, palette: ShellPalette) -> Self {
        Self {
            w_q: (cap.w * scale).round() as i32,
            h_q: (cap.h * scale).round() as i32,
            scale_q: (scale * 96.0).round() as i32,
            online,
            palette: palette_code(palette),
        }
    }
}

#[derive(Default)]
struct HubLabels {
    model: RefCell<CachedText>,
    reasoning: [RefCell<CachedText>; 4],
    guards: [RefCell<CachedText>; 3],
    asr: [RefCell<CachedText>; 4],
    qwen_idle: [RefCell<CachedText>; 3],
    hint: RefCell<CachedText>,
    keys: [RefCell<CachedText>; 5],
    keys_alt: [RefCell<CachedText>; 5],
}

struct CachedShell {
    key: ShellCacheKey,
    bitmap: ID2D1Bitmap,
    w_dp: f64,
    h_dp: f64,
}

#[derive(Default)]
struct Caption {
    text: String,
    stable: usize,
    layout: Option<(IDWriteTextLayout, f64)>,
}

pub struct D2dSurface {
    scale: f64,
    dwrite: IDWriteFactory,
    caption: RefCell<Caption>,
    fmt_caption: IDWriteTextFormat,
    factory: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    shell_grad: ID2D1LinearGradientBrush,
    shimmer_grad: ID2D1LinearGradientBrush,
    fmt_body: IDWriteTextFormat,
    fmt_body_bold: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_bold: IDWriteTextFormat,
    fmt_tiny: IDWriteTextFormat,
    fmt_title: IDWriteTextFormat,
    fmt_wrap: IDWriteTextFormat,
    fmt_mono_bold: IDWriteTextFormat,
    fmt_mono_sm: IDWriteTextFormat,
    fmt_mono_xs: IDWriteTextFormat,
    fmt_mono_title: IDWriteTextFormat,
    last_shell_key: Option<ShellCacheKey>,
    cached_shell: Option<CachedShell>,
    shell: RefCell<ParticleRim>,
    approval: RefCell<ParticleRim>,
    cards: [RefCell<ParticleRim>; 2],
    wide: RefCell<Vec<u16>>,
    bar: RefCell<String>,
    status: RefCell<CachedText>,
    counter: RefCell<CachedText>,
    effort: RefCell<CachedText>,
    approval_labels: RefCell<Option<(ApprovalCard, String, String, String)>>,
    hub_text: HubLabels,
    settings: RefCell<Option<(HubSnapshot, String, SettingsLayout)>>,
}

fn color(rgb: Rgb, alpha: f64) -> D2D1_COLOR_F {
    let c = RgbaF::from_rgb(rgb, alpha.clamp(0.0, 1.0) as f32);
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn rect_f(x: f64, y: f64, w: f64, h: f64) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x as f32,
        top: y as f32,
        right: (x + w) as f32,
        bottom: (y + h) as f32,
    }
}

fn rrect(x: f64, y: f64, w: f64, h: f64, rad: f64) -> D2D1_ROUNDED_RECT {
    let r = (rad as f32)
        .min((w as f32) * 0.5)
        .min((h as f32) * 0.5)
        .max(0.0);
    D2D1_ROUNDED_RECT {
        rect: rect_f(x, y, w, h),
        radiusX: r,
        radiusY: r,
    }
}

fn has_font_family(dwrite: &IDWriteFactory, name: &str) -> bool {
    unsafe {
        let mut coll = None;
        if dwrite.GetSystemFontCollection(&mut coll, false).is_err() {
            return false;
        }
        let Some(coll) = coll else { return false };
        let mut idx = 0u32;
        let mut exists = BOOL(0);
        coll.FindFamilyName(&HSTRING::from(name), &mut idx, &mut exists)
            .is_ok()
            && exists.as_bool()
    }
}

fn make_format(
    dwrite: &IDWriteFactory,
    family: &str,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    wrap: bool,
) -> Result<IDWriteTextFormat, String> {
    unsafe {
        let fmt = dwrite
            .CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )
            .map_err(|e| format!("CreateTextFormat({family}) failed: {e}"))?;
        let _ = fmt.SetWordWrapping(if wrap {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        });
        let _ = fmt.SetParagraphAlignment(if wrap {
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        } else {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        });
        if !wrap {
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                let _ = fmt.SetTrimming(&trimming, &ellipsis);
            }
        }
        Ok(fmt)
    }
}

fn create_rt(
    factory: &ID2D1Factory,
) -> Result<
    (
        ID2D1DCRenderTarget,
        ID2D1SolidColorBrush,
        ID2D1LinearGradientBrush,
        ID2D1LinearGradientBrush,
    ),
    String,
> {
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        ..Default::default()
    };
    unsafe {
        let rt = factory
            .CreateDCRenderTarget(&props)
            .map_err(|e| format!("CreateDCRenderTarget failed: {e}"))?;
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = rt
            .CreateSolidColorBrush(&color(WHITE, 1.0), None)
            .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;

        // Subtle nebula top sheen + deep void bottom shade inside obsidian capsule
        let shell_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: color(ACCENT_NEBULA_SOFT, TOP_GLOW_ALPHA),
            },
            D2D1_GRADIENT_STOP {
                position: 0.28,
                color: color(ACCENT_NEBULA_DEEP, 0.03),
            },
            D2D1_GRADIENT_STOP {
                position: 0.72,
                color: color(BLACK, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: color(BLACK, BOTTOM_SHADE_ALPHA),
            },
        ];
        let shell_coll = rt
            .CreateGradientStopCollection(&shell_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .map_err(|e| format!("CreateGradientStopCollection(shell) failed: {e}"))?;
        let grad_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2::new(0.0, 0.0),
            endPoint: Vector2::new(0.0, 1.0),
        };
        let shell_grad = rt
            .CreateLinearGradientBrush(&grad_props, None, &shell_coll)
            .map_err(|e| format!("CreateLinearGradientBrush(shell) failed: {e}"))?;

        let shimmer_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: color(ACCENT_NEBULA, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 0.30,
                color: color(ACCENT_NEBULA, 0.55),
            },
            D2D1_GRADIENT_STOP {
                position: 0.52,
                color: color(ACCENT_SHIMMER, 1.0),
            },
            D2D1_GRADIENT_STOP {
                position: 0.76,
                color: color(ACCENT_EMBER, 0.35),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: color(ACCENT_NEBULA, 0.0),
            },
        ];
        let shimmer_coll = rt
            .CreateGradientStopCollection(&shimmer_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .map_err(|e| format!("CreateGradientStopCollection(shimmer) failed: {e}"))?;
        let shimmer_grad = rt
            .CreateLinearGradientBrush(&grad_props, None, &shimmer_coll)
            .map_err(|e| format!("CreateLinearGradientBrush(shimmer) failed: {e}"))?;

        Ok((rt, brush, shell_grad, shimmer_grad))
    }
}

use super::palette_for_mode;

fn palette_code(p: ShellPalette) -> u8 {
    match p {
        ShellPalette::Nebula => 0,
        ShellPalette::Emerald => 1,
        ShellPalette::Listening => 2,
        ShellPalette::Approval => 3,
        ShellPalette::Offline => 4,
        ShellPalette::Panel => 5,
    }
}

impl D2dSurface {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
            let (rt, brush, shell_grad, shimmer_grad) = create_rt(&factory)?;

            let text_family = if has_font_family(&dwrite, FONT_CJK) {
                FONT_CJK
            } else {
                FONT_LATIN
            };
            let mono_family = if has_font_family(&dwrite, FONT_MONO) {
                FONT_MONO
            } else if has_font_family(&dwrite, FONT_MONO_FALLBACK) {
                FONT_MONO_FALLBACK
            } else {
                "Courier New"
            };

            let fmt_body =
                make_format(&dwrite, text_family, 14.5, DWRITE_FONT_WEIGHT_MEDIUM, false)?;
            let fmt_body_bold =
                make_format(&dwrite, text_family, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
            let fmt_small =
                make_format(&dwrite, text_family, 13.0, DWRITE_FONT_WEIGHT_MEDIUM, false)?;
            let fmt_small_bold =
                make_format(&dwrite, text_family, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
            let fmt_tiny =
                make_format(&dwrite, text_family, 12.5, DWRITE_FONT_WEIGHT_MEDIUM, false)?;
            let fmt_title =
                make_format(&dwrite, text_family, 16.0, DWRITE_FONT_WEIGHT_BOLD, false)?;
            let fmt_wrap =
                make_format(&dwrite, text_family, 15.0, DWRITE_FONT_WEIGHT_MEDIUM, true)?;

            let fmt_mono_bold =
                make_format(&dwrite, mono_family, 14.0, DWRITE_FONT_WEIGHT_BOLD, false)?;
            let fmt_mono_sm =
                make_format(&dwrite, mono_family, 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
            let fmt_mono_xs =
                make_format(&dwrite, mono_family, 10.0, DWRITE_FONT_WEIGHT_BOLD, false)?;
            let fmt_mono_title =
                make_format(&dwrite, mono_family, 15.0, DWRITE_FONT_WEIGHT_BOLD, false)?;

            Ok(Self {
                scale: 1.0,
                fmt_caption: make_format(&dwrite, text_family, 16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?,
                dwrite,
                caption: Default::default(),
                factory,
                rt,
                brush,
                shell_grad,
                shimmer_grad,
                fmt_body,
                fmt_body_bold,
                fmt_small,
                fmt_small_bold,
                fmt_tiny,
                fmt_title,
                fmt_wrap,
                fmt_mono_bold,
                fmt_mono_sm,
                fmt_mono_xs,
                fmt_mono_title,
                last_shell_key: None,
                cached_shell: None,
                shell: Default::default(),
                approval: Default::default(),
                cards: Default::default(),
                wide: RefCell::new(Vec::with_capacity(256)),
                bar: RefCell::new(String::with_capacity(56 * 3)),
                status: Default::default(),
                counter: Default::default(),
                effort: Default::default(),
                approval_labels: Default::default(),
                hub_text: Default::default(),
                settings: Default::default(),
            })
        }
    }

    fn recreate_target(&mut self) -> Result<(), String> {
        let (rt, brush, shell_grad, shimmer_grad) = create_rt(&self.factory)?;
        self.rt = rt;
        self.brush = brush;
        self.shell_grad = shell_grad;
        self.shimmer_grad = shimmer_grad;
        self.caption.get_mut().layout = None;
        self.cached_shell = None;
        self.last_shell_key = None;
        Ok(())
    }

    fn set_color(&self, rgb: Rgb, alpha: f64) {
        unsafe {
            self.brush.SetColor(&color(rgb, alpha));
        }
    }

    fn fill_rr(&self, r: RectF, rad: f64, rgb: Rgb, alpha: f64) {
        if alpha <= 0.002 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set_color(rgb, alpha);
        unsafe {
            self.rt
                .FillRoundedRectangle(&rrect(r.x, r.y, r.w, r.h, rad), &self.brush);
        }
    }

    fn snap(&self, value: f64) -> f64 {
        (value * self.scale).round() / self.scale
    }

    fn particle(&self, x: f64, y: f64, radius: f64) -> D2D1_ELLIPSE {
        let r = (radius * self.scale * 2.0).round().max(1.0) / (2.0 * self.scale);
        D2D1_ELLIPSE {
            point: Vector2::new((self.snap(x - r) + r) as f32, (self.snap(y - r) + r) as f32),
            radiusX: r as f32,
            radiusY: r as f32,
        }
    }

    fn fill_circle(&self, cx: f64, cy: f64, rad: f64, rgb: Rgb, alpha: f64) {
        if alpha <= 0.002 || rad <= 0.0 {
            return;
        }
        self.set_color(rgb, alpha);
        let el = self.particle(cx, cy, rad);
        unsafe {
            self.rt.FillEllipse(&el, &self.brush);
        }
    }

    fn progress_text(&self, chars: impl Iterator<Item = char>) -> Ref<'_, str> {
        let mut bar = self.bar.borrow_mut();
        bar.clear();
        bar.extend(chars);
        drop(bar);
        Ref::map(self.bar.borrow(), String::as_str)
    }

    fn draw_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        r: RectF,
        rgb: Rgb,
        alpha: f64,
        align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    ) {
        if text.is_empty() || alpha <= 0.005 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        self.set_color(rgb, alpha);
        let mut wide = self.wide.borrow_mut();
        wide.clear();
        wide.extend(text.encode_utf16());
        unsafe {
            if fmt.GetTextAlignment() != align {
                let _ = fmt.SetTextAlignment(align);
            }
            self.rt.DrawText(
                &wide,
                fmt,
                &D2D_RECT_F {
                    left: self.snap(r.x) as f32, top: self.snap(r.y) as f32,
                    right: self.snap(r.x + r.w) as f32, bottom: self.snap(r.y + r.h) as f32,
                },
                &self.brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    // Shape stable and changing speech together. A colored UTF-16 range preserves kerning,
    // spaces and fallback advances. Only recognition changes invalidate the cached layout.
    fn paint_caption(&self, text: &str, ctx: &RenderContext<'_>, r: RectF) {
        let text = text.trim();
        let stable = ctx.caption_stable.len();
        let mut cache = self.caption.borrow_mut();
        if cache.layout.is_none() || cache.text != text || cache.stable != stable {
            let mut units = self.wide.borrow_mut();
            units.clear();
            units.extend(text.encode_utf16());
            let build = || unsafe {
                let layout = self.dwrite.CreateTextLayout(&units, &self.fmt_caption, 1_000_000.0, 32.0).ok()?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics).ok()?;
                if !ctx.caption_live.is_empty() && text.strip_prefix(ctx.caption_stable) == Some(ctx.caption_live) {
                    let live = self.rt.CreateSolidColorBrush(&color(ACCENT_SHIMMER, 1.0), None).ok()?;
                    let start = ctx.caption_stable.encode_utf16().count() as u32;
                    layout.SetDrawingEffect(&live, DWRITE_TEXT_RANGE {
                        startPosition: start, length: units.len() as u32 - start,
                    }).ok()?;
                }
                Some((layout, metrics.width as f64))
            };
            cache.layout = build();
            text.clone_into(&mut cache.text);
            cache.stable = stable;
        }
        let Some((layout, width)) = &cache.layout else {
            self.draw_text(text, &self.fmt_title, r, TEXT_PRIMARY, 1.0, DWRITE_TEXT_ALIGNMENT_LEADING);
            return;
        };
        let mut offset = 0.0;
        let mut left = r.x;
        if *width > r.w {
            self.draw_text("…", &self.fmt_body, RectF { w: 18.0, ..r }, TEXT_SECONDARY, 1.0, DWRITE_TEXT_ALIGNMENT_LEADING);
            left += 18.0;
            offset = width - r.w + 18.0;
            let mut hit = Default::default();
            unsafe {
                if layout.HitTestPoint(offset as f32, 16.0, &mut BOOL(0), &mut BOOL(0), &mut hit).is_ok() {
                    offset = (hit.left + hit.width) as f64;
                }
            }
        }
        self.set_color(TEXT_PRIMARY, ctx.master_alpha);
        unsafe {
            self.rt.PushAxisAlignedClip(&rect_f(self.snap(left), r.y, (r.x + r.w - left).max(1.0), r.h),
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
            self.rt.DrawTextLayout(Vector2::new(self.snap(left - offset) as f32,
                self.snap(r.y + r.h * 0.5 - 16.0) as f32), layout, &self.brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE);
            self.rt.PopAxisAlignedClip();
        }
    }

    /// Renders a static obsidian + particle shell onto an arbitrary Direct2D target
    /// (used for both offscreen bitmap caching and real-time spring-morph frames).
    fn render_shell_into(
        &self,
        rt: &ID2D1RenderTarget,
        cap: RectF,
        online: bool,
        palette: ShellPalette,
        master: f64,
    ) {
        let rad = capsule_radius(cap.h);
        let brush = &self.brush;
        unsafe {
            // 1. 7-layer soft ambient shadow
            for (dy, spread, a) in SHADOW_LAYERS {
                let sr = RectF {
                    x: cap.x - spread,
                    y: cap.y + dy - spread * 0.35,
                    w: cap.w + spread * 2.0,
                    h: cap.h + spread * 1.4,
                };
                brush.SetColor(&color(BLACK, a * master));
                rt.FillRoundedRectangle(
                    &rrect(sr.x, sr.y, sr.w, sr.h, rad + spread * 0.65),
                    brush,
                );
            }

            // 2. High-opacity reading surface, even offline.
            let base_a = if online {
                BG_ALPHA_ONLINE
            } else {
                BG_ALPHA_OFFLINE
            } * master;
            let bg = if palette == ShellPalette::Panel { reading::BG_OBSIDIAN } else { BG_OBSIDIAN };
            brush.SetColor(&color(bg, base_a));
            rt.FillRoundedRectangle(&rrect(cap.x, cap.y, cap.w, cap.h, rad), brush);

            // 3. Subtle nebula vertical depth sheen inside the capsule
            // Compatible targets share the parent's resource domain and the exact same sheen.
            let grad = &self.shell_grad;
            grad.SetStartPoint(Vector2::new(cap.x as f32, cap.y as f32));
            grad.SetEndPoint(Vector2::new(cap.x as f32, (cap.y + cap.h) as f32));
            grad.SetOpacity(master.clamp(0.0, 1.0) as f32);
            rt.FillRoundedRectangle(&rrect(cap.x, cap.y, cap.w, cap.h, rad), grad);

            // 4. Devault `style=particle` SDF micro-particle perimeter + outer splash/drift stardust
            let (core_rgb, soft_rgb, hi_rgb) = palette.colors();
            let seed = ((cap.w.round() as u32).wrapping_mul(31))
                ^ ((cap.h.round() as u32).wrapping_mul(131))
                ^ ((palette_code(palette) as u32) << 12);
            let mut rim = self.shell.borrow_mut();
            for pt in rim.points(cap.w, cap.h, rad, seed, true) {
                let rgb = if pt.tone < 0.58 {
                    lerp_rgb(core_rgb, soft_rgb, pt.tone / 0.58)
                } else {
                    lerp_rgb(soft_rgb, hi_rgb, (pt.tone - 0.58) / 0.42)
                };
                brush.SetColor(&color(rgb, pt.alpha * master));
                let el = self.particle(cap.x + pt.x, cap.y + pt.y, pt.radius);
                rt.FillEllipse(&el, brush);
            }
        }
    }

    /// Rebuilds the cached static shell bitmap once a capsule settles at a steady size.
    /// Must be called after `BindDC`/`SetDpi` and strictly BEFORE `BeginDraw`.
    fn ensure_shell_cache(
        &mut self,
        cap: RectF,
        scale: f64,
        online: bool,
        palette: ShellPalette,
    ) {
        let key = ShellCacheKey::new(cap, scale, online, palette);
        if self.cached_shell.as_ref().is_some_and(|c| c.key == key) {
            self.last_shell_key = Some(key);
            return;
        }
        // Only allocate an offscreen bitmap once the exact quantized size repeats (spring settled
        // or steady-state animation), avoiding churn during 120fps size-morph transitions.
        let stable = self.last_shell_key == Some(key);
        self.last_shell_key = Some(key);
        if !stable {
            return;
        }

        let w_px = ((cap.w + CACHE_PAD_L + CACHE_PAD_R) * scale).ceil() as u32;
        let h_px = ((cap.h + CACHE_PAD_T + CACHE_PAD_B) * scale).ceil() as u32;
        let w_dp = w_px as f64 / scale;
        let h_dp = h_px as f64 / scale;
        let desired_size = D2D_SIZE_F {
            width: w_dp as f32,
            height: h_dp as f32,
        };
        let desired_px = D2D_SIZE_U {
            width: w_px,
            height: h_px,
        };
        let fmt = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };

        unsafe {
            let Ok(offscreen) = self.rt.CreateCompatibleRenderTarget(
                Some(&desired_size),
                Some(&desired_px),
                Some(&fmt),
                D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
            ) else {
                return;
            };
            offscreen.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            offscreen.BeginDraw();
            offscreen.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            let local_cap = RectF {
                x: self.snap(CACHE_PAD_L),
                y: self.snap(CACHE_PAD_T),
                w: cap.w,
                h: cap.h,
            };
            self.render_shell_into(&offscreen, local_cap, online, palette, 1.0);
            if offscreen.EndDraw(None, None).is_ok() {
                if let Ok(bitmap) = offscreen.GetBitmap() {
                    self.cached_shell = Some(CachedShell {
                        key,
                        bitmap,
                        w_dp,
                        h_dp,
                    });
                }
            }
        }
    }

    fn paint_shell(
        &self,
        cap: RectF,
        scale: f64,
        online: bool,
        palette: ShellPalette,
        master: f64,
        phase: f64,
        reduced_motion: bool,
    ) {
        let key = ShellCacheKey::new(cap, scale, online, palette);
        if let Some(cached) = self.cached_shell.as_ref().filter(|c| c.key == key) {
                let dst = rect_f(
                    self.snap(cap.x) - self.snap(CACHE_PAD_L),
                    self.snap(cap.y) - self.snap(CACHE_PAD_T),
                    cached.w_dp,
                    cached.h_dp,
                );
                unsafe {
                    self.rt.DrawBitmap(
                        &cached.bitmap,
                        Some(&dst),
                        master.clamp(0.0, 1.0) as f32,
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        None,
                    );
                }
        } else {
            self.render_shell_into(&self.rt, cap, online, palette, master);
        }

        if cap.h >= 70.0 && cap.w >= 180.0 {
            let alert = palette == ShellPalette::Approval;
            let ink = if alert { ACCENT_EMBER_GLOW } else { reading::RULE };
            let rail = if alert { "+== // == // == // ==+" } else { "+────·────+" };
            for y in [cap.y - 6.0, cap.y + cap.h - 8.0] {
                self.draw_text(rail, &self.fmt_mono_xs, RectF { x: cap.x, y, w: cap.w, h: 14.0 },
                    ink, 0.95 * master, DWRITE_TEXT_ALIGNMENT_CENTER);
            }
        }
        // Dynamic pulse accent along approval perimeter
        if palette == ShellPalette::Approval && !reduced_motion {
            let glow = 0.25 + 0.45 * pulse(phase * 1.4);
            let mut rim = self.approval.borrow_mut();
            let pts = rim.points(cap.w, cap.h, capsule_radius(cap.h), 991, false);
            for pt in pts.iter().step_by(3) {
                self.fill_circle(
                    cap.x + pt.x,
                    cap.y + pt.y,
                    pt.radius * 1.15,
                    ACCENT_EMBER_GLOW,
                    pt.alpha * glow * master,
                );
            }
        }
    }

    /// Renders a dark violet-black inset Control Center card bordered by compact micro-particles
    /// instead of flat solid strokes.
    fn paint_ascii_card(&self, r: RectF, rad: f64, accent: Rgb, seed: u32, master: f64) {
        let r_eff = rad.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
        self.fill_rr(r, r_eff, reading::BG_OBSIDIAN_CARD, 0.96 * master);
        // Subtle top dot-matrix texture inside card header band, inset past rounded corners
        let inset = r_eff.max(14.0);
        let span = (r.w - inset * 2.0).max(0.0);
        let dot_cols = (span / 10.0).floor().max(0.0) as usize;
        for c in 0..dot_cols.min(38) {
            if c % 2 == 0 {
                self.fill_circle(
                    r.x + inset + c as f64 * 10.0,
                    r.y + 5.0,
                    0.72,
                    accent,
                    0.12 * master,
                );
            }
        }
        // Compact perimeter particle cloud (no outer drift so sibling cards stay clean)
        let mut rim = self.cards[usize::from(seed == 202)].borrow_mut();
        let pts = rim.points(r.w, r.h, r_eff, seed, false);
        for (idx, pt) in pts.iter().enumerate() {
            if idx % 2 != 0 && pt.tone < 0.55 {
                continue;
            }
            let rgb = lerp_rgb(ACCENT_NEBULA_DEEP, accent, pt.tone.clamp(0.2, 1.0));
            self.fill_circle(
                r.x + pt.x,
                r.y + pt.y,
                pt.radius * 0.85,
                rgb,
                pt.alpha * 0.38 * master,
            );
        }
    }

    /// Draws an ASCII micro-dotted interactive chip/button with corner-arc anchor sparkles
    /// strictly aligned to the rounded geometry (zero corner bleed, zero heap allocations).
    fn paint_ascii_chip(
        &self,
        r: RectF,
        rad: f64,
        fill_rgb: Rgb,
        fill_alpha: f64,
        rim_rgb: Rgb,
        rim_alpha: f64,
        master: f64,
    ) {
        let r_eff = rad.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
        self.fill_rr(r, r_eff, fill_rgb, fill_alpha * master);
        if rim_alpha > 0.02 {
            let inset = (r_eff * 0.85).max(4.0).min(r.w * 0.45);
            let span = (r.w - inset * 2.0).max(0.0);
            if span >= 4.0 {
                let step = 7.0;
                let nx = (span / step).floor().max(1.0) as usize;
                for i in 0..=nx {
                    let px = r.x + inset + i as f64 * (span / nx.max(1) as f64);
                    let edge_boost = if i == 0 || i == nx { 1.20 } else { 0.65 };
                    self.fill_circle(px, r.y + 0.8, 0.70, rim_rgb, rim_alpha * edge_boost * master);
                    self.fill_circle(
                        px,
                        r.y + r.h - 0.8,
                        0.70,
                        rim_rgb,
                        rim_alpha * edge_boost * master,
                    );
                }
            }
            // Place 4 crisp micro-sparkles directly on the 45-degree rounded corner arcs.
            if r_eff >= 4.0 {
                let arc_off = r_eff * (1.0 - std::f64::consts::FRAC_1_SQRT_2) + 0.6;
                for (cx, cy) in [
                    (r.x + arc_off, r.y + arc_off),
                    (r.x + r.w - arc_off, r.y + arc_off),
                    (r.x + arc_off, r.y + r.h - arc_off),
                    (r.x + r.w - arc_off, r.y + r.h - arc_off),
                ] {
                    self.fill_circle(cx, cy, 0.78, rim_rgb, rim_alpha * 1.10 * master);
                }
            }
        }
    }

    // Registration marks adapted to rounded corners so glyphs hug the curve cleanly without colliding with content.
    fn frame_marks(&self, r: RectF, rad: f64, ink: Rgb, alpha: f64) {
        if r.w < 72.0 || r.h < 36.0 { return; }
        let rounded = rad >= 10.0;
        let marks = if rounded {
            [(false, false, "╭"), (true, false, "╮"), (false, true, "╰"), (true, true, "╯")]
        } else {
            [(false, false, "┌─"), (true, false, "─┐"), (false, true, "└─"), (true, true, "─┘")]
        };
        let inset_x = if rounded { 4.0 } else { -1.0 };
        let inset_y = if rounded { 2.5 } else { -10.0 };
        let box_w = if rounded { 10.0 } else { 20.0 };
        let box_h = if rounded { 12.0 } else { 20.0 };
        for (right, bottom, mark) in marks {
            self.draw_text(
                mark,
                if rounded { &self.fmt_mono_xs } else { &self.fmt_mono_bold },
                RectF {
                    x: if right { r.x + r.w - inset_x - box_w } else { r.x + inset_x },
                    y: if bottom { r.y + r.h - inset_y - box_h } else { r.y + inset_y },
                    w: box_w,
                    h: box_h,
                },
                ink,
                alpha * if rounded { 0.72 } else { 1.0 },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    fn signal(&self, x: f64, cy: f64, width: f64, label: &str, color: Rgb, a: f64) {
        let r = RectF { x, y: cy - 10.5, w: width, h: 21.0 };
        self.fill_rr(r, r.h * 0.5, color, a);
        self.draw_text(label, &self.fmt_mono_sm, r, BG_OBSIDIAN, a, DWRITE_TEXT_ALIGNMENT_CENTER);
    }

    fn scan(&self, x: f64, cy: f64, label: &str, ctx: &RenderContext<'_>) {
        self.draw_text(label, &self.fmt_mono_sm, RectF { x, y: cy - 16.0, w: 70.0, h: 18.0 },
            ACCENT_SHIMMER, ctx.master_alpha, DWRITE_TEXT_ALIGNMENT_CENTER);
        let t = if ctx.reduced_motion { 5 } else { (ctx.phase * 15.0) as usize % 14 };
        let chars = (0..10).map(|i| match (t + 14 - i) % 14 {
            0 => '█', 1 => '▓', 2 => '▒', 3 => '░', _ => '·',
        });
        let bar = self.progress_text(chars);
        self.draw_text(&bar, &self.fmt_mono_xs, RectF { x, y: cy + 1.0, w: 70.0, h: 12.0 },
            TEXT_SECONDARY, ctx.master_alpha, DWRITE_TEXT_ALIGNMENT_CENTER);
    }

    /// Restrained shimmer sweeping inside the capsule during Thinking.
    fn paint_thinking_shimmer(&self, cap: RectF, phase: f64, master: f64) {
        const CYCLE_SECS: f64 = 3.6;
        const SWEEP_SECS: f64 = 2.2;
        let t = phase.rem_euclid(CYCLE_SECS);
        if t > SWEEP_SECS || cap.w <= 8.0 || cap.h <= 4.0 {
            return;
        }
        let u = (t / SWEEP_SECS).clamp(0.0, 1.0);
        let eased = u * u * (3.0 - 2.0 * u);
        let env = (u * std::f64::consts::PI).sin().powf(0.45);
        let peak = 0.11 * env * master;
        if peak <= 0.002 {
            return;
        }
        let band_w = (cap.w * 0.44).clamp(110.0, 190.0);
        let cx = (cap.x - band_w * 0.55) + eased * (cap.w + band_w * 1.10);
        let rad = capsule_radius(cap.h);
        unsafe {
            self.shimmer_grad
                .SetStartPoint(Vector2::new((cx - band_w * 0.5) as f32, cap.y as f32));
            self.shimmer_grad.SetEndPoint(Vector2::new(
                (cx + band_w * 0.5) as f32,
                (cap.y + cap.h * 0.42) as f32,
            ));
            self.shimmer_grad.SetOpacity(peak.clamp(0.0, 1.0) as f32);
            self.rt
                .FillRoundedRectangle(&rrect(cap.x, cap.y, cap.w, cap.h, rad), &self.shimmer_grad);
        }
    }

    /// Draws the rotating nebula-violet ASCII character vortex on the left of Thinking/Working pills.
    fn paint_ascii_vortex(&self, cx: f64, cy: f64, radius: f64, phase: f64, reduced: bool, master: f64) {
        let particles = generate_thinking_vortex(cx, cy, radius, phase, reduced);
        let mut buf = [0u8; 4];
        for pt in particles {
            let rgb = if pt.highlight {
                TEXT_PRIMARY
            } else {
                ACCENT_SHIMMER
            };
            self.fill_circle(pt.x, pt.y, pt.radius * 0.9, ACCENT_NEBULA, pt.alpha * 0.35 * master);
            let s = pt.ch.encode_utf8(&mut buf);
            self.draw_text(
                s,
                &self.fmt_mono_xs,
                RectF {
                    x: pt.x - 6.0,
                    y: pt.y - 7.0,
                    w: 12.0,
                    h: 14.0,
                },
                rgb,
                pt.alpha * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    /// Draws a micro-particle orbital emblem for Idle / AlwaysListening / Working indicators.
    fn paint_particle_orb(&self, cx: f64, cy: f64, core: Rgb, halo: Rgb, master: f64) {
        self.fill_circle(cx, cy, 5.8, halo, 0.14 * master);
        self.fill_circle(cx, cy, 2.8, core, 0.96 * master);
        for i in 0..6 {
            let ang = i as f64 * (std::f64::consts::TAU / 6.0);
            self.fill_circle(
                cx + 5.0 * ang.cos(),
                cy + 5.0 * ang.sin(),
                0.85,
                halo,
                0.70 * master,
            );
        }
    }

    /// Draws the fiery coral-red `[■]` ASCII emergency stop block (strictly matching `stop_button_rects`).
    fn paint_stop_button(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let (vis, _) = stop_button_rects(cap.w, cap.h);
        let r = RectF {
            x: cap.x + vis.x,
            y: cap.y + vis.y,
            w: vis.w,
            h: vis.h,
        };
        let is_hover = ctx.hovered == UpgradedHit::Stop;
        let is_press = ctx.pressed == UpgradedHit::Stop;
        let bg_a = if is_press {
            0.44
        } else if is_hover {
            0.32
        } else {
            0.22
        };
        self.paint_ascii_chip(r, 10.0, ACCENT_DANGER, bg_a, ACCENT_DANGER, 0.78, ctx.master_alpha);
        self.draw_text(
            "[■]",
            &self.fmt_mono_sm,
            r,
            if is_hover || is_press {
                TEXT_PRIMARY
            } else {
                ACCENT_DANGER
            },
            0.98 * ctx.master_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    fn paint_compact_buttons(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let rects = button_rects(cap.w, cap.h, false);
        let master = ctx.master_alpha;

        // Mic button (`[●]` active / `[◎]` always / `[○]` idle)
        {
            let r = RectF {
                x: cap.x + rects.mic.x,
                y: cap.y + rects.mic.y,
                w: rects.mic.w,
                h: rects.mic.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::Mic;
            let is_press = ctx.pressed == UpgradedHit::Mic;
            let listening = ctx.hub_snap.listening;
            let always = ctx.hub_snap.always;
            let (bg_col, bg_a, fg, glyph) = if listening {
                (
                    ACCENT_EMBER,
                    if is_press { 0.36 } else if is_hover { 0.28 } else { 0.20 },
                    ACCENT_EMBER_GLOW,
                    "●",
                )
            } else if always {
                (
                    ACCENT_LISTEN,
                    if is_press { 0.30 } else if is_hover { 0.22 } else { 0.14 },
                    ACCENT_LISTEN,
                    "◎",
                )
            } else if is_press {
                (ACCENT_NEBULA, 0.26, TEXT_PRIMARY, "○")
            } else if is_hover {
                (ACCENT_NEBULA, 0.16, TEXT_PRIMARY, "○")
            } else {
                (BG_OBSIDIAN_RAISED, 0.55, TEXT_SECONDARY, "○")
            };
            self.paint_ascii_chip(r, 10.0, bg_col, bg_a, fg, 0.42, master);
            self.draw_text(
                glyph,
                &self.fmt_mono_bold,
                r,
                fg,
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // Menu / Hub button (`::`)
        {
            let r = RectF {
                x: cap.x + rects.menu.x,
                y: cap.y + rects.menu.y,
                w: rects.menu.w,
                h: rects.menu.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::Menu;
            let is_press = ctx.pressed == UpgradedHit::Menu;
            let bg_a = if is_press {
                0.26
            } else if is_hover {
                0.18
            } else {
                0.45
            };
            let bg_col = if is_hover || is_press {
                ACCENT_NEBULA
            } else {
                BG_OBSIDIAN_RAISED
            };
            self.paint_ascii_chip(
                r,
                10.0,
                bg_col,
                bg_a,
                if is_hover || is_press {
                    ACCENT_NEBULA_SOFT
                } else {
                    TEXT_MUTED
                },
                0.42,
                master,
            );
            self.draw_text(
                "::",
                &self.fmt_mono_bold,
                r,
                if is_hover || is_press {
                    TEXT_PRIMARY
                } else {
                    ACCENT_NEBULA_SOFT
                },
                0.95 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    fn paint_ascii_badge(
        &self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        text: &str,
        tint_rgb: Rgb,
        bg_alpha: f64,
        master: f64,
    ) {
        let r = RectF { x, y, w, h };
        self.paint_ascii_chip(r, h * 0.5, tint_rgb, bg_alpha, tint_rgb, 0.52, master);
        self.draw_text(
            text,
            &self.fmt_mono_sm,
            r,
            tint_rgb,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    fn paint_mode(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let master = ctx.master_alpha;
        let p = if ctx.reduced_motion {
            0.5
        } else {
            pulse(ctx.phase)
        };
        let text_a = master * ctx.text_fade_in.clamp(0.42, 1.0);
        let bar_h = if cap.h > 48.0 { HEADER_HEIGHT } else { cap.h };
        let bar_cy = cap.y + bar_h * 0.5;

        match ctx.mode {
            IslandMode::Dormant { connected, always } => {
                // Micro-ASCII stardust ribbon (`· . : = * = : . ·`) inside the 72x8 bar
                let ribbon = dormant_stardust(ctx.phase, *connected, *always, ctx.reduced_motion);
                let col = if !connected {
                    DOT_OFFLINE
                } else if *always {
                    ACCENT_LISTEN
                } else {
                    ACCENT_NEBULA_SOFT
                };
                self.draw_text(
                    &ribbon,
                    &self.fmt_mono_xs,
                    RectF {
                        x: cap.x + 2.0,
                        y: cap.y - 1.5,
                        w: (cap.w - 4.0).max(4.0),
                        h: cap.h + 3.0,
                    },
                    col,
                    0.92 * master,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
                // Core sparkle anchor
                let cx = cap.x + cap.w * 0.5;
                let cy = cap.y + cap.h * 0.5;
                if *connected {
                    self.fill_circle(cx, cy, 2.4, col, 0.25 * master);
                    self.fill_circle(cx, cy, 1.4, TEXT_PRIMARY, 0.85 * master);
                }
            }
            IslandMode::Idle { connected } => {
                if *connected {
                    self.paint_particle_orb(cap.x + 15.0, bar_cy, ACCENT_SHIMMER, crate::island::tokens::ACCENT_THINK, (0.70 + 0.30 * p) * master);
                } else {
                    self.fill_circle(cap.x + 15.0, bar_cy, 3.0, DOT_OFFLINE, 0.88 * master);
                }
                self.paint_compact_buttons(cap, ctx);
                let avail = (text_right_edge(cap.w, cap.h, false) - 27.0).max(20.0);
                let label = if ctx.hover_hint {
                    label!(lang::tr("Click for hub", &[]))
                } else if *connected {
                    "[SKYVOX]"
                } else {
                    label!(format!("{BRAND_NAME} · {}", lang::tr("Offline", &[])))
                };
                self.draw_text(
                    &label,
                    if *connected && !ctx.hover_hint { &self.fmt_mono_bold } else { &self.fmt_small_bold },
                    RectF {
                        x: cap.x + 27.0,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    if *connected { TEXT_PRIMARY } else { TEXT_MUTED },
                    text_a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::AlwaysListening { connected } => {
                if *connected {
                    self.paint_particle_orb(cap.x + 15.0, bar_cy, ACCENT_LISTEN, ACCENT_SHIMMER, master);
                    if !ctx.hover_hint && lang::code() == "zh" && cap.w >= 205.0 {
                        let wave = if p > 0.6 { "⠂⠖⠿⠦⠂" } else { "⠂⠆⠶⠆⠂" };
                        self.draw_text(wave, &self.fmt_mono_sm, RectF {
                            x: cap.x + 91.0, y: cap.y, w: 52.0, h: bar_h,
                        }, ACCENT_SHIMMER, (0.72 + 0.28 * p) * master, DWRITE_TEXT_ALIGNMENT_CENTER);
                    }
                } else {
                    self.fill_circle(cap.x + 15.0, bar_cy, 3.0, DOT_OFFLINE, 0.88 * master);
                }
                self.paint_compact_buttons(cap, ctx);
                let avail = (text_right_edge(cap.w, cap.h, false) - 27.0).max(20.0);
                let label = if ctx.hover_hint {
                    label!(lang::tr("Click for hub", &[]))
                } else if *connected {
                    label!(lang::tr("Always listening", &[]))
                } else {
                    label!(format!("{BRAND_NAME} · {}", lang::tr("Offline", &[])))
                };
                self.draw_text(
                    &label,
                    &self.fmt_small_bold,
                    RectF {
                        x: cap.x + 27.0,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    if *connected { TEXT_PRIMARY } else { TEXT_MUTED },
                    text_a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::Listening {
                text,
                connected,
                elapsed_secs,
                ..
            } => {
                // Multi-column fiery ember -> nebula ASCII particle jet driven by live wave_bars
                let max_rows = 4usize;
                let col_w = 7.0;
                let row_h = 8.0;
                let start_x = cap.x + 14.0;
                let base_y = bar_cy + (max_rows as f64 * row_h) * 0.5 - row_h;
                let mut buf = [0u8; 4];

                // Warm ember glow bed beneath active jet
                self.fill_rr(
                    RectF {
                        x: start_x - 2.0,
                        y: base_y + 1.5,
                        w: ctx.wave_bars.len() as f64 * col_w + 4.0,
                        h: 5.0,
                    },
                    2.5,
                    if *connected { ACCENT_EMBER } else { ACCENT_EMBER_GLOW },
                    0.18 * master,
                );

                visit_wave_jet(&ctx.wave_bars, if ctx.reduced_motion { 0.0 } else { ctx.phase }, max_rows, |cell| {
                    let rgb = wave_cell_color(&cell, *connected);
                    let cx = start_x + cell.col as f64 * col_w;
                    let cy = base_y - cell.row as f64 * row_h;
                    if cell.is_dust {
                        self.fill_circle(
                            cx + col_w * 0.5,
                            cy + row_h * 0.5,
                            1.05,
                            rgb,
                            cell.alpha * master,
                        );
                    } else {
                        let s = cell.ch.encode_utf8(&mut buf);
                        self.draw_text(
                            s,
                            &self.fmt_mono_xs,
                            RectF {
                                x: cx - 2.5,
                                y: cy - 3.0,
                                w: col_w + 5.0,
                                h: row_h + 6.0,
                            },
                            rgb,
                            cell.alpha * master,
                            DWRITE_TEXT_ALIGNMENT_CENTER,
                        );
                    }
                });

                self.paint_compact_buttons(cap, ctx);
                let tag_x = start_x + ctx.wave_bars.len() as f64 * col_w + 8.0;
                self.signal(tag_x, bar_cy, 58.0, "[LIVE]", ACCENT_EMBER_GLOW, master);
                let text_x = tag_x + 68.0;
                let right_edge = cap.x + text_right_edge(cap.w, cap.h, false);
                let avail = (right_edge - text_x).max(24.0);

                if text.is_empty() {
                    let secs = *elapsed_secs as u64;
                    let mut counter = self.counter.borrow_mut();
                    let timer_str = counter.get("time", secs as usize, || format!("{}:{:02}", secs / 60, secs % 60));
                    let listening_str = label!(lang::tr("Listening…", &[]));
                    self.draw_text(
                        &listening_str,
                        &self.fmt_body_bold,
                        RectF {
                            x: text_x,
                            y: cap.y,
                            w: (avail - 44.0).max(20.0),
                            h: bar_h,
                        },
                        TEXT_PRIMARY,
                        text_a,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                    self.draw_text(
                        &timer_str,
                        &self.fmt_mono_sm,
                        RectF {
                            x: right_edge - 42.0,
                            y: cap.y,
                            w: 42.0,
                            h: bar_h,
                        },
                        ACCENT_EMBER_GLOW,
                        0.90 * master,
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                    );
                } else {
                    self.paint_caption(text, ctx, RectF { x: text_x, y: cap.y, w: avail, h: bar_h });
                }
            }
            IslandMode::Thinking { text, meta } => {
                if !ctx.reduced_motion {
                    self.paint_thinking_shimmer(cap, ctx.phase, master);
                }
                self.paint_ascii_vortex(
                    cap.x + 24.0,
                    bar_cy,
                    14.0,
                    ctx.phase,
                    ctx.reduced_motion,
                    master,
                );
                self.paint_stop_button(cap, ctx);

                let (stop_vis, _) = stop_button_rects(cap.w, cap.h);
                let mut right_cursor = cap.x + stop_vis.x - 8.0;

                if meta.step > 0 {
                    let mut counter = self.counter.borrow_mut();
                    let step_label = counter.get("step", meta.step, || format!("#{}", meta.step));
                    let bw = 36.0;
                    right_cursor -= bw;
                    self.paint_ascii_badge(
                        right_cursor,
                        bar_cy - 10.0,
                        bw,
                        20.0,
                        &step_label,
                        TEXT_SECONDARY,
                        0.12,
                        master,
                    );
                    right_cursor -= 5.0;
                }
                if meta.fast {
                    let bw = 60.0;
                    right_cursor -= bw;
                    self.paint_ascii_badge(
                        right_cursor,
                        bar_cy - 10.0,
                        bw,
                        20.0,
                        "⚡ FAST",
                        ACCENT_EMBER_GLOW,
                        0.20,
                        master,
                    );
                    right_cursor -= 5.0;
                }
                if !meta.effort.is_empty() {
                    let mut effort = self.effort.borrow_mut();
                    let lvl = effort.get(&meta.effort, 0, || ReasoningLevel::parse(&meta.effort).short_label());
                    let bw = 48.0;
                    right_cursor -= bw;
                    self.paint_ascii_badge(
                        right_cursor,
                        bar_cy - 10.0,
                        bw,
                        20.0,
                        &lvl,
                        ACCENT_NEBULA_SOFT,
                        0.18,
                        master,
                    );
                    right_cursor -= 6.0;
                }

                self.scan(cap.x + 43.0, bar_cy, "[ THINK ]", ctx);
                let text_x = cap.x + 121.0;
                let avail = (right_cursor - text_x).max(24.0);
                let mut status = self.status.borrow_mut();
                let label = status.get(text, 0, || if text.is_empty() {
                    lang::tr("Thinking", &[])
                } else { rebrand(text) });
                self.draw_text(
                    &label,
                    &self.fmt_body_bold,
                    RectF {
                        x: text_x,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    TEXT_PRIMARY,
                    text_a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::Working { text, acting, step } => {
                if *acting {
                    self.paint_ascii_vortex(
                        cap.x + 24.0,
                        bar_cy,
                        14.0,
                        ctx.phase * 1.25,
                        ctx.reduced_motion,
                        master,
                    );
                } else {
                    self.paint_particle_orb(
                        cap.x + 18.0,
                        bar_cy,
                        ACCENT_EMBER_GLOW,
                        ACCENT_EMBER,
                        (0.75 + 0.25 * p) * master,
                    );
                }

                let mut right_cursor = if *acting {
                    self.paint_stop_button(cap, ctx);
                    let (stop_vis, _) = stop_button_rects(cap.w, cap.h);
                    cap.x + stop_vis.x - 8.0
                } else {
                    self.paint_compact_buttons(cap, ctx);
                    cap.x + text_right_edge(cap.w, cap.h, false)
                };

                if *acting && *step > 0 {
                    let mut counter = self.counter.borrow_mut();
                    let step_label = counter.get("step", *step, || format!("#{}", step));
                    let bw = 36.0;
                    right_cursor -= bw;
                    self.paint_ascii_badge(
                        right_cursor,
                        bar_cy - 10.0,
                        bw,
                        20.0,
                        &step_label,
                        ACCENT_NEBULA_SOFT,
                        0.14,
                        master,
                    );
                    right_cursor -= 6.0;
                }

                let text_x = if *acting {
                    self.scan(cap.x + 43.0, bar_cy, "[ EXEC ]", ctx);
                    cap.x + 121.0
                } else if text == label!(lang::tr("Done", &[])) || text == "Done" {
                    self.signal(cap.x + 32.0, bar_cy, 52.0, "[ OK ]", ACCENT_LISTEN, master);
                    cap.x + 94.0
                } else {
                    cap.x + 36.0
                };
                let avail = (right_cursor - text_x).max(24.0);
                let max_u = (avail / 6.8).floor().max(4.0) as usize;
                let mut status = self.status.borrow_mut();
                let label = status.get(text, usize::MAX - max_u, || {
                    let full = if text.is_empty() { lang::tr("Working…", &[]) } else { rebrand(text) };
                    truncate_tail(&full, max_u)
                });
                self.draw_text(
                    label,
                    &self.fmt_body_bold,
                    RectF {
                        x: text_x,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    TEXT_PRIMARY,
                    text_a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::Approving {
                card,
                armed,
                hold_progress,
            } => {
                self.paint_approval(cap, card, *armed, *hold_progress, ctx);
            }
            IslandMode::Replying {
                status,
                preview_lines,
                all_lines,
                alpha,
                final_progress,
                expanded,
                scroll_y,
                copied,
                show_stop,
                ..
            } => {
                self.paint_reply(
                    cap,
                    status,
                    preview_lines,
                    all_lines,
                    *alpha,
                    *final_progress,
                    *expanded,
                    *scroll_y,
                    *copied,
                    *show_stop,
                    ctx,
                );
            }
            IslandMode::Hub => {
                self.paint_hub(cap, ctx);
            }
        }
    }

    fn paint_approval(
        &self,
        cap: RectF,
        card: &crate::island::approval::ApprovalCard,
        armed: bool,
        hold_progress: f64,
        ctx: &RenderContext<'_>,
    ) {
        let master = ctx.master_alpha;
        let pad = 16.0;
        let inner_w = cap.w - pad * 2.0;

        self.signal(cap.x + pad + 17.0, cap.y + 22.0, 91.0, "[ ! GUARD ]", ACCENT_EMBER_GLOW, master);
        self.paint_particle_orb(
            cap.x + pad + 5.0,
            cap.y + 22.0,
            ACCENT_EMBER,
            ACCENT_EMBER_GLOW,
            master,
        );
        let mut cached = self.approval_labels.borrow_mut();
        if cached.as_ref().is_some_and(|(old, ..)| !old.same_request(card)) {
            *cached = None;
        }
        let (_, badge, detail, verb) = cached.get_or_insert_with(|| (
            card.clone(), format!(":: {}", card.kind.badge_label()), card.detail_line(),
            format!("[ {} ]", card.kind.confirm_verb()),
        ));
        self.draw_text(
            &badge,
            &self.fmt_body_bold,
            RectF {
                x: cap.x + pad + 118.0,
                y: cap.y + 10.0,
                w: inner_w - 118.0,
                h: 24.0,
            },
            ACCENT_EMBER_GLOW,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Why (crisp high-contrast Chinese/English explanation)
        let why_text = if card.why.is_empty() {
            label!(lang::tr("Confirm this action before continuing", &[]))
        } else {
            &card.why
        };
        self.draw_text(
            &why_text,
            &self.fmt_wrap,
            RectF {
                x: cap.x + pad,
                y: cap.y + 38.0,
                w: inner_w,
                h: (cap.h - 38.0 - if detail.is_empty() { 56.0 } else { 86.0 }).max(1.0),
            },
            TEXT_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Target + preview inset ASCII chip
        if !detail.is_empty() {
            let chip = RectF {
                x: cap.x + pad,
                y: cap.y + cap.h - 82.0,
                w: inner_w,
                h: 24.0,
            };
            self.paint_ascii_chip(
                chip,
                10.0,
                BG_OBSIDIAN_CARD,
                0.92,
                ACCENT_EMBER,
                0.38,
                master,
            );
            self.draw_text(
                &detail,
                &self.fmt_mono_sm,
                RectF {
                    x: chip.x + 10.0,
                    y: chip.y,
                    w: chip.w - 20.0,
                    h: chip.h,
                },
                TEXT_SECONDARY,
                0.94 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }

        // Action buttons (dimmed during initial 400ms anti-misclick guard)
        let layout = ApprovalLayout::compute(cap.w, cap.h);
        let arm_alpha = if armed { 1.0 } else { 0.45 };

        // Deny button
        let deny_r = RectF {
            x: cap.x + layout.deny.x,
            y: cap.y + layout.deny.y,
            w: layout.deny.w,
            h: layout.deny.h,
        };
        let deny_bg = if ctx.pressed == UpgradedHit::ApproveDeny {
            BG_OBSIDIAN_RAISED
        } else if ctx.hovered == UpgradedHit::ApproveDeny {
            BG_OBSIDIAN_RAISED
        } else {
            BG_OBSIDIAN_CARD
        };
        self.paint_ascii_chip(
            deny_r,
            12.0,
            deny_bg,
            0.92 * arm_alpha,
            TEXT_MUTED,
            0.46 * arm_alpha,
            master,
        );
        self.draw_text(
            label!(format!("[ {} ]", lang::tr("Deny", &[]))),
            &self.fmt_body_bold,
            deny_r,
            TEXT_PRIMARY,
            0.92 * master * arm_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // Confirm button (single-click or 600ms ASCII density-block `░▒▓█` charging fill)
        let confirm_r = RectF {
            x: cap.x + layout.confirm.x,
            y: cap.y + layout.confirm.y,
            w: layout.confirm.w,
            h: layout.confirm.h,
        };
        let destructive = card.requires_hold();
        let accent = if destructive {
            ACCENT_EMBER
        } else {
            ACCENT_EMBER_GLOW
        };
        let base_a = if ctx.hovered == UpgradedHit::ApproveConfirm {
            if destructive { 0.28 } else { 1.0 }
        } else if destructive {
            0.16
        } else {
            0.95
        };
        self.paint_ascii_chip(
            confirm_r,
            12.0,
            accent,
            base_a * arm_alpha,
            ACCENT_EMBER_GLOW,
            0.72 * arm_alpha,
            master,
        );

        // 600ms hold ASCII density-block `░▒▓█` charging overlay
        if destructive && hold_progress > 0.005 {
            let p = hold_progress.clamp(0.0, 1.0);
            let fill_w = (confirm_r.w * p).max(12.0);
            self.fill_rr(
                RectF {
                    x: confirm_r.x + 1.0,
                    y: confirm_r.y + 1.0,
                    w: (fill_w - 2.0).max(2.0),
                    h: (confirm_r.h - 2.0).max(2.0),
                },
                11.0,
                ACCENT_DANGER,
                0.21 * master,
            );
            let cells = ((confirm_r.w - 30.0) / 6.2).floor().clamp(8.0, 40.0) as usize;
            let blocks = self.progress_text(hold_glyphs(p, cells));
            self.draw_text(
                &blocks,
                &self.fmt_mono_xs,
                RectF {
                    x: confirm_r.x + 14.0,
                    y: confirm_r.y + confirm_r.h - 12.5,
                    w: (confirm_r.w - 28.0).max(8.0),
                    h: 10.0,
                },
                ACCENT_EMBER_GLOW,
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let fg = if !destructive {
            BG_OBSIDIAN
        } else {
            TEXT_PRIMARY
        };
        self.draw_text(
            &verb,
            &self.fmt_body_bold,
            RectF {
                y: if destructive && hold_progress > 0.005 {
                    confirm_r.y - 4.0
                } else {
                    confirm_r.y
                },
                ..confirm_r
            },
            fg,
            0.98 * master * arm_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_reply(
        &self,
        cap: RectF,
        status: &str,
        preview_lines: &[String],
        all_lines: &[String],
        alpha: f64,
        final_progress: Option<f64>,
        expanded: bool,
        scroll_y: f64,
        copied: bool,
        show_stop: bool,
        ctx: &RenderContext<'_>,
    ) {
        let master = ctx.master_alpha * alpha.clamp(0.0, 1.0);
        let pad = 14.0;
        let header_cy = cap.y + HEADER_HEIGHT * 0.5;

        // Top nebula dot-matrix shimmer header accent (inset past 30dp outer corners)
        let dot_inset = 26.0;
        let dots = ((cap.w - dot_inset * 2.0) / 12.0).floor().max(1.0) as usize;
        for i in 0..dots.min(34) {
            self.fill_circle(
                cap.x + dot_inset + i as f64 * 12.0,
                cap.y + 3.5,
                0.7,
                ACCENT_NEBULA_SOFT,
                0.24 * master,
            );
        }

        // Status indicator + `:: SKYVOX` header title
        self.paint_particle_orb(
            cap.x + pad + 4.0,
            header_cy,
            if show_stop {
                ACCENT_NEBULA_SOFT
            } else {
                ACCENT_LISTEN
            },
            ACCENT_NEBULA,
            master,
        );
        let done = !show_stop && (status == "Done" || status == label!(lang::tr("Done", &[])));
        if done {
            self.signal(cap.x + pad + 15.0, header_cy, 54.0, "[ OK ]", ACCENT_LISTEN, master);
            let p = if ctx.reduced_motion { 0.5 } else { pulse(ctx.phase * 1.8) };
            self.fill_circle(cap.x + pad + 4.0, header_cy, 5.5 + 4.0 * p, ACCENT_LISTEN, (1.0 - p) * 0.35 * master);
        }
        let shift = if done { 62.0 } else { 0.0 };
        let mut cached = self.status.borrow_mut();
        let title = cached.get(status, 1, || if status.is_empty() {
            format!(":: {BRAND_UPPER}")
        } else {
            format!(":: {}", rebrand(status))
        });
        self.draw_text(
            &title,
            &self.fmt_body_bold,
            RectF {
                x: cap.x + pad + 15.0 + shift,
                y: cap.y,
                w: (cap.w - pad * 2.0 - shift - if show_stop { 130.0 } else { 90.0 }).max(40.0),
                h: HEADER_HEIGHT,
            },
            ACCENT_NEBULA_SOFT,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let layout =
            ReplyLayout::compute(cap.w, cap.h, preview_lines.len(), all_lines.len(), expanded);

        // One-click Copy button (`[⧉]` / `[✓]`)
        let copy_r = RectF {
            x: cap.x + layout.copy_rect(show_stop).x,
            y: cap.y + layout.copy.y,
            w: layout.copy.w,
            h: layout.copy.h,
        };
        let copy_hover = ctx.hovered == UpgradedHit::ReplyCopy;
        let copy_fg = if copied {
            ACCENT_LISTEN
        } else if copy_hover {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        self.paint_ascii_chip(
            copy_r,
            10.0,
            if copied {
                ACCENT_LISTEN
            } else if copy_hover {
                ACCENT_NEBULA
            } else {
                BG_OBSIDIAN_CARD
            },
            if copied {
                0.22
            } else if copy_hover {
                0.20
            } else {
                0.85
            },
            if copied {
                ACCENT_LISTEN
            } else {
                ACCENT_NEBULA_SOFT
            },
            0.46,
            master,
        );
        let copy_label = if copied {
            label!(format!("✓ {}", lang::tr("Copied", &[])))
        } else {
            label!(format!("⧉ {}", lang::tr("Copy", &[])))
        };
        self.draw_text(
            &copy_label,
            &self.fmt_tiny,
            copy_r,
            copy_fg,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        if show_stop {
            self.paint_stop_button(cap, ctx);
        }

        // Dotted nebula hairline divider
        let div_cols = ((cap.w - pad * 2.0) / 6.0).floor().max(1.0) as usize;
        for i in 0..div_cols {
            self.fill_circle(
                cap.x + pad + i as f64 * 6.0,
                cap.y + HEADER_HEIGHT,
                0.6,
                ACCENT_NEBULA,
                0.28 * master,
            );
        }

        // Body lines (crisp ice-silver text, clipped viewport)
        let vp = RectF {
            x: cap.x + layout.body_viewport.x,
            y: cap.y + layout.body_viewport.y,
            w: layout.body_viewport.w,
            h: layout.body_viewport.h,
        };
        let lines = if expanded { all_lines } else { preview_lines };
        unsafe {
            self.rt.PushAxisAlignedClip(
                &rect_f(vp.x, vp.y, vp.w, vp.h),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        let offset = if expanded {
            scroll_y.clamp(0.0, layout.max_scroll)
        } else {
            0.0
        };
        for (idx, line) in lines.iter().enumerate() {
            let ly = vp.y + idx as f64 * 20.0 - offset;
            if ly + 20.0 < vp.y || ly > vp.y + vp.h {
                continue;
            }
            self.draw_text(
                line,
                &self.fmt_body,
                RectF {
                    x: vp.x,
                    y: ly,
                    w: vp.w - 6.0,
                    h: 20.0,
                },
                TEXT_PRIMARY,
                0.98 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
        if expanded && layout.max_scroll > 1.0 {
            let total_h = (lines.len() as f64 * 20.0).max(vp.h);
            let thumb_h = (vp.h * (vp.h / total_h)).max(24.0);
            let ratio = offset / layout.max_scroll;
            let thumb_y = vp.y + ratio * (vp.h - thumb_h);
            self.fill_rr(
                RectF {
                    x: vp.x + vp.w - 3.0,
                    y: thumb_y,
                    w: 3.0,
                    h: thumb_h,
                },
                1.5,
                ACCENT_NEBULA_SOFT,
                0.55 * master,
            );
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }

        // Expand / Collapse button (`[⤢]` / `[⤡]`)
        if let Some(exp) = layout.expand {
            let er = RectF {
                x: cap.x + exp.x,
                y: cap.y + exp.y,
                w: exp.w,
                h: exp.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::ReplyToggleExpand;
            self.paint_ascii_chip(
                er,
                10.0,
                if is_hover {
                    ACCENT_NEBULA
                } else {
                    BG_OBSIDIAN_CARD
                },
                if is_hover { 0.24 } else { 0.85 },
                ACCENT_NEBULA_SOFT,
                0.48,
                master,
            );
            let txt = if expanded {
                label!(format!("⤡ {}", lang::tr("Show less", &[])))
            } else {
                label!(format!("⤢ {}", lang::tr("Expand full", &[])))
            };
            self.draw_text(
                &txt,
                &self.fmt_tiny,
                er,
                ACCENT_NEBULA_SOFT,
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // Final 1-second bottom ASCII progress bar (`━━━━····`), inset past 30dp bottom corners
        if let Some(prog) = final_progress {
            let edge = 24.0;
            let start = if layout.expand.is_some() { 104.0 } else { 0.0 };
            let cells = ((cap.w - edge * 2.0 - start) / 6.0).floor().clamp(10.0, 56.0) as usize;
            let bar = self.progress_text(progress_glyphs(prog, cells));
            self.draw_text(
                &bar,
                &self.fmt_mono_xs,
                RectF {
                    x: cap.x + edge + start,
                    y: cap.y + cap.h - 11.0,
                    w: (cap.w - edge * 2.0 - start).max(12.0),
                    h: 10.0,
                },
                ACCENT_LISTEN,
                0.85 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
    }

    fn section(&self, r: RectF, text: &str, a: f64) {
        let label = RectF { w: (r.w - 118.0).max(1.0), ..r };
        self.draw_text(text, &self.fmt_small_bold, label, reading::ACCENT_SHIMMER, a, DWRITE_TEXT_ALIGNMENT_LEADING);
        if r.w >= 310.0 {
            self.draw_text("· ───┬───┬─── +", &self.fmt_mono_sm, r, reading::RULE, a, DWRITE_TEXT_ALIGNMENT_TRAILING);
        }
    }

    fn paint_settings(&self, cap: RectF, ctx: &RenderContext<'_>, a: f64) {
        use reading::{BG_OBSIDIAN, BG_OBSIDIAN_CARD, BG_OBSIDIAN_RAISED, TEXT_PRIMARY, TEXT_SECONDARY,
            TEXT_MUTED, ACCENT_DANGER, ACCENT_LISTEN, ACCENT_SHIMMER};
        let snap = ctx.hub_snap;
        let mut cache = self.settings.borrow_mut();
        if cache.as_ref().is_some_and(|(old, ..)| old != snap) {
            *cache = None;
        }
        let (_, heading_text, layout) = cache.get_or_insert_with(|| {
            let mut rows = SettingsLayout::compute(cap.w, cap.h, snap);
            for row in &mut rows.rows {
                if row.hit.is_none() && !row.is_note && !row.title.is_empty() {
                    row.title = if snap.nav.page == HubPage::More {
                        format!("// {}", row.title)
                    } else {
                        format!(":: {}", row.title)
                    };
                }
            }
            (snap.clone(), format!("// {}", rebrand(&snap.title())), rows)
        });
        layout.resize(cap.w, cap.h, snap.nav.scroll);
        let absolute = |r: RectF| RectF {
            x: cap.x + r.x,
            y: cap.y + r.y,
            ..r
        };
        let hovered = |hit| ctx.hovered == UpgradedHit::Hub(hit);
        let back = absolute(layout.back);
        let close = absolute(layout.close);

        self.paint_ascii_chip(
            back,
            10.0,
            if hovered(HubHit::Back) {
                ACCENT_NEBULA
            } else {
                BG_OBSIDIAN_CARD
            },
            if hovered(HubHit::Back) { 0.24 } else { 0.88 },
            ACCENT_NEBULA_SOFT,
            0.48,
            a,
        );
        self.draw_text(
            label!(format!("[← {}]", lang::tr("Back", &[]))),
            &self.fmt_small_bold,
            back,
            if hovered(HubHit::Back) {
                TEXT_PRIMARY
            } else {
                ACCENT_NEBULA_SOFT
            },
            a,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        self.paint_ascii_chip(
            close,
            10.0,
            if hovered(HubHit::Close) {
                ACCENT_DANGER
            } else {
                BG_OBSIDIAN_CARD
            },
            if hovered(HubHit::Close) { 0.24 } else { 0.88 },
            if hovered(HubHit::Close) {
                ACCENT_DANGER
            } else {
                TEXT_MUTED
            },
            0.45,
            a,
        );
        self.draw_text(
            "[×]",
            &self.fmt_mono_sm,
            close,
            if hovered(HubHit::Close) {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
            a,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let heading = RectF {
            x: back.x + back.w + 12.0,
            w: (cap.w - 164.0).max(1.0),
            ..back
        };
        self.draw_text(
            heading_text,
            &self.fmt_title,
            heading,
            TEXT_PRIMARY,
            a,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let vp = absolute(layout.viewport);
        unsafe {
            self.rt
                .PushAxisAlignedClip(&rect_f(vp.x, vp.y, vp.w, vp.h), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        if let Some(segs) = layout.asr_segs {
            let slot = absolute(RectF {
                x: segs[0].1.x,
                y: segs[0].1.y,
                w: segs[0].1.w * 4.0,
                h: segs[0].1.h,
            });
            if slot.y < vp.y + vp.h && slot.y + slot.h > vp.y {
                self.paint_ascii_chip(
                    slot,
                    12.0,
                    BG_OBSIDIAN,
                    0.92,
                    ACCENT_NEBULA_DEEP,
                    0.46,
                    a,
                );
                for (idx, (backend, r_local)) in segs.into_iter().enumerate() {
                    let r = RectF {
                        x: cap.x + r_local.x + 2.0,
                        y: cap.y + r_local.y + 2.0,
                        w: r_local.w - 4.0,
                        h: r_local.h - 4.0,
                    };
                    let selected = snap.asr_backend == backend;
                    let hot = hovered(HubHit::AsrBackend(backend));
                    if selected {
                        self.paint_ascii_chip(
                            r,
                            10.0,
                            ACCENT_SHIMMER,
                            CARD_SELECTED_ALPHA,
                            ACCENT_SHIMMER,
                            0.52,
                            a,
                        );
                    } else if hot {
                        self.fill_rr(r, 10.0, ACCENT_NEBULA, CARD_HOVER_ALPHA * a);
                    }
                    let mut cache = self.hub_text.asr[idx].borrow_mut();
                    let lbl = cache.get("", selected as usize, || segment_label(backend.label(), selected));
                    self.draw_text(
                        lbl,
                        if selected { &self.fmt_tiny } else { &self.fmt_tiny },
                        r,
                        if selected { TEXT_PRIMARY } else { TEXT_SECONDARY },
                        0.98 * a,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                }
            }
        }
        if let Some(segs) = layout.qwen_idle_segs {
            let slot = absolute(RectF {
                x: segs[0].1.x,
                y: segs[0].1.y,
                w: segs[0].1.w * 3.0,
                h: segs[0].1.h,
            });
            if slot.y < vp.y + vp.h && slot.y + slot.h > vp.y {
                self.paint_ascii_chip(
                    slot,
                    12.0,
                    BG_OBSIDIAN,
                    0.92,
                    ACCENT_NEBULA_DEEP,
                    0.46,
                    a,
                );
                for (idx, (policy, r_local)) in segs.into_iter().enumerate() {
                    let r = RectF {
                        x: cap.x + r_local.x + 2.0,
                        y: cap.y + r_local.y + 2.0,
                        w: r_local.w - 4.0,
                        h: r_local.h - 4.0,
                    };
                    let selected = snap.qwen_idle_policy == policy;
                    let hot = hovered(HubHit::QwenIdlePolicy(policy));
                    if selected {
                        self.paint_ascii_chip(
                            r,
                            10.0,
                            ACCENT_SHIMMER,
                            CARD_SELECTED_ALPHA,
                            ACCENT_SHIMMER,
                            0.52,
                            a,
                        );
                    } else if hot {
                        self.fill_rr(r, 10.0, ACCENT_NEBULA, CARD_HOVER_ALPHA * a);
                    }
                    let mut cache = self.hub_text.qwen_idle[idx].borrow_mut();
                    let lbl = cache.get(policy.label(), selected as usize, || segment_label(policy.label(), selected));
                    self.draw_text(
                        lbl,
                        &self.fmt_tiny,
                        r,
                        if selected { TEXT_PRIMARY } else { TEXT_SECONDARY },
                        0.98 * a,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                }
            }
        }
        if let Some(btns) = layout.hotkey_alt_btns {
            let zh = lang::code() == "zh";
            for (action, r_local) in btns {
                let r = absolute(r_local);
                if r.y >= vp.y + vp.h || r.y + r.h <= vp.y {
                    continue;
                }
                let raw = snap.hotkeys.get_slot(action, crate::hotkey::HotkeySlot::Secondary).trim();
                let set_alt = !raw.is_empty();
                let warn = set_alt && !snap.available_alt[action as usize];
                let hit = HubHit::HotkeyAlt(action);
                let hot = hovered(hit);
                let pressed = ctx.pressed == UpgradedHit::Hub(hit);
                let accent = if warn {
                    ACCENT_DANGER
                } else if set_alt {
                    ACCENT_SHIMMER
                } else {
                    ACCENT_NEBULA_SOFT
                };
                self.paint_ascii_chip(
                    r,
                    11.0,
                    if pressed {
                        accent
                    } else if hot {
                        BG_OBSIDIAN_RAISED
                    } else if set_alt {
                        BG_OBSIDIAN_CARD
                    } else {
                        BG_OBSIDIAN
                    },
                    if pressed {
                        0.28
                    } else if hot {
                        0.95
                    } else if set_alt {
                        0.86
                    } else {
                        0.55
                    },
                    if hot || warn || set_alt {
                        accent
                    } else {
                        ACCENT_NEBULA_DEEP
                    },
                    if hot || warn { 0.62 } else if set_alt { 0.48 } else { 0.34 },
                    a,
                );
                let mut cache = self.hub_text.keys_alt[action as usize].borrow_mut();
                let lbl = cache.get(raw, zh as usize | ((warn as usize) << 1), || {
                    crate::island::hub::secondary_label(raw, zh, warn)
                });
                self.draw_text(
                    lbl,
                    &self.fmt_tiny,
                    RectF { x: r.x + 4.0, w: (r.w - 8.0).max(1.0), ..r },
                    if warn {
                        ACCENT_DANGER
                    } else if set_alt {
                        TEXT_PRIMARY
                    } else if hot {
                        TEXT_SECONDARY
                    } else {
                        TEXT_MUTED
                    },
                    0.96 * a,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            }
        }
        for row in &layout.rows {
            let r = absolute(row.rect);
            if r.y >= vp.y + vp.h || r.y + r.h <= vp.y {
                continue;
            }
            if row.title.is_empty() {
                // Dotted ASCII separator
                let cols = (r.w / 7.0).floor().max(1.0) as usize;
                for c in 0..cols {
                    self.fill_circle(r.x + c as f64 * 7.0, r.y + 3.0, 0.65, ACCENT_NEBULA, 0.24 * a);
                }
                continue;
            }
            let active = row.hit.is_some();
            let hot = row.hit.is_some_and(hovered);
            let accent = if row.warning {
                ACCENT_DANGER
            } else if row.checked {
                ACCENT_LISTEN
            } else {
                ACCENT_NEBULA_SOFT
            };

            if active {
                let pressed = row.hit.is_some_and(|hit| ctx.pressed == UpgradedHit::Hub(hit));
                self.paint_ascii_chip(
                    r,
                    if row.is_note { 10.0 } else { 12.0 },
                    if pressed {
                        accent
                    } else if hot {
                        BG_OBSIDIAN_RAISED
                    } else if row.is_note {
                        BG_OBSIDIAN
                    } else {
                        BG_OBSIDIAN_CARD
                    },
                    if pressed {
                        0.28
                    } else if hot {
                        0.95
                    } else if row.is_note {
                        0.52
                    } else {
                        0.86
                    },
                    if row.checked || hot || row.warning {
                        accent
                    } else {
                        ACCENT_NEBULA_DEEP
                    },
                    if row.checked || hot || row.warning { 0.58 } else if row.is_note { 0.32 } else { 0.45 },
                    a,
                );
            }

            let toggle = matches!(row.hit, Some(HubHit::ToggleIsland | HubHit::TogglePanel));
            let space = if toggle {
                72.0
            } else if row.is_note {
                108.0
            } else if matches!(row.hit, Some(HubHit::Hotkey(_))) {
                (r.w * 0.56).min(164.0)
            } else if row.hit == Some(HubHit::ResetPosition) {
                16.0
            } else if row.hit == Some(HubHit::CheckUpdate) {
                78.0
            } else if row.hit == Some(HubHit::Models) {
                r.w * 0.49
            } else if row.detail.is_empty() {
                0.0
            } else {
                28.0
            };

            let left = if snap.nav.page == HubPage::Models && active {
                self.draw_text(if row.checked { "[■]" } else if hot { "[>]" } else { "::" },
                    &self.fmt_mono_bold, RectF { x: r.x + 6.0, w: 30.0, ..r },
                    if row.checked { ACCENT_LISTEN } else if hot { ACCENT_SHIMMER } else { TEXT_MUTED },
                    a, DWRITE_TEXT_ALIGNMENT_CENTER);
                40.0
            } else if row.checked && !toggle {
                self.draw_text(
                    "[✓]",
                    &self.fmt_mono_sm,
                    RectF {
                        x: r.x + 6.0,
                        w: 28.0,
                        ..r
                    },
                    ACCENT_LISTEN,
                    a,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
                36.0
            } else {
                12.0
            };

            let label = RectF {
                x: r.x + left,
                w: (r.w - left - space - 14.0).max(1.0),
                ..r
            };
            if row.is_note {
                self.draw_text(
                    &row.title,
                    &self.fmt_tiny,
                    label,
                    if hot { TEXT_PRIMARY } else { TEXT_SECONDARY },
                    a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            } else if active {
                self.draw_text(
                    &row.title,
                    &self.fmt_small,
                    label,
                    TEXT_PRIMARY,
                    a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            } else if snap.nav.page == HubPage::More {
                self.section(label, &row.title, a);
            } else {
                self.draw_text(
                    &row.title,
                    &self.fmt_small,
                    label,
                    TEXT_SECONDARY,
                    a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }

            if toggle {
                let badge_r = RectF {
                    x: r.x + r.w - 70.0,
                    y: r.y + (r.h - 20.0) * 0.5,
                    w: 60.0,
                    h: 20.0,
                };
                let on = row.checked;
                self.paint_ascii_chip(
                    badge_r,
                    10.0,
                    if on { ACCENT_LISTEN } else { BG_OBSIDIAN },
                    if on { 0.12 } else { 0.85 },
                    if on { ACCENT_LISTEN } else { TEXT_MUTED },
                    0.55,
                    a,
                );
                self.draw_text(
                    toggle_badge(on),
                    &self.fmt_mono_sm,
                    badge_r,
                    if on { ACCENT_LISTEN } else { TEXT_SECONDARY },
                    a,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            } else if !row.detail.is_empty() {
                let detail = RectF {
                    x: r.x + r.w - space - 12.0,
                    w: space,
                    ..r
                };
                self.draw_text(
                    &row.detail,
                    if row.is_note || row.hit == Some(HubHit::CheckUpdate) { &self.fmt_tiny } else { &self.fmt_mono_sm },
                    detail,
                    if row.hit == Some(HubHit::ConfigureCustomStt) {
                        if hot { TEXT_PRIMARY } else { ACCENT_SHIMMER }
                    } else if row.warning || hot {
                        accent
                    } else {
                        TEXT_SECONDARY
                    },
                    a,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                );
            }
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }
        if layout.max_scroll > 0.0 {
            let h = (vp.h * vp.h / (vp.h + layout.max_scroll)).max(18.0);
            let y = vp.y + (vp.h - h) * layout.offset / layout.max_scroll;
            self.fill_rr(
                RectF {
                    x: vp.x + vp.w + 5.0,
                    y,
                    w: 3.0,
                    h,
                },
                1.5,
                ACCENT_NEBULA_SOFT,
                a * 0.55,
            );
        }
    }

    fn paint_hub(&self, cap: RectF, ctx: &RenderContext<'_>) {
        use reading::{BG_OBSIDIAN, BG_OBSIDIAN_CARD, BG_OBSIDIAN_RAISED, TEXT_PRIMARY, TEXT_SECONDARY,
            TEXT_MUTED, ACCENT_DANGER, ACCENT_LISTEN, ACCENT_EMBER_GLOW, ACCENT_SHIMMER};
        let master = ctx.master_alpha * (0.45 + 0.55 * ctx.text_fade_in);
        let snap = ctx.hub_snap;
        if snap.nav.page != HubPage::Main {
            self.paint_settings(cap, ctx, master);
            return;
        }
        let layout = HubLayout::compute(cap.w);
        let pad = 16.0;

        // --- Header: `:: SKYVOX` + live online particle dot + `[ ⋯ 更多 ]` + `[×]` ---
        self.paint_particle_orb(
            cap.x + pad + 5.0,
            cap.y + 22.0,
            if snap.connected {
                ACCENT_LISTEN
            } else {
                DOT_OFFLINE
            },
            ACCENT_NEBULA,
            master,
        );
        self.draw_text(
            label!(format!("[ {BRAND_UPPER} ]")),
            &self.fmt_mono_title,
            RectF {
                x: cap.x + pad + 16.0,
                y: cap.y + 8.0,
                w: 96.0,
                h: 28.0,
            },
            TEXT_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let sub_title = if snap.connected {
            "// ONLINE"
        } else {
            "// OFFLINE"
        };
        self.draw_text(
            sub_title,
            &self.fmt_mono_sm,
            RectF {
                x: cap.x + pad + 112.0,
                y: cap.y + 9.0,
                w: 110.0,
                h: 26.0,
            },
            if snap.connected {
                ACCENT_LISTEN
            } else {
                TEXT_MUTED
            },
            0.90 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // In-island settings button (`[ 更多 › ]`)
        let more_r = RectF {
            x: cap.x + layout.more_btn.x,
            y: cap.y + layout.more_btn.y,
            w: layout.more_btn.w,
            h: layout.more_btn.h,
        };
        let more_hover = ctx.hovered == UpgradedHit::Hub(HubHit::MoreMenu);
        self.paint_ascii_chip(
            more_r,
            10.0,
            if more_hover {
                ACCENT_NEBULA
            } else {
                BG_OBSIDIAN_CARD
            },
            if more_hover { 0.24 } else { 0.88 },
            ACCENT_NEBULA_SOFT,
            if more_hover { 0.65 } else { 0.40 },
            master,
        );
        self.draw_text(
            label!(format!("{} ›", lang::tr("More…", &[]).trim_end_matches('…').trim_end_matches("..."))),
            &self.fmt_small_bold,
            more_r,
            if more_hover {
                TEXT_PRIMARY
            } else {
                ACCENT_NEBULA_SOFT
            },
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // Close button (`[×]`)
        let close_r = RectF {
            x: cap.x + layout.close_btn.x,
            y: cap.y + layout.close_btn.y,
            w: layout.close_btn.w,
            h: layout.close_btn.h,
        };
        let close_hover = ctx.hovered == UpgradedHit::Hub(HubHit::Close);
        self.paint_ascii_chip(
            close_r,
            10.0,
            if close_hover {
                ACCENT_DANGER
            } else {
                BG_OBSIDIAN_CARD
            },
            if close_hover { 0.24 } else { 0.88 },
            if close_hover {
                ACCENT_DANGER
            } else {
                TEXT_MUTED
            },
            0.45,
            master,
        );
        self.draw_text(
            "[×]",
            &self.fmt_mono_sm,
            close_r,
            if close_hover {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // --- Section 1: Brain Card ---
        let bc = RectF {
            x: cap.x + layout.brain_card.x,
            y: cap.y + layout.brain_card.y,
            w: layout.brain_card.w,
            h: layout.brain_card.h,
        };
        self.paint_ascii_card(bc, 18.0, ACCENT_NEBULA, 101, master);
        self.frame_marks(bc, 18.0, reading::RULE, master);
        let brain_hdr = label!(format!("// {}", lang::tr("Brain", &[])));
        self.section(
            RectF {
                x: bc.x + 16.0,
                y: bc.y + 5.0,
                w: bc.w - 32.0,
                h: 21.0,
            },
            brain_hdr,
            master,
        );
        self.draw_text(
            self.hub_text.model.borrow_mut().get(&snap.model_name, snap.connected as usize, || snap.display_model()),
            &self.fmt_body_bold,
            RectF {
                x: bc.x + 16.0,
                y: bc.y + 26.0,
                w: bc.w - 32.0,
                h: 20.0,
            },
            TEXT_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        if !snap.account_note.is_empty() {
            self.draw_text(
                &snap.account_note,
                &self.fmt_tiny,
                RectF {
                    x: bc.x + 16.0,
                    y: bc.y + 47.0,
                    w: bc.w - 32.0,
                    h: 16.0,
                },
                TEXT_SECONDARY,
                0.88 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }

        // Reasoning segmented selector (`[ 中 ]` highlighted in nebula violet)
        let seg_bg = RectF {
            x: cap.x + layout.reasoning_segs[0].1.x,
            y: cap.y + layout.reasoning_segs[0].1.y,
            w: layout.reasoning_segs[0].1.w * 4.0,
            h: layout.reasoning_segs[0].1.h,
        };
        self.paint_ascii_chip(
            seg_bg,
            12.0,
            BG_OBSIDIAN,
            0.90,
            ACCENT_NEBULA_DEEP,
            0.45,
            master,
        );
        let tuning_alpha = if snap.connected && snap.supports_brain_tuning {
            1.0
        } else {
            0.68
        };
        for (lvl, r_local) in layout.reasoning_segs {
            let r = RectF {
                x: cap.x + r_local.x + 2.0,
                y: cap.y + r_local.y + 2.0,
                w: r_local.w - 4.0,
                h: r_local.h - 4.0,
            };
            let selected = snap.reasoning == lvl;
            let hovered = ctx.hovered == UpgradedHit::Hub(HubHit::Reasoning(lvl));
            if selected {
                self.paint_ascii_chip(
                    r,
                    10.0,
                    ACCENT_SHIMMER,
                    CARD_SELECTED_ALPHA,
                    ACCENT_SHIMMER,
                    0.45,
                    master * tuning_alpha,
                );
            } else if hovered {
                self.fill_rr(r, 10.0, ACCENT_NEBULA, CARD_HOVER_ALPHA * master);
            }
            let mut cache = self.hub_text.reasoning[lvl as usize].borrow_mut();
            let lbl = cache.get("", selected as usize, || segment_label(&lvl.short_label(), selected));
            self.draw_text(
                &lbl,
                if selected {
                    &self.fmt_small_bold
                } else {
                    &self.fmt_small
                },
                r,
                if selected {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
                0.98 * master * tuning_alpha,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // ⚡ Fast toggle pill (fiery ember orange glow when enabled)
        let fast_r = RectF {
            x: cap.x + layout.fast_btn.x,
            y: cap.y + layout.fast_btn.y,
            w: layout.fast_btn.w,
            h: layout.fast_btn.h,
        };
        let fast_hover = ctx.hovered == UpgradedHit::Hub(HubHit::FastToggle);
        self.paint_ascii_chip(
            fast_r,
            12.0,
            if snap.fast {
                ACCENT_EMBER_GLOW
            } else if fast_hover {
                BG_OBSIDIAN_RAISED
            } else {
                BG_OBSIDIAN
            },
            if snap.fast { 0.12 } else { 0.90 },
            if snap.fast {
                ACCENT_EMBER_GLOW
            } else {
                ACCENT_NEBULA_DEEP
            },
            if snap.fast { 0.45 } else { 0.30 },
            master * tuning_alpha,
        );
        self.draw_text(
            if snap.fast { "[» FAST]" } else { "» FAST" },
            if snap.fast {
                &self.fmt_mono_sm
            } else {
                &self.fmt_small
            },
            fast_r,
            if snap.fast {
                ACCENT_EMBER_GLOW
            } else {
                TEXT_SECONDARY
            },
            0.98 * master * tuning_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // --- Section 2: Controls Card ---
        let cc = RectF {
            x: cap.x + layout.control_card.x,
            y: cap.y + layout.control_card.y,
            w: layout.control_card.w,
            h: layout.control_card.h,
        };
        self.paint_ascii_card(cc, 18.0, ACCENT_NEBULA_SOFT, 202, master);
        self.frame_marks(cc, 18.0, reading::RULE, master);

        // Always-listening toggle row (`[● ON ]` / `[○ OFF]`)
        let al_r = RectF {
            x: cap.x + layout.always_toggle.x,
            y: cap.y + layout.always_toggle.y,
            w: layout.always_toggle.w,
            h: layout.always_toggle.h,
        };
        if ctx.hovered == UpgradedHit::Hub(HubHit::AlwaysToggle) {
            self.fill_rr(al_r, 12.0, ACCENT_NEBULA, 0.14 * master);
        }
        self.draw_text(
            label!(hotkey_label(HotkeyAction::AlwaysListen)),
            &self.fmt_body,
            RectF {
                x: al_r.x + 4.0,
                y: al_r.y,
                w: (al_r.w - 68.0).max(20.0),
                h: al_r.h,
            },
            TEXT_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let sw_r = RectF {
            x: al_r.x + al_r.w - 62.0,
            y: al_r.y + (al_r.h - 22.0) * 0.5,
            w: 60.0,
            h: 22.0,
        };
        self.paint_ascii_chip(
            sw_r,
            11.0,
            if snap.always {
                ACCENT_LISTEN
            } else {
                BG_OBSIDIAN
            },
            if snap.always { 0.12 } else { 0.88 },
            if snap.always {
                ACCENT_LISTEN
            } else {
                TEXT_MUTED
            },
            0.62,
            master,
        );
        self.draw_text(
            toggle_badge(snap.always),
            &self.fmt_mono_sm,
            sw_r,
            if snap.always {
                ACCENT_LISTEN
            } else {
                TEXT_SECONDARY
            },
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // Always-listen hotkey recorder box (`[ Ctrl+Alt+L ]`)
        let key = RectF {
            x: cap.x + layout.always_key.x,
            y: cap.y + layout.always_key.y,
            ..layout.always_key
        };
        let key_hover = ctx.hovered == UpgradedHit::Hub(HubHit::Hotkey(HotkeyAction::AlwaysListen));
        let key_ok = snap.available[HotkeyAction::AlwaysListen as usize];
        self.paint_ascii_chip(
            key,
            12.0,
            if key_hover {
                BG_OBSIDIAN_RAISED
            } else {
                BG_OBSIDIAN
            },
            0.92,
            if !key_ok {
                ACCENT_DANGER
            } else if key_hover {
                ACCENT_NEBULA_SOFT
            } else {
                ACCENT_NEBULA_DEEP
            },
            0.60,
            master,
        );
        self.draw_text(
            self.key_badge(HotkeyAction::AlwaysListen, &snap.hotkeys.always_listen).as_ref(),
            &self.fmt_mono_sm,
            key,
            if key_ok { TEXT_PRIMARY } else { ACCENT_DANGER },
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // Mouse guard ASCII section header + 3-segment bracket selector
        let guard_hdr = label!(format!("// {}", lang::tr("Mouse guard", &[])));
        self.section(
            RectF {
                x: cc.x + 12.0,
                y: cap.y + layout.guard_segs[0].1.y - 24.0,
                w: cc.w - 24.0,
                h: 21.0,
            },
            guard_hdr,
            master,
        );
        let g_bg = RectF {
            x: cap.x + layout.guard_segs[0].1.x,
            y: cap.y + layout.guard_segs[0].1.y,
            w: layout.guard_segs[0].1.w * 3.0,
            h: layout.guard_segs[0].1.h,
        };
        self.paint_ascii_chip(
            g_bg,
            12.0,
            BG_OBSIDIAN,
            0.90,
            ACCENT_NEBULA_DEEP,
            0.45,
            master,
        );
        for (mode, r_local) in layout.guard_segs {
            let r = RectF {
                x: cap.x + r_local.x + 2.0,
                y: cap.y + r_local.y + 2.0,
                w: r_local.w - 4.0,
                h: r_local.h - 4.0,
            };
            let selected = snap.mouse_guard == mode;
            let hovered = ctx.hovered == UpgradedHit::Hub(HubHit::MouseGuard(mode));
            if selected {
                self.paint_ascii_chip(
                    r,
                    10.0,
                    ACCENT_SHIMMER,
                    CARD_SELECTED_ALPHA,
                    ACCENT_SHIMMER,
                    0.45,
                    master,
                );
            } else if hovered {
                self.fill_rr(r, 10.0, ACCENT_NEBULA, CARD_HOVER_ALPHA * master);
            }
            let mut cache = self.hub_text.guards[mode as usize].borrow_mut();
            let lbl = cache.get("", selected as usize, || {
                let raw_lbl = match mode {
                MouseGuard::Relaxed => lang::tr("Relaxed", &[]),
                MouseGuard::ClickOnly => lang::tr("Click only", &[]),
                MouseGuard::Strict => lang::tr("Strict", &[]),
            };
                segment_label(&raw_lbl, selected)
            });
            self.draw_text(
                &lbl,
                if selected {
                    &self.fmt_small_bold
                } else {
                    &self.fmt_small
                },
                r,
                if selected {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
                0.98 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let hint = layout.guard_hint;
        self.draw_text(
            self.hub_text.hint.borrow_mut().get("", snap.mouse_guard as usize, || guard_description(snap.mouse_guard)),
            &self.fmt_small,
            RectF {
                x: cap.x + hint.x,
                y: cap.y + hint.y,
                ..hint
            },
            TEXT_SECONDARY,
            0.90 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Global hotkeys 2x2 grid (click to record)
        self.draw_text(
            label!(format!(":: {}", talk_hint())),
            &self.fmt_tiny,
            RectF {
                x: cap.x + layout.hotkey_hint.x,
                y: cap.y + layout.hotkey_hint.y,
                ..layout.hotkey_hint
            },
            TEXT_SECONDARY,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        for (act, r_local) in layout.hotkey_rows {
            let r = RectF {
                x: cap.x + r_local.x,
                y: cap.y + r_local.y,
                w: r_local.w,
                h: r_local.h,
            };
            let hovered = ctx.hovered == UpgradedHit::Hub(HubHit::Hotkey(act));
            let ok = snap.available[act as usize];
            self.paint_ascii_chip(
                r,
                12.0,
                if hovered {
                    BG_OBSIDIAN_RAISED
                } else {
                    BG_OBSIDIAN
                },
                0.92,
                if !ok {
                    ACCENT_DANGER
                } else if hovered {
                    ACCENT_NEBULA_SOFT
                } else {
                    ACCENT_NEBULA_DEEP
                },
                if hovered || !ok { 0.65 } else { 0.42 },
                master,
            );
            static NAMES: std::sync::OnceLock<[String; 5]> = std::sync::OnceLock::new();
            let name = &NAMES.get_or_init(|| HotkeyAction::ALL.map(hotkey_label))[act as usize];
            self.draw_text(
                &name,
                &self.fmt_small,
                RectF {
                    x: r.x + 8.0,
                    y: r.y,
                    w: 60.0,
                    h: r.h,
                },
                TEXT_SECONDARY,
                0.95 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                &self.key_badge(act, snap.hotkeys.get(act)),
                &self.fmt_mono_sm,
                RectF {
                    x: r.x + 63.0,
                    y: r.y,
                    w: (r.w - 67.0).max(20.0),
                    h: r.h,
                },
                if ok { TEXT_PRIMARY } else { ACCENT_DANGER },
                0.98 * master,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            );
        }

        // --- Footer Quick Actions ---
        // Quick text input (`>_ 快捷输入`)
        let qr = RectF {
            x: cap.x + layout.quick_btn.x,
            y: cap.y + layout.quick_btn.y,
            w: layout.quick_btn.w,
            h: layout.quick_btn.h,
        };
        let qr_hover = ctx.hovered == UpgradedHit::Hub(HubHit::QuickInput);
        self.paint_ascii_chip(
            qr,
            12.0,
            ACCENT_NEBULA,
            if qr_hover { 0.28 } else { 0.18 },
            ACCENT_NEBULA_SOFT,
            if qr_hover { 0.78 } else { 0.52 },
            master,
        );
        self.draw_text(
            ">_",
            &self.fmt_mono_bold,
            RectF {
                x: qr.x + 8.0,
                y: qr.y,
                w: 20.0,
                h: qr.h,
            },
            ACCENT_NEBULA_SOFT,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.draw_text(
            label!(lang::tr("Quick text input", &[])),
            &self.fmt_small_bold,
            RectF {
                x: qr.x + 30.0,
                y: qr.y,
                w: (qr.w - 36.0).max(20.0),
                h: qr.h,
            },
            TEXT_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Toggle history panel (`:: 对话记录`)
        let pr = RectF {
            x: cap.x + layout.panel_btn.x,
            y: cap.y + layout.panel_btn.y,
            w: layout.panel_btn.w,
            h: layout.panel_btn.h,
        };
        let pr_hover = ctx.hovered == UpgradedHit::Hub(HubHit::TogglePanel);
        self.paint_ascii_chip(
            pr,
            12.0,
            if pr_hover {
                BG_OBSIDIAN_RAISED
            } else {
                BG_OBSIDIAN_CARD
            },
            0.92,
            if pr_hover {
                ACCENT_NEBULA_SOFT
            } else {
                ACCENT_NEBULA_DEEP
            },
            0.55,
            master,
        );
        self.draw_text(
            "::",
            &self.fmt_mono_bold,
            RectF {
                x: pr.x + 8.0,
                y: pr.y,
                w: 18.0,
                h: pr.h,
            },
            TEXT_SECONDARY,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.draw_text(
            &if snap.panel_shown {
                label!(lang::tr("Hide the conversation", &[]))
            } else {
                label!(lang::tr("Show the conversation", &[]))
            },
            &self.fmt_small,
            RectF {
                x: pr.x + 28.0,
                y: pr.y,
                w: (pr.w - 34.0).max(20.0),
                h: pr.h,
            },
            TEXT_PRIMARY,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Quit button (`[× 退出]`)
        let qtr = RectF {
            x: cap.x + layout.quit_btn.x,
            y: cap.y + layout.quit_btn.y,
            w: layout.quit_btn.w,
            h: layout.quit_btn.h,
        };
        let qtr_hover = ctx.hovered == UpgradedHit::Hub(HubHit::Quit);
        self.paint_ascii_chip(
            qtr,
            12.0,
            ACCENT_DANGER,
            if qtr_hover { 0.28 } else { 0.16 },
            ACCENT_DANGER,
            if qtr_hover { 0.80 } else { 0.50 },
            master,
        );
        self.draw_text(
            label!(format!("× {}", lang::tr("Quit", &[]))),
            &self.fmt_small_bold,
            qtr,
            if qtr_hover {
                TEXT_PRIMARY
            } else {
                ACCENT_DANGER
            },
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }
}

impl D2dSurface {
    fn key_badge(&self, action: HotkeyAction, text: &str) -> Ref<'_, str> {
        let slot = &self.hub_text.keys[action as usize];
        slot.borrow_mut().get(text, 0, || hotkey_badge(text));
        Ref::map(slot.borrow(), |c| c.output.as_str())
    }

    fn draw(&mut self, dib: &Dib, ctx: &RenderContext<'_>) -> windows::core::Result<()> {
        let sub = ctx.dirty.unwrap_or(RECT {
            left: 0,
            top: 0,
            right: dib.w,
            bottom: dib.h,
        });
        self.scale = ctx.scale;
        let dpi = (96.0 * ctx.scale) as f32;
        let online = match ctx.mode {
            IslandMode::Idle { connected }
            | IslandMode::AlwaysListening { connected }
            | IslandMode::Dormant { connected, .. }
            | IslandMode::Listening { connected, .. } => *connected,
            _ => true,
        };
        let cap = ctx.stage.capsule_local;
        let palette = palette_for_mode(ctx.mode);

        unsafe {
            self.rt.BindDC(dib.dc, &sub)?;
            self.rt.SetDpi(dpi, dpi);
        }
        // Build or reuse cached static particle shell bitmap BEFORE BeginDraw.
        self.ensure_shell_cache(cap, ctx.scale, online, palette);

        unsafe {
            self.rt.BeginDraw();
            self.rt.SetTransform(&Matrix3x2::translation(
                -(sub.left as f64 / ctx.scale) as f32,
                -(sub.top as f64 / ctx.scale) as f32,
            ));
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            self.paint_shell(
                cap,
                ctx.scale,
                online,
                palette,
                ctx.master_alpha,
                ctx.phase,
                ctx.reduced_motion,
            );
            self.rt.PushAxisAlignedClip(
                &rect_f(cap.x, cap.y, cap.w, cap.h),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
            self.paint_mode(cap, ctx);
            self.rt.PopAxisAlignedClip();
            self.rt.EndDraw(None, None)?;
        }
        Ok(())
    }
}

impl IslandSurface for D2dSurface {
    fn paint(&mut self, dib: &Dib, ctx: &RenderContext<'_>) -> Result<(), String> {
        match self.draw(dib, ctx) {
            Err(e) if e.code() == windows::Win32::Foundation::D2DERR_RECREATE_TARGET => {
                self.recreate_target()?;
                self.draw(dib, ctx).map_err(|e| e.to_string())
            }
            result => result.map_err(|e| e.to_string()),
        }
    }
}
