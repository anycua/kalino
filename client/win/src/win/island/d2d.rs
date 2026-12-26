//! Direct2D (`ID2D1DCRenderTarget`) + DirectWrite renderer for the Dynamic Island.
//! Uses grayscale text anti-aliasing (`D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE`) to eliminate
//! ClearType color fringes on premultiplied transparent layered windows, with 7-layer soft
//! shadows, obsidian glass `#0E0F12`, subtle top glow, and bottom darkening gradient.

use super::surface::{IslandSurface, RenderContext};
use crate::canvas::Rgb;
use crate::hotkey::HotkeyAction;
use crate::island::hub::{guard_description, hotkey_label, talk_hint, HubHit, HubLayout, HubPage, ReasoningLevel, SettingsLayout};
use crate::island::tokens::{
    capsule_radius, RgbaF, ACCENT_APPROVE, ACCENT_DANGER, ACCENT_LISTEN, ACCENT_SHIMMER,
    ACCENT_THINK, BG_ALPHA_OFFLINE, BG_ALPHA_ONLINE, BG_OBSIDIAN, BLACK, BOTTOM_SHADE_ALPHA,
    CARD_BG_ALPHA, CARD_HOVER_ALPHA, CARD_SELECTED_ALPHA, DOT_OFFLINE, FONT_ICONS,
    FONT_ICONS_FALLBACK, FONT_LATIN, HAIRLINE_ALPHA, SHADOW_LAYERS, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, TOP_GLOW_ALPHA, WHITE,
};
use crate::island::{
    button_rects, pulse, stop_button_rects, text_right_edge, truncate_head, truncate_tail,
    ApprovalLayout, IslandMode, RectF, ReplyLayout, UpgradedHit, HEADER_HEIGHT,
};
use crate::lang;
use crate::motion::MouseGuard;
use crate::win::screen::Dib;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1LinearGradientBrush,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_CAP_STYLE_ROUND,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

const ICON_MIC: &str = "\u{E720}";
const ICON_MORE: &str = "\u{E712}";
const ICON_CLOSE: &str = "\u{E711}";
const ICON_COPY: &str = "\u{E8C8}";
const ICON_CHECK: &str = "\u{E73E}";
const ICON_KEYBOARD: &str = "\u{E765}";
const ICON_CHAT: &str = "\u{E8BD}";

pub struct D2dSurface {
    factory: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    shell_grad: ID2D1LinearGradientBrush,
    shimmer_grad: ID2D1LinearGradientBrush,
    round_stroke: ID2D1StrokeStyle,
    fmt_body: IDWriteTextFormat,
    fmt_body_bold: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_bold: IDWriteTextFormat,
    fmt_tiny: IDWriteTextFormat,
    fmt_title: IDWriteTextFormat,
    fmt_icon: IDWriteTextFormat,
    fmt_icon_sm: IDWriteTextFormat,
    fmt_wrap: IDWriteTextFormat,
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
    let r = (rad as f32).min((w as f32) * 0.5).min((h as f32) * 0.5).max(0.0);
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
        // Critical for layered windows: grayscale AA avoids ClearType RGB color fringes.
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = rt
            .CreateSolidColorBrush(&color(WHITE, 1.0), None)
            .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;

