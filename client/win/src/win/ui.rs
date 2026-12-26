//! What the user sees and does on the agent's own thread, the one with the message loop: the overlay (a status
//! line at the top, a ring where the agent is about to act, a subtitle at the bottom with the words heard, and a
//! fade-out reply bubble when the conversation panel is hidden), the tray icon and its menu, global shortcuts
//! and the mouse hook. Only --keys enables legacy keyboard takeover. The user is heard all the
//! time from the start, until they turn it off. The overlay lets every click through and is left out of the agent's
//! own picture.

use super::ask::{ask, capture_hotkey_slot, CaptureOutcome};
use super::hotkey::{HotkeyManager, RegisteredHotkeys};
use super::input::{Input, MARK};
use super::island;
use super::paint::{lettered, put, text_width, Gdi};
use super::panel;
use super::quick;
use super::screen::{pixels, scale, Dib};
use super::takeover::Takeover;
use crate::agent::Agent;
use crate::bubble::{self, BubbleState};
use crate::canvas::{fill, lay, stroke, tint_alpha};
use crate::chat::Letters;
use crate::hand::{CoreState, Outcome, Taps, TriggerKey, RIGHT_CTRL};
use crate::hotkey::{
    suppress_for_key, HotkeyAction, HotkeyConfig, HotkeySlot, KeyEdges, Route, TalkEffect,
    TalkPress, MOD_CONTROL,
};
use crate::island::approval::ApprovalCard;
use crate::island::hub::{HubAction, HubSnapshot};
use crate::island::tokens::{ACCENT_APPROVE, ACCENT_THINK, BG_OBSIDIAN, TEXT_PRIMARY};
use crate::island::ThinkingMeta;
use crate::keys;
use crate::lang;
use crate::model_menu::{self, Act, Entry};
use crate::motion::{MotionGuard, MotionOutcome, MouseGuard};
use crate::pose;
use crate::settings::{next_qwen_idle_mins, AsrBackend, QwenIdlePolicy, Settings};
use crate::tray::{Look, TrayMark};
use crate::wire::{epoch, monotonic, Json};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH: u32 = WM_APP + 2;
const WM_TAPPED: u32 = WM_APP + 3;      // the trigger key, once or (wParam 1) twice quickly
const WM_ESCAPE: u32 = WM_APP + 4;
const WM_CAPTURED: u32 = WM_APP + 5;
const WM_SHOWN: u32 = WM_APP + 6;
const WM_VOICE: u32 = WM_APP + 7;       // the user speaks
const WM_CLEANUP: u32 = WM_APP + 8;     // run explicit UI-thread cleanup before process exit
const WM_ISLAND_CMD: u32 = WM_APP + 9;  // marshalled actions from the dedicated island render thread
const WM_SHORTCUT: u32 = WM_APP + 10;
const WM_LEGACY_KEY: u32 = WM_APP + 11;
const WM_HUB_ESCAPE: u32 = WM_APP + 12;
const WM_CANCEL_TALK: u32 = WM_APP + 13;

const MOVE: usize = 1;                  // the tray window's timer: the mark may look different
const OVERLAY_TIMER: usize = 1;
const OVERLAY_ANIM_MS: u32 = 16;

const LINE_STAYS: f64 = 3.0;            // seconds a status line stays, but for acting and choosing
const RING_STAYS: f64 = 0.70;           // click expansion ripple duration
const BOX_STAYS: f64 = 1.60;            // target frame highlight duration
const TAKEOVER_FADE_SECS: f64 = 0.08;   // 80ms smooth HUD fade-out when user takes over
const CAPTION_STAYS: f64 = 4.0;         // seconds the subtitle stays after the last words came

// Tray menu IDs
const ID_LISTEN: usize = 1;
const ID_ALWAYS: usize = 2;
const ID_STOP: usize = 3;
const ID_CHANGE_TRIGGER: usize = 4;
const ID_RESET_TRIGGER: usize = 5;
const ID_QUIT: usize = 6;
const ID_PANEL: usize = 7;
const ID_ISLAND: usize = 8;
const ID_QUICK: usize = 9;
const ID_GUARD_RELAXED: usize = 10;
const ID_GUARD_CLICK_ONLY: usize = 11;
const ID_GUARD_STRICT: usize = 12;
const ID_HK_LISTEN: usize = 20;
const ID_HK_STOP: usize = 21;
const ID_HK_PANEL: usize = 22;
const ID_HK_QUICK: usize = 23;
const ID_HK_RESET: usize = 24;
const ID_HK_ALWAYS: usize = 25;
const FIRST_ACT: usize = 100;           // the menu ids of the model part's choices, from here up

enum UiCommand {
    MicTap(bool),
    Stop,
    MenuAt(i32, i32),
    Placed(Option<[f64; 2]>),
    AnswerApproval(ApprovalCard, bool),
    HubAction(HubAction),
    Model(Act),
    ReplyHover(bool),
}

#[derive(Default)]
struct Shown {
    line: String,
    line_until: Option<f64>,            // None: stays
    thinking: bool,
    thinking_meta: Option<ThinkingMeta>,
    approval: Option<ApprovalCard>,
    ring: Option<(f64, f64)>,
    ring_started: f64,
    ring_until: f64,
    target_box: Option<[f64; 4]>,
    box_until: f64,
    hud_fade_until: Option<f64>,
    caption: String,
    caption_until: f64,
    bubble: BubbleState,
}

pub struct Ui {
    input: Arc<Input>,
    motion: Arc<Mutex<MotionGuard>>,
    takeover: Arc<Takeover>,
    hotkeys_shared: Arc<RegisteredHotkeys>,
    agent: OnceLock<Arc<Agent>>,
    shown: Mutex<Shown>,
    commands: Mutex<VecDeque<UiCommand>>,
    trigger: Mutex<TriggerKey>,
    clicks: Mutex<Taps>,                // on the tray icon
    confirming_always: AtomicBool,
    keyboard_thread: AtomicU32,
    settings: Mutex<Settings>,
    status: Mutex<(Json, Arc<Vec<Entry>>)>, // one immutable menu tree per provider update
    update_available: Mutex<Option<String>>,
    update_checking: AtomicBool,
    keys_watched: AtomicBool,
    tray: AtomicIsize,
    overlay: AtomicIsize,
    kb_hook: AtomicIsize,
    mouse_hook: AtomicIsize,
    ui_thread_id: AtomicU32,
    cleaned_ui: AtomicBool,
    cleanup_finished: AtomicBool,
    cleaned_all: AtomicBool,
}

static UI: OnceLock<Ui> = OnceLock::new();

fn settings_file() -> std::path::PathBuf {
    crate::place::home().join("settings.json")
}

/// A setting changed, and kept for the next start.
fn set(change: impl FnOnce(&mut Settings)) {
    let s = {
        let mut s = ui().settings.lock().unwrap();
        change(&mut s);
        s.clone()
    };
    s.save(&settings_file());
}

pub fn init(
    settings: Settings,
    input: Arc<Input>,
    motion: Arc<Mutex<MotionGuard>>,
    takeover: Arc<Takeover>,
    hotkeys_shared: Arc<RegisteredHotkeys>,
) {
    let trigger = TriggerKey::new(&settings.trigger);
    let _ = UI.set(Ui {
        input,
        motion,
        takeover,
        hotkeys_shared,
        agent: OnceLock::new(),
        shown: Mutex::new(Shown::default()),
        commands: Mutex::new(VecDeque::new()),
        trigger: Mutex::new(trigger),
        clicks: Mutex::new(Taps::default()),
        confirming_always: AtomicBool::new(false),
        keyboard_thread: AtomicU32::new(0),
        settings: Mutex::new(settings),
        status: Mutex::new((Json::new(), Arc::new(model_menu::entries(&Json::new())))),
        update_available: Mutex::new(None),
        update_checking: AtomicBool::new(false),
        keys_watched: AtomicBool::new(false),
        tray: AtomicIsize::new(0),
        overlay: AtomicIsize::new(0),
        kb_hook: AtomicIsize::new(0),
        mouse_hook: AtomicIsize::new(0),
        ui_thread_id: AtomicU32::new(0),
        cleaned_ui: AtomicBool::new(false),
        cleanup_finished: AtomicBool::new(false),
        cleaned_all: AtomicBool::new(false),
    });
}

fn ui() -> &'static Ui {
    UI.get().expect("ui::init first")
}

pub fn keys_watched() -> bool {
    UI.get().map_or(false, |u| u.keys_watched.load(Ordering::Relaxed))
}

pub fn hook_active() -> bool {
    UI.get().is_some_and(|u| u.kb_hook.load(Ordering::Acquire) != 0)
}

fn post(to: &AtomicIsize, msg: u32, w: usize) {
    let h = to.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(w), LPARAM(0));
        }
    }
}

fn enqueue_cmd(cmd: UiCommand) {
    let Some(u) = UI.get() else { return };
    u.commands.lock().unwrap().push_back(cmd);
    post(&u.tray, WM_ISLAND_CMD, 0);
}

fn fade_overlay_on_takeover() {
    let Some(u) = UI.get() else { return };
    let now = monotonic();
    let had_hud = {
        let mut s = u.shown.lock().unwrap();
        let active = s.ring.is_some() || s.target_box.is_some();
        if active && s.hud_fade_until.is_none() {
            s.hud_fade_until = Some(now + TAKEOVER_FADE_SECS);
        }
        active
    };
    if had_hud {
        post(&u.overlay, WM_SHOWN, 0);
    }
}

fn clear_bubble() {
    let Some(u) = UI.get() else { return };
    let cleared = {
        let mut s = u.shown.lock().unwrap();
        let was = s.bubble.is_active();
        s.bubble.clear();
        was
    };
    if cleared {
        post(&u.overlay, WM_SHOWN, 0);
        island::refresh();
    }
}

