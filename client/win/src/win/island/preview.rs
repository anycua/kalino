//! Opt-in contact sheets. Run with SKYVOX_PREVIEW_DIR and KALINO_LANG=zh in a test process.
//! No window, screen capture, user configuration or live provider data is needed.
use super::*;
use crate::lang;
use crate::{frame::Frame, island::approval::ApprovalKind, island::hub::ReasoningLevel};

#[test]
fn direct2d_contact_sheets() {
    let Some(dir) = std::env::var_os("SKYVOX_PREVIEW_DIR") else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let _com = ComApartment(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
    let scale = 1.5;
    let lines = [
        ("note", "语音服务已连接，随时可以说话。", "", "ok"),
        ("user", "把今天的会议纪要整理成表格，标出待办事项和负责人。", "", ""),
        ("assistant", "我会按议题、负责人和截止日期整理。", "正在读取会议记录", ""),
        ("tool", "会议记录.txt  →  12 条记录", "", ""),
        ("assistant", "已整理出 4 项待办。产品组周五前确认原型，研发组下周一提交排期。", "已保存到 Documents / 会议纪要.xlsx", ""),
        ("user", "把表格发给参会人。", "", ""),
        ("note", "请先核对收件人，再确认发送。", "", "wait"),
    ].map(|(who, text, detail, tone)| crate::transcript::Line {
        who: who.into(), text: text.into(), detail: detail.into(), tone: tone.into(),
    });
    let (w, h) = (k(crate::seat::WIDTH, scale), k(640.0, scale));
    let mut log = vec![0; (w * h * 4) as usize];
    let chat = crate::chat::Chat::new(&crate::win::paint::Gdi, scale);
    assert_eq!(chat.draw(&mut log, w, h, &lines, 0), 0);
    let side = w as usize + 48;
    let mut sheet = Vec::new();
    for y in 0..h as usize + 48 {
        for bg in [[255u16; 3], [24, 18, 18]] {
            for x in 0..side {
                let p = if (24..side - 24).contains(&x) && (24..h as usize + 24).contains(&y) {
                    let start = ((y - 24) * w as usize + x - 24) * 4;
                    &log[start..start + 4]
                } else { &[0; 4][..] };
                composite(&mut sheet, p, bg);
            }
        }
    }
    let frame = Frame::new(side * 2, h as usize + 48, sheet).unwrap();
    std::fs::write(std::path::Path::new(&dir).join("chat-150.png"), crate::picture::png(&frame).unwrap()).unwrap();
    let mut surface = D2dSurface::new().unwrap();
    let dib = Dib::new(k(STAGE_WIDTH, scale), k(STAGE_HEIGHT, scale)).unwrap();
    let wa = WorkArea { left: 0.0, top: 0.0, width: 1920.0, height: 1080.0 };
    let mut snap = HubSnapshot {
        connected: true, model_name: "GPT-5.4  /  OpenAI".into(), account_note: "ChatGPT Plus".into(),
        reasoning: ReasoningLevel::Medium, supports_brain_tuning: true, fast: true,
        mouse_guard: crate::motion::MouseGuard::ClickOnly, ..Default::default()
    };
    let providers = serde_json::json!({
        "name": snap.model_name, "use": "chatgpt", "groups": [],
        "account": {"signed_in":true, "email":"demo@example.com"}
    });
    snap.models = std::sync::Arc::new(crate::model_menu::entries(providers.as_object().unwrap()));
    let caption = "把今天的会议纪要整理成表格";
    let reply = "已将系统音量调到 35%。";
    let states = [
        IslandMode::Dormant { connected: true, always: true },
        IslandMode::Idle { connected: true },
        IslandMode::AlwaysListening { connected: true },
        IslandMode::Listening { text: String::new(), connected: true, loudness: 0.4, elapsed_secs: 5.0 },
        IslandMode::Listening { text: caption.into(), connected: true, loudness: 0.9, elapsed_secs: 6.0 },
        IslandMode::Thinking { text: "正在分析会议记录".into(), meta: ThinkingMeta {
            effort: "medium".into(), fast: true, step: 2,
        }},
        IslandMode::Working { text: "正在填写表格".into(), acting: true, step: 3 },
        IslandMode::Working { text: lang::tr("Done", &[]), acting: false, step: 0 },
    ];
    let cards = [
        IslandMode::Replying {
            status: lang::tr("Done", &[]), preview_lines: vec![reply.into()], all_lines: vec![reply.into()],
            full_text: reply.into(), alpha: 1.0, final_progress: Some(0.62), expanded: false,
            scroll_y: 0.0, copied: false, show_stop: false,
        },
        IslandMode::Approving { card: ApprovalCard {
            id: "sample".into(), kind: ApprovalKind::Delete, shown_at: 0.0,
            why: "将永久删除选中的 3 份文件。此操作无法撤销，请核对文件夹后再确认。".into(),
            target: "D:\\Documents\\Archive".into(), preview: "会议记录 · 3 项".into(),
        }, armed: true, hold_progress: 0.63 },
    ];
    let hub = [IslandMode::Hub];
    for (name, modes, page) in [
        ("states", states.as_slice(), HubPage::Main),
        ("cards", cards.as_slice(), HubPage::Main),
        ("hub", hub.as_slice(), HubPage::Main),
        ("more", hub.as_slice(), HubPage::More),
        ("models", hub.as_slice(), HubPage::Models),
    ] {
        snap.nav.page = page;
        let mut pixels = Vec::new();
        let margin = k(16.0, scale) as usize;
        let width = dib.w as usize - 2 * margin;
        for mode in modes {
            snap.listening = matches!(mode, IslandMode::Listening { .. });
            snap.always = !matches!(mode, IslandMode::Idle { .. } | IslandMode::Working { .. });
            let stage = StageGeometry::compute(None, mode_target_size(mode), wa);
            let cap = stage.capsule_local;
            let mut ctx = RenderContext {
                dirty: None, mode, hub_snap: &snap, stage, scale, phase: 0.74,
                wave_bars: [0.22, 0.55, 0.92, 0.69, 0.35, 0.61, 1.0, 0.47, 0.24],
                caption_stable: "把今天的会议纪要", caption_live: "整理成表格",
                hovered: UpgradedHit::None, pressed: UpgradedHit::None, master_alpha: 1.0,
                hover_hint: false, text_fade_in: 1.0, reduced_motion: false,
            };
            surface.paint(&dib, &ctx).unwrap();
            ctx.dirty = Some(dirty_rect_for_capsule(Some(cap), cap, scale, dib.w, dib.h));
            surface.paint(&dib, &ctx).unwrap();
            let rows = k(cap.y + cap.h + 32.0, scale) as usize;
            for row in dib.pixels().chunks_exact(dib.w as usize * 4).take(rows) {
                for bg in [[255u16; 3], [24, 18, 18]] {
                    for px in row[margin * 4..][..width * 4].chunks_exact(4) {
                        composite(&mut pixels, px, bg);
                    }
                }
            }
        }
        let frame = Frame::new(width * 2, pixels.len() / (width * 8), pixels).unwrap();
        let path = std::path::Path::new(&dir).join(format!("{name}-150.png"));
        std::fs::write(path, crate::picture::png(&frame).unwrap()).unwrap();
    }
}

fn composite(out: &mut Vec<u8>, pixel: &[u8], bg: [u16; 3]) {
    for c in 0..3 {
        let under = (bg[c] * (255 - pixel[3] as u16) + 127) / 255;
        out.push(pixel[c].saturating_add(under as u8));
    }
    out.push(255);
}
