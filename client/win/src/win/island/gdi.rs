//! Seamless GDI/software fallback surface when Direct2D initialization fails.
//! Renders the fixed-stage capsule using premultiplied `canvas.rs` primitives and `paint.rs` GDI text.

use super::surface::{IslandSurface, RenderContext};
use crate::canvas::{circle, fill, tint_alpha};
use crate::island::hub::HubLayout;
use crate::island::tokens::{
    capsule_radius, ACCENT_APPROVE, ACCENT_DANGER, ACCENT_LISTEN, ACCENT_THINK, BG_ALPHA_OFFLINE,
    BG_ALPHA_ONLINE, BG_OBSIDIAN, BLACK, CARD_BG_ALPHA, DOT_OFFLINE, SHADOW_LAYERS, TEXT_PRIMARY,
    TEXT_SECONDARY, WHITE,
};
use crate::island::{stop_button_rects, ApprovalLayout, IslandMode, RectF, HEADER_HEIGHT};
use crate::lang;
use crate::win::paint::lettered;
use crate::win::screen::Dib;

#[derive(Default)]
pub struct GdiSurface;

fn k(v: f64, s: f64) -> i32 {
    (v * s).round() as i32
}

impl IslandSurface for GdiSurface {
    fn paint(&mut self, dib: &Dib, ctx: &RenderContext<'_>) -> Result<(), String> {
        let px = dib.pixels();
        px.fill(0);
        let (w, h, s) = (dib.w, dib.h, ctx.scale);
        let cap = ctx.stage.capsule_local;
        let rad = capsule_radius(cap.h);
        let master = ctx.master_alpha;

        // Soft ambient shadows (3 representative layers in software fallback for speed)
        for &(dy, spread, a) in &[SHADOW_LAYERS[0], SHADOW_LAYERS[3], SHADOW_LAYERS[6]] {
            fill(
                px,
                w,
                h,
                (
                    k(cap.x - spread, s),
                    k(cap.y + dy - spread * 0.3, s),
                    k(cap.w + spread * 2.0, s),
                    k(cap.h + spread * 1.3, s),
                ),
                k(rad + spread * 0.5, s),
                BLACK,
                a * master,
            );
        }

        let online = match ctx.mode {
            IslandMode::Idle { connected }
            | IslandMode::AlwaysListening { connected }
            | IslandMode::Dormant { connected, .. }
            | IslandMode::Listening { connected, .. } => *connected,
            _ => true,
        };
        let bg_a = if online { BG_ALPHA_ONLINE } else { BG_ALPHA_OFFLINE } * master;
        fill(
            px,
            w,
            h,
            (k(cap.x, s), k(cap.y, s), k(cap.w, s), k(cap.h, s)),
            k(rad, s),
            BG_OBSIDIAN,
            bg_a,
        );

        let draw_label = |px: &mut [u8], text: &str, rx: f64, ry: f64, col: (u8, u8, u8), a: f64| {
            if let Some(sh) = lettered(text, k(13.0, s).max(10), (0, 0)) {
                tint_alpha(px, w, h, &sh, k(rx, s), k(ry, s), col, a * master);
            }
        };

        match ctx.mode {
            IslandMode::Dormant { connected, always } => {
                let col = if *connected && *always { ACCENT_LISTEN } else { DOT_OFFLINE };
                circle(px, w, h, (cap.x + cap.w * 0.5) * s, (cap.y + cap.h * 0.5) * s, 2.4 * s, col, 0.9 * master);
            }
            IslandMode::Idle { connected } => {
                circle(px, w, h, (cap.x + 15.0) * s, (cap.y + cap.h * 0.5) * s, 3.5 * s, if *connected { TEXT_SECONDARY } else { DOT_OFFLINE }, 0.9 * master);
                let lbl = if *connected {
                    format!("Kalino · {}", lang::tr("Ready", &[]))
                } else {
                    format!("Kalino · {}", lang::tr("Offline", &[]))
                };
                draw_label(px, &lbl, cap.x + 26.0, cap.y + 9.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::AlwaysListening { connected } => {
                circle(px, w, h, (cap.x + 15.0) * s, (cap.y + cap.h * 0.5) * s, 3.6 * s, if *connected { ACCENT_LISTEN } else { DOT_OFFLINE }, 0.95 * master);
                draw_label(px, &lang::tr("Always listening", &[]), cap.x + 27.0, cap.y + 9.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::Listening { text, .. } => {
                let lbl = if text.is_empty() { lang::tr("Listening…", &[]) } else { text.clone() };
                circle(px, w, h, (cap.x + 16.0) * s, (cap.y + cap.h * 0.5) * s, 4.0 * s, ACCENT_LISTEN, 0.95 * master);
                draw_label(px, &lbl, cap.x + 30.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::Thinking { text, .. } => {
                let lbl = if text.is_empty() { lang::tr("Thinking", &[]) } else { text.clone() };
                circle(px, w, h, (cap.x + 18.0) * s, (cap.y + cap.h * 0.5) * s, 4.5 * s, ACCENT_THINK, 0.95 * master);
                draw_label(px, &lbl, cap.x + 32.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
                let (sv, _) = stop_button_rects(cap.w, cap.h);
                circle(px, w, h, (cap.x + sv.x + sv.w * 0.5) * s, (cap.y + sv.y + sv.h * 0.5) * s, (sv.w * 0.5) * s, ACCENT_DANGER, 0.9 * master);
            }
            IslandMode::Working { text, acting, .. } => {
                let lbl = if text.is_empty() { lang::tr("Working…", &[]) } else { text.clone() };
                circle(px, w, h, (cap.x + 18.0) * s, (cap.y + cap.h * 0.5) * s, 4.0 * s, if *acting { ACCENT_THINK } else { ACCENT_APPROVE }, 0.95 * master);
                draw_label(px, &lbl, cap.x + 32.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
                if *acting {
                    let (sv, _) = stop_button_rects(cap.w, cap.h);
                    circle(px, w, h, (cap.x + sv.x + sv.w * 0.5) * s, (cap.y + sv.y + sv.h * 0.5) * s, (sv.w * 0.5) * s, ACCENT_DANGER, 0.9 * master);
                }
            }
            IslandMode::Approving { card, hold_progress, .. } => {
                draw_label(px, &card.why, cap.x + 16.0, cap.y + 18.0, ACCENT_APPROVE, 0.96);
                let al = ApprovalLayout::compute(cap.w, cap.h);
                let draw_btn = |px: &mut [u8], r: RectF, col: (u8, u8, u8), a: f64, label: &str| {
                    fill(px, w, h, (k(cap.x + r.x, s), k(cap.y + r.y, s), k(r.w, s), k(r.h, s)), k(10.0, s), col, a * master);
                    draw_label(px, label, cap.x + r.x + 12.0, cap.y + r.y + 8.0, TEXT_PRIMARY, 0.95);
                };
                draw_btn(px, al.deny, WHITE, CARD_BG_ALPHA, &lang::tr("Deny", &[]));
                let c_col = if card.requires_hold() { ACCENT_DANGER } else { ACCENT_APPROVE };
                draw_btn(px, al.confirm, c_col, 0.35 + 0.55 * hold_progress, &card.kind.confirm_verb());
            }
            IslandMode::Replying { preview_lines, alpha, .. } => {
                draw_label(px, "Kalino", cap.x + 14.0, cap.y + 9.0, TEXT_SECONDARY, *alpha);
                for (i, line) in preview_lines.iter().enumerate() {
                    draw_label(px, line, cap.x + 14.0, cap.y + HEADER_HEIGHT + 8.0 + i as f64 * 20.0, TEXT_PRIMARY, *alpha);
                }
            }
            IslandMode::Hub => {
                let layout = HubLayout::compute(cap.w);
                draw_label(px, &lang::tr("Kalino Control Center", &[]), cap.x + 16.0, cap.y + 12.0, TEXT_PRIMARY, 0.95);
                fill(
                    px,
                    w,
                    h,
                    (k(cap.x + layout.brain_card.x, s), k(cap.y + layout.brain_card.y, s), k(layout.brain_card.w, s), k(layout.brain_card.h, s)),
                    k(12.0, s),
                    WHITE,
                    CARD_BG_ALPHA * master,
                );
                draw_label(px, &ctx.hub_snap.display_model(), cap.x + 28.0, cap.y + 68.0, TEXT_PRIMARY, 0.95);
            }
        }

        Ok(())
    }
}