/// The overlay: {"status", "label", "ring": [x, y], "box": [x, y, w, h]} in logical units from the top left; {}
/// clears; {"caption"} alone sets the subtitle and leaves the rest as it is; {"chat": {...}} adds to the panel
/// and pops a fade-out HUD bubble when the panel is hidden. From any thread.
pub fn show(what: &Json) {
    let Some(u) = UI.get() else { return };
    let mut auxiliary = false;
    if let Some(line) = what.get("chat").and_then(Value::as_object) {
        auxiliary = true;
        panel::add(line);
        if !panel::shown() {
            if let Some(text) = bubble::reply_text(line) {
                u.shown.lock().unwrap().bubble.show(&text, monotonic());
                post(&u.overlay, WM_SHOWN, 0);
                island::refresh();
            }
        }
    }
    if let Some(status) = what.get("providers").and_then(Value::as_object) {
        auxiliary = true;
        let mut last = u.status.lock().unwrap();
        if last.0 != *status {
            *last = (status.clone(), Arc::new(model_menu::entries(status)));
        }
        drop(last);
        island::refresh();
    }
    if auxiliary && !what.contains_key("ask") {
        return;
    }
    let now = monotonic();
    {
        let mut s = u.shown.lock().unwrap();
        if let Some(ask) = what.get("ask") {
            let next = ApprovalCard::from_value(ask, now);
            if !matches!((&s.approval, &next), (Some(a), Some(b)) if a.same_request(b)) {
                s.target_box = None;
            }
            ApprovalCard::update(&mut s.approval, next);
        }
        if let Some(text) = what.get("caption").and_then(Value::as_str) {
            s.caption = text.to_string();
            s.caption_until = now + CAPTION_STAYS;
            if what.len() == 1 {
                drop(s);
                post(&u.overlay, WM_SHOWN, 0);
                island::refresh();
                return;
            }
        } else if what.is_empty() {
            s.caption.clear();
            s.thinking = false;
            s.thinking_meta = None;
            s.approval = None;
            s.ring = None;
            s.target_box = None;
            s.hud_fade_until = None;
        }

        let status = what.get("status").and_then(Value::as_str).unwrap_or("");
        let label = what.get("label").and_then(Value::as_str).unwrap_or("");
        let state = what.get("state").and_then(Value::as_str).unwrap_or("");

        // Thinking state with structured meta (`effort`, `fast`, `step`).
        if state == "Thinking" {
            s.thinking = true;
            if let Some(meta_val) = what.get("meta") {
                s.thinking_meta = ThinkingMeta::from_value(meta_val);
            }
        } else if !state.is_empty() || what.is_empty() {
            s.thinking = false;
            if let Some(meta_val) = what.get("meta") {
                s.thinking_meta = ThinkingMeta::from_value(meta_val);
            } else if CoreState::idle(state) {
                s.thinking_meta = None;
            }
        }

        s.line = if CoreState::idle(state) && label.is_empty() {
            String::new()
        } else {
            [status, label]
                .iter()
                .filter(|t| !t.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(&lang::tr(": ", &[]))
        };
        let acting = CoreState::acts(state) || s.thinking || s.approval.is_some();
        s.line_until = if !s.line.is_empty() && !acting {
            Some(now + LINE_STAYS)
        } else {
            None
        };
        let num = |k: &str| {
            what.get(k)
                .and_then(Value::as_array)
                .map_or(vec![], |a| a.iter().filter_map(Value::as_f64).collect::<Vec<f64>>())
        };
        let (ring_v, boxed) = (num("ring"), num("box"));
        s.hud_fade_until = None;
        if boxed.len() == 4 && boxed[2] > 0.0 && boxed[3] > 0.0 {
            s.target_box = Some([boxed[0], boxed[1], boxed[2], boxed[3]]);
            s.box_until = if s.approval.is_some() { f64::INFINITY } else { now + BOX_STAYS };
        } else if s.approval.is_none() {
            s.target_box = None;
        }
        if ring_v.len() == 2 {
            s.ring = Some((ring_v[0], ring_v[1]));
            s.ring_started = now;
            s.ring_until = now + RING_STAYS;
        } else if boxed.len() == 4 && s.approval.is_none() {
            s.ring = Some((boxed[0] + boxed[2] / 2.0, boxed[1] + boxed[3] / 2.0));
            s.ring_started = now;
            s.ring_until = now + RING_STAYS;
        } else {
            s.ring = None;
        }
    }
    post(&u.overlay, WM_SHOWN, 0);
    island::refresh();
}

fn caption(text: &str) {
    let mut m = Json::new();
    m.insert("caption".into(), json!(text));
    show(&m);
}

// ------------------------------------------------------------------ drawing

/// An expanding anti-aliased click ripple ring round `(cx, cy)` with configurable color and alpha.
fn ring(
    canvas: &mut [u8],
    cw: i32,
    ch: i32,
    cx: f64,
    cy: f64,
    radius: f64,
    width: f64,
    col: (u8, u8, u8),
    alpha: f64,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.005 {
        return;
    }
    let reach = (radius + width) as i32 + 2;
    for y in (cy as i32 - reach).max(0)..(cy as i32 + reach).min(ch) {
        for x in (cx as i32 - reach).max(0)..(cx as i32 + reach).min(cw) {
            let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
            let a = (width / 2.0 + 0.5 - (d - radius).abs()).clamp(0.0, 1.0) * alpha;
            if a > 0.0 {
                let o = ((y * cw + x) * 4) as usize;
                let inv = 1.0 - a;
                canvas[o] = (col.2 as f64 * a + canvas[o] as f64 * inv).round() as u8;
                canvas[o + 1] = (col.1 as f64 * a + canvas[o + 1] as f64 * inv).round() as u8;
                canvas[o + 2] = (col.0 as f64 * a + canvas[o + 2] as f64 * inv).round() as u8;
                canvas[o + 3] = (255.0 * a + canvas[o + 3] as f64 * inv).round() as u8;
            }
        }
    }
}

thread_local! {
    static CANVAS: RefCell<Option<Dib>> = const { RefCell::new(None) };
    static OVERLAY_TIMER_MS: Cell<Option<u32>> = const { Cell::new(None) };
    static OVERLAY_WAS_EMPTY: Cell<bool> = const { Cell::new(true) };
    static HOTKEYS: RefCell<Option<HotkeyManager>> = const { RefCell::new(None) };
    static TALK: RefCell<TalkPress> = RefCell::new(TalkPress::default());
    static EDITING_HOTKEY: Cell<bool> = const { Cell::new(false) };
}

/// Event-driven overlay timer: stops the timer completely (`None`) when the screen HUD is empty,
/// eliminating idle full-screen repaints and saving ~16MB/frame of memory bandwidth.
fn schedule_overlay_timer(hwnd: HWND, next_ms: Option<u32>) {
    OVERLAY_TIMER_MS.with(|cur| {
        if cur.get() == next_ms {
            return;
        }
        cur.set(next_ms);
        unsafe {
            match next_ms {
                Some(ms) => {
                    SetTimer(Some(hwnd), OVERLAY_TIMER, ms.max(16), None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), OVERLAY_TIMER);
                }
            }
        }
    });
}

fn island_snapshot(now: f64, hub_open: bool) -> island::IslandSnapshot {
    let u = ui();
    let (line, line_until, caption, reply, reply_needs_fast_timer, thinking, thinking_meta, approval) = {
        let mut sh = u.shown.lock().unwrap();
        if sh.line_until.map_or(false, |t| now >= t) {
            sh.line.clear();
            sh.line_until = None;
        }
        if now >= sh.caption_until {
            sh.caption.clear();
        }
        if panel::shown() {
            sh.bubble.clear();
        }
        let bf = sh.bubble.sample(now);
        let fast = sh.bubble.needs_fast_timer(now) || sh.bubble.needs_progress_animation(now);
        (
            sh.line.clone(),
            sh.line_until,
            sh.caption.clone(),
            bf,
            fast,
            sh.thinking,
            sh.thinking_meta.clone(),
            sh.approval.clone(),
        )
    };
    let (connected, listening, always, acting, loudness) = match u.agent.get() {
        Some(agent) => {
            let s = agent.menu_state();
            let loud = if s.hears() && s.connected {
                agent.loudness.now()
            } else {
                0.0
            };
            let confirm = s.always && u.confirming_always.load(Ordering::Relaxed);
            (s.connected, s.listening || confirm, s.always, s.acting(), loud)
        }
        None => (false, false, false, false, 0.0),
    };
    let hub = hub_open.then(|| {
        let (
            mouse_guard,
            hotkeys,
            asr_backend,
            custom_stt_url,
            custom_stt_model,
            custom_stt_key,
            qwen_idle_policy,
            qwen_idle_mins,
        ) = {
            let st = u.settings.lock().unwrap();
            (
                st.mouse_guard,
                st.hotkeys.clone(),
                st.asr_backend,
                st.custom_stt_url.clone(),
                st.custom_stt_model.clone(),
                st.custom_stt_key.clone(),
                st.qwen_idle_policy,
                st.qwen_idle_mins,
            )
        };
        let providers = u.status.lock().unwrap();
        let mut snap = HubSnapshot::from_cached(
            &providers.0, providers.1.clone(), connected, always, listening, mouse_guard, hotkeys, panel::shown(),
        );
        snap.asr_backend = asr_backend;
        snap.custom_stt_url = custom_stt_url;
        snap.custom_stt_model = custom_stt_model;
        snap.custom_stt_key = custom_stt_key;
        snap.qwen_idle_policy = qwen_idle_policy;
        snap.qwen_directml = std::env::var_os("SKYVOX_QWEN_DIRECTML").is_some();
        snap.qwen_idle_mins = qwen_idle_mins;
        snap.update_available = u.update_available.lock().unwrap().clone();
        snap.island_shown = island::enabled();
        let active = super::hotkey::bindings();
        snap.available = HotkeyAction::ALL.map(|a| hook_active() && active.get(a).is_some());
        snap.available_alt = HotkeyAction::ALL.map(|a| {
            snap.hotkeys.get_slot(a, HotkeySlot::Secondary).trim().is_empty()
                || (hook_active() && active.get_slot(a, HotkeySlot::Secondary).is_some())
        });
        snap
    });
    island::IslandSnapshot {
        connected,
        listening,
        always,
        acting,
        thinking,
        thinking_meta,
        loudness,
        line,
        line_until,
        caption,
        reply,
        reply_needs_fast_timer,
        approval,
        hub,
    }
}

/// Event-driven screen-space HUD renderer (2dp target frame, click ripple ring,
/// amber approval highlight, 80ms takeover fade-out; completely silent with timer killed when idle).
fn render(hwnd: HWND) {
    let u = ui();
    let now = monotonic();
    let (w, h) = pixels();
    let s = scale();
    let island_active = island::shown();

    let (line, ring_info, target_box, approval_active, hud_alpha, cap, bubble_frame, next_ms) = {
        let mut sh = u.shown.lock().unwrap();
        let mut fade_alpha = 1.0;
        let mut animating_hud = false;

        if let Some(fade_end) = sh.hud_fade_until {
            let rem = fade_end - now;
            if rem <= 0.0 {
                sh.ring = None;
                sh.target_box = None;
                sh.hud_fade_until = None;
                fade_alpha = 0.0;
            } else {
                fade_alpha = (rem / TAKEOVER_FADE_SECS).clamp(0.0, 1.0);
                animating_hud = true;
            }
        }
        if now >= sh.ring_until {
            sh.ring = None;
        }
        if now >= sh.box_until {
            sh.target_box = None;
        }

        let ring_info = sh.ring.map(|(x, y)| {
            let prog = ((now - sh.ring_started) / RING_STAYS).clamp(0.0, 1.0);
            animating_hud = true;
            (x, y, prog)
        });
        let target_box = sh.target_box;
        let approval_active = sh.approval.is_some();

        let (line, cap, bf, fallback_next) = if island_active || island::suppressed() {
            // Dynamic Island owns status, captions, and reply card; overlay only draws target box & click ring.
            (String::new(), String::new(), None, None)
        } else {
            if sh.line_until.map_or(false, |t| now >= t) {
                sh.line.clear();
                sh.line_until = None;
            }
            if now >= sh.caption_until {
                sh.caption.clear();
            }
            if panel::shown() {
                sh.bubble.clear();
            }
            let bf = sh.bubble.sample(now);
            let mut due_ms: Option<u32> = None;
            let mut push_due = |sec: f64| {
                if sec > 0.0 {
                    let ms = (sec * 1000.0).ceil() as u32;
                    due_ms = Some(due_ms.map_or(ms, |cur| cur.min(ms)));
                }
            };
            if sh.bubble.needs_fast_timer(now) {
                push_due(0.033);
            } else if let Some(u_t) = sh.bubble.until() {
                push_due((u_t - now - bubble::FADE_DURATION).max(0.05));
            }
            if let Some(lt) = sh.line_until {
                push_due(lt - now);
            }
            if !sh.caption.is_empty() {
                push_due(sh.caption_until - now);
            }
            (sh.line.clone(), sh.caption.clone(), bf, due_ms)
        };

        let mut next_ms = fallback_next;
        if animating_hud {
            next_ms = Some(OVERLAY_ANIM_MS);
        } else if target_box.is_some() && sh.box_until.is_finite() {
            let ms = ((sh.box_until - now).max(0.05) * 1000.0).ceil() as u32;
            next_ms = Some(next_ms.map_or(ms, |cur| cur.min(ms)));
        }
        (line, ring_info, target_box, approval_active, fade_alpha, cap, bf, next_ms)
    };

    schedule_overlay_timer(hwnd, next_ms);

    let is_empty = line.is_empty()
        && ring_info.is_none()
        && target_box.is_none()
        && cap.is_empty()
        && bubble_frame.is_none();

    // Avoid reallocating/repainting a 16MB full-screen bitmap if the screen HUD was already clear.
    if is_empty && OVERLAY_WAS_EMPTY.with(|f| f.get()) {
        return;
    }
    OVERLAY_WAS_EMPTY.with(|f| f.set(is_empty));

    CANVAS.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map_or(true, |d| d.w != w || d.h != h) {
            *c = None;
            *c = Dib::new(w, h).ok();
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, w, h, SWP_NOACTIVATE);
            }
        }
        let Some(d) = c.as_ref() else { return };
        let px = d.pixels();
        px.fill(0);
        let k = |v: f64| (v * s).round() as i32;
        if !line.is_empty() {
            let size = k(16.0);
            let mut text = format!("[ SYS ]  {}", crate::island::ascii::rebrand(&line));
            while text_width(&text, size) > w * 4 / 5 && text.chars().count() > 2 {
                text = text.chars().take(text.chars().count() - 2).collect::<String>() + "…";
                text = text.replacen("……", "…", 1);
            }
            if let Some(l) = lettered(&text, size, (k(12.0), k(6.0))) {
                lay(px, w, h, &l, (w - l.w) / 2, k(36.0), k(2.0));
            }
        }
        let mut caption_top: Option<i32> = None;
        if !cap.is_empty() {
            let size = k(22.0);
            let mut text = cap.clone();
            let mut cut = false;
            while text_width(&text, size) > w * 3 / 4 && text.chars().count() > 1 {
                text = text.chars().skip(2).collect();
                cut = true;
            }
            if cut {
                text = format!("…{text}");
            }
            if let Some(l) = lettered(&format!(">_  {text}"), size, (k(16.0), k(8.0))) {
                let y = h - k(90.0) - l.h;
                caption_top = Some(y);
                lay(px, w, h, &l, (w - l.w) / 2, y, k(2.0));
            }
        }
        if let Some(bf) = bubble_frame {
            let max_text_w = (w * 3 / 5).min(k(560.0)).max(k(180.0));
            let font_px = k(16.0);
            if let Some(words) = Gdi.wrapped(&bf.text, font_px, max_text_w, false) {
                let (padx, pady) = (k(16.0), k(10.0));
                let bw = words.w.max(k(98.0)) + padx * 2;
                let head = k(24.0);
                let bh = words.h + pady * 2 + head;
                let bx = (w - bw) / 2;
                let by = match caption_top {
                    Some(cap_y) => (cap_y - k(14.0) - bh).max(k(72.0)),
                    None => (h - k(90.0) - bh).max(k(72.0)),
                };
                fill(px, w, h, (bx, by, bw, bh), k(2.0), BG_OBSIDIAN, 0.98 * bf.alpha);
                if let Some(tag) = Gdi.mono("[ SKYVOX ]", k(14.0)) {
                    tint_alpha(px, w, h, &tag, bx + padx, by + pady, ACCENT_THINK, bf.alpha);
                }
                tint_alpha(px, w, h, &words, bx + padx, by + pady + head, TEXT_PRIMARY, bf.alpha);
            }
        }

        let hud_col = if approval_active { ACCENT_APPROVE } else { ACCENT_THINK };
        // Dark keyline under the signal stays visible on white pages.
        if let Some([bx, by, bw, bh]) = target_box {
            let rx = k(bx);
            let ry = k(by);
            let rw = k(bw).max(4);
            let rh = k(bh).max(4);
            let rad = 0;
            stroke(px, w, h, (rx - 1, ry - 1, rw + 2, rh + 2), rad, (3.5 * s).max(2.5), BG_OBSIDIAN, 0.78 * hud_alpha);
            fill(px, w, h, (rx, ry, rw, rh), rad, hud_col, 0.08 * hud_alpha);
            stroke(px, w, h, (rx, ry, rw, rh), rad, (2.0 * s).max(1.5), hud_col, 0.92 * hud_alpha);
            if rw >= k(76.0) && ry >= k(22.0) {
                let label = if approval_active { "[ ! GUARD ]" } else { "[ TARGET ]" };
                if let Some(tag) = Gdi.mono(label, k(12.0)) {
                    fill(px, w, h, (rx, ry - tag.h - k(4.0), tag.w + k(10.0), tag.h + k(4.0)), 0,
                        BG_OBSIDIAN, 0.98 * hud_alpha);
                    tint_alpha(px, w, h, &tag, rx + k(5.0), ry - tag.h - k(2.0), hud_col, hud_alpha);
                }
            }
        }
        // Expanding click ripple ring
        if let Some((x, y, prog)) = ring_info {
            let eased = 1.0 - (1.0 - prog).powi(3);
            let rad = (9.0 + 17.0 * eased) * s;
            let ring_a = (1.0 - prog).powf(1.2) * 0.92 * hud_alpha;
            ring(px, w, h, x * s, y * s, rad, (2.4 * s).max(1.5), hud_col, ring_a);
        }
        put(hwnd, d, (0, 0));
    });
}