        let shell_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: color(WHITE, TOP_GLOW_ALPHA),
            },
            D2D1_GRADIENT_STOP {
                position: 0.24,
                color: color(WHITE, 0.0),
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
                color: color(ACCENT_SHIMMER, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 0.30,
                color: color(ACCENT_SHIMMER, 0.48),
            },
            D2D1_GRADIENT_STOP {
                position: 0.50,
                color: color(ACCENT_SHIMMER, 1.0),
            },
            D2D1_GRADIENT_STOP {
                position: 0.72,
                color: color(ACCENT_THINK, 0.48),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: color(ACCENT_THINK, 0.0),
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

impl D2dSurface {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
            let (rt, brush, shell_grad, shimmer_grad) = create_rt(&factory)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                ..Default::default()
            };
            let round_stroke = factory
                .CreateStrokeStyle(&stroke_props, None)
                .map_err(|e| format!("CreateStrokeStyle failed: {e}"))?;

            let text_family = if has_font_family(&dwrite, FONT_LATIN) {
                FONT_LATIN
            } else {
                "Microsoft YaHei UI"
            };
            let icon_family = if has_font_family(&dwrite, FONT_ICONS) {
                FONT_ICONS
            } else {
                FONT_ICONS_FALLBACK
            };

            let fmt_body = make_format(&dwrite, text_family, 13.0, DWRITE_FONT_WEIGHT_REGULAR, false)?;
            let fmt_body_bold =
                make_format(&dwrite, text_family, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
            let fmt_small = make_format(&dwrite, text_family, 11.5, DWRITE_FONT_WEIGHT_REGULAR, false)?;
            let fmt_small_bold =
                make_format(&dwrite, text_family, 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
            let fmt_tiny = make_format(&dwrite, text_family, 10.5, DWRITE_FONT_WEIGHT_MEDIUM, false)?;
            let fmt_title = make_format(&dwrite, text_family, 14.0, DWRITE_FONT_WEIGHT_BOLD, false)?;
            let fmt_icon = make_format(&dwrite, icon_family, 13.0, DWRITE_FONT_WEIGHT_REGULAR, false)?;
            let fmt_icon_sm =
                make_format(&dwrite, icon_family, 11.0, DWRITE_FONT_WEIGHT_REGULAR, false)?;
            let fmt_wrap = make_format(&dwrite, text_family, 13.0, DWRITE_FONT_WEIGHT_REGULAR, true)?;

            Ok(Self {
                factory,
                rt,
                brush,
                shell_grad,
                shimmer_grad,
                round_stroke,
                fmt_body,
                fmt_body_bold,
                fmt_small,
                fmt_small_bold,
                fmt_tiny,
                fmt_title,
                fmt_icon,
                fmt_icon_sm,
                fmt_wrap,
            })
        }
    }

    fn recreate_target(&mut self) -> Result<(), String> {
        let (rt, brush, shell_grad, shimmer_grad) = create_rt(&self.factory)?;
        self.rt = rt;
        self.brush = brush;
        self.shell_grad = shell_grad;
        self.shimmer_grad = shimmer_grad;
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

    fn fill_circle(&self, cx: f64, cy: f64, rad: f64, rgb: Rgb, alpha: f64) {
        if alpha <= 0.002 || rad <= 0.0 {
            return;
        }
        self.set_color(rgb, alpha);
        let el = D2D1_ELLIPSE {
            point: Vector2::new(cx as f32, cy as f32),
            radiusX: rad as f32,
            radiusY: rad as f32,
        };
        unsafe {
            self.rt.FillEllipse(&el, &self.brush);
        }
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
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = fmt.SetTextAlignment(align);
            self.rt.DrawText(
                &wide,
                fmt,
                &rect_f(r.x, r.y, r.w, r.h),
                &self.brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn draw_icon(&self, glyph: &str, small: bool, r: RectF, rgb: Rgb, alpha: f64) {
        let fmt = if small { &self.fmt_icon_sm } else { &self.fmt_icon };
        self.draw_text(glyph, fmt, r, rgb, alpha, DWRITE_TEXT_ALIGNMENT_CENTER);
    }

    /// Draws the 7-layer soft ambient shadow, obsidian glass body `#0E0F12`, bottom darkening gradient,
    /// and subtle top specular glow (no colored outer stroke).
    fn paint_shell(&self, cap: RectF, online: bool, master: f64) {
        let rad = capsule_radius(cap.h);

        // 1. 7-layer soft ambient shadow
        for (dy, spread, a) in SHADOW_LAYERS {
            let sr = RectF {
                x: cap.x - spread,
                y: cap.y + dy - spread * 0.35,
                w: cap.w + spread * 2.0,
                h: cap.h + spread * 1.4,
            };
            self.fill_rr(sr, rad + spread * 0.65, BLACK, a * master);
        }

        // 2. Obsidian glass body (#0E0F12 at 94% online / 88% offline)
        let base_a = if online { BG_ALPHA_ONLINE } else { BG_ALPHA_OFFLINE } * master;
        self.fill_rr(cap, rad, BG_OBSIDIAN, base_a);

        // 3. Subtle bottom darkening gradient + top ambient glow inside the capsule (cached brush)
        unsafe {
            self.shell_grad.SetStartPoint(Vector2::new(cap.x as f32, cap.y as f32));
            self.shell_grad.SetEndPoint(Vector2::new(cap.x as f32, (cap.y + cap.h) as f32));
            self.shell_grad.SetOpacity(master.clamp(0.0, 1.0) as f32);
            self.rt
                .FillRoundedRectangle(&rrect(cap.x, cap.y, cap.w, cap.h, rad), &self.shell_grad);

            // Ultra-subtle neutral rim highlight (pure white 7% — never a colored outline)
            self.set_color(WHITE, HAIRLINE_ALPHA * master);
            self.rt.DrawRoundedRectangle(
                &rrect(cap.x + 0.5, cap.y + 0.5, cap.w - 1.0, cap.h - 1.0, (rad - 0.5).max(1.0)),
                &self.brush,
                0.85,
                None,
            );
        }
    }

    /// Draws a restrained indigo-violet liquid shimmer band sweeping gently inside the obsidian
    /// capsule during `Thinking` mode (low peak opacity 0.090, calm ~3.8s cadence, cached brush).
    fn paint_thinking_shimmer(&self, cap: RectF, phase: f64, master: f64) {
        const CYCLE_SECS: f64 = 3.8;
        const SWEEP_SECS: f64 = 2.4;
        let t = phase.rem_euclid(CYCLE_SECS);
        if t > SWEEP_SECS || cap.w <= 8.0 || cap.h <= 4.0 {
            return;
        }
        let u = (t / SWEEP_SECS).clamp(0.0, 1.0);
        // Smoothstep ease-in-out for a calm, organic sweep without harsh edges.
        let eased = u * u * (3.0 - 2.0 * u);
        // Gentle fade at the very start/end of the sweep.
        let env = (u * std::f64::consts::PI).sin().powf(0.45);
        let peak = 0.090 * env * master;
        if peak <= 0.002 {
            return;
        }

        let band_w = (cap.w * 0.44).clamp(110.0, 190.0);
        let cx = (cap.x - band_w * 0.55) + eased * (cap.w + band_w * 1.10);
        let rad = capsule_radius(cap.h);

        unsafe {
            self.shimmer_grad
                .SetStartPoint(Vector2::new((cx - band_w * 0.5) as f32, cap.y as f32));
            self.shimmer_grad
                .SetEndPoint(Vector2::new((cx + band_w * 0.5) as f32, (cap.y + cap.h * 0.42) as f32));
            self.shimmer_grad.SetOpacity(peak.clamp(0.0, 1.0) as f32);
            self.rt
                .FillRoundedRectangle(&rrect(cap.x, cap.y, cap.w, cap.h, rad), &self.shimmer_grad);
        }
    }

    /// Draws the smooth rotating thinking arc (`#5AA2FF`) using a Direct2D PathGeometry arc.
    fn paint_spinner_arc(&self, cx: f64, cy: f64, radius: f64, phase: f64, master: f64) {
        // Subtle full track ring
        self.set_color(ACCENT_THINK, 0.20 * master);
        let el = D2D1_ELLIPSE {
            point: Vector2::new(cx as f32, cy as f32),
            radiusX: radius as f32,
            radiusY: radius as f32,
        };
        unsafe {
            self.rt.DrawEllipse(&el, &self.brush, 2.0, None);
            let Ok(geo) = self.factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geo.Open() else { return };
            let start_ang = phase * 3.8;
            let sweep_ang = std::f64::consts::PI * 1.15;
            let sx = cx + radius * start_ang.cos();
            let sy = cy + radius * start_ang.sin();
            let ex = cx + radius * (start_ang + sweep_ang).cos();
            let ey = cy + radius * (start_ang + sweep_ang).sin();
            sink.BeginFigure(Vector2::new(sx as f32, sy as f32), D2D1_FIGURE_BEGIN_HOLLOW);
            let arc = D2D1_ARC_SEGMENT {
                point: Vector2::new(ex as f32, ey as f32),
                size: D2D_SIZE_F {
                    width: radius as f32,
                    height: radius as f32,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if sweep_ang > std::f64::consts::PI {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            };
            sink.AddArc(&arc);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                self.set_color(ACCENT_THINK, 0.96 * master);
                self.rt
                    .DrawGeometry(&geo, &self.brush, 2.2, &self.round_stroke);
            }
        }
    }

    fn paint_stop_button(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let (vis, _) = stop_button_rects(cap.w, cap.h);
        let bx = cap.x + vis.x;
        let by = cap.y + vis.y;
        let cx = bx + vis.w * 0.5;
        let cy = by + vis.h * 0.5;
        let is_hover = ctx.hovered == UpgradedHit::Stop;
        let is_press = ctx.pressed == UpgradedHit::Stop;
        let a = if is_press {
            0.98
        } else if is_hover {
            0.95
        } else {
            0.86
        } * ctx.master_alpha;
        self.fill_circle(cx, cy, vis.w * 0.5, ACCENT_DANGER, a);
        let sq = 8.5;
        self.fill_rr(
            RectF {
                x: cx - sq * 0.5,
                y: cy - sq * 0.5,
                w: sq,
                h: sq,
            },
            2.2,
            WHITE,
            0.96 * ctx.master_alpha,
        );
    }

    fn paint_compact_buttons(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let rects = button_rects(cap.w, cap.h, false);
        let master = ctx.master_alpha;
        // Mic button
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
            let (bg, fg) = if listening {
                (
                    Some((ACCENT_LISTEN, if is_press { 0.42 } else if is_hover { 0.32 } else { 0.22 })),
                    ACCENT_LISTEN,
                )
            } else if always {
                (
                    Some((ACCENT_LISTEN, if is_press { 0.28 } else if is_hover { 0.20 } else { 0.12 })),
                    ACCENT_LISTEN,
                )
            } else if is_press {
                (Some((WHITE, 0.20)), WHITE)
            } else if is_hover {
                (Some((WHITE, 0.12)), WHITE)
            } else {
                (None, TEXT_SECONDARY)
            };
            if let Some((col, a)) = bg {
                self.fill_circle(r.x + r.w * 0.5, r.y + r.h * 0.5, r.w * 0.5, col, a * master);
            }
            self.draw_icon(ICON_MIC, false, r, fg, 0.95 * master);
        }
        // Menu / Hub button
        {
            let r = RectF {
                x: cap.x + rects.menu.x,
                y: cap.y + rects.menu.y,
                w: rects.menu.w,
                h: rects.menu.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::Menu;
            let is_press = ctx.pressed == UpgradedHit::Menu;
            if is_press {
                self.fill_circle(r.x + r.w * 0.5, r.y + r.h * 0.5, r.w * 0.5, WHITE, 0.20 * master);
            } else if is_hover {
                self.fill_circle(r.x + r.w * 0.5, r.y + r.h * 0.5, r.w * 0.5, WHITE, 0.12 * master);
            }
            self.draw_icon(
                ICON_MORE,
                false,
                r,
                if is_hover || is_press { WHITE } else { TEXT_SECONDARY },
                0.92 * master,
            );
        }
    }

    fn paint_pill_badge(&self, x: f64, y: f64, w: f64, h: f64, text: &str, tint_rgb: Rgb, bg_alpha: f64, master: f64) {
        let r = RectF { x, y, w, h };
        self.fill_rr(r, h * 0.5, tint_rgb, bg_alpha * master);
        self.draw_text(
            text,
            &self.fmt_tiny,
            r,
            tint_rgb,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    fn paint_mode(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let master = ctx.master_alpha;
        let p = if ctx.reduced_motion { 0.5 } else { pulse(ctx.phase) };
        let text_a = master * ctx.text_fade_in.clamp(0.15, 1.0);
        // Anchor compact-bar icons & text to HEADER_HEIGHT while shrinking down from a tall card
        // so the header row stays aligned with the top-right buttons instead of splitting vertically.
        let bar_h = if cap.h > 48.0 { HEADER_HEIGHT } else { cap.h };
        let bar_cy = cap.y + bar_h * 0.5;

        match ctx.mode {
            IslandMode::Dormant { connected, always } => {
                let cx = cap.x + cap.w * 0.5;
                let cy = cap.y + cap.h * 0.5;
                // Keep halo radius <= 3.3dp so it never clips flat against the 8dp dormant bar height,
                // and use calm steady luminance (no frozen-phase flicker when idle).
                if *connected && *always {
                    self.fill_circle(cx, cy, 3.3, ACCENT_LISTEN, 0.22 * master);
                    self.fill_circle(cx, cy, 2.2, ACCENT_LISTEN, 0.94 * master);
                } else if *connected {
                    self.fill_circle(cx, cy, 2.3, TEXT_SECONDARY, 0.86 * master);
                } else {
                    self.fill_circle(cx, cy, 2.2, DOT_OFFLINE, 0.85 * master);
                }
            }
            IslandMode::Idle { connected } => {
                if *connected {
                    self.fill_circle(cap.x + 15.0, bar_cy, 5.8, TEXT_SECONDARY, 0.12 * master);
                    self.fill_circle(cap.x + 15.0, bar_cy, 3.5, TEXT_SECONDARY, 0.90 * master);
                } else {
                    self.fill_circle(cap.x + 15.0, bar_cy, 3.5, DOT_OFFLINE, 0.90 * master);
                }
                self.paint_compact_buttons(cap, ctx);
                let avail = (text_right_edge(cap.w, cap.h, false) - 26.0).max(20.0);
                let label = if ctx.hover_hint {
                    lang::tr("Click for hub", &[])
                } else if *connected {
                    format!("Kalino · {}", lang::tr("Ready", &[]))
                } else {
                    format!("Kalino · {}", lang::tr("Offline", &[]))
                };
                self.draw_text(
                    &label,
                    &self.fmt_body,
                    RectF {
                        x: cap.x + 26.0,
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
                    self.fill_circle(cap.x + 15.0, bar_cy, 6.6, ACCENT_LISTEN, 0.18 * master);
                    self.fill_circle(cap.x + 15.0, bar_cy, 3.6, ACCENT_LISTEN, 0.96 * master);
                } else {
                    self.fill_circle(cap.x + 15.0, bar_cy, 3.5, DOT_OFFLINE, 0.90 * master);
                }
                self.paint_compact_buttons(cap, ctx);
                let avail = (text_right_edge(cap.w, cap.h, false) - 27.0).max(20.0);
                let label = if ctx.hover_hint {
                    lang::tr("Click for hub", &[])
                } else if *connected {
                    lang::tr("Always listening", &[])
                } else {
                    format!("Kalino · {}", lang::tr("Offline", &[]))
                };
                self.draw_text(
                    &label,
                    &self.fmt_body,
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
                let bar_col = if *connected { ACCENT_THINK } else { ACCENT_APPROVE };
                // Rolling 9-bar real loudness waveform
                let bar_w = 2.6;
                let bar_gap = 2.4;
                let start_x = cap.x + 14.0;
                for (i, lvl) in ctx.wave_bars.iter().enumerate() {
                    let bh = (lvl * 20.0).max(3.5);
                    let bx = start_x + i as f64 * (bar_w + bar_gap);
                    self.fill_rr(
                        RectF {
                            x: bx,
                            y: bar_cy - bh * 0.5,
                            w: bar_w,
                            h: bh,
                        },
                        bar_w * 0.5,
                        bar_col,
                        0.94 * master,
                    );
                }
                self.paint_compact_buttons(cap, ctx);
                let text_x = cap.x + 64.0;
                let right_edge = cap.x + text_right_edge(cap.w, cap.h, false);
                let avail = (right_edge - text_x).max(24.0);

                if text.is_empty() {
                    let secs = *elapsed_secs as u64;
                    let timer_str = format!("{}:{:02}", secs / 60, secs % 60);
                    let listening_str = lang::tr("Listening…", &[]);
                    self.draw_text(
                        &listening_str,
                        &self.fmt_body,
                        RectF {
                            x: text_x,
                            y: cap.y,
                            w: (avail - 42.0).max(20.0),
                            h: bar_h,
                        },
                        TEXT_PRIMARY,
                        text_a,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                    self.draw_text(
                        &timer_str,
                        &self.fmt_small,
                        RectF {
                            x: right_edge - 40.0,
                            y: cap.y,
                            w: 40.0,
                            h: bar_h,
                        },
                        TEXT_SECONDARY,
                        0.85 * master,
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                    );
                } else {
                    // Layered caption: stable confirmed prefix (primary ink) + live changing tail (secondary ink)
                    let max_units = (avail / 6.8).floor().max(6.0) as usize;
                    let total_units = crate::bubble::text_units(text);
                    if total_units <= max_units && !ctx.caption_stable.is_empty() && !ctx.caption_live.is_empty() {
                        let stable_ratio = (crate::bubble::text_units(ctx.caption_stable) as f64
                            / total_units.max(1) as f64)
                            .clamp(0.15, 0.85);
                        let stable_w = (avail * stable_ratio).min(crate::bubble::text_units(ctx.caption_stable) as f64 * 7.2 + 4.0);
                        self.draw_text(
                            ctx.caption_stable,
                            &self.fmt_body,
                            RectF {
                                x: text_x,
                                y: cap.y,
                                w: stable_w,
                                h: bar_h,
                            },
                            TEXT_PRIMARY,
                            master,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                        self.draw_text(
                            ctx.caption_live,
                            &self.fmt_body,
                            RectF {
                                x: text_x + stable_w,
                                y: cap.y,
                                w: (avail - stable_w).max(12.0),
                                h: bar_h,
                            },
                            TEXT_SECONDARY,
                            0.88 * master,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                    } else {
                        let shown = truncate_head(text, max_units);
                        self.draw_text(
                            &shown,
                            &self.fmt_body,
                            RectF {
                                x: text_x,
                                y: cap.y,
                                w: avail,
                                h: bar_h,
                            },
                            TEXT_PRIMARY,
                            master,
                            DWRITE_TEXT_ALIGNMENT_LEADING,
                        );
                    }
                }
            }
            IslandMode::Thinking { text, meta } => {
                if !ctx.reduced_motion {
                    self.paint_thinking_shimmer(cap, ctx.phase, master);
                }
                self.paint_spinner_arc(cap.x + 20.0, bar_cy, 8.0, if ctx.reduced_motion { 0.4 } else { ctx.phase }, master);
                self.paint_stop_button(cap, ctx);

                let (stop_vis, _) = stop_button_rects(cap.w, cap.h);
                let mut right_cursor = cap.x + stop_vis.x - 8.0;

                // Right-side badges: step + ⚡ Fast + effort level
                if meta.step > 0 {
                    let step_label = lang::tr("Step {n}", &[("n", &meta.step.to_string())]);
                    let bw = 48.0;
                    right_cursor -= bw;
                    self.paint_pill_badge(right_cursor, bar_cy - 10.0, bw, 20.0, &step_label, TEXT_SECONDARY, 0.11, master);
                    right_cursor -= 5.0;
                }
                if meta.fast {
                    let bw = 58.0;
                    right_cursor -= bw;
                    self.paint_pill_badge(right_cursor, bar_cy - 10.0, bw, 20.0, "⚡ Fast", ACCENT_APPROVE, 0.16, master);
                    right_cursor -= 5.0;
                }
                if !meta.effort.is_empty() {
                    let lvl = ReasoningLevel::parse(&meta.effort).short_label();
                    let bw = 46.0;
                    right_cursor -= bw;
                    self.paint_pill_badge(right_cursor, bar_cy - 10.0, bw, 20.0, &lvl, ACCENT_THINK, 0.16, master);
                    right_cursor -= 6.0;
                }

                let text_x = cap.x + 36.0;
                let avail = (right_cursor - text_x).max(24.0);
                let label = if text.is_empty() {
                    lang::tr("Thinking", &[])
                } else {
                    text.clone()
                };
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
                let col = if *acting { ACCENT_THINK } else { ACCENT_APPROVE };
                self.fill_circle(cap.x + 18.0, bar_cy, 7.0 + 2.0 * p, col, (0.16 + 0.14 * p) * master);
                self.fill_circle(cap.x + 18.0, bar_cy, 4.0, col, 0.96 * master);

                let mut right_cursor = if *acting {
                    self.paint_stop_button(cap, ctx);
                    let (stop_vis, _) = stop_button_rects(cap.w, cap.h);
                    cap.x + stop_vis.x - 8.0
                } else {
                    self.paint_compact_buttons(cap, ctx);
                    cap.x + text_right_edge(cap.w, cap.h, false)
                };

                if *acting && *step > 0 {
                    let step_label = lang::tr("Step {n}", &[("n", &step.to_string())]);
                    let bw = 48.0;
                    right_cursor -= bw;
                    self.paint_pill_badge(right_cursor, bar_cy - 10.0, bw, 20.0, &step_label, TEXT_SECONDARY, 0.11, master);
                    right_cursor -= 6.0;
                }

                let text_x = cap.x + 33.0;
                let avail = (right_cursor - text_x).max(24.0);
                let label = if text.is_empty() {
                    lang::tr("Working…", &[])
                } else {
                    text.clone()
                };
                let max_u = (avail / 6.8).floor().max(4.0) as usize;
                self.draw_text(
                    &truncate_tail(&label, max_u),
                    &self.fmt_body,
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

        // Top amber badge + kind label
        self.fill_circle(cap.x + pad + 5.0, cap.y + 22.0, 4.5, ACCENT_APPROVE, 0.96 * master);
        self.draw_text(
            &card.kind.badge_label(),
            &self.fmt_small_bold,
            RectF {
                x: cap.x + pad + 16.0,
                y: cap.y + 12.0,
                w: inner_w - 16.0,
                h: 20.0,
            },
            ACCENT_APPROVE,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Why (main explanation)
        let detail = card.detail_line();
        let why_text = if card.why.is_empty() {
            lang::tr("Confirm this action before continuing", &[])
        } else {
            card.why.clone()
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
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Optional target + preview inset chip
        if !detail.is_empty() {
            let chip = RectF {
                x: cap.x + pad,
                y: cap.y + cap.h - 82.0,
                w: inner_w,
                h: 24.0,
            };
            self.fill_rr(chip, 8.0, WHITE, CARD_BG_ALPHA * master);
            self.draw_text(
                &detail,
                &self.fmt_small,
                RectF {
                    x: chip.x + 8.0,
                    y: chip.y,
                    w: chip.w - 16.0,
                    h: chip.h,
                },
                TEXT_SECONDARY,
                0.90 * master,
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
            CARD_SELECTED_ALPHA
        } else if ctx.hovered == UpgradedHit::ApproveDeny {
            CARD_HOVER_ALPHA
        } else {
            CARD_BG_ALPHA
        };
        self.fill_rr(deny_r, 10.0, WHITE, deny_bg * master * arm_alpha);
        self.draw_text(
            &lang::tr("Deny", &[]),
            &self.fmt_body_bold,
            deny_r,
            TEXT_PRIMARY,
            0.90 * master * arm_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // Confirm button (single-click or 600ms hold-to-fill)
        let confirm_r = RectF {
            x: cap.x + layout.confirm.x,
            y: cap.y + layout.confirm.y,
            w: layout.confirm.w,
            h: layout.confirm.h,
        };
        let destructive = card.requires_hold();
        let accent = if destructive { ACCENT_DANGER } else { ACCENT_APPROVE };
        let base_a = if ctx.hovered == UpgradedHit::ApproveConfirm {
            if destructive { 0.24 } else { 0.92 }
        } else if destructive {
            0.18
        } else {
            0.84
        };
        self.fill_rr(confirm_r, 10.0, accent, base_a * master * arm_alpha);

        // 600ms hold progress bar fill inside destructive confirm button
        if destructive && hold_progress > 0.005 {
            let fill_w = (confirm_r.w * hold_progress.clamp(0.0, 1.0)).max(6.0);
            self.fill_rr(
                RectF {
                    x: confirm_r.x + 4.0,
                    y: confirm_r.y + confirm_r.h - 5.0,
                    w: (fill_w - 8.0).max(2.0),
                    h: 3.0,
                },
                10.0,
                accent,
                0.88 * master,
            );
        }

        let verb = card.kind.confirm_verb();
        let fg = if !destructive {
            BG_OBSIDIAN
        } else {
            TEXT_PRIMARY
        };
        self.draw_text(
            &verb,
            &self.fmt_body_bold,
            confirm_r,
            fg,
            0.96 * master * arm_alpha,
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

        // Status indicator + header title
        self.fill_circle(
            cap.x + pad + 4.0,
            header_cy,
            3.6,
            if show_stop { ACCENT_THINK } else { ACCENT_LISTEN },
            0.95 * master,
        );
        let title = if status.is_empty() { "Kalino" } else { status };
        self.draw_text(
            title,
            &self.fmt_small_bold,
            RectF {
                x: cap.x + pad + 14.0,
                y: cap.y,
                w: (cap.w - pad * 2.0 - if show_stop { 130.0 } else { 90.0 }).max(40.0),
                h: HEADER_HEIGHT,
            },
            TEXT_SECONDARY,
            0.92 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let layout = ReplyLayout::compute(cap.w, cap.h, preview_lines.len(), all_lines.len(), expanded);

        // One-click Copy full text button
        let copy_r = RectF {
            x: cap.x + layout.copy_rect(show_stop).x,
            y: cap.y + layout.copy.y,
            w: layout.copy.w,
            h: layout.copy.h,
        };
        let copy_hover = ctx.hovered == UpgradedHit::ReplyCopy;
        self.fill_rr(
            copy_r,
            7.0,
            if copied { ACCENT_LISTEN } else { WHITE },
            (if copied {
                0.20
            } else if copy_hover {
                CARD_HOVER_ALPHA
            } else {
                CARD_BG_ALPHA
            }) * master,
        );
        let copy_fg = if copied { ACCENT_LISTEN } else { TEXT_PRIMARY };
        self.draw_icon(
            if copied { ICON_CHECK } else { ICON_COPY },
            true,
            RectF {
                x: copy_r.x + 5.0,
                y: copy_r.y,
                w: 14.0,
                h: copy_r.h,
            },
            copy_fg,
            0.95 * master,
        );
        self.draw_text(
            &if copied {
                lang::tr("Copied", &[])
            } else {
                lang::tr("Copy", &[])
            },
            &self.fmt_tiny,
            RectF {
                x: copy_r.x + 19.0,
                y: copy_r.y,
                w: copy_r.w - 22.0,
                h: copy_r.h,
            },
            copy_fg,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        if show_stop {
            self.paint_stop_button(cap, ctx);
        }

        // Hairline divider
        self.fill_rr(
            RectF {
                x: cap.x + pad,
                y: cap.y + HEADER_HEIGHT,
                w: (cap.w - pad * 2.0).max(1.0),
                h: 1.0,
            },
            0.0,
            WHITE,
            HAIRLINE_ALPHA * master,
        );

        // Body lines (clipped viewport for smooth expanded scrolling)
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
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
        // Subtle scrollbar when expanded and scrollable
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
                WHITE,
                0.28 * master,
            );
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }

        // Expand / Collapse toggle button
        if let Some(exp) = layout.expand {
            let er = RectF {
                x: cap.x + exp.x,
                y: cap.y + exp.y,
                w: exp.w,
                h: exp.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::ReplyToggleExpand;
            self.fill_rr(
                er,
                7.0,
                WHITE,
                (if is_hover { CARD_HOVER_ALPHA } else { CARD_BG_ALPHA }) * master,
            );
            let txt = if expanded {
                lang::tr("Show less", &[])
            } else {
                lang::tr("Expand full", &[])
            };
            self.draw_text(
                &txt,
                &self.fmt_tiny,
                er,
                ACCENT_THINK,
                0.95 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // Final 1-second bottom hairline countdown progress bar
        if let Some(prog) = final_progress {
            let bar_w = ((cap.w - pad * 2.0) * prog.clamp(0.0, 1.0)).max(0.0);
            if bar_w > 1.0 {
                self.fill_rr(
                    RectF {
                        x: cap.x + pad,
                        y: cap.y + cap.h - 3.0,
                        w: bar_w,
                        h: 2.0,
                    },
                    1.0,
                    ACCENT_LISTEN,
                    0.75 * master,
                );
            }
        }
    }

    fn paint_settings(&self, cap: RectF, ctx: &RenderContext<'_>, a: f64) {
        let snap = ctx.hub_snap;
        let layout = SettingsLayout::compute(cap.w, cap.h, snap);
        let absolute = |r: RectF| RectF { x: cap.x + r.x, y: cap.y + r.y, ..r };
        let hovered = |hit| ctx.hovered == UpgradedHit::Hub(hit);
        let back = absolute(layout.back);
        let close = absolute(layout.close);
        for (hit, r) in [(HubHit::Back, back), (HubHit::Close, close)] {
            self.fill_rr(r, 12.0, WHITE, if hovered(hit) { 0.15*a } else { 0.065*a });
        }
        self.draw_text(&format!("←  {}", lang::tr("Back", &[])), &self.fmt_small_bold, back,
            TEXT_SECONDARY, a, DWRITE_TEXT_ALIGNMENT_CENTER);
        self.draw_icon(ICON_CLOSE, true, close, TEXT_PRIMARY, a);
        let heading = RectF { x: back.x + back.w + 12.0, w: (cap.w - 164.0).max(1.0), ..back };
        self.draw_text(&snap.title(), &self.fmt_title, heading, TEXT_PRIMARY, a, DWRITE_TEXT_ALIGNMENT_LEADING);
        let vp = absolute(layout.viewport);
        unsafe { self.rt.PushAxisAlignedClip(&rect_f(vp.x, vp.y, vp.w, vp.h), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE); }
        for row in &layout.rows {
            let r = absolute(row.rect);
            if r.y >= vp.y + vp.h || r.y + r.h <= vp.y { continue; }
            if row.title.is_empty() {
                self.fill_rr(RectF { y: r.y + 2.0, h: 1.0, ..r }, 0.5, WHITE, a*0.09);
                continue;
            }
            let active = row.hit.is_some();
            let hot = row.hit.is_some_and(hovered);
            let color = if row.warning { ACCENT_DANGER } else if row.checked { ACCENT_LISTEN } else { ACCENT_THINK };
            if active {
                let pressed = row.hit.is_some_and(|hit| ctx.pressed == UpgradedHit::Hub(hit));
                self.fill_rr(r, 9.0, if row.checked || pressed { color } else { WHITE },
                    a * if pressed { 0.23 } else if hot { 0.15 } else { 0.075 });
            }
            let toggle = matches!(row.hit, Some(HubHit::ToggleIsland | HubHit::TogglePanel));
            let space = if toggle { 52.0 } else if matches!(row.hit, Some(HubHit::Hotkey(_))) { r.w * 0.62 }
                else if row.hit == Some(HubHit::Models) { r.w * 0.49 }
                else if row.detail.is_empty() { 0.0 } else { 24.0 };
            let left = if row.checked && !toggle {
                self.draw_icon(ICON_CHECK, true, RectF { x: r.x + 8.0, w: 18.0, ..r }, ACCENT_LISTEN, a);
                31.0
            } else { 12.0 };
            let label = RectF { x: r.x + left, w: (r.w - left - space - 14.0).max(1.0), ..r };
            self.draw_text(&row.title, if active { &self.fmt_body } else { &self.fmt_small_bold },
                label, if active { TEXT_PRIMARY } else { TEXT_SECONDARY }, a, DWRITE_TEXT_ALIGNMENT_LEADING);
            if toggle {
                let track = RectF { x: r.x + r.w - 46.0, y: r.y + r.h*0.5 - 9.0, w: 34.0, h: 18.0 };
                self.fill_rr(track, 9.0, if row.checked { ACCENT_LISTEN } else { WHITE },
                    a * if row.checked { 0.85 } else { 0.2 });
                self.fill_circle(track.x + if row.checked { 25.0 } else { 9.0 }, track.y + 9.0, 6.5, WHITE, a);
            } else if !row.detail.is_empty() {
                let detail = RectF { x: r.x + r.w - space - 12.0, w: space, ..r };
                self.draw_text(&row.detail, &self.fmt_small_bold, detail,
                    if row.warning || hot { color } else { TEXT_SECONDARY }, a, DWRITE_TEXT_ALIGNMENT_TRAILING);
            }
        }
        unsafe { self.rt.PopAxisAlignedClip(); }
        if layout.max_scroll > 0.0 {
            let h = (vp.h * vp.h / (vp.h + layout.max_scroll)).max(18.0);
            let y = vp.y + (vp.h - h) * layout.offset / layout.max_scroll;
            self.fill_rr(RectF { x: vp.x + vp.w + 5.0, y, w: 3.0, h }, 1.5, WHITE, a * 0.35);
        }
    }

    fn paint_hub(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let master = ctx.master_alpha * (0.45 + 0.55 * ctx.text_fade_in);
        let snap = ctx.hub_snap;
        if snap.nav.page != HubPage::Main {
            self.paint_settings(cap, ctx, master);
            return;
        }
        let layout = HubLayout::compute(cap.w);
        let pad = 16.0;

        // Header
        self.fill_circle(
            cap.x + pad + 5.0,
            cap.y + 22.0,
            4.2,
            if snap.connected { ACCENT_LISTEN } else { DOT_OFFLINE },
            0.95 * master,
        );
        self.draw_text(
            &lang::tr("Kalino Control Center", &[]),
            &self.fmt_title,
            RectF {
                x: cap.x + pad + 16.0,
                y: cap.y + 8.0,
                w: 220.0,
                h: 28.0,
            },
            TEXT_PRIMARY,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // In-island settings
        let more_r = RectF {
            x: cap.x + layout.more_btn.x,
            y: cap.y + layout.more_btn.y,
            w: layout.more_btn.w,
            h: layout.more_btn.h,
        };
        self.fill_rr(
            more_r,
            8.0,
            WHITE,
            (if ctx.hovered == UpgradedHit::Hub(HubHit::MoreMenu) {
                CARD_HOVER_ALPHA
            } else {
                CARD_BG_ALPHA
            }) * master,
        );
        self.draw_text(
            &lang::tr("More…", &[]),
            &self.fmt_small,
            more_r,
            TEXT_SECONDARY,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // Close button
        let close_r = RectF {
            x: cap.x + layout.close_btn.x,
            y: cap.y + layout.close_btn.y,
            w: layout.close_btn.w,
            h: layout.close_btn.h,
        };
        if ctx.hovered == UpgradedHit::Hub(HubHit::Close) {
            self.fill_circle(
                close_r.x + close_r.w * 0.5,
                close_r.y + close_r.h * 0.5,
                close_r.w * 0.5,
                WHITE,
                CARD_HOVER_ALPHA * master,
            );
        }
        self.draw_icon(ICON_CLOSE, true, close_r, TEXT_SECONDARY, 0.92 * master);

        // --- Section 1: Brain Card ---
        let bc = RectF {
            x: cap.x + layout.brain_card.x,
            y: cap.y + layout.brain_card.y,
            w: layout.brain_card.w,
            h: layout.brain_card.h,
        };
        self.fill_rr(bc, 14.0, WHITE, CARD_BG_ALPHA * master);
        self.draw_text(
            &lang::tr("Brain", &[]),
            &self.fmt_tiny,
            RectF {
                x: bc.x + 12.0,
                y: bc.y + 8.0,
                w: 120.0,
                h: 16.0,
            },
            TEXT_MUTED,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &snap.display_model(),
            &self.fmt_body_bold,
            RectF {
                x: bc.x + 12.0,
                y: bc.y + 25.0,
                w: bc.w - 24.0,
                h: 20.0,
            },
            TEXT_PRIMARY,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        if !snap.account_note.is_empty() {
            self.draw_text(
                &snap.account_note,
                &self.fmt_tiny,
                RectF {
                    x: bc.x + 12.0,
                    y: bc.y + 46.0,
                    w: bc.w - 24.0,
                    h: 16.0,
                },
                TEXT_SECONDARY,
                0.85 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }

        // Reasoning segmented pill background
        let seg_bg = RectF {
            x: cap.x + layout.reasoning_segs[0].1.x,
            y: cap.y + layout.reasoning_segs[0].1.y,
            w: layout.reasoning_segs[0].1.w * 4.0,
            h: layout.reasoning_segs[0].1.h,
        };
        self.fill_rr(seg_bg, 10.0, BLACK, 0.28 * master);
        let tuning_alpha = if snap.connected && snap.supports_brain_tuning { 1.0 } else { 0.4 };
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
                self.fill_rr(r, 8.0, ACCENT_THINK, 0.28 * master);
            } else if hovered {
                self.fill_rr(r, 8.0, WHITE, CARD_HOVER_ALPHA * master);
            }
            self.draw_text(
                &lvl.short_label(),
                if selected { &self.fmt_small_bold } else { &self.fmt_small },
                r,
                if selected { TEXT_PRIMARY } else { TEXT_SECONDARY },
                0.96 * master * tuning_alpha,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // ⚡ Fast toggle pill
        let fast_r = RectF {
            x: cap.x + layout.fast_btn.x,
            y: cap.y + layout.fast_btn.y,
            w: layout.fast_btn.w,
            h: layout.fast_btn.h,
        };
        let fast_hover = ctx.hovered == UpgradedHit::Hub(HubHit::FastToggle);
        self.fill_rr(
            fast_r,
            10.0,
            if snap.fast { ACCENT_APPROVE } else { WHITE },
            (if snap.fast {
                0.24
            } else if fast_hover {
                CARD_HOVER_ALPHA
            } else {
                CARD_BG_ALPHA
            }) * master,
        );
        self.draw_text(
            "⚡ Fast",
            if snap.fast { &self.fmt_small_bold } else { &self.fmt_small },
            fast_r,
            if snap.fast { ACCENT_APPROVE } else { TEXT_SECONDARY },
            0.96 * master * tuning_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        // --- Section 2: Controls Card ---
        let cc = RectF {
            x: cap.x + layout.control_card.x,
            y: cap.y + layout.control_card.y,
            w: layout.control_card.w,
            h: layout.control_card.h,
        };
        self.fill_rr(cc, 14.0, WHITE, CARD_BG_ALPHA * master);

        // Always-listening toggle row
        let al_r = RectF {
            x: cap.x + layout.always_toggle.x,
            y: cap.y + layout.always_toggle.y,
            w: layout.always_toggle.w,
            h: layout.always_toggle.h,
        };
        if ctx.hovered == UpgradedHit::Hub(HubHit::AlwaysToggle) {
            self.fill_rr(al_r, 8.0, WHITE, 0.06 * master);
        }
        self.draw_text(
            &hotkey_label(HotkeyAction::AlwaysListen),
            &self.fmt_body,
            RectF {
                x: al_r.x + 4.0,
                y: al_r.y,
                w: al_r.w - 60.0,
                h: al_r.h,
            },
            TEXT_PRIMARY,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        // Switch pill
        let sw_w = 38.0;
        let sw_h = 20.0;
        let sw_r = RectF {
            x: al_r.x + al_r.w - sw_w - 4.0,
            y: al_r.y + (al_r.h - sw_h) * 0.5,
            w: sw_w,
            h: sw_h,
        };
        self.fill_rr(
            sw_r,
            sw_h * 0.5,
            if snap.always { ACCENT_LISTEN } else { WHITE },
            (if snap.always { 0.85 } else { 0.18 }) * master,
        );
        let knob_x = if snap.always {
            sw_r.x + sw_r.w - sw_h * 0.5
        } else {
            sw_r.x + sw_h * 0.5
        };
        self.fill_circle(knob_x, sw_r.y + sw_h * 0.5, 7.2, WHITE, 0.98 * master);
        let key = RectF { x: cap.x + layout.always_key.x, y: cap.y + layout.always_key.y, ..layout.always_key };
        let hover = ctx.hovered == UpgradedHit::Hub(HubHit::Hotkey(HotkeyAction::AlwaysListen));
        self.fill_rr(key, 10.0, WHITE, master * if hover { CARD_HOVER_ALPHA } else { 0.06 });
        self.draw_text(&snap.hotkeys.always_listen, &self.fmt_small_bold, key,
            if snap.available[HotkeyAction::AlwaysListen as usize] { TEXT_PRIMARY } else { ACCENT_DANGER },
            master, DWRITE_TEXT_ALIGNMENT_CENTER);

        // Mouse guard label + 3-segment capsule
        self.draw_text(
            &lang::tr("Mouse guard", &[]),
            &self.fmt_tiny,
            RectF {
                x: cc.x + 12.0,
                y: cap.y + layout.guard_segs[0].1.y - 19.0,
                w: 180.0,
                h: 16.0,
            },
            TEXT_MUTED,
            0.95 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let g_bg = RectF {
            x: cap.x + layout.guard_segs[0].1.x,
            y: cap.y + layout.guard_segs[0].1.y,
            w: layout.guard_segs[0].1.w * 3.0,
            h: layout.guard_segs[0].1.h,
        };
        self.fill_rr(g_bg, 9.0, BLACK, 0.28 * master);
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
                self.fill_rr(r, 7.0, WHITE, CARD_SELECTED_ALPHA * master);
            } else if hovered {
                self.fill_rr(r, 7.0, WHITE, CARD_HOVER_ALPHA * master);
            }
            let lbl = match mode {
                MouseGuard::Relaxed => lang::tr("Relaxed", &[]),
                MouseGuard::ClickOnly => lang::tr("Click only", &[]),
                MouseGuard::Strict => lang::tr("Strict", &[]),
            };
            self.draw_text(
                &lbl,
                if selected { &self.fmt_small_bold } else { &self.fmt_small },
                r,
                if selected { TEXT_PRIMARY } else { TEXT_SECONDARY },
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let hint = layout.guard_hint;
        self.draw_text(&guard_description(snap.mouse_guard), &self.fmt_small,
            RectF { x: cap.x + hint.x, y: cap.y + hint.y, ..hint },
            (0x9a, 0xa0, 0xad), master, DWRITE_TEXT_ALIGNMENT_LEADING);
        // Global hotkeys 2x2 grid (click to record)
        self.draw_text(
            &talk_hint(),
            &self.fmt_small,
            RectF {
                x: cap.x + layout.hotkey_hint.x,
                y: cap.y + layout.hotkey_hint.y,
                ..layout.hotkey_hint
            },
            TEXT_MUTED,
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
            self.fill_rr(
                r,
                9.0,
                WHITE,
                (if hovered { CARD_HOVER_ALPHA } else { 0.06 }) * master,
            );
            let name = hotkey_label(act);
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
                0.94 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                snap.hotkeys.get(act),
                &self.fmt_tiny,
                RectF {
                    x: r.x + 70.0,
                    y: r.y,
                    w: (r.w - 78.0).max(20.0),
                    h: r.h,
                },
                if snap.available[act as usize] { TEXT_PRIMARY } else { ACCENT_DANGER },
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            );
        }

        // --- Footer Quick Actions ---
        // Quick text input
        let qr = RectF {
            x: cap.x + layout.quick_btn.x,
            y: cap.y + layout.quick_btn.y,
            w: layout.quick_btn.w,
            h: layout.quick_btn.h,
        };
        self.fill_rr(
            qr,
            10.0,
            ACCENT_THINK,
            (if ctx.hovered == UpgradedHit::Hub(HubHit::QuickInput) {
                0.24
            } else {
                0.15
            }) * master,
        );
        self.draw_icon(
            ICON_KEYBOARD,
            true,
            RectF {
                x: qr.x + 10.0,
                y: qr.y,
                w: 16.0,
                h: qr.h,
            },
            ACCENT_THINK,
            0.96 * master,
        );
        self.draw_text(
            &lang::tr("Quick text input", &[]),
            &self.fmt_small_bold,
            RectF {
                x: qr.x + 28.0,
                y: qr.y,
                w: qr.w - 34.0,
                h: qr.h,
            },
            TEXT_PRIMARY,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Toggle history panel
        let pr = RectF {
            x: cap.x + layout.panel_btn.x,
            y: cap.y + layout.panel_btn.y,
            w: layout.panel_btn.w,
            h: layout.panel_btn.h,
        };
        self.fill_rr(
            pr,
            10.0,
            WHITE,
            (if ctx.hovered == UpgradedHit::Hub(HubHit::TogglePanel) {
                CARD_HOVER_ALPHA
            } else {
                CARD_BG_ALPHA
            }) * master,
        );
        self.draw_icon(
            ICON_CHAT,
            true,
            RectF {
                x: pr.x + 10.0,
                y: pr.y,
                w: 16.0,
                h: pr.h,
            },
            TEXT_SECONDARY,
            0.95 * master,
        );
        self.draw_text(
            &if snap.panel_shown {
                lang::tr("Hide the conversation", &[])
            } else {
                lang::tr("Show the conversation", &[])
            },
            &self.fmt_small,
            RectF {
                x: pr.x + 28.0,
                y: pr.y,
                w: pr.w - 34.0,
                h: pr.h,
            },
            TEXT_PRIMARY,
            0.94 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Quit button
        let qtr = RectF {
            x: cap.x + layout.quit_btn.x,
            y: cap.y + layout.quit_btn.y,
            w: layout.quit_btn.w,
            h: layout.quit_btn.h,
        };
        self.fill_rr(
            qtr,
            10.0,
            ACCENT_DANGER,
            (if ctx.hovered == UpgradedHit::Hub(HubHit::Quit) {
                0.26
            } else {
                0.15
            }) * master,
        );
        self.draw_text(
            &lang::tr("Quit", &[]),
            &self.fmt_small_bold,
            qtr,
            ACCENT_DANGER,
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

    }
}

impl D2dSurface {
    fn draw(&self, dib: &Dib, ctx: &RenderContext<'_>) -> windows::core::Result<()> {
        let sub = ctx.dirty.unwrap_or(RECT {
            left: 0,
            top: 0,
            right: dib.w,
            bottom: dib.h,
        });
        let dpi = (96.0 * ctx.scale) as f32;
        unsafe {
            self.rt.BindDC(dib.dc, &sub)?;
            self.rt.SetDpi(dpi, dpi);
            self.rt.BeginDraw();
            self.rt.SetTransform(&Matrix3x2::translation(
                -(sub.left as f64 / ctx.scale) as f32, -(sub.top as f64 / ctx.scale) as f32,
            ));
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let online = match ctx.mode {
                IslandMode::Idle { connected }
                | IslandMode::AlwaysListening { connected }
                | IslandMode::Dormant { connected, .. }
                | IslandMode::Listening { connected, .. } => *connected,
                _ => true,
            };
            let cap = ctx.stage.capsule_local;
            self.paint_shell(cap, online, ctx.master_alpha);
            self.rt.PushAxisAlignedClip(&rect_f(cap.x, cap.y, cap.w, cap.h), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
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
