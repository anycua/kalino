use kalino_agent::island::ascii::{
    approval_hold_blocks, ascii_progress_bar, contrast_ratio, density_char, dormant_stardust,
    generate_shell_particles, generate_thinking_vortex, generate_wave_jet, hash2d, hotkey_badge,
    lerp_rgb, particle_glyph, rebrand, rounded_rect_sdf, section_header, segment_label,
    toggle_badge, wave_cell_color, ShellPalette, BRAND_NAME, BRAND_UPPER,
};
use kalino_agent::island::hub::{HubHit, HubSnapshot, SettingsLayout};
use kalino_agent::island::tokens::{
    ACCENT_EMBER, ACCENT_EMBER_GLOW, ACCENT_LISTEN, ACCENT_NEBULA, ACCENT_NEBULA_SOFT,
    BG_OBSIDIAN, BG_OBSIDIAN_CARD, HUB_WIDTH, STAGE_PAD_TOP, TEXT_PRIMARY, TEXT_SECONDARY,
};

#[test]
fn rebrand_updates_english_chinese_and_uppercase_brand_names() {
    assert_eq!(BRAND_NAME, "SkyVox");
    assert_eq!(BRAND_UPPER, "SKYVOX");
    assert_eq!(rebrand("Kalino Control Center"), "SkyVox Control Center");
    assert_eq!(rebrand("Kalino 控制中心"), "SkyVox 控制中心");
    assert_eq!(rebrand("退出 Kalino"), "退出 SkyVox");
    assert_eq!(rebrand("Kalino：准备就绪"), "SkyVox：准备就绪");
    assert_eq!(rebrand("KALINO ONLINE"), "SKYVOX ONLINE");

    let snap = HubSnapshot::default();
    let title = snap.title();
    assert!(title.contains("SkyVox"), "hub title must show SkyVox: {title}");
    assert!(!title.contains("Kalino"), "hub title must not leak Kalino: {title}");
}

#[test]
fn shell_particles_are_deterministic_and_bounded_inside_stage_padding() {
    let w = 210.0;
    let h = 36.0;
    let rad = 18.0;
    let pts_a = generate_shell_particles(w, h, rad, 42, true);
    let pts_b = generate_shell_particles(w, h, rad, 42, true);
    assert_eq!(pts_a, pts_b, "static particle cloud must be deterministic for bitmap caching");
    assert!(pts_a.len() >= 48, "shell should be densely populated");

    for pt in &pts_a {
        assert!(pt.x.is_finite() && pt.y.is_finite());
        assert!(pt.alpha > 0.0 && pt.alpha <= 1.0);
        assert!(pt.radius > 0.0 && pt.radius <= 2.0);
        // Never exceed top stage padding (12dp) or lateral dirty margin
        assert!(pt.y >= -STAGE_PAD_TOP + 2.0, "top particle clipped stage padding: {}", pt.y);
        assert!(pt.x >= -10.0 && pt.x <= w + 10.0, "horizontal drift out of bounds: {}", pt.x);
        assert!(pt.y <= h + 10.0, "bottom drift out of bounds: {}", pt.y);
    }

    // Defensive handling for invalid or tiny dimensions
    assert!(generate_shell_particles(0.0, 36.0, 10.0, 1, true).is_empty());
    assert!(generate_shell_particles(f64::NAN, 36.0, 10.0, 1, true).is_empty());
    assert!(rounded_rect_sdf(10.0, 10.0, 100.0, 40.0, 12.0) < 0.0);
    assert!(rounded_rect_sdf(-5.0, 10.0, 100.0, 40.0, 12.0) > 0.0);
    let h0 = hash2d(7, 13, 99);
    assert!((0.0..1.0).contains(&h0));
}

#[test]
fn five_state_ascii_generators_produce_valid_glyphs_and_colors() {
    // 1. Dormant stardust
    let off = dormant_stardust(0.0, false, false, false);
    let always = dormant_stardust(1.0, true, true, false);
    assert!(!off.is_empty() && !always.is_empty());

    // 2. Listening ember-to-nebula wave jet
    let bars = [0.25, 0.85, 0.65, 0.40, 0.95, 0.30];
    let jet = generate_wave_jet(&bars, 1.25, 4);
    assert!(!jet.is_empty());
    assert!(jet.iter().any(|c| c.is_dust), "high-energy columns should emit stardust sparks");
    for cell in &jet {
        let rgb = wave_cell_color(cell, true);
        assert!(rgb != (0, 0, 0));
        assert!(cell.alpha > 0.0 && cell.alpha <= 1.0);
    }
    assert!(generate_wave_jet(&[f64::NAN, f64::INFINITY], f64::NAN, 4).len() >= 2);

    // 3. Thinking rotating nebula vortex
    let vortex = generate_thinking_vortex(20.0, 20.0, 9.0, 0.75, false);
    assert_eq!(vortex.len(), 14);
    let reduced_a = generate_thinking_vortex(20.0, 20.0, 9.0, 0.0, true);
    let reduced_b = generate_thinking_vortex(20.0, 20.0, 9.0, 5.0, true);
    assert_eq!(reduced_a, reduced_b, "reduced motion must freeze vortex rotation");

    // 4. Approval 600ms density-block charging bar & reply progress bar
    assert_eq!(approval_hold_blocks(0.0, 8), "········");
    assert_eq!(approval_hold_blocks(1.0, 8), "████████");
    let mid = approval_hold_blocks(0.5, 10);
    assert_eq!(mid.chars().count(), 10);
    assert!(mid.contains('█') && mid.contains('·'));

    assert_eq!(ascii_progress_bar(0.0, 6), "······");
    assert_eq!(ascii_progress_bar(0.5, 6), "━━━···");
    assert_eq!(ascii_progress_bar(1.0, 6), "━━━━━━");

    // 5. Luminance & particle glyph mappers clamp safely
    assert_eq!(density_char(-1.0), ' ');
    assert_eq!(density_char(2.0), '@');
    assert_eq!(density_char(f64::NAN), ' ');
    assert_eq!(particle_glyph(0.0), ' ');
    assert_eq!(particle_glyph(1.0), '●');
    assert_eq!(lerp_rgb(ACCENT_EMBER, ACCENT_NEBULA, 0.0), ACCENT_EMBER);
    assert_eq!(lerp_rgb(ACCENT_EMBER, ACCENT_NEBULA, 1.0), ACCENT_NEBULA);
}