// ------------------------------------------------------------------ the tray icon

const SKYVOX_ICO: &[u8] = include_bytes!("../../../../assets/skyvox.ico");

/// Load the closest-size frame from the embedded SkyVox V2 `.ico` (16..256 px).
fn skyvox_tray_icon(size: i32) -> Option<HICON> {
    if SKYVOX_ICO.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([SKYVOX_ICO[4], SKYVOX_ICO[5]]) as usize;
    if count == 0 || SKYVOX_ICO.len() < 6 + count * 16 {
        return None;
    }
    let target = size.clamp(16, 256);
    let mut best: Option<(i32, usize, usize)> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        let w = match SKYVOX_ICO[off] {
            0 => 256,
            v => v as i32,
        };
        let bytes_len = u32::from_le_bytes([
            SKYVOX_ICO[off + 8],
            SKYVOX_ICO[off + 9],
            SKYVOX_ICO[off + 10],
            SKYVOX_ICO[off + 11],
        ]) as usize;
        let data_off = u32::from_le_bytes([
            SKYVOX_ICO[off + 12],
            SKYVOX_ICO[off + 13],
            SKYVOX_ICO[off + 14],
            SKYVOX_ICO[off + 15],
        ]) as usize;
        if bytes_len == 0 || data_off.saturating_add(bytes_len) > SKYVOX_ICO.len() {
            continue;
        }
        // Prefer exact match, else smallest frame >= target, else largest available.
        let score = if w == target {
            0
        } else if w > target {
            w - target
        } else {
            1000 + (target - w)
        };
        if best.map_or(true, |(b_score, _, _)| score < b_score) {
            best = Some((score, data_off, bytes_len));
        }
    }
    let (_, data_off, bytes_len) = best?;
    let frame = &SKYVOX_ICO[data_off..data_off + bytes_len];
    let h = unsafe {
        CreateIconFromResourceEx(frame, true, 0x0003_0000, target, target, LR_DEFAULTCOLOR)
    }
    .ok()?;
    (!h.is_invalid()).then_some(h)
}

/// Process-cached small and big SkyVox V2 icons (`ICON_SMALL` / `ICON_BIG`) decoded from `assets/skyvox.ico`.
fn cached_window_icons() -> (Option<HICON>, Option<HICON>) {
    static ICONS: OnceLock<(isize, isize)> = OnceLock::new();
    let &(small, big) = ICONS.get_or_init(|| {
        let dpi = (scale() * 96.0).round() as u32;
        let sm_sz = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.max(16);
        let lg_sz = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) }.max(32);
        let sm = skyvox_tray_icon(sm_sz).map_or(0, |h| h.0 as isize);
        let lg = skyvox_tray_icon(lg_sz).map_or(0, |h| h.0 as isize);
        (sm, lg)
    });
    (
        (small != 0).then(|| HICON(small as *mut _)),
        (big != 0).then(|| HICON(big as *mut _)),
    )
}

pub(crate) fn app_icon_big() -> Option<HICON> {
    cached_window_icons().1
}

/// Attaches the embedded SkyVox V2 icon to a Win32 window for titlebar, taskbar and Alt+Tab parity.
pub(crate) fn apply_window_icon(hwnd: HWND) {
    let (small, big) = cached_window_icons();
    unsafe {
        if let Some(h) = small {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(h.0 as isize)));
        }
        if let Some(h) = big {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(h.0 as isize)));
        }
    }
}

/// An icon of `n` by `n` pixels, BGRA with the colour not multiplied by the alpha.
fn icon(px: &[u8], n: i32) -> HICON {
    unsafe {
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: n,
            biHeight: -n,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return HICON::default();
        };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
        let mask = CreateBitmap(n, n, 1, 1, None);
        let ii = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let h = CreateIconIndirect(&ii).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        h
    }
}

fn wide<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (i, u) in text.encode_utf16().take(N - 1).enumerate() {
        out[i] = u;
    }
    out
}

/// Whether the user has the taskbar light (Settings, Personalisation, Colours).
fn light_taskbar() -> bool {
    let (mut light, mut size) = (0u32, std::mem::size_of::<u32>() as u32);
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    read.is_ok() && light != 0
}

/// Whether the user has Windows show no animations (Settings, Accessibility, Visual effects).
fn less_motion() -> bool {
    let mut moves = TRUE;
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut moves as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && !moves.as_bool()
}

/// How loud the user is; None while no core hears them, and the mark rests.
fn heard(agent: &Agent) -> Option<f64> {
    let s = agent.menu_state();
    (s.hears() && s.connected).then(|| agent.loudness.now())
}

/// The tray icon as the taskbar has it.
struct Tray {
    mark: TrayMark,
    look: Look,
    icon: HICON,
    icon_size: i32,
    due: f64,                       // when the mark is looked at next
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

impl Tray {
    /// The mark as it stands now, handed to the taskbar when it looks different or its words (`tip`) are to change, and
    /// looked at again when it next may look different.
    fn show(&mut self, hwnd: HWND, how: NOTIFY_ICON_MESSAGE, tip: Option<&str>, heard: Option<f64>) {
        let mut made: Option<HICON> = None;
        let mut used_brand_icon = false;
        if self.icon.is_invalid() || self.icon_size != self.look.size {
            if let Some(h) = skyvox_tray_icon(self.look.size) {
                made = Some(h);
                self.icon_size = self.look.size;
                used_brand_icon = true;
            }
        } else {
            used_brand_icon = true;
        }

        if used_brand_icon {
            self.due = f64::INFINITY;
            unsafe {
                let _ = KillTimer(Some(hwnd), MOVE);
            }
        } else {
            let now = monotonic();
            made = self.mark.step(now, self.look, heard).map(|px| icon(px, self.look.size));
            let rest = heard.map(|_| self.mark.rest(now));
            self.due = rest.map_or(f64::INFINITY, |r| now + r);
            unsafe {
                match rest {
                    Some(r) => {
                        SetTimer(Some(hwnd), MOVE, (r * 1000.0) as u32, None);
                    }
                    None => {
                        let _ = KillTimer(Some(hwnd), MOVE);
                    }
                }
            }
        }
        if made.is_none() && tip.is_none() {
            return;
        }
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | if tip.is_some() { NIF_TIP } else { NOTIFY_ICON_DATA_FLAGS(0) },
            uCallbackMessage: WM_TRAY,
            hIcon: made.unwrap_or(self.icon),
            szTip: wide(tip.unwrap_or("")),
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(how, &data);
        }
        if let Some(new) = made {
            let old = std::mem::replace(&mut self.icon, new);
            if !old.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(old);
                }
            }
        }
    }
}

/// How to be heard and not, said in the conversation once a core first listens: with no microphone, or a core that takes
/// only what is typed, nothing is heard.
fn said_how() {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        let mut line = Json::new();
        for (k, v) in [("who", "note"), ("tone", "tip"), ("text", hint().as_str())] {
            line.insert(k.into(), json!(v));
        }
        panel::add(&line);
    }
}

/// The tray icon and its words as things stand, added or shown anew.
fn tray(hwnd: HWND, add: bool) {
    let Some(agent) = ui().agent.get() else { return };
    let s = agent.menu_state();
    if s.connected {
        said_how();
    }
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, (scale() * 96.0) as u32) }.max(16);
    let look = Look { size, light: light_taskbar(), connected: s.connected, still: less_motion() };
    TRAY.with(|t| match t.try_borrow_mut() {
        Ok(mut t) => {
            let t = t.get_or_insert_with(|| Tray {
                mark: TrayMark::new((epoch() * 1e6) as u64),
                look,
                icon: HICON::default(),
                icon_size: 0,
                due: f64::INFINITY,
            });
            t.look = look;
            let tip = if lang::code() == "zh" {
                format!("SkyVox：{}", s.line())
            } else {
                format!("SkyVox: {}", s.line())
            };
            t.show(hwnd, if add { NIM_ADD } else { NIM_MODIFY }, Some(&tip), heard(agent));
        }
        // Come in while the taskbar takes an icon (a message sent to this window is handled then): done after it.
        Err(_) => post(&ui().tray, WM_REFRESH, 0),
    });
}

