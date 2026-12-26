//! Shared rendering surface abstraction and `UpdateLayeredWindowIndirect` dirty-rect presentation
//! for the Dynamic Island fixed stage.

use crate::island::hub::HubSnapshot;
use crate::island::spring::WAVE_BARS;
use crate::island::{IslandMode, RectF, StageGeometry, UpgradedHit};
use crate::win::screen::Dib;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
use windows::Win32::UI::WindowsAndMessaging::{
    UpdateLayeredWindowIndirect, ULW_ALPHA, UPDATELAYEREDWINDOWINFO,
};

/// Immutable per-frame visual inputs passed to either Direct2D or GDI surface backends.
pub struct RenderContext<'a> {
    pub dirty: Option<RECT>,
    pub mode: &'a IslandMode,
    pub hub_snap: &'a HubSnapshot,
    pub stage: StageGeometry,
    pub scale: f64,
    pub phase: f64,
    pub wave_bars: [f64; WAVE_BARS],
    pub caption_stable: &'a str,
    pub caption_live: &'a str,
    pub hovered: UpgradedHit,
    pub pressed: UpgradedHit,
    /// Content opacity. Ctrl pass-through applies to the composited window at presentation.
    pub master_alpha: f64,
    /// Subtle hover hint when resting cursor on the compact standby capsule.
    pub hover_hint: bool,
    /// Header text crossfade layers `(outgoing, incoming)` when compact text changes.
    pub text_fade_in: f64,
    /// True when Windows reduced-motion preference is active (disables shimmer sweep & decorative motion).
    pub reduced_motion: bool,
}

/// Abstract rendering surface for the Dynamic Island; D2D primary with seamless GDI fallback.
pub trait IslandSurface {
    fn paint(&mut self, dib: &Dib, ctx: &RenderContext<'_>) -> Result<(), String>;
}

/// Computes the pixel dirty rectangle covering both the previous and current capsule bounds plus shadow margin.
pub fn dirty_rect_for_capsule(
    prev: Option<RectF>,
    cur: RectF,
    scale: f64,
    stage_w_px: i32,
    stage_h_px: i32,
) -> RECT {
    let pad_l = 22.0;
    let pad_t = 14.0;
    let pad_r = 22.0;
    let pad_b = 30.0;

    let expand = |r: RectF| {
        (
            r.x - pad_l,
            r.y - pad_t,
            r.x + r.w + pad_r,
            r.y + r.h + pad_b,
        )
    };
    let (mut l, mut t, mut r, mut b) = expand(cur);
    if let Some(p) = prev {
        let (pl, pt, pr, pb) = expand(p);
        l = l.min(pl);
        t = t.min(pt);
        r = r.max(pr);
        b = b.max(pb);
    }
    RECT {
        left: (l * scale).floor().max(0.0) as i32,
        top: (t * scale).floor().max(0.0) as i32,
        right: ((r * scale).ceil() as i32).min(stage_w_px).max(1),
        bottom: ((b * scale).ceil() as i32).min(stage_h_px).max(1),
    }
}

/// Presents a premultiplied BGRA DIB to a layered window using `UpdateLayeredWindowIndirect`
/// with an optional dirty rectangle so DWM only composites the modified capsule region.
pub fn put_dirty(hwnd: HWND, d: &Dib, at: (i32, i32), dirty: Option<RECT>, opacity: f64) -> bool {
    unsafe {
        let screen = GetDC(None);
        let dst = POINT { x: at.0, y: at.1 };
        let size = SIZE { cx: d.w, cy: d.h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let dirty_rect = dirty.unwrap_or(RECT {
            left: 0,
            top: 0,
            right: d.w,
            bottom: d.h,
        });
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: screen,
            pptDst: &dst,
            psize: &size,
            hdcSrc: d.dc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &dirty_rect,
        };
        let ok = UpdateLayeredWindowIndirect(hwnd, &info).as_bool();
        ReleaseDC(None, screen);
        ok
    }
}