#[test]
fn control_center_ascii_chrome_and_wcag_contrast_stay_crisp() {
    assert_eq!(section_header("大脑", '─', 4), ":: 大脑 ────");
    assert_eq!(toggle_badge(true), "[■ ON ]");
    assert_eq!(toggle_badge(false), "[□ OFF]");
    assert_eq!(segment_label("中", true), "[ 中 ]");
    assert_eq!(segment_label("中", false), "中");
    assert_eq!(hotkey_badge("Ctrl+Alt+Space"), "[ Ctrl+Alt+Space ]");

    // More settings page uses bracketed hotkey badges
    let mut snap = HubSnapshot::default();
    snap.navigate(HubHit::MoreMenu);
    let layout = SettingsLayout::compute(HUB_WIDTH, 470.0, &snap);
    let hotkey_rows: Vec<_> = layout
        .rows
        .iter()
        .filter(|r| matches!(r.hit, Some(kalino_agent::island::hub::HubHit::Hotkey(_))))
        .collect();
    assert_eq!(hotkey_rows.len(), 5);
    for row in hotkey_rows {
        assert!(
            row.detail.contains('[') && row.detail.contains(']'),
            "more settings hotkey detail should use ASCII brackets: {}",
            row.detail
        );
    }

    // Design token exact palette check
    assert_eq!(BG_OBSIDIAN, (6, 6, 8));
    assert_eq!(ACCENT_NEBULA, (126, 149, 166));
    assert_eq!(TEXT_PRIMARY, (255, 255, 255));
    assert_eq!(TEXT_SECONDARY, (214, 214, 223));
    use kalino_agent::island::tokens::{BG_ALPHA_ONLINE, BG_ALPHA_OFFLINE};
    for alpha in [BG_ALPHA_ONLINE, BG_ALPHA_OFFLINE] {
        let surface = lerp_rgb(TEXT_PRIMARY, BG_OBSIDIAN, alpha);
        assert!(contrast_ratio(TEXT_SECONDARY, surface) >= 11.0);
        assert!(contrast_ratio(TEXT_MUTED, surface) >= 6.0);
    }
    assert_eq!(ACCENT_EMBER, (0xFF, 0x6B, 0x2B));
    assert_eq!(ShellPalette::Listening.colors().0, ACCENT_EMBER);

    // WCAG 2.1 contrast guarantees for crisp readability on deep obsidian surfaces
    assert!(contrast_ratio(TEXT_PRIMARY, BG_OBSIDIAN) >= 15.0);
    assert!(contrast_ratio(TEXT_PRIMARY, BG_OBSIDIAN_CARD) >= 14.0);
    assert!(contrast_ratio(TEXT_SECONDARY, BG_OBSIDIAN_CARD) >= 8.0);
    assert!(contrast_ratio(ACCENT_NEBULA_SOFT, BG_OBSIDIAN_CARD) >= 6.0);
    assert!(contrast_ratio(ACCENT_EMBER_GLOW, BG_OBSIDIAN_CARD) >= 8.0);
    assert!(contrast_ratio(ACCENT_LISTEN, BG_OBSIDIAN_CARD) >= 10.0);
    use kalino_agent::island::tokens::{TEXT_MUTED, BG_OBSIDIAN_RAISED};
    assert!(contrast_ratio(TEXT_MUTED, BG_OBSIDIAN_RAISED) >= 4.5);
}

#[test]
fn reusable_rims_and_settings_follow_spring_geometry() {
    use kalino_agent::island::ascii::ParticleRim;
    let mut rim = ParticleRim::default();
    let mut snap = HubSnapshot::default();
    snap.navigate(HubHit::MoreMenu);
    snap.nav.scroll = 195.0;
    let mut page = SettingsLayout::compute(210.0, 44.0, &snap);
    for (w, h) in [(210.0, 44.0), (460.0, 350.0), (460.0, 560.0), (344.0, 140.0)] {
        let expected = generate_shell_particles(w, h, 20.0, 7, true);
        assert_eq!(rim.points(w, h, 20.0, 7, true), expected);
        page.resize(w, h, snap.nav.scroll);
        let fresh = SettingsLayout::compute(w, h, &snap);
        assert_eq!(page.offset, fresh.offset);
        assert_eq!(page.close, fresh.close);
        for row in &fresh.rows {
            let (x, y) = (row.rect.x + 10.0, row.rect.y + 5.0);
            assert_eq!(page.hit_test(x, y), fresh.hit_test(x, y));
        }
    }
}