/// The mark looked at again: when it is due, or at a voice while it keeps still until its next glance.
fn moved(hwnd: HWND, voice: bool) {
    let Some(agent) = ui().agent.get() else { return };
    TRAY.with(|t| {
        if let Some(t) = t.try_borrow_mut().ok().as_mut().and_then(|t| t.as_mut()) {
            if !voice || t.due - monotonic() > 1.0 / pose::FPS {
                t.show(hwnd, NIM_MODIFY, None, heard(agent));
            }
        }
    });
}

fn key_names() -> String {
    let codes = ui().settings.lock().unwrap().trigger.clone();
    codes.iter().map(|&c| keys::display_name(c)).collect::<Vec<_>>().join(&lang::tr(" or ", &[]))
}

fn listen_hotkey_label() -> Option<String> {
    if !hook_active() { return None; }
    HOTKEYS.with(|hk| {
        hk.borrow()
            .as_ref()
            .and_then(|m| m.current(HotkeyAction::Listen))
            .map(|s| s.format())
    })
}

/// How to be heard and not, as things stand: with the trigger key when --keys is enabled, else the global
/// listen hotkey (when registered) or the tray icon.
fn hint() -> String {
    let always = ui().agent.get().map_or(true, |a| a.ear.always());
    if keys_watched() {
        return match always {
            true => lang::tr("Listening all the time; tap {keys} to stop listening", &[("keys", &key_names())]),
            false => lang::tr(
                "Tap {keys} to start speaking and again to stop, twice quickly to be heard all the time",
                &[("keys", &key_names())],
            ),
        };
    }
    if let Some(hk) = listen_hotkey_label() {
        return match always {
            true => lang::tr(
                "Listening all the time; press {keys} or click the tray icon to stop listening",
                &[("keys", &hk)],
            ),
            false => lang::tr(
                "Tap {keys} to toggle listening or hold to talk",
                &[("keys", &hk)],
            ),
        };
    }
    match always {
        // Windows 11 keeps a new icon behind the ^ until the user takes it out
        true => lang::tr("Listening all the time; click the tray icon (behind the ^ if it is not there) to stop listening", &[]),
        false => lang::tr("Click the tray icon (behind the ^ if it is not there) to start speaking and again to stop, twice quickly to be heard all the time", &[]),
    }
}

/// Whether the user is heard for this request, said on the screen.
fn said_listening(agent: &Agent) {
    let s = agent.menu_state();
    let stop = if keys_watched() {
        lang::tr("tap {keys} again to stop", &[("keys", &key_names())])
    } else if let Some(hk) = listen_hotkey_label() {
        lang::tr("press {keys} again to stop", &[("keys", &hk)])
    } else {
        lang::tr("click the tray icon again to stop", &[])
    };
    caption(&if !s.listening {
        String::new()
    } else if s.connected {
        lang::tr("Listening… ({stop})", &[("stop", &stop)])
    } else {
        lang::tr("Core not connected; nothing said is heard", &[])
    });
}

fn listen(on: bool) {
    let Some(agent) = ui().agent.get() else { return };
    agent.ear.set_listening(on);
    said_listening(agent);
}

/// The user chose to be heard all the time, or not to be: kept for the next start and said on the screen.
fn chose_always(on: bool) {
    set(|s| s.always = Some(on));
    let text = if !on {
        lang::tr("Always listening: off", &[])
    } else if keys_watched() {
        lang::tr("Always listening: on (tap {keys} to turn it off)", &[("keys", &key_names())])
    } else if let Some(hk) = listen_hotkey_label() {
        lang::tr("Always listening: on (press {keys} to turn it off)", &[("keys", &hk)])
    } else {
        lang::tr("Always listening: on (click the tray icon to turn it off)", &[])
    };
    caption(&text);
}

/// The trigger key tapped, global listen hotkey pressed, or tray icon clicked, once or twice quickly.
fn tapped(twice: bool) {
    cancel_talk();
    let Some(agent) = ui().agent.get() else { return };
    match agent.ear.tapped(twice) {
        Some(always) => chose_always(always),
        None => said_listening(agent),
    }
}

fn set_keys(codes: Vec<u16>) {
    ui().trigger.lock().unwrap().codes = codes.iter().copied().collect();
    set(|s| s.trigger = codes);
    caption(&lang::tr("Shortcut: {keys}", &[("keys", &key_names())]));
}

fn set_panel_shown(on: bool) {
    if on {
        clear_bubble();
    }
    panel::show(on);
    set(|s| s.panel = Some(on));
    island::refresh();
}

fn set_island_shown(on: bool) {
    island::show(on);
    set(|s| s.island = Some(on));
    post(&ui().overlay, WM_SHOWN, 0);
}

fn emergency_stop() {
    cancel_talk();
    let u = ui();
    u.takeover.bump();
    u.input.release_all();
    listen(false);
    fade_overlay_on_takeover();
    if let Some(agent) = u.agent.get() {
        agent.hand.escaped(monotonic());
    }
    caption(&lang::tr("Stopped", &[]));
}

fn submit_typed(text: String) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(agent) = ui().agent.get() {
        if let Value::Object(ev) = json!({"kind": "typed", "text": trimmed}) {
            agent.inbox.post(ev);
        }
    }
}

fn answer_approval(card: ApprovalCard, yes: bool) {
    {
        let mut sh = ui().shown.lock().unwrap();
        if !ApprovalCard::consume(&mut sh.approval, &card) {
            return;
        }
        sh.target_box = None;
    }
    if let Some(agent) = ui().agent.get() {
        agent.inbox.post(card.answer_event(yes));
    }
    post(&ui().overlay, WM_SHOWN, 0);
    island::refresh();
}

fn handle_hub_action(action: HubAction) {
    let u = ui();
    match action {
        HubAction::Close | HubAction::Navigate(_) | HubAction::ResetPosition => {}
        HubAction::SetAsrBackend(backend) => {
            set_asr_backend(backend);
            island::refresh();
        }
        HubAction::ConfigureCustomStt => {
            configure_custom_stt(false);
            island::refresh();
        }
        HubAction::SetQwenIdlePolicy(policy) => {
            set_qwen_idle_policy(policy);
            island::refresh();
        }
        HubAction::CycleQwenIdleMins => {
            cycle_qwen_idle_mins();
            island::refresh();
        }
        HubAction::ToggleIsland => set_island_shown(!island::enabled()),
        HubAction::CheckUpdate => trigger_update_or_check(),
        HubAction::ResetHotkeys => { reset_hotkeys(); island::refresh(); }
        HubAction::PostInbox(ev) => {
            // Optimistically mirror reasoning/speed into local provider status for instant Hub feedback.
            if let Some(set_obj) = ev.get("set").and_then(Value::as_object) {
                let mut status = u.status.lock().unwrap();
                let st = &mut status.0;
                if let Some(r) = set_obj.get("reasoning").cloned() {
                    st.insert("reasoning".into(), r);
                }
                if let Some(sp) = set_obj.get("speed").cloned() {
                    st.insert("speed".into(), sp);
                }
                status.1 = Arc::new(model_menu::entries(st));
            }
            if let Some(agent) = u.agent.get() {
                agent.inbox.post(ev);
            }
            island::refresh();
        }
        HubAction::ToggleAlways => toggle_always(),
        HubAction::SetMouseGuard(mode) => {
            set_mouse_guard(mode);
            island::refresh();
        }
        HubAction::EditHotkey(act) => {
            edit_hotkey_slot(act, HotkeySlot::Primary);
            island::refresh();
        }
        HubAction::EditHotkeyAlt(act) => {
            edit_hotkey_slot(act, HotkeySlot::Secondary);
            island::refresh();
        }
        HubAction::OpenQuickInput => {
            quick::open();
        }
        HubAction::TogglePanel => {
            set_panel_shown(!panel::shown());
        }
        HubAction::Quit => {
            crate::place::log("quit from the control center");
            cleanup_before_exit();
            std::process::exit(0);
        }
    }
}

fn drain_island_commands() {
    let cmds: Vec<UiCommand> = {
        let mut q = ui().commands.lock().unwrap();
        q.drain(..).collect()
    };
    for cmd in cmds {
        match cmd {
            UiCommand::MicTap(twice) => tapped(twice),
            UiCommand::Stop => emergency_stop(),
            UiCommand::MenuAt(x, y) => {
                menu_at(HWND(ui().tray.load(Ordering::Relaxed) as *mut _), Some((x, y)));
            }
            UiCommand::Placed(pos) => set(|s| s.island_pos = pos),
            UiCommand::AnswerApproval(id, yes) => answer_approval(id, yes),
            UiCommand::HubAction(act) => handle_hub_action(act),
            UiCommand::Model(choice) => {
                if let Some(agent) = ui().agent.get() { act(agent, &choice); }
                island::refresh();
            }
            UiCommand::ReplyHover(paused) => {
                ui().shown.lock().unwrap().bubble.set_paused(paused, monotonic());
                island::refresh();
            }
        }
    }
}

fn set_mouse_guard(mode: MouseGuard) {
    ui().motion.lock().unwrap().set_mode(mode);
    set(|s| s.mouse_guard = mode);
    let label = match mode {
        MouseGuard::Relaxed => lang::tr("Relaxed", &[]),
        MouseGuard::ClickOnly => lang::tr("Click or key only", &[]),
        MouseGuard::Strict => lang::tr("Strict", &[]),
    };
    caption(&lang::tr("Mouse guard: {mode}", &[("mode", &label)]));
}

fn spawn_asr_switcher(backend: AsrBackend, allow_download: bool) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let Some(script) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("Switch-SkyVox-ASR.ps1")))
        .filter(|p| p.is_file())
    else {
        return false;
    };

    for shell in ["pwsh.exe", "powershell.exe"] {
        let mut cmd = std::process::Command::new(shell);
        cmd.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script)
        .args(["-Mode", backend.cli_mode()]);
        if allow_download {
            cmd.arg("-AllowDownload");
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        match cmd.spawn() {
            Ok(_) => {
                crate::place::log(&format!(
                    "spawned {} via {shell} (-Mode {}, allow_download={allow_download})",
                    script.display(),
                    backend.cli_mode()
                ));
                return true;
            }
            Err(e) => {
                crate::place::log(&format!("failed to spawn {shell} for ASR switch: {e}"));
            }
        }
    }
    false
}

fn switch_asr_with_notice(backend: AsrBackend, allow_download: bool) {
    let zh = lang::code() == "zh";
    let status = match (backend, allow_download, zh) {
        (AsrBackend::XAsrStream, true, true) => "正在下载并校验 X-ASR 流式模型…".to_string(),
        (AsrBackend::XAsrStream, true, false) => "Downloading & verifying X-ASR Streaming model…".to_string(),
        (AsrBackend::XAsrOffline, true, true) => "正在下载并校验 X-ASR 离线模型…".to_string(),
        (AsrBackend::XAsrOffline, true, false) => "Downloading & verifying X-ASR Offline model…".to_string(),
        (AsrBackend::Qwen3Torch, true, true) => "正在按需下载 Qwen3-ASR-0.6B GPU 模型…".to_string(),
        (AsrBackend::Qwen3Torch, true, false) => "Downloading Qwen3-ASR-0.6B GPU model…".to_string(),
        (AsrBackend::Qwen3Torch, false, true) => "正在启动 Qwen3 GPU 服务…".to_string(),
        (AsrBackend::Qwen3Torch, false, false) => "Starting Qwen3 GPU service…".to_string(),
        (_, _, true) => format!("正在切换语音后端：{}…", backend.label()),
        (_, _, false) => format!("Switching speech backend: {}…", backend.label()),
    };
    if spawn_asr_switcher(backend, allow_download) {
        caption(&status);
    } else {
        let fallback = if zh {
            format!("已保存语音后端：{}，重启后生效", backend.label())
        } else {
            format!("Saved speech backend: {} (takes effect after restart)", backend.label())
        };
        caption(&fallback);
    }
}

fn updater_script_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let script = exe.parent()?.join("Update-SkyVox.ps1");
    script.is_file().then_some(script)
}

