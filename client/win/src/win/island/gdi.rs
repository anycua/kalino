//! Seamless GDI/software fallback surface when Direct2D initialization fails.
//! Renders the fixed-stage SkyVox capsule using premultiplied `canvas.rs` primitives,
//! Devault micro-ASCII particle perimeter clouds, and `paint.rs` GDI text.

use super::surface::{IslandSurface, RenderContext};
use crate::canvas::{circle, fill, tint_alpha, Rgb};
use crate::hotkey::HotkeyAction;
use crate::island::ascii::{
    dormant_stardust, ParticleRim, hotkey_badge, lerp_rgb, rebrand, segment_label,
    toggle_badge, ShellPalette, BRAND_NAME, BRAND_UPPER,
};
use crate::island::hub::{
    guard_description, hotkey_label, talk_hint, HubLayout, HubPage, SettingsLayout,
};
use crate::island::tokens::{
    capsule_radius, ACCENT_DANGER, ACCENT_EMBER, ACCENT_EMBER_GLOW, ACCENT_LISTEN, ACCENT_NEBULA,
    ACCENT_NEBULA_DEEP, ACCENT_NEBULA_SOFT, BG_ALPHA_OFFLINE, BG_ALPHA_ONLINE, BG_OBSIDIAN,
    BG_OBSIDIAN_CARD, BLACK, DOT_OFFLINE, SHADOW_LAYERS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::island::{
    button_rects, stop_button_rects, truncate_tail, ApprovalLayout, IslandMode, RectF, ReplyLayout,
};
use crate::lang;
use crate::motion::MouseGuard;
use crate::win::paint::lettered;
use crate::win::screen::Dib;

#[derive(Default)]
pub struct GdiSurface(ParticleRim);

fn k(v: f64, s: f64) -> i32 {
    (v * s).round() as i32
}

use super::palette_for_mode;

fn paint_particle_rim(
    rim: &mut ParticleRim,
    px: &mut [u8],
    w: i32,
    h: i32,
    s: f64,
    r: RectF,
    rad: f64,
    palette: ShellPalette,
    outer_drift: bool,
    master: f64,
) {
    let (core, soft, hi) = palette.colors();
    let seed = ((r.w.round() as u32).wrapping_mul(31)) ^ ((r.h.round() as u32).wrapping_mul(131));
    let pts = rim.points(r.w, r.h, rad, seed, outer_drift);
    for pt in pts {
        let rgb = if pt.tone < 0.58 {
            lerp_rgb(core, soft, pt.tone / 0.58)
        } else {
            lerp_rgb(soft, hi, (pt.tone - 0.58) / 0.42)
        };
        circle(
            px,
            w,
            h,
            (r.x + pt.x) * s,
            (r.y + pt.y) * s,
            (pt.radius * s).max(0.8),
            rgb,
            pt.alpha * master,
        );
    }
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
        let bg_a = if online {
            BG_ALPHA_ONLINE
        } else {
            BG_ALPHA_OFFLINE
        } * master;
        fill(
            px,
            w,
            h,
            (k(cap.x, s), k(cap.y, s), k(cap.w, s), k(cap.h, s)),
            k(rad, s),
            BG_OBSIDIAN,
            bg_a,
        );
        // Micro-ASCII particle perimeter cloud around main capsule
        paint_particle_rim(&mut self.0, px, w, h, s, cap, rad, palette_for_mode(ctx.mode), true, master);

        let draw_label = |px: &mut [u8], text: &str, rx: f64, ry: f64, col: Rgb, a: f64| {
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
        let button = |px: &mut [u8], r: RectF, label: &str, col: Rgb, a: f64, rim: Rgb| {
            if r.x < 0.0 || r.y < 0.0 || r.x + r.w > cap.w || r.y + r.h > cap.h {
                return;
            }
            let x = k(cap.x + r.x, s);
            let y = k(cap.y + r.y, s);
            let width = k(r.w, s);
            let height = k(r.h, s);
            if a > 0.005 {
                let rad_dp = (r.h * 0.45).min(11.0).max(6.0);
                fill(px, w, h, (x, y, width, height), k(rad_dp, s), col, a * master);
                // Micro-dotted top/bottom rim accents inset past rounded corners
                let inset = (rad_dp * 0.85).min(r.w * 0.45);
                let span = (r.w - inset * 2.0).max(0.0);
                if span >= 4.0 {
                    let step = 8.0;
                    let nx = (span / step).floor().max(1.0) as usize;
                    for i in 0..=nx {
                        let dot_x = cap.x + r.x + inset + i as f64 * (span / nx.max(1) as f64);
                        let da = if i == 0 || i == nx { 0.65 } else { 0.32 };
                        circle(px, w, h, dot_x * s, (cap.y + r.y + 1.0) * s, 0.85 * s, rim, da * master);
                        circle(
                            px,
                            w,
                            h,
                            dot_x * s,
                            (cap.y + r.y + r.h - 1.0) * s,
                            0.85 * s,
                            rim,
                            da * master,
                        );
                    }
                }
            }
            let limit = ((r.w - 6.0) / 6.5).max(1.0) as usize;
            let text = truncate_tail(label, limit);
            if let Some(sh) = lettered(&text, k(11.5, s), (0, 0)) {
                if sh.w <= width {
                    tint_alpha(
                        px,
                        w,
                        h,
                        &sh,
                        x + (width - sh.w) / 2,
                        y + (height - sh.h) / 2,
                        TEXT_PRIMARY,
                        master,
                    );
                }
            }
        };

        match ctx.mode {
            IslandMode::Dormant { connected, always } => {
                let col = if !connected {
                    DOT_OFFLINE
                } else if *always {
                    ACCENT_LISTEN
                } else {
                    ACCENT_NEBULA_SOFT
                };
                let ribbon = dormant_stardust(ctx.phase, *connected, *always, ctx.reduced_motion);
                draw_label(px, &ribbon, cap.x + 8.0, cap.y - 2.0, col, 0.9);
                circle(
                    px,
                    w,
                    h,
                    (cap.x + cap.w * 0.5) * s,
                    (cap.y + cap.h * 0.5) * s,
                    2.0 * s,
                    col,
                    0.9 * master,
                );
            }
            IslandMode::Idle { connected } => {
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 15.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    3.5 * s,
                    if *connected {
                        ACCENT_NEBULA_SOFT
                    } else {
                        DOT_OFFLINE
                    },
                    0.95 * master,
                );
                let lbl = if *connected {
                    format!("{BRAND_NAME} · {}", lang::tr("Ready", &[]))
                } else {
                    format!("{BRAND_NAME} · {}", lang::tr("Offline", &[]))
                };
                draw_label(
                    px,
                    &lbl,
                    cap.x + 26.0,
                    cap.y + 9.0,
                    if *connected { TEXT_PRIMARY } else { TEXT_MUTED },
                    0.95,
                );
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
                let lbl = if *connected {
                    lang::tr("Always listening", &[])
                } else {
                    format!("{BRAND_NAME} · {}", lang::tr("Offline", &[]))
                };
                draw_label(
                    px,
                    &lbl,
                    cap.x + 27.0,
                    cap.y + 9.0,
                    if *connected { TEXT_PRIMARY } else { TEXT_MUTED },
                    0.95,
                );
            }
            IslandMode::Listening { text, .. } => {
                let lbl = if text.is_empty() {
                    lang::tr("Listening…", &[])
                } else {
                    text.clone()
                };
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 16.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    4.0 * s,
                    ACCENT_EMBER,
                    0.95 * master,
                );
                draw_label(px, &lbl, cap.x + 30.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
            }
            IslandMode::Thinking { text, .. } => {
                let lbl = if text.is_empty() {
                    lang::tr("Thinking", &[])
                } else {
                    rebrand(text)
                };
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 18.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    4.5 * s,
                    ACCENT_NEBULA,
                    0.95 * master,
                );
                draw_label(px, &lbl, cap.x + 32.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
                let (sv, _) = stop_button_rects(cap.w, cap.h);
                button(px, sv, "[■]", ACCENT_DANGER, 0.28, ACCENT_DANGER);
            }
            IslandMode::Working { text, acting, .. } => {
                let lbl = if text.is_empty() {
                    lang::tr("Working…", &[])
                } else {
                    rebrand(text)
                };
                circle(
                    px,
                    w,
                    h,
                    (cap.x + 18.0) * s,
                    (cap.y + cap.h * 0.5) * s,
                    4.0 * s,
                    if *acting {
                        ACCENT_NEBULA
                    } else {
                        ACCENT_EMBER_GLOW
                    },
                    0.95 * master,
                );
                draw_label(px, &lbl, cap.x + 32.0, cap.y + 13.0, TEXT_PRIMARY, 0.95);
                if *acting {
                    let (sv, _) = stop_button_rects(cap.w, cap.h);
                    button(px, sv, "[■]", ACCENT_DANGER, 0.28, ACCENT_DANGER);
                }
            }
            IslandMode::Approving {
                card,
                hold_progress,
                armed,
            } => {
                draw_label(
                    px,
                    &format!(":: {}", card.kind.badge_label()),
                    cap.x + 16.0,
                    cap.y + 12.0,
                    ACCENT_EMBER_GLOW,
                    0.96,
                );
                let why = crate::bubble::format_lines(&card.why, 42, 2);
                for (i, line) in why.iter().enumerate() {
                    draw_label(
                        px,
                        line,
                        cap.x + 16.0,
                        cap.y + 36.0 + 19.0 * i as f64,
                        TEXT_PRIMARY,
                        0.96,
                    );
                }
                draw_label(
                    px,
                    &card.detail_line(),
                    cap.x + 16.0,
                    cap.y + 78.0,
                    TEXT_SECONDARY,
                    0.96,
                );
                let al = ApprovalLayout::compute(cap.w, cap.h);
                button(
                    px,
                    al.deny,
                    &format!("[ {} ]", lang::tr("Deny", &[])),
                    BG_OBSIDIAN_CARD,
                    0.92,
                    TEXT_MUTED,
                );
                let c_col = if card.requires_hold() {
                    ACCENT_EMBER
                } else {
                    ACCENT_EMBER_GLOW
                };
                button(
                    px,
                    al.confirm,
                    &format!("[ {} ]", card.kind.confirm_verb()),
                    c_col,
                    if *armed { 0.35 } else { 0.14 },
                    ACCENT_EMBER_GLOW,
                );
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
                        ACCENT_DANGER,
                        master,
                    );
                }
            }
            IslandMode::Replying {
                status,
                preview_lines,
                all_lines,
                expanded,
                scroll_y,
                copied,
                show_stop,
                alpha,
                ..
            } => {
                let layout = ReplyLayout::compute(
                    cap.w,
                    cap.h,
                    preview_lines.len(),
                    all_lines.len(),
                    *expanded,
                );
                let title = if status.is_empty() {
                    format!(":: {BRAND_UPPER}")
                } else {
                    format!(":: {}", rebrand(status))
                };
                draw_label(px, &title, cap.x + 14.0, cap.y + 9.0, ACCENT_NEBULA_SOFT, *alpha);
                let copy = if *copied {
                    format!("✓ {}", lang::tr("Copied", &[]))
                } else {
                    format!("⧉ {}", lang::tr("Copy", &[]))
                };
                button(
                    px,
                    layout.copy_rect(*show_stop),
                    &copy,
                    BG_OBSIDIAN_CARD,
                    0.85,
                    if *copied {
                        ACCENT_LISTEN
                    } else {
                        ACCENT_NEBULA_SOFT
                    },
                );
                if *show_stop {
                    button(px, stop_button_rects(cap.w, cap.h).0, "[■]", ACCENT_DANGER, 0.35, ACCENT_DANGER);
                }
                if let Some(r) = layout.expand {
                    let label = if *expanded {
                        format!("⤡ {}", lang::tr("Show less", &[]))
                    } else {
                        format!("⤢ {}", lang::tr("Expand full", &[]))
                    };
                    button(px, r, &label, BG_OBSIDIAN_CARD, 0.85, ACCENT_NEBULA_SOFT);
                }
                let lines = if *expanded { all_lines } else { preview_lines };
                let vp = layout.body_viewport;
                let first = (scroll_y.min(layout.max_scroll) / 20.0).ceil() as usize;
                for (i, line) in lines
                    .iter()
                    .skip(first)
                    .take((vp.h / 20.0) as usize)
                    .enumerate()
                {
                    draw_label(
                        px,
                        line,
                        cap.x + vp.x,
                        cap.y + vp.y + i as f64 * 20.0,
                        TEXT_PRIMARY,
                        *alpha,
                    );
                }
            }
            IslandMode::Hub if ctx.hub_snap.nav.page != HubPage::Main => {
                let snap = ctx.hub_snap;
                let layout = SettingsLayout::compute(cap.w, cap.h, snap);
                button(
                    px,
                    layout.back,
                    &format!("[← {}]", lang::tr("Back", &[])),
                    BG_OBSIDIAN_CARD,
                    0.90,
                    ACCENT_NEBULA_SOFT,
                );
                button(px, layout.close, "[×]", BG_OBSIDIAN_CARD, 0.90, TEXT_MUTED);
                button(
                    px,
                    RectF {
                        x: 100.0,
                        w: (cap.w - 150.0).max(1.0),
                        ..layout.back
                    },
                    &format!(":: {}", rebrand(&snap.title())),
                    BG_OBSIDIAN,
                    0.0,
                    ACCENT_NEBULA_DEEP,
                );
                if let Some(segs) = layout.asr_segs {
                    for (backend, r) in segs {
                        if r.y < layout.viewport.y || r.y + r.h > layout.viewport.y + layout.viewport.h {
                            continue;
                        }
                        let sel = snap.asr_backend == backend;
                        button(
                            px,
                            r,
                            &segment_label(backend.label(), sel),
                            if sel { ACCENT_NEBULA } else { BG_OBSIDIAN_CARD },
                            if sel { 0.30 } else { 0.86 },
                            if sel { ACCENT_NEBULA_SOFT } else { ACCENT_NEBULA_DEEP },
                        );
                    }
                }
                if let Some(segs) = layout.qwen_idle_segs {
                    for (policy, r) in segs {
                        if r.y < layout.viewport.y || r.y + r.h > layout.viewport.y + layout.viewport.h {
                            continue;
                        }
                        let sel = snap.qwen_idle_policy == policy;
                        button(
                            px,
                            r,
                            &segment_label(policy.label(), sel),
                            if sel { ACCENT_NEBULA } else { BG_OBSIDIAN_CARD },
                            if sel { 0.30 } else { 0.86 },
                            if sel { ACCENT_NEBULA_SOFT } else { ACCENT_NEBULA_DEEP },
                        );
                    }
                }
                if let Some(btns) = layout.hotkey_alt_btns {
                    for (action, r) in btns {
                        if r.y < layout.viewport.y || r.y + r.h > layout.viewport.y + layout.viewport.h {
                            continue;
                        }
                        let raw = snap.hotkeys.get_slot(action, crate::hotkey::HotkeySlot::Secondary).trim();
                        let warn = !raw.is_empty() && !snap.available_alt[action as usize];
                        let label = crate::island::hub::secondary_label(raw, lang::code() == "zh", warn);
                        button(
                            px,
                            r,
                            &label,
                            BG_OBSIDIAN_CARD,
                            0.86,
                            if warn { ACCENT_DANGER } else { ACCENT_NEBULA_DEEP },
                        );
                    }
                }
                for row in layout.rows {
                    let r = row.rect;
                    if r.y < layout.viewport.y || r.y + r.h > layout.viewport.y + layout.viewport.h {
                        continue;
                    }
                    let check = if row.checked { "[✓] " } else { "" };
                    let label = format!("{check}{}  {}", row.title, row.detail);
                    let rim = if row.warning {
                        ACCENT_DANGER
                    } else if row.checked {
                        ACCENT_LISTEN
                    } else {
                        ACCENT_NEBULA_DEEP
                    };
                    button(
                        px,
                        r,
                        &label,
                        BG_OBSIDIAN_CARD,
                        if row.hit.is_some() { 0.88 } else { 0.0 },
                        rim,
                    );
                }
            }
            IslandMode::Hub => {
                let layout = HubLayout::compute(cap.w);
                draw_label(
                    px,
                    &format!(":: {BRAND_UPPER}"),
                    cap.x + 16.0,
                    cap.y + 12.0,
                    TEXT_PRIMARY,
                    0.98,
                );
                let snap = ctx.hub_snap;
                button(px, layout.close_btn, "[×]", BG_OBSIDIAN_CARD, 0.90, TEXT_MUTED);
                button(
                    px,
                    layout.more_btn,
                    &format!(
                        "{} ›",
                        lang::tr("More…", &[])
                            .trim_end_matches('…')
                            .trim_end_matches("...")
                    ),
                    BG_OBSIDIAN_CARD,
                    0.90,
                    ACCENT_NEBULA_SOFT,
                );
                draw_label(
                    px,
                    &ctx.hub_snap.display_model(),
                    cap.x + 28.0,
                    cap.y + 68.0,
                    TEXT_PRIMARY,
                    0.95,
                );
                if snap.connected && snap.supports_brain_tuning {
                    for (level, r) in layout.reasoning_segs {
                        let sel = snap.reasoning == level;
                        button(
                            px,
                            r,
                            &segment_label(&level.short_label(), sel),
                            if sel { ACCENT_NEBULA } else { BG_OBSIDIAN_CARD },
                            if sel { 0.30 } else { 0.85 },
                            if sel {
                                ACCENT_NEBULA_SOFT
                            } else {
                                ACCENT_NEBULA_DEEP
                            },
                        );
                    }
                    button(
                        px,
                        layout.fast_btn,
                        if snap.fast { "[⚡ FAST]" } else { "⚡ Fast" },
                        if snap.fast { ACCENT_EMBER } else { BG_OBSIDIAN_CARD },
                        if snap.fast { 0.28 } else { 0.85 },
                        if snap.fast {
                            ACCENT_EMBER_GLOW
                        } else {
                            ACCENT_NEBULA_DEEP
                        },
                    );
                }
                button(
                    px,
                    layout.always_toggle,
                    &format!("{} {}", hotkey_label(HotkeyAction::AlwaysListen), toggle_badge(snap.always)),
                    if snap.always { ACCENT_LISTEN } else { BG_OBSIDIAN_CARD },
                    if snap.always { 0.22 } else { 0.88 },
                    if snap.always { ACCENT_LISTEN } else { TEXT_MUTED },
                );
                button(
                    px,
                    layout.always_key,
                    &hotkey_badge(&snap.hotkeys.always_listen),
                    BG_OBSIDIAN_CARD,
                    0.90,
                    ACCENT_NEBULA_DEEP,
                );
                for (mode, r) in layout.guard_segs {
                    let raw = match mode {
                        MouseGuard::Relaxed => lang::tr("Relaxed", &[]),
                        MouseGuard::ClickOnly => lang::tr("Click only", &[]),
                        MouseGuard::Strict => lang::tr("Strict", &[]),
                    };
                    let sel = mode == snap.mouse_guard;
                    button(
                        px,
                        r,
                        &segment_label(&raw, sel),
                        if sel { ACCENT_NEBULA } else { BG_OBSIDIAN_CARD },
                        if sel { 0.28 } else { 0.85 },
                        if sel {
                            ACCENT_NEBULA_SOFT
                        } else {
                            ACCENT_NEBULA_DEEP
                        },
                    );
                }
                button(px, layout.guard_hint, &guard_description(snap.mouse_guard), BG_OBSIDIAN, 0.0, ACCENT_NEBULA_DEEP);
                button(px, layout.hotkey_hint, &format!(":: {}", talk_hint()), BG_OBSIDIAN, 0.0, ACCENT_NEBULA_DEEP);
                for (action, r) in layout.hotkey_rows {
                    let label = hotkey_label(action);
                    button(
                        px,
                        r,
                        &format!("{} {}", label, hotkey_badge(snap.hotkeys.get(action))),
                        BG_OBSIDIAN_CARD,
                        0.90,
                        ACCENT_NEBULA_DEEP,
                    );
                }
                button(
                    px,
                    layout.quick_btn,
                    &format!(">_ {}", lang::tr("Quick text input", &[])),
                    ACCENT_NEBULA,
                    0.22,
                    ACCENT_NEBULA_SOFT,
                );
                button(
                    px,
                    layout.panel_btn,
                    &format!(":: {}", lang::tr("History", &[])),
                    BG_OBSIDIAN_CARD,
                    0.90,
                    ACCENT_NEBULA_DEEP,
                );
                button(
                    px,
                    layout.quit_btn,
                    &format!("× {}", lang::tr("Quit", &[])),
                    ACCENT_DANGER,
                    0.22,
                    ACCENT_DANGER,
                );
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
            button(
                px,
                r.mic,
                if ctx.hub_snap.listening {
                    "●"
                } else if ctx.hub_snap.always {
                    "◎"
                } else {
                    "○"
                },
                if ctx.hub_snap.listening {
                    ACCENT_EMBER
                } else if ctx.hub_snap.always {
                    ACCENT_LISTEN
                } else {
                    BG_OBSIDIAN_CARD
                },
                if ctx.hub_snap.listening { 0.30 } else { 0.85 },
                if ctx.hub_snap.listening {
                    ACCENT_EMBER_GLOW
                } else {
                    ACCENT_NEBULA_SOFT
                },
            );
            button(px, r.menu, "::", BG_OBSIDIAN_CARD, 0.85, ACCENT_NEBULA_SOFT);
        }

        Ok(())
    }
}
