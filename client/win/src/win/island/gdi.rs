//! Seamless GDI/software fallback surface when Direct2D initialization fails.
//! Renders the fixed-stage capsule using premultiplied `canvas.rs` primitives and `paint.rs` GDI text.

use super::surface::{IslandSurface, RenderContext};
use crate::canvas::{circle, fill, tint_alpha};
use crate::hotkey::HotkeyAction;
use crate::island::hub::{guard_description, hotkey_label, talk_hint, HubLayout, HubPage, SettingsLayout};
use crate::island::tokens::{
    capsule_radius, ACCENT_APPROVE, ACCENT_DANGER, ACCENT_LISTEN, ACCENT_THINK, BG_ALPHA_OFFLINE, BG_ALPHA_ONLINE,
    BG_OBSIDIAN, BLACK, CARD_BG_ALPHA, DOT_OFFLINE, SHADOW_LAYERS, TEXT_PRIMARY, TEXT_SECONDARY, WHITE,
};
use crate::island::{button_rects, stop_button_rects, truncate_tail, ApprovalLayout, IslandMode, RectF, ReplyLayout};
use crate::lang;
use crate::motion::MouseGuard;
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
        fill(px, w, h, (k(cap.x, s), k(cap.y, s), k(cap.w, s), k(cap.h, s)), k(rad, s), BG_OBSIDIAN, bg_a);

        let draw_label = |px: &mut [u8], text: &str, rx: f64, ry: f64, col: (u8, u8, u8), a: f64| {
            let available = cap.x + cap.w - rx - 6.0;
            if available < 8.0 || ry < cap.y || ry + 18.0 > cap.y + cap.h || text.is_empty() {
                return;
            }
            let text = truncate_tail(text, (available / 7.5) as usize);
            if let Some(sh) = lettered(&text, k(13.0, s).max(10), (0, 0)) {
                if sh.w > k(available, s) {
                    return;
                }
                tint_alpha(px, w, h, &sh, k(rx, s), k(ry, s), col, a * master);
            }
        };
        let button = |px: &mut [u8], r: RectF, label: &str, col, a: f64| {
            if r.x < 0.0 || r.y < 0.0 || r.x + r.w > cap.w || r.y + r.h > cap.h {
                return;
            }
            let x = k(cap.x + r.x, s);
            let y = k(cap.y + r.y, s);
            let width = k(r.w, s);
            let height = k(r.h, s);
            fill(px, w, h, (x, y, width, height), k(7.0, s), col, a * master);
            let limit = ((r.w - 6.0) / 6.5).max(1.0) as usize;
            let text = truncate_tail(label, limit);
            if let Some(sh) = lettered(&text, k(11.5, s), (0, 0)) {
                if sh.w <= width {
                    tint_alpha(px, w, h, &sh, x + (width - sh.w) / 2, y + (height - sh.h) / 2, TEXT_PRIMARY, master);
                }
            }
        };

        match ctx.mode {
            IslandMode::Dormant { connected, always } => {
                let col = if *connected && *always { ACCENT_LISTEN } else { DOT_OFFLINE };
                circle(px, w, h, (cap.x + cap.w * 0.5) * s, (cap.y + cap.h * 0.5) * s, 2.4 * s, col, 0.9 * master);
            }
            IslandMode::Idle { connected } => {
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 15.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    3.5 * s,
                    if *connected { TEXT_SECONDARY } else { DOT_OFFLINE },
                    0.9 * master,
                );
                let lbl = if *connected {
                    format!("Kalino · {}", lang::tr("Ready", &[]))
                } else {
                    format!("Kalino · {}", lang::tr("Offline", &[]))
                };
                draw_label(px, &lbl, cap.x + 26.0, cap.y + 9.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::AlwaysListening { connected } => {
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 15.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    3.6 * s,
                    if *connected { ACCENT_LISTEN } else { DOT_OFFLINE },
                    0.95 * master,
                );
                draw_label(px, &lang::tr("Always listening", &[]), cap.x + 27.0, cap.y + 9.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::Listening { text, .. } => {
                let lbl = if text.is_empty() { lang::tr("Listening…", &[]) } else { text.clone() };
                circle(px, w, h, (cap.x + 16.0) * s, (cap.y + cap.h * 0.5) * s, 4.0 * s, ACCENT_THINK, 0.95 * master);
                draw_label(px, &lbl, cap.x + 30.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::Thinking { text, .. } => {
                let lbl = if text.is_empty() { lang::tr("Thinking", &[]) } else { text.clone() };
                circle(px, w, h, (cap.x + 18.0) * s, (cap.y + cap.h * 0.5) * s, 4.5 * s, ACCENT_THINK, 0.95 * master);
                draw_label(px, &lbl, cap.x + 32.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
                let (sv, _) = stop_button_rects(cap.w, cap.h);
                circle(
                    px,
                    w,
                    h,
                    (cap.x + sv.x + sv.w * 0.5) * s,
                    (cap.y + sv.y + sv.h * 0.5) * s,
                    (sv.w * 0.5) * s,
                    ACCENT_DANGER,
                    0.9 * master,
                );
            }
            IslandMode::Working { text, acting, .. } => {
                let lbl = if text.is_empty() { lang::tr("Working…", &[]) } else { text.clone() };
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 18.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    4.0 * s,
                    if *acting { ACCENT_THINK } else { ACCENT_APPROVE },
                    0.95 * master,
                );
                draw_label(px, &lbl, cap.x + 32.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
                if *acting {
                    let (sv, _) = stop_button_rects(cap.w, cap.h);
                    circle(
                        px,
                        w,
                        h,
                        (cap.x + sv.x + sv.w * 0.5) * s,
                        (cap.y + sv.y + sv.h * 0.5) * s,
                        (sv.w * 0.5) * s,
                        ACCENT_DANGER,
                        0.9 * master,
                    );
                }
            }
            IslandMode::Approving { card, hold_progress, armed } => {
                draw_label(px, &card.kind.badge_label(), cap.x + 16.0, cap.y + 12.0, ACCENT_APPROVE, 0.96);
                let why = crate::bubble::format_lines(&card.why, 42, 2);
                for (i, line) in why.iter().enumerate() {
                    draw_label(px, line, cap.x + 16.0, cap.y + 36.0 + 19.0 * i as f64, TEXT_PRIMARY, 0.96);
                }
                draw_label(px, &card.detail_line(), cap.x + 16.0, cap.y + 78.0, TEXT_SECONDARY, 0.96);
                let al = ApprovalLayout::compute(cap.w, cap.h);
                button(px, al.deny, &lang::tr("Deny", &[]), WHITE, CARD_BG_ALPHA);
                let c_col = if card.requires_hold() { ACCENT_DANGER } else { ACCENT_APPROVE };
                button(px, al.confirm, &card.kind.confirm_verb(), c_col, if *armed { 0.35 } else { 0.12 });
                if *hold_progress > 0.0 {
                    let r = al.confirm;
                    fill(
                        px,
                        w,
                        h,
                        (
                            k(cap.x + r.x + 5.0, s),
                            k(cap.y + r.y + r.h - 5.0, s),
                            k((r.w - 10.0) * hold_progress, s),
                            k(3.0, s),
                        ),
                        k(1.5, s),
                        c_col,
                        master,
                    );
                }
            }
            IslandMode::Replying { preview_lines, all_lines, expanded, scroll_y, copied, show_stop, alpha, .. } => {
                let layout = ReplyLayout::compute(cap.w, cap.h, preview_lines.len(), all_lines.len(), *expanded);
                draw_label(px, "Kalino", cap.x + 14.0, cap.y + 9.0, TEXT_SECONDARY, *alpha);
                let copy = if *copied { lang::tr("Copied", &[]) } else { lang::tr("Copy", &[]) };
                button(px, layout.copy_rect(*show_stop), &copy, WHITE, 0.12);
                if *show_stop {
                    button(px, stop_button_rects(cap.w, cap.h).0, "■", ACCENT_DANGER, 0.75);
                }
                if let Some(r) = layout.expand {
                    let label = if *expanded { lang::tr("Show less", &[]) } else { lang::tr("Expand full", &[]) };
                    button(px, r, &label, ACCENT_THINK, 0.25);
                }
                let lines = if *expanded { all_lines } else { preview_lines };
                let vp = layout.body_viewport;
                let first = (scroll_y.min(layout.max_scroll) / 20.0).ceil() as usize;
                for (i, line) in lines.iter().skip(first).take((vp.h / 20.0) as usize).enumerate() {
                    draw_label(px, line, cap.x + vp.x, cap.y + vp.y + i as f64 * 20.0, TEXT_PRIMARY, *alpha);
                }
            }
            IslandMode::Hub if ctx.hub_snap.nav.page != HubPage::Main => {
                let snap = ctx.hub_snap;
                let layout = SettingsLayout::compute(cap.w, cap.h, snap);
                button(px, layout.back, &format!("← {}", lang::tr("Back", &[])), WHITE, CARD_BG_ALPHA);
                button(px, layout.close, "×", WHITE, CARD_BG_ALPHA);
                button(px, RectF { x: 100.0, w: (cap.w - 150.0).max(1.0), ..layout.back },
                    &snap.title(), WHITE, 0.0);
                for row in layout.rows {
                    let r = row.rect;
                    if r.y < layout.viewport.y || r.y + r.h > layout.viewport.y + layout.viewport.h { continue; }
                    let check = if row.checked { "✓  " } else { "" };
                    let label = format!("{check}{}    {}", row.title, row.detail);
                    button(px, r, &label, if row.warning { ACCENT_DANGER } else if row.checked { ACCENT_LISTEN } else { WHITE },
                        if row.hit.is_some() { CARD_BG_ALPHA } else { 0.0 });
                }
            }
            IslandMode::Hub => {
                let layout = HubLayout::compute(cap.w);
                draw_label(px, &lang::tr("Kalino Control Center", &[]), cap.x + 16.0, cap.y + 12.0, TEXT_PRIMARY, 0.95);
                let snap = ctx.hub_snap;
                button(px, layout.close_btn, "×", WHITE, CARD_BG_ALPHA);
                button(px, layout.more_btn, &lang::tr("More…", &[]), WHITE, CARD_BG_ALPHA);
                draw_label(px, &ctx.hub_snap.display_model(), cap.x + 28.0, cap.y + 68.0, TEXT_PRIMARY, 0.95);
                if snap.connected && snap.supports_brain_tuning {
                    for (level, r) in layout.reasoning_segs {
                        button(
                            px,
                            r,
                            &level.short_label(),
                            ACCENT_THINK,
                            if snap.reasoning == level { 0.4 } else { 0.1 },
                        );
                    }
                    button(px, layout.fast_btn, "Fast", ACCENT_APPROVE, if snap.fast { 0.4 } else { 0.1 });
                }
                button(
                    px,
                    layout.always_toggle,
                    &hotkey_label(HotkeyAction::AlwaysListen),
                    ACCENT_LISTEN,
                    if snap.always { 0.4 } else { 0.1 },
                );
                button(px, layout.always_key, &snap.hotkeys.always_listen, WHITE, CARD_BG_ALPHA);
                for (mode, r) in layout.guard_segs {
                    let label = match mode {
                        MouseGuard::Relaxed => lang::tr("Relaxed", &[]),
                        MouseGuard::ClickOnly => lang::tr("Click only", &[]),
                        MouseGuard::Strict => lang::tr("Strict", &[]),
                    };
                    button(px, r, &label, ACCENT_THINK, if mode == snap.mouse_guard { 0.4 } else { 0.1 });
                }
                button(px, layout.guard_hint, &guard_description(snap.mouse_guard), WHITE, 0.0);
                button(px, layout.hotkey_hint, &talk_hint(), WHITE, 0.0);
                for (action, r) in layout.hotkey_rows {
                    let label = hotkey_label(action);
                    button(px, r, &format!("{} · {}", label, snap.hotkeys.get(action)), WHITE, CARD_BG_ALPHA);
                }
                button(px, layout.quick_btn, &lang::tr("Quick text input", &[]), ACCENT_THINK, 0.22);
                button(px, layout.panel_btn, &lang::tr("History", &[]), WHITE, CARD_BG_ALPHA);
                button(px, layout.quit_btn, &lang::tr("Quit", &[]), ACCENT_DANGER, 0.24);
            }
        }

        if matches!(
            ctx.mode,
            IslandMode::Idle { .. }
                | IslandMode::AlwaysListening { .. }
                | IslandMode::Listening { .. }
                | IslandMode::Working { acting: false, .. }
        ) {
            let r = button_rects(cap.w, cap.h, false);
            button(px, r.mic, "●", ACCENT_LISTEN, if ctx.hub_snap.listening { 0.5 } else { 0.15 });
            button(px, r.menu, "…", WHITE, CARD_BG_ALPHA);
        }

        Ok(())
    }
}