fn spawn_update_check(silent: bool) {
    let u = ui();
    if u.update_checking.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        struct ResetCheck;
        impl Drop for ResetCheck {
            fn drop(&mut self) {
                ui().update_checking.store(false, Ordering::Release);
            }
        }
        let _guard = ResetCheck;
        if silent {
            std::thread::sleep(Duration::from_secs(4));
        }
        let Some(script) = updater_script_path() else {
            if !silent {
                let zh = lang::code() == "zh";
                caption(if zh {
                    "未找到更新脚本 Update-SkyVox.ps1"
                } else {
                    "Update-SkyVox.ps1 not found"
                });
            }
            return;
        };
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let current = env!("CARGO_PKG_VERSION");
        let mut out = None;
        for shell in ["pwsh.exe", "powershell.exe"] {
            if let Ok(o) = std::process::Command::new(shell)
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
                .arg(&script)
                .args(["-CheckOnly", "-CurrentVersion", current])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if o.status.success() {
                    out = Some(String::from_utf8_lossy(&o.stdout).trim().to_string());
                    break;
                }
            }
        }
        let zh = lang::code() == "zh";
        let Some(raw) = out else {
            if !silent {
                caption(if zh { "检查更新失败，请检查网络连接" } else { "Update check failed" });
            }
            return;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            if !silent {
                caption(if zh { "当前已是最新版本" } else { "SkyVox is up to date" });
            }
            return;
        };
        let has_update = val.get("has_update").and_then(Value::as_bool).unwrap_or(false);
        let latest = val.get("latest").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if has_update && !latest.is_empty() {
            *ui().update_available.lock().unwrap() = Some(latest.clone());
            island::refresh();
            caption(&if zh {
                format!("发现新版本 {latest}（控制中心→更多设置可一键升级）")
            } else {
                format!("Update {latest} available in More settings")
            });
        } else {
            *ui().update_available.lock().unwrap() = None;
            island::refresh();
            if !silent {
                caption(&if zh {
                    format!("当前已是最新版本 (v{current})")
                } else {
                    format!("SkyVox v{current} is up to date")
                });
            }
        }
    });
}

fn spawn_update_apply(version: &str) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let Some(script) = updater_script_path() else {
        return false;
    };
    for shell in ["pwsh.exe", "powershell.exe"] {
        let mut cmd = std::process::Command::new(shell);
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
            .arg(&script)
            .args(["-Apply", "-CurrentVersion", env!("CARGO_PKG_VERSION")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        if cmd.spawn().is_ok() {
            crate::place::log(&format!("spawned update apply to {version} via {shell}"));
            return true;
        }
    }
    false
}

fn trigger_update_or_check() {
    let pending = ui().update_available.lock().unwrap().clone();
    let zh = lang::code() == "zh";
    if let Some(ver) = pending {
        if spawn_update_apply(&ver) {
            caption(&if zh {
                format!("正在下载并校验升级至 {ver}…")
            } else {
                format!("Downloading and verifying {ver}…")
            });
        } else {
            caption(if zh {
                "未找到更新脚本 Update-SkyVox.ps1"
            } else {
                "Update-SkyVox.ps1 not found"
            });
        }
    } else {
        caption(if zh { "正在检查新版本…" } else { "Checking for updates…" });
        spawn_update_check(false);
    }
}

fn confirm_asr_download(backend: AsrBackend) -> bool {
    let zh = lang::code() == "zh";
    let (heading, note, ok) = match (backend, zh) {
        (AsrBackend::XAsrStream, true) => (
            "按需下载 X-ASR 流式模型",
            "X-ASR 流式 INT8（约 121 MB，0 显存边说边出字）未包含在安装包中。\n确认后将从 GitHub Release 单独下载、校验 SHA-256 并自动切换。",
            "下载并切换",
        ),
        (AsrBackend::XAsrStream, false) => (
            "Download X-ASR Streaming model",
            "X-ASR Streaming INT8 (~121 MB, 0 VRAM live captions) is an optional download.\nConfirm to download from GitHub Releases with SHA-256 verification.",
            "Download",
        ),
        (AsrBackend::XAsrOffline, true) => (
            "下载 X-ASR 离线模型",
            "本机尚未安装 X-ASR 离线 INT8 模型（约 125 MB，0 显存 71ms 双向高精度）。\n确认后将从 GitHub Release 下载、校验 SHA-256 并自动启用。",
            "下载并启用",
        ),
        (AsrBackend::XAsrOffline, false) => (
            "Download X-ASR Offline model",
            "X-ASR Offline INT8 (~125 MB, 0 VRAM 71ms high-accuracy) is not installed locally.\nConfirm to download from GitHub Releases with SHA-256 verification.",
            "Download",
        ),
        (AsrBackend::Qwen3Torch, true) => (
            "按需下载 Qwen3-ASR-0.6B GPU 模型",
            "Qwen3-ASR-0.6B INT8（约 987 MB，本机 GPU 推理）未包含在安装包中。\n确认后将开始下载并校验 SHA-256（支持断点续传与国内镜像），完成后自动切换。",
            "下载并切换",
        ),
        (AsrBackend::Qwen3Torch, false) => (
            "Download Qwen3-ASR-0.6B GPU model",
            "Qwen3-ASR-0.6B INT8 (~987 MB, local GPU) is an optional download.\nConfirm to download with SHA-256 verification and resume support.",
            "Download",
        ),
        (AsrBackend::CustomApi, _) => return true,
    };
    super::ask::confirm(heading, note, ok)
}

fn post_qwen_config(policy: QwenIdlePolicy, mins: u16) -> std::io::Result<bool> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    let port = std::env::var("SKYVOX_QWEN_PORT").ok()
        .and_then(|v| v.parse::<u16>().ok()).filter(|&v| v != 0).unwrap_or(18900);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let body = json!({"idle_policy": policy.as_str(), "idle_mins": mins}).to_string();
    write!(stream, "POST /config HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
    let mut reply = String::new();
    stream.take(4096).read_to_string(&mut reply)?;
    let Some((headers, payload)) = reply.split_once("\r\n\r\n") else { return Ok(false) };
    let data: Value = serde_json::from_str(payload).unwrap_or_default();
    Ok(headers.split_ascii_whitespace().nth(1) == Some("200")
        && data["ok"] == true && data["idle_policy"] == policy.as_str()
        && data["idle_mins"].as_f64() == Some(mins as f64))
}

fn notify_qwen_idle_config(policy: QwenIdlePolicy, mins: u16) {
    // Exactly one sender drains the latest selection, even on rapid clicks.
    static PENDING: Mutex<Option<(QwenIdlePolicy, u16)>> = Mutex::new(None);
    if PENDING.lock().unwrap().replace((policy, mins)).is_some() { return; }
    std::thread::spawn(|| loop {
        let Some((policy, mins)) = *PENDING.lock().unwrap() else { break };
        let applied = matches!(post_qwen_config(policy, mins), Ok(true));
        let mut pending = PENDING.lock().unwrap();
        if *pending == Some((policy, mins)) {
            *pending = None;
            drop(pending);
            if applied {
                caption(&policy.description(mins));
            } else {
                caption(if lang::code() == "zh" { "已保存，未能连接 PyTorch 服务或应用设置" }
                    else { "Saved. Could not apply to the PyTorch server." });
            }
            break;
        }
    });
}

fn set_qwen_idle_policy(policy: QwenIdlePolicy) {
    let mins = ui().settings.lock().unwrap().qwen_idle_mins;
    set(|s| s.qwen_idle_policy = policy);
    notify_qwen_idle_config(policy, mins);
}

fn cycle_qwen_idle_mins() {
    let (policy, current_mins) = {
        let st = ui().settings.lock().unwrap();
        (st.qwen_idle_policy, st.qwen_idle_mins)
    };
    if policy == QwenIdlePolicy::KeepInVram { return; }
    let next_mins = next_qwen_idle_mins(current_mins);
    set(|s| s.qwen_idle_mins = next_mins);
    notify_qwen_idle_config(policy, next_mins);
}

fn set_asr_backend(backend: AsrBackend) {
    let (current, has_custom_url) = {
        let st = ui().settings.lock().unwrap();
        (st.asr_backend, !st.custom_stt_url.trim().is_empty())
    };
    if backend == AsrBackend::CustomApi && !has_custom_url {
        configure_custom_stt(true);
        return;
    }
    let install_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::Path::to_path_buf));
    let ready = crate::settings::asr_model_ready(backend, install_dir.as_deref(), &crate::settings::hf_hub_dir());
    if current == backend && ready {
        return;
    }
    let allow_download = if ready {
        false
    } else {
        if !confirm_asr_download(backend) {
            return;
        }
        true
    };
    set(|s| s.asr_backend = backend);
    switch_asr_with_notice(backend, allow_download);
}

fn configure_custom_stt(activate_on_save: bool) {
    let zh = lang::code() == "zh";
    let (cur_url, cur_model, cur_key, cur_backend) = {
        let st = ui().settings.lock().unwrap();
        (
            st.custom_stt_url.clone(),
            st.custom_stt_model.clone(),
            st.custom_stt_key.clone(),
            st.asr_backend,
        )
    };
    let Some(url_raw) = super::ask::ask(&model_menu::Question {
        heading: if zh { "自定义语音 API 地址" } else { "Custom speech API URL" }.into(),
        note: if zh {
            "例如 https://api.openai.com/v1 或 http://127.0.0.1:8000/v1"
        } else {
            "e.g. https://api.openai.com/v1 or http://127.0.0.1:8000/v1"
        }
        .into(),
        value: cur_url.clone(),
        secret: false,
        choices: vec![],
    }) else {
        return;
    };
    let url = url_raw.trim().to_string();
    if url.is_empty() {
        return;
    }
    let Some(model_raw) = super::ask::ask(&model_menu::Question {
        heading: if zh { "自定义语音模型名（可选）" } else { "Custom speech model (optional)" }.into(),
        note: if zh {
            "例如 whisper-1 或留空沿用服务端默认模型"
        } else {
            "e.g. whisper-1, or leave blank for server default"
        }
        .into(),
        value: cur_model,
        secret: false,
        choices: vec![],
    }) else {
        return;
    };
    let model = model_raw.trim().to_string();
    let key_note = if cur_key.is_empty() {
        if zh {
            "可选，本地免鉴权接口可直接留空"
        } else {
            "Optional; leave empty for local unauthenticated servers"
        }
    } else if zh {
        "已保存密钥；留空保留原密钥，输入新值可覆盖"
    } else {
        "Key saved; leave blank to keep current key, or enter a new one"
    };
    let Some(key_raw) = super::ask::ask(&model_menu::Question {
        heading: if zh { "自定义语音 API Key（可选）" } else { "Custom speech API key (optional)" }.into(),
        note: key_note.into(),
        value: String::new(),
        secret: true,
        choices: vec![],
    }) else {
        return;
    };
    let next_key = if key_raw.trim().is_empty() {
        cur_key
    } else {
        key_raw.trim().to_string()
    };

    let should_activate = activate_on_save || cur_backend == AsrBackend::CustomApi;
    set(|s| {
        s.custom_stt_url = url;
        s.custom_stt_model = model;
        s.custom_stt_key = next_key;
        if should_activate {
            s.asr_backend = AsrBackend::CustomApi;
        }
    });
    if should_activate {
        switch_asr_with_notice(AsrBackend::CustomApi, false);
    } else {
        caption(if zh {
            "已保存自定义语音 API 配置"
        } else {
            "Saved custom speech API configuration"
        });
    }
}

fn hotkey_action_title(action: HotkeyAction) -> String {
    match action {
        HotkeyAction::Listen => lang::tr("Talk", &[]),
        HotkeyAction::AlwaysListen => lang::tr("Always listen", &[]),
        HotkeyAction::Stop => lang::tr("Emergency stop", &[]),
        HotkeyAction::Panel => lang::tr("Show or hide panel", &[]),
        HotkeyAction::Quick => lang::tr("Quick text input", &[]),
    }
}

fn edit_hotkey(action: HotkeyAction) {
    edit_hotkey_slot(action, HotkeySlot::Primary);
}

fn edit_hotkey_slot(action: HotkeyAction, slot: HotkeySlot) {
    if EDITING_HOTKEY.with(|flag| flag.replace(true)) {
        return;
    }
    struct ResetEditing;
    impl Drop for ResetEditing {
        fn drop(&mut self) {
            EDITING_HOTKEY.with(|flag| flag.set(false));
        }
    }
    let _guard = ResetEditing;

    let zh = lang::code() == "zh";
    let old_cfg = ui().settings.lock().unwrap().hotkeys.clone();
    let title = hotkey_action_title(action);
    let (heading, current, default) = match slot {
        HotkeySlot::Primary => (
            lang::tr("Global hotkey for {name}", &[("name", &title)]),
            Some(old_cfg.parsed(action).unwrap_or_else(|_| action.default_spec())),
            Some(action.default_spec()),
        ),
        HotkeySlot::Secondary => (
            if zh {
                format!("{title} · 副快捷键")
            } else {
                format!("Secondary hotkey for {title}")
            },
            old_cfg.parsed_slot(action, HotkeySlot::Secondary).and_then(Result::ok),
            None,
        ),
    };
    let note = if zh {
        "直接按组合键或单键；短时间连按同一键 2~3 次可录双击/三击（支持左右 Ctrl/Alt/Shift/Win）"
    } else {
        "Press a shortcut, or tap the same key 2–3x quickly for multi-tap (supports L/R Ctrl/Alt/Shift/Win)"
    };

    let outcome = capture_hotkey_slot(&heading, note, current.as_ref(), default.as_ref());
    let next_spec = match outcome {
        CaptureOutcome::Picked(spec) => Some(spec),
        CaptureOutcome::Reset => Some(action.default_spec()),
        CaptureOutcome::Clear => None,
        CaptureOutcome::Cancelled => return,
    };
    if let Some(spec) = next_spec {
        if let Some((other, other_slot)) = old_cfg.conflict_for_slot(action, slot, spec) {
            let target_name = if other == action {
                if zh {
                    match other_slot {
                        HotkeySlot::Primary => "本功能的主快捷键".into(),
                        HotkeySlot::Secondary => "本功能的副快捷键".into(),
                    }
                } else {
                    match other_slot {
                        HotkeySlot::Primary => "this action's primary hotkey".into(),
                        HotkeySlot::Secondary => "this action's secondary hotkey".into(),
                    }
                }
            } else {
                hotkey_action_title(other)
            };
            let reason = lang::tr("already assigned to {name}", &[("name", &target_name)]);
            caption(&lang::tr("Global hotkey could not be changed: {reason}", &[("reason", &reason)]));
            return;
        }
    }
    let mut updated = old_cfg;
    updated.set_slot(action, slot, next_spec.as_ref());
    HOTKEYS.with(|hk| {
        if let Some(mgr) = hk.borrow().as_ref() {
            mgr.register_all(&updated);
        }
    });
    set(|s| s.hotkeys = updated);
    match next_spec {
        Some(spec) => caption(&lang::tr("Global hotkey updated: {keys}", &[("keys", &spec.format())])),
        None => caption(if zh { "已清除副快捷键" } else { "Secondary hotkey cleared" }),
    }
    island::refresh();
}

fn reset_hotkeys() {
    let defaults = HotkeyConfig::default();
    let failures = HOTKEYS.with(|hk| {
        let mut hk = hk.borrow_mut();
        hk.as_mut().map_or_else(Vec::new, |mgr| {
            mgr.register_all(&defaults)
        })
    });
    set(|s| s.hotkeys = defaults);
    if failures.is_empty() {
        caption(&lang::tr("Global hotkeys reset to defaults", &[]));
    } else {
        let joined = failures
            .iter()
            .map(|f| f.spec.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        crate::place::log(&format!("some default hotkeys could not be registered: {joined}"));
        caption(&lang::tr(
            "Global hotkey unavailable ({keys}); click the tray icon instead",
            &[("keys", &joined)],
        ));
    }
}

fn menu(hwnd: HWND) {
    menu_at(hwnd, None);
}

fn menu_at(hwnd: HWND, anchor: Option<(i32, i32)>) {
    let Some(agent) = ui().agent.get() else { return };
    let s = agent.menu_state();
    let (guard_mode, hk_cfg) = {
        let st = ui().settings.lock().unwrap();
        (st.mouse_guard, st.hotkeys.clone())
    };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let add = |flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let _ = AppendMenuW(m, flags, id, &HSTRING::from(text));
        };
        let models = ui().status.lock().unwrap().1.clone();
        let mut acts = Vec::new();
        build(m, &models, &mut acts);
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING | MF_GRAYED, 0, &hint());
        add(MF_STRING | MF_GRAYED, 0, &s.line());
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING, ID_LISTEN, &s.listen_title());
        add(
            MF_STRING | if s.always { MF_CHECKED } else { MF_UNCHECKED },
            ID_ALWAYS,
            &lang::tr("Always listen (no key)", &[]),
        );
        add(MF_STRING, ID_STOP, &lang::tr("Stop what is under way", &[]));
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING, ID_QUICK, &lang::tr("Quick text input…", &[]));
        add(
            MF_STRING,
            ID_PANEL,
            &lang::tr(if panel::shown() { "Hide the conversation" } else { "Show the conversation" }, &[]),
        );
        add(
            MF_STRING,
            ID_ISLAND,
            &lang::tr(if island::enabled() { "Hide top island" } else { "Show top island" }, &[]),
        );

        // Mouse guard submenu
        if let Ok(guard_sub) = CreatePopupMenu() {
            let add_g = |id: usize, active: bool, text: &str| {
                let flags = MF_STRING | if active { MF_CHECKED } else { MF_UNCHECKED };
                let _ = AppendMenuW(guard_sub, flags, id, &HSTRING::from(text));
            };
            add_g(
                ID_GUARD_RELAXED,
                guard_mode == MouseGuard::Relaxed,
                &lang::tr("Relaxed (default, ignore small bumps)", &[]),
            );
            add_g(
                ID_GUARD_CLICK_ONLY,
                guard_mode == MouseGuard::ClickOnly,
                &lang::tr("Click or key only (ignore mouse moves)", &[]),
            );
            add_g(
                ID_GUARD_STRICT,
                guard_mode == MouseGuard::Strict,
                &lang::tr("Strict (pause on any mouse move)", &[]),
            );
            let _ = AppendMenuW(m, MF_POPUP, guard_sub.0 as usize, &HSTRING::from(lang::tr("Mouse guard", &[])));
        }

        // Global hotkeys submenu
        if let Ok(hk_sub) = CreatePopupMenu() {
            let item_label = |action: HotkeyAction, tmpl: &str| {
                let active = super::hotkey::bindings().get(action).filter(|_| hook_active());
                let keys_text = active.map(|x| x.format()).unwrap_or_else(|| hk_cfg.get(action).to_string());
                let mut label = lang::tr(tmpl, &[("keys", &keys_text)]);
                if active.is_none() {
                    label.push_str(&lang::tr(" (unavailable)", &[]));
                }
                label
            };
            let _ = AppendMenuW(
                hk_sub,
                MF_STRING,
                ID_HK_LISTEN,
                &HSTRING::from(item_label(HotkeyAction::Listen, "Toggle listening: {keys}")),
            );
            let _ = AppendMenuW(hk_sub, MF_STRING, ID_HK_ALWAYS,
                &HSTRING::from(item_label(HotkeyAction::AlwaysListen, "Always listen: {keys}")));
            let _ = AppendMenuW(
                hk_sub,
                MF_STRING,
                ID_HK_STOP,
                &HSTRING::from(item_label(HotkeyAction::Stop, "Emergency stop: {keys}")),
            );
            let _ = AppendMenuW(
                hk_sub,
                MF_STRING,
                ID_HK_PANEL,
                &HSTRING::from(item_label(HotkeyAction::Panel, "Show or hide panel: {keys}")),
            );
            let _ = AppendMenuW(
                hk_sub,
                MF_STRING,
                ID_HK_QUICK,
                &HSTRING::from(item_label(HotkeyAction::Quick, "Quick text input: {keys}")),
            );
            let _ = AppendMenuW(hk_sub, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(
                hk_sub,
                MF_STRING,
                ID_HK_RESET,
                &HSTRING::from(lang::tr("Reset global hotkeys to defaults", &[])),
            );
            let _ = AppendMenuW(m, MF_POPUP, hk_sub.0 as usize, &HSTRING::from(lang::tr("Global hotkeys", &[])));
        }

        add(MF_SEPARATOR, 0, "");
        if keys_watched() {
            add(MF_STRING, ID_CHANGE_TRIGGER, &lang::tr("Change the shortcut…", &[]));
            add(MF_STRING, ID_RESET_TRIGGER, &lang::tr("Reset the shortcut to Right Ctrl", &[]));
            add(MF_SEPARATOR, 0, "");
        }
        add(MF_STRING, ID_QUIT, if lang::code() == "zh" { "退出 SkyVox" } else { "Quit SkyVox" });
        let p = match anchor {
            Some((x, y)) => POINT { x, y },
            None => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                pt
            }
        };
        let previous = GetForegroundWindow();
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        match id {
            ID_LISTEN => { cancel_talk(); listen(!agent.ear.listening()); }
            ID_ALWAYS => toggle_always(),
            ID_STOP => emergency_stop(),
            ID_CHANGE_TRIGGER => {
                caption(&lang::tr("Press the key you want to start speaking with (Esc gives up)", &[]));
                ui().trigger.lock().unwrap().capturing = true;
            }
            ID_RESET_TRIGGER => set_keys(vec![RIGHT_CTRL]),
            ID_QUICK => quick::open_from(previous),
            ID_PANEL => set_panel_shown(!panel::shown()),
            ID_ISLAND => set_island_shown(!island::enabled()),
            ID_GUARD_RELAXED => set_mouse_guard(MouseGuard::Relaxed),
            ID_GUARD_CLICK_ONLY => set_mouse_guard(MouseGuard::ClickOnly),
            ID_GUARD_STRICT => set_mouse_guard(MouseGuard::Strict),
            ID_HK_LISTEN => edit_hotkey(HotkeyAction::Listen),
            ID_HK_ALWAYS => edit_hotkey(HotkeyAction::AlwaysListen),
            ID_HK_STOP => edit_hotkey(HotkeyAction::Stop),
            ID_HK_PANEL => edit_hotkey(HotkeyAction::Panel),
            ID_HK_QUICK => edit_hotkey(HotkeyAction::Quick),
            ID_HK_RESET => reset_hotkeys(),
            n if n >= FIRST_ACT && n - FIRST_ACT < acts.len() => act(&agent, &acts[n - FIRST_ACT]),
            ID_QUIT => {
                crate::place::log("quit from the tray menu");
                cleanup_before_exit();
                std::process::exit(0);
            }
            _ => {}
        }
    }
}

/// The model part of the menu put into `m`: a line to read as a grey item, a header too, a choice as an item whose
/// id finds its act in `acts`.
fn build(m: HMENU, entries: &[Entry], acts: &mut Vec<Act>) {
    unsafe {
        for e in entries {
            match e {
                Entry::Text { text, .. } | Entry::Header(text) => {
                    let _ = AppendMenuW(m, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text.as_str()));
                }
                Entry::Separator => {
                    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
                }
                Entry::Item { title, checked, act } => {
                    let mut flags = MF_STRING | if *checked { MF_CHECKED } else { MF_UNCHECKED };
                    let id = match act {
                        Some(a) => {
                            acts.push(a.clone());
                            FIRST_ACT + acts.len() - 1
                        }
                        None => {
                            flags |= MF_GRAYED;
                            0
                        }
                    };
                    let _ = AppendMenuW(m, flags, id, &HSTRING::from(title.as_str()));
                }
                Entry::Sub { title, checked, entries } => {
                    let Ok(sub) = CreatePopupMenu() else { continue };
                    build(sub, entries, acts);
                    let flags = MF_POPUP | if *checked { MF_CHECKED } else { MF_UNCHECKED };
                    let _ = AppendMenuW(m, flags, sub.0 as usize, &HSTRING::from(title.as_str()));
                }
            }
        }
    }
}

/// A choice in the model part done: its event to the core, after the boxes asking for what it needs (one each; a
/// box cancelled drops the choice).
fn act(agent: &Agent, a: &Act) {
    match a {
        Act::Post(event) => agent.inbox.post(event.clone()),
        Act::Ask { provider, title, fields, then } => {
            let mut given = Vec::new();
            for f in fields {
                let q = model_menu::question(title, f);
                let Some(v) = ask(&q).and_then(|typed| model_menu::given(&q, &typed)) else { return };
                given.push((f.get("name").and_then(Value::as_str).unwrap_or("").to_string(), v));
            }
            agent.inbox.post(model_menu::answered(provider, *then, &given));
        }
    }
}

fn cancel_talk() {
    TALK.with(|s| s.borrow_mut().cancel());
    ui().confirming_always.store(false, Ordering::Release);
}

fn toggle_always() {
    let Some(agent) = ui().agent.get() else { return };
    cancel_talk();
    let always = !agent.ear.always();
    agent.ear.set_always(always);
    agent.ear.set_listening(false);
    chose_always(always);
    island::wake();
    post(&ui().tray, WM_REFRESH, 0);
    island::refresh();
}

fn handle_hotkey(action: HotkeyAction, down: bool, time: u32) {
    if !down && action != HotkeyAction::Listen { return; }
    if down && keys_watched() {
        // The legacy tap detector saw the prefix (e.g. Right Ctrl) but not the
        // consumed main key. Its release must not produce a second action.
        let codes = ui().settings.lock().unwrap().trigger.clone();
        let mut legacy = ui().trigger.lock().unwrap();
        if !legacy.capturing { *legacy = TriggerKey::new(&codes); }
    }
    match action {
        HotkeyAction::Listen => {
            let Some(agent) = ui().agent.get() else { return };
            let state = agent.menu_state();
            let effect = TALK.with(|s| s.borrow_mut().edge(down, time, state.always, state.listening));
            ui().confirming_always.store(effect == TalkEffect::ConfirmAlways, Ordering::Release);
            match effect {
                TalkEffect::Start => { island::close_hub_if_open(); clear_bubble(); listen(true); island::wake(); }
                TalkEffect::Stop => { listen(false); island::wake(); }
                TalkEffect::DisableAlways => toggle_always(),
                TalkEffect::ConfirmAlways => { island::close_hub_if_open(); clear_bubble(); island::wake(); }
                TalkEffect::None => {}
            }
            post(&ui().tray, WM_REFRESH, 0);
            island::refresh();
        }
        HotkeyAction::AlwaysListen => toggle_always(),
        HotkeyAction::Stop => emergency_stop(),
        HotkeyAction::Panel => set_panel_shown(!panel::shown()),
        HotkeyAction::Quick => quick::toggle(),
    }
}

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let event = (l.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP {
                menu(hwnd);
            } else if event == WM_LBUTTONUP {
                // Humanized tray click: softly wake hidden/dormant island first; otherwise toggle listening.
                if !island::shown() || island::is_dormant() {
                    if !island::enabled() {
                        set(|s| s.island = Some(true));
                    }
                    island::wake();
                    post(&ui().overlay, WM_SHOWN, 0);
                } else {
                    let click = ui().clicks.lock().unwrap().tap(monotonic());
                    tapped(click == Outcome::Twice);
                }
            }
        }
        WM_SHORTCUT => {
            if let Some(&action) = HotkeyAction::ALL.get(w.0 >> 1) {
                handle_hotkey(action, w.0 & 1 != 0, l.0 as u32);
            }
        }
        WM_LEGACY_KEY => seen_key((w.0 >> 1) as u16, w.0 & 1 != 0),
        WM_HUB_ESCAPE => { if !quick::is_focused() { island::close_hub_if_open(); } }
        WM_CANCEL_TALK => {
            if TALK.with(|s| s.borrow_mut().lost_release()) {
                listen(false);
            }
            ui().confirming_always.store(false, Ordering::Release);
            island::refresh();
        }
        WM_ISLAND_CMD => drain_island_commands(),
        WM_CLEANUP => {
            cleanup_on_ui_thread();
        }
        WM_REFRESH | WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
            tray(hwnd, false); // the taskbar's colour and size too
            island::refresh();
        }
        WM_TIMER if w.0 == MOVE => moved(hwnd, false),
        WM_VOICE => moved(hwnd, true),
        WM_TAPPED => tapped(w.0 == 1),
        WM_ESCAPE => {
            TALK.with(|s| s.borrow_mut().cancel());
            ui().confirming_always.store(false, Ordering::Release);
            ui().input.release_all();
            if ui().agent.get().map_or(false, |a| a.ear.listening()) {
                listen(false);
            }
        }
        WM_CAPTURED => {
            let vk = w.0 as u16;
            if vk == 0x1B {
                caption("");
            } else if TriggerKey::typing(vk) {
                caption(&lang::tr("{key} is a key for typing, not a good shortcut", &[("key", &keys::display_name(vk))]));
            } else {
                set_keys(vec![vk]);
            }
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => tray(hwnd, true),
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
    LRESULT(0)
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_SHOWN | WM_TIMER | WM_DISPLAYCHANGE => {
            render(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

// ------------------------------------------------------------------ the user's hand

thread_local! {
    static EDGES: RefCell<KeyEdges> = const { RefCell::new(KeyEdges::new()) };
    static HOLD_TIMER: Cell<usize> = const { Cell::new(0) };
}

fn post_shortcut(action: HotkeyAction, pressed: bool, time: u32) {
    let hwnd = HWND(ui().tray.load(Ordering::Relaxed) as *mut _);
    let _ = unsafe { PostMessageW(Some(hwnd), WM_SHORTCUT,
        WPARAM((action as usize) << 1 | pressed as usize), LPARAM(time as isize)) };
}

// Keep the hook pump independent of settings IO, modal dialogs and tray drawing.
fn start_keyboard(keys: bool) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new().name("skyvox-keys".into()).spawn(move || unsafe {
        let u = ui();
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), Some(instance), 0) else { return };
        u.keyboard_thread.store(GetCurrentThreadId(), Ordering::Release);
        u.kb_hook.store(hook.0 as isize, Ordering::Release);
        u.keys_watched.store(keys, Ordering::Release);
        if tx.send(()).is_ok() {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_TIMER && msg.hwnd.is_invalid() && msg.wParam.0 == HOLD_TIMER.get() {
                    let _ = KillTimer(None, HOLD_TIMER.replace(0));
                    let held = EDGES.with(|edges| {
                        let mut edges = edges.borrow_mut();
                        let (vk, _) = edges.pending_listen()?;
                        edges.begin_hold(super::hotkey::capture_target().is_invalid()
                            && GetAsyncKeyState(vk as i32) < 0)
                    });
                    if let Some(start) = held {
                        post_shortcut(HotkeyAction::Listen, true, start);
                    }
                } else {
                    DispatchMessageW(&msg);
                }
            }
        }
        if HOLD_TIMER.get() != 0 { let _ = KillTimer(None, HOLD_TIMER.replace(0)); }
        unhook(&u.kb_hook);
        u.keys_watched.store(false, Ordering::Release);
        u.keyboard_thread.store(0, Ordering::Release);
    });
    started.is_ok() && rx.recv().is_ok()
}

fn stop_keyboard(u: &Ui) {
    unhook(&u.kb_hook);
    let tid = u.keyboard_thread.swap(0, Ordering::AcqRel);
    if tid != 0 {
        let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// Safely resets any stale `TalkPress` state on foreground switch if the physical listen key is no longer held.
pub fn on_foreground_change() {
    let Some(u) = UI.get() else { return };
    let stale = super::hotkey::bindings()
        .all_for(HotkeyAction::Listen).into_iter().flatten()
        .all(|spec| unsafe { GetAsyncKeyState(spec.vk as i32) >= 0 });
    if stale {
        post(&u.tray, WM_CANCEL_TALK, 0);
    }
}

/// Injects a harmless unassigned virtual key (`0xFF`, marked with `MARK`) so releasing `Win` or `Alt`
/// after consuming a hotkey like `Copilot` (`Win+Shift+F23`) or `Alt+,` never pops the Start menu
/// or activates the foreground application's menu bar.
fn suppress_modifier_menu() {
    let make = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0xFF),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MARK,
            },
        },
    };
    let inputs = [make(KEYBD_EVENT_FLAGS(0)), make(KEYEVENTF_KEYUP)];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if k.dwExtraInfo != MARK {
            let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let vk = super::hotkey::physical_key(k.vkCode, k.scanCode, k.flags.contains(LLKHF_EXTENDED));
            let target = super::hotkey::capture_target();
            let active_bindings = super::hotkey::bindings();
            let (route, mods, healed_listen, mods_changed, pending, suppress, multi_mod) = EDGES.with(|edges| {
                let mut edges = edges.borrow_mut();
                let prev_mods = edges.modifiers();
                let mut healed_listen = false;
                // Reconcile against live physical key state on real hardware key-downs so missed
                // KEYUPs across lock screen / UAC / elevated windows never leave stuck modifiers.
                if down && target.is_invalid() && !k.flags.contains(LLKHF_INJECTED) {
                    let healed = edges.reconcile_physical(vk, |v| unsafe {
                        GetAsyncKeyState(v as i32) < 0
                    });
                    healed_listen = healed.contains(&HotkeyAction::Listen);
                }
                let before = edges.modifiers();
                let multi_mod = crate::hotkey::is_physical_modifier_vk(vk)
                    && active_bindings.has_multitap_for(0, vk);
                let r = edges.route_at(vk, down, k.time, !target.is_invalid(), active_bindings);
                let next_mods = edges.modifiers();
                let suppress = down && target.is_invalid() && suppress_for_key(vk, before)
                    && (matches!(r, Route::Action(_, true)) || (multi_mod && before == 0));
                (r, next_mods, healed_listen, prev_mods != next_mods, edges.pending_listen(), suppress, multi_mod)
            });
            if pending.is_none() && HOLD_TIMER.get() != 0 {
                let _ = unsafe { KillTimer(None, HOLD_TIMER.replace(0)) };
            } else if pending.is_some() && HOLD_TIMER.get() == 0 {
                HOLD_TIMER.set(unsafe { SetTimer(None, 0, crate::hotkey::TALK_HOLD_MS, None) });
            }
            if suppress { suppress_modifier_menu(); }
            if mods_changed || matches!(vk, 0x11 | 0xa2 | 0xa3) {
                island::update_ctrl(mods & MOD_CONTROL != 0);
            }
            if healed_listen {
                post(&ui().tray, WM_CANCEL_TALK, 0);
            }
            match route {
                Route::Record(spec) => {
                    let _ = unsafe { PostMessageW(Some(target), super::hotkey::WM_RECORDED,
                        WPARAM((spec.vk | ((spec.taps as u32 - 1) << 8)) as usize), LPARAM(spec.mods as isize)) };
                    return LRESULT(1);
                }
                Route::Action(action, pressed) => {
                    post_shortcut(action, pressed, k.time);
                    return LRESULT(1);
                }
                Route::ModifierTap(action, start) => {
                    post_shortcut(action, true, start);
                    post_shortcut(action, false, k.time);
                }
                Route::ModifierReleased(action) => post_shortcut(action, false, k.time),
                Route::Consume => return LRESULT(1),
                Route::Pass if multi_mod => {} // Keep the prefix out of the legacy tap detector.
                Route::Pass if keys_watched() => post(&ui().tray, WM_LEGACY_KEY, (vk as usize) << 1 | down as usize),
                Route::Pass if down && vk == 0x1b => post(&ui().tray, WM_HUB_ESCAPE, 0),
                Route::Pass => {}
            }
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

#[cfg(test)]
#[test]
fn copilot_capture_posts_one_chord_to_a_hidden_window_without_real_input() {
    use super::hotkey::{set_capture_target, WM_RECORDED};
    use crate::hotkey::{MOD_WIN, MOD_SHIFT, VK_F23};
    unsafe {
        let target = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_CHILD,
            0, 0, 1, 1, Some(HWND_MESSAGE), None, None, None).unwrap();
        set_capture_target(target);
        let mut events = Vec::new();
        for (vk, message) in [(0x5b,WM_KEYDOWN), (0xa0,WM_KEYDOWN), (VK_F23,WM_KEYDOWN),
            (VK_F23,WM_KEYDOWN), (VK_F23,WM_KEYUP), (0xa0,WM_KEYUP), (0x5b,WM_KEYUP)] {
            let k = KBDLLHOOKSTRUCT { vkCode: vk, ..Default::default() };
            let result = keyboard(HC_ACTION as i32, WPARAM(message as usize), LPARAM((&k as *const _) as isize));
            assert_eq!(result, LRESULT(1));
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(target), WM_RECORDED, WM_RECORDED, PM_REMOVE).as_bool() {
                events.push((msg.wParam.0 as u32, msg.lParam.0 as u32));
            }
        }
        set_capture_target(HWND::default());
        DestroyWindow(target).unwrap();
        assert_eq!(events, [(0x5b, MOD_WIN), (0xa0, MOD_WIN | MOD_SHIFT), (VK_F23, MOD_WIN | MOD_SHIFT)]);
    }
}

fn seen_key(vk: u16, down: bool) {
    // Allow natural typing & Microsoft Pinyin IME inside the Quick Text Input bar without triggering takeover.
    if quick::is_focused() || EDITING_HOTKEY.with(Cell::get) {
        return;
    }
    if vk == 0x1B && down && island::close_hub_if_open() {
        return;
    }
    let u = ui();
    let Some(agent) = u.agent.get() else { return };
    let now = monotonic();
    let (outcome, repeat) = {
        let mut t = u.trigger.lock().unwrap();
        let repeat = down && t.repeating(vk);
        (if down { t.key_down(vk, now) } else { t.key_up(vk, now) }, repeat)
    };
    match outcome {
        Outcome::Fired => post(&u.tray, WM_TAPPED, 0),
        Outcome::Twice => post(&u.tray, WM_TAPPED, 1),
        Outcome::Captured(vk) => post(&u.tray, WM_CAPTURED, vk as usize),
        Outcome::Mine => {}
        Outcome::None => {
            if !down || repeat || keys::is_modifier_vk(vk) {
                return;                                 // a modifier alone changes nothing on the screen
            }
            u.takeover.bump();
            fade_overlay_on_takeover();
            if vk == 0x1B {
                agent.hand.escaped(now);
                post(&u.tray, WM_ESCAPE, 0);
            } else {
                agent.hand.moved(true);
            }
        }
    }
}

unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let m = unsafe { &*(l.0 as *const MSLLHOOKSTRUCT) };
        if m.dwExtraInfo != MARK {
            seen_mouse(w.0 as u32, m.pt);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn seen_mouse(event: u32, pt: POINT) {
    let u = ui();
    let Some(agent) = u.agent.get() else { return };
    // Lock-free proximity wake & Ctrl click-through update on the dedicated island thread.
    island::on_pointer_move(pt.x, pt.y);
    let inside = island::contains_point(pt.x, pt.y);
    if !inside && matches!(event, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
        island::close_hub_if_open();
    }
    if quick::contains_point(pt.x, pt.y) {
        return;
    }
    if inside {
        return; // clicking or dragging the Dynamic Island itself never counts as external user takeover
    }
    if panel::contains(pt.x, pt.y) {
        panel::hand_back();                         // the panel takes the user's clicks and scrolls again
        return;                                     // and moving on it is not the user's hand on the agent's work
    }
    let s = scale();
    let pos = (pt.x as f64 / s, pt.y as f64 / s);
    let now = monotonic();
    match event {
        WM_MOUSEMOVE => {
            let outcome = u.motion.lock().unwrap().on_move(pos, now);
            if outcome == MotionOutcome::PointerMove {
                agent.hand.moved(false);
            }
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let _ = u.motion.lock().unwrap().on_press(Some(pos), now);
            u.takeover.bump();
            fade_overlay_on_takeover();
            agent.hand.moved(true);
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ explicit shutdown cleanup

fn unhook(slot: &AtomicIsize) {
    let raw = slot.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(raw as *mut _));
        }
    }
}

fn remove_tray_icon(tray_hwnd: HWND) {
    if !tray_hwnd.is_invalid() {
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: tray_hwnd,
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
    }
}

/// Runs UI-thread-affine cleanup: clears bindings, destroys tray icon/HICON,
/// frees overlay GDI DIB, unhooks LL hooks, and destroys windows.
fn cleanup_on_ui_thread() {
    let Some(u) = UI.get() else { return };
    if u.cleaned_ui.swap(true, Ordering::SeqCst) {
        return;
    }
    u.takeover.bump();
    u.input.release_all();

    HOTKEYS.with(|hk| {
        if let Some(mgr) = hk.borrow_mut().as_mut() {
            mgr.unregister_all();
        }
    });
    stop_keyboard(u);
    unhook(&u.mouse_hook);

    let tray_raw = u.tray.swap(0, Ordering::SeqCst);
    if tray_raw != 0 {
        let hwnd = HWND(tray_raw as *mut _);
        unsafe {
            let _ = KillTimer(Some(hwnd), MOVE);
        }
        remove_tray_icon(hwnd);
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    TRAY.with(|t| {
        if let Some(mut tray) = t.borrow_mut().take() {
            if !tray.icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(tray.icon);
                }
                tray.icon = HICON::default();
            }
        }
    });

    let overlay_raw = u.overlay.swap(0, Ordering::SeqCst);
    if overlay_raw != 0 {
        let hwnd = HWND(overlay_raw as *mut _);
        unsafe {
            let _ = KillTimer(Some(hwnd), OVERLAY_TIMER);
            let _ = DestroyWindow(hwnd);
        }
    }
    CANVAS.with(|c| {
        *c.borrow_mut() = None; // drops Dib, releasing HDC and HBITMAP
    });
    quick::destroy();
    island::destroy();
    panel::destroy();
    u.cleanup_finished.store(true, Ordering::Release);
}

/// Unified explicit cleanup called before every `std::process::exit()` path.
/// Safe to invoke from either the UI thread or a background thread (e.g. `follow_parent()`).
pub fn cleanup_before_exit() {
    let Some(u) = UI.get() else { return };
    if u.cleaned_all.swap(true, Ordering::SeqCst) {
        return;
    }
    u.takeover.bump();
    u.input.release_all();

    let cur_tid = unsafe { GetCurrentThreadId() };
    let ui_tid = u.ui_thread_id.load(Ordering::SeqCst);
    if ui_tid != 0 && cur_tid == ui_tid {
        cleanup_on_ui_thread();
        return;
    }

    // Background thread: ask the UI thread to perform thread-affine cleanup (RegisterHotKey, GDI, windows),
    // waiting briefly before falling back to cross-thread-safe cleanup.
    let tray_raw = u.tray.load(Ordering::SeqCst);
    if tray_raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(tray_raw as *mut _)), WM_CLEANUP, WPARAM(0), LPARAM(0));
        }
        let deadline = Instant::now() + Duration::from_millis(850);
        while !u.cleanup_finished.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if !u.cleaned_ui.load(Ordering::SeqCst) {
        stop_keyboard(u);
        unhook(&u.mouse_hook);
        let fallback_tray = u.tray.swap(0, Ordering::SeqCst);
        if fallback_tray != 0 {
            remove_tray_icon(HWND(fallback_tray as *mut _));
        }
        u.hotkeys_shared.clear();
    }
}

// ------------------------------------------------------------------ the loop

fn window(class: PCWSTR, proc_: WNDPROC, ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, size: (i32, i32)) -> HWND {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: instance,
            lpszClassName: class,
            hIcon: app_icon_big().unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(ex, class, w!("SkyVox"), style, 0, 0, size.0, size.1, None, None, Some(instance), None)
            .unwrap_or_default();
        if !hwnd.is_invalid() {
            apply_window_icon(hwnd);
        }
        hwnd
    }
}

/// The agent's thread owns the overlay, tray, shortcut effects and mouse hook.
pub fn run(agent: Arc<Agent>, keys: bool) -> ! {
    let u = ui();
    let _ = u.agent.set(agent.clone());
    u.ui_thread_id.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    agent.ear.set_always(u.settings.lock().unwrap().hears_always());
    let (w, h) = pixels();
    let overlay = window(
        w!("SkyVoxOverlay"),
        Some(overlay_proc),
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        WS_POPUP,
        (w, h),
    );
    let tray_window = window(w!("SkyVoxTray"), Some(tray_proc), WINDOW_EX_STYLE(0), WS_OVERLAPPED, (0, 0));
    u.overlay.store(overlay.0 as isize, Ordering::SeqCst);
    u.tray.store(tray_window.0 as isize, Ordering::SeqCst);
    spawn_update_check(true);
    unsafe {
        if let Err(e) = SetWindowDisplayAffinity(overlay, WDA_EXCLUDEFROMCAPTURE) {
            crate::place::log(&format!("the overlay may show in the pictures: {e}"));
        }
        // Marked before it is first shown as no full-screen program (ITaskbarList2::MarkFullscreenWindow, remarks), which
        // Windows would take it for by its size, holding back every app's notifications.
        let _ = SetPropW(overlay, w!("NonRudeHWND"), Some(HANDLE(1 as *mut _)));
        let _ = ShowWindow(overlay, SW_SHOWNOACTIVATE);
        // Overlay is purely event-driven: no idle timer started at boot.
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        // Only the hook dispatches shortcuts. No WM_HOTKEY duplicates.
        let hk_cfg = u.settings.lock().unwrap().hotkeys.clone();
        let failures = HOTKEYS.with(|hk| {
            let mgr = HotkeyManager { shared: u.hotkeys_shared.clone() };
            let fails = mgr.register_all(&hk_cfg);
            *hk.borrow_mut() = Some(mgr);
            fails
        });
        if !failures.is_empty() {
            for f in &failures {
                crate::place::log(&format!(
                    "global hotkey {} ({}) could not be registered: {}",
                    f.action.key_name(),
                    f.spec,
                    f.reason
                ));
            }
            let joined = failures.iter().map(|f| f.spec.as_str()).collect::<Vec<_>>().join(", ");
            caption(&lang::tr(
                "Global hotkey unavailable ({keys}); click the tray icon instead",
                &[("keys", &joined)],
            ));
        }

        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        if start_keyboard(keys) {
            if keys { agent.hand.hearing(); }
        } else {
            crate::place::log("keyboard hook unavailable");
            caption(&lang::tr("Keyboard shortcuts unavailable. Use the tray icon.", &[]));
        }
        match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), Some(instance), 0) {
            Ok(h) => {
                u.mouse_hook.store(h.0 as isize, Ordering::SeqCst);
            }
            Err(_) => {
                crate::place::log("the mouse hook could not be set: the user's hand is not watched");
            }
        }
    }
    let tw = tray_window.0 as isize;
    agent.loudness.heard(Box::new(|level| {
        if level >= pose::SPEAKING {
            post(&ui().tray, WM_VOICE, 0);
        }
        island::on_voice(level);
    }));
    *agent.on_change.lock().unwrap() = Some(Arc::new(move || unsafe {
        let _ = PostMessageW(Some(HWND(tw as *mut _)), WM_REFRESH, WPARAM(0), LPARAM(0));
    }));
    let (shows, place, shows_island, island_pos) = {
        let s = u.settings.lock().unwrap();
        (s.shows_panel(), s.place, s.shows_island(), s.island_pos)
    };
    panel::create(
        place,
        panel::Asks {
            menu: || menu(HWND(ui().tray.load(Ordering::Relaxed) as *mut _)),
            placed: |at| set(|s| s.place = at),
        },
    );
    panel::show(shows);
    quick::create(quick::Asks { submit: submit_typed });
    island::create(
        island_pos,
        island::Asks {
            snapshot: island_snapshot,
            mic_tap: |twice| enqueue_cmd(UiCommand::MicTap(twice)),
            stop: || enqueue_cmd(UiCommand::Stop),
            menu_at: |x, y| enqueue_cmd(UiCommand::MenuAt(x, y)),
            placed: |pos| enqueue_cmd(UiCommand::Placed(pos)),
            answer_approval: |id, yes| enqueue_cmd(UiCommand::AnswerApproval(id, yes)),
            hub_action: |act| enqueue_cmd(UiCommand::HubAction(act)),
            model: |choice| enqueue_cmd(UiCommand::Model(choice)),
            reply_hover: |paused| enqueue_cmd(UiCommand::ReplyHover(paused)),
        },
    );
    island::show(shows_island);
    tray(tray_window, true);
    crate::place::log(&format!("the screen is {w} by {h} pixels at {:.2} pixels a unit", scale()));
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    crate::place::log("the message loop ended");
    cleanup_before_exit();
    std::process::exit(0);
}
