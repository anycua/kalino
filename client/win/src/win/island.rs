//! Dedicated render-thread Win32 layered Dynamic Island (`KalinoIsland`):
//! - Runs on its own OS thread completely isolated from `ui.rs` global mouse/keyboard hooks.
//! - Fixed transparent stage window (`540×620` dp) with Direct2D/DirectWrite primary surface
//!   (grayscale AA) and seamless GDI fallback, committed via `UpdateLayeredWindowIndirect` dirty rects.
//! - 120fps `DwmFlush`-paced critically-damped spring animations; blocks completely in `GetMessageW`
//!   when settled for ~0% idle CPU.
//! - Security hardened: `stand_aside()` temporary `WS_EX_TRANSPARENT` during agent actions,
//!   `GetMessageExtraInfo() == MARK` filtering on all input messages, exact visual-capsule hit testing
//!   (`contains_point` never matches transparent stage pixels), Ctrl click-through, and fullscreen hiding.

pub mod d2d;
pub mod gdi;
pub mod surface;

use self::d2d::D2dSurface;
use self::gdi::GdiSurface;
use self::surface::{dirty_rect_for_capsule, put_dirty, IslandSurface, RenderContext};
use super::input::MARK;
use super::screen::{scale, Dib};
use crate::bubble::BubbleFrame;
use crate::hand::{Outcome, Taps};
use crate::island::approval::{ApprovalCard, ApprovalOutcome, ApprovalTracker};
use crate::island::hub::{action_for_hit, HubAction, HubHit, HubSnapshot};
use crate::island::spring::{CaptionLayers, Spring2D, TextCrossfade, WaveformBuffer};
use crate::island::tokens::{
    CTRL_PASS_ALPHA, MIN_FRAME_INTERVAL, STAGE_HEIGHT, STAGE_WIDTH,
};
use crate::island::{
    clamp_origin, derive_mode, hit_test_mode, mode_target_size, spring_preset_for, DormantPolicy,
    IslandMode, ModeInputs, RectF, StageGeometry, ThinkingMeta, UpgradedHit, WorkArea, IDLE_SIZE,
    SPEAKING_THRESHOLD,
};
use crate::wire::monotonic;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_ISLAND_REFRESH: u32 = WM_APP + 30;
const WM_ISLAND_SHOW: u32 = WM_APP + 31;
const WM_ISLAND_WAKE: u32 = WM_APP + 32;
const WM_ISLAND_CLOSE_HUB: u32 = WM_APP + 33;
const WM_ISLAND_DESTROY: u32 = WM_APP + 34;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WAKE_TIMER: usize = 1;
const DRAG_THRESHOLD_PX: i32 = 4;
const CF_UNICODETEXT_ID: u32 = 13;

/// Read-only runtime snapshot pulled from `ui.rs` on the island thread.
pub struct IslandSnapshot {
    pub connected: bool,
    pub listening: bool,
    pub always: bool,
    pub acting: bool,
    pub thinking: bool,
    pub thinking_meta: Option<ThinkingMeta>,
    pub loudness: f64,
    pub line: String,
    pub caption: String,
    pub reply: Option<BubbleFrame>,
    pub reply_needs_fast_timer: bool,
    pub approval: Option<ApprovalCard>,
    pub hub: HubSnapshot,
}

/// Cross-thread callbacks dispatched from the island render thread back into `ui.rs`.
pub struct Asks {
    pub snapshot: fn(f64) -> IslandSnapshot,
    pub mic_tap: fn(bool),
    pub stop: fn(),
    pub menu_at: fn(i32, i32),
    pub placed: fn(Option<[f64; 2]>),
    pub answer_approval: fn(String, bool),
    pub hub_action: fn(HubAction),
    pub reply_hover: fn(bool),
}

struct IslandShared {
    hwnd: AtomicIsize,
    visible: AtomicBool,
    actually_shown: AtomicBool,
    dormant: AtomicBool,
    hub_open: AtomicBool,
    dragging: AtomicBool,
    aside: AtomicBool,
    ctrl_pass: AtomicBool,
    voice_pending: AtomicBool,
    pointer_x: AtomicI32,
    pointer_y: AtomicI32,
    cap_left: AtomicI32,
    cap_top: AtomicI32,
    cap_right: AtomicI32,
    cap_bottom: AtomicI32,
    asks: OnceLock<Asks>,
    custom_pos: Mutex<Option<[f64; 2]>>,
}

fn shared() -> &'static IslandShared {
    static S: OnceLock<IslandShared> = OnceLock::new();
    S.get_or_init(|| IslandShared {
        hwnd: AtomicIsize::new(0),
        visible: AtomicBool::new(false),
        actually_shown: AtomicBool::new(false),
        dormant: AtomicBool::new(false),
        hub_open: AtomicBool::new(false),
        dragging: AtomicBool::new(false),
        aside: AtomicBool::new(false),
        ctrl_pass: AtomicBool::new(false),
        voice_pending: AtomicBool::new(false),
        pointer_x: AtomicI32::new(-10000),
        pointer_y: AtomicI32::new(-10000),
        cap_left: AtomicI32::new(0),
        cap_top: AtomicI32::new(0),
        cap_right: AtomicI32::new(0),
        cap_bottom: AtomicI32::new(0),
        asks: OnceLock::new(),
        custom_pos: Mutex::new(None),
    })
}

fn hwnd() -> Option<HWND> {
    let h = shared().hwnd.load(Ordering::Acquire);
    (h != 0).then(|| HWND(h as *mut _))
}

/// RAII guard that temporarily makes the Dynamic Island click-through while the agent performs an action,
/// then restores interactivity even if the action returns an error.
pub struct StandAsideGuard {
    active: bool,
}

impl Drop for StandAsideGuard {
    fn drop(&mut self) {
        if self.active {
            hand_back();
        }
    }
}

/// Temporarily sets `WS_EX_TRANSPARENT` on the island window so agent clicks pass straight through.
pub fn stand_aside() -> StandAsideGuard {
    set_ex_transparent(true);
    shared().aside.store(true, Ordering::Release);
    StandAsideGuard { active: true }
}

/// Restores normal mouse hit-testing on the island (unless Ctrl click-through is currently held).
pub fn hand_back() {
    shared().aside.store(false, Ordering::Release);
    if !shared().ctrl_pass.load(Ordering::Relaxed) {
        set_ex_transparent(false);
    }
}

fn set_ex_transparent(on: bool) {
    let Some(h) = hwnd() else { return };
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT.0 as isize;
        let desired = if on { ex | t } else { ex & !t };
        if desired != ex {
            SetWindowLongPtrW(h, GWL_EXSTYLE, desired);
        }
    }
}

/// Spawns the dedicated `kalino-island` render thread and creates the hidden fixed-stage layered window.
pub fn create(custom_pos: Option<[f64; 2]>, asks: Asks) {
    *shared().custom_pos.lock().unwrap() = custom_pos;
    let _ = shared().asks.set(asks);

    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let _ = std::thread::Builder::new()
        .name("kalino-island".into())
        .spawn(move || {
            island_thread_main(ready_tx);
        });
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
}

/// Shows or hides the Dynamic Island; safe to call from any thread.
pub fn show(on: bool) {
    shared().visible.store(on, Ordering::SeqCst);
    if let Some(h) = hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_ISLAND_SHOW, WPARAM(on as usize), LPARAM(0));
        }
    }
}

/// Whether the Dynamic Island is enabled and visible.
pub fn shown() -> bool {
    shared().visible.load(Ordering::Relaxed) && shared().actually_shown.load(Ordering::Relaxed)
}

/// Whether the Dynamic Island is currently collapsed into the 72×8 dormant bar.
pub fn is_dormant() -> bool {
    shared().dormant.load(Ordering::Relaxed)
}

/// Softly wakes the island out of dormancy or hidden state (used by humanized tray click).
pub fn wake() {
    shared().visible.store(true, Ordering::SeqCst);
    if let Some(h) = hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_ISLAND_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Closes the expanded Control Hub when user clicks outside the island.
pub fn close_hub_if_open() {
    if shared().hub_open.load(Ordering::Relaxed) {
        if let Some(h) = hwnd() {
            unsafe {
                let _ = PostMessageW(Some(h), WM_ISLAND_CLOSE_HUB, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Requests an asynchronous render pass on the dedicated island thread; safe from any thread.
pub fn refresh() {
    if !shared().visible.load(Ordering::Relaxed) {
        return;
    }
    if let Some(h) = hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_ISLAND_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

/// Wakes the Dynamic Island when live microphone audio arrives, coalescing redundant messages.
pub fn on_voice(level: f64) {
    if !shared().visible.load(Ordering::Relaxed) || level < SPEAKING_THRESHOLD {
        return;
    }
    if !shared().voice_pending.swap(true, Ordering::AcqRel) {
        refresh();
    }
}

/// Lock-free notification from the global mouse hook so the island wakes on pointer proximity
/// and tracks Ctrl click-through without polling timers while idle.
pub fn on_pointer_move(px: i32, py: i32) {
    let sh = shared();
    sh.pointer_x.store(px, Ordering::Relaxed);
    sh.pointer_y.store(py, Ordering::Relaxed);
    if !sh.visible.load(Ordering::Relaxed) {
        return;
    }
    let ctrl = unsafe { ((GetAsyncKeyState(VK_CONTROL.0 as i32) as u16) & 0x8000) != 0 };
    let prev_ctrl = sh.ctrl_pass.swap(ctrl, Ordering::Relaxed);
    if prev_ctrl != ctrl {
        if ctrl {
            set_ex_transparent(true);
        } else if !sh.aside.load(Ordering::Relaxed) {
            set_ex_transparent(false);
        }
        refresh();
        return;
    }
    // Wake dormant island as soon as cursor enters proximity zone around the top bar.
    let l = sh.cap_left.load(Ordering::Relaxed);
    let t = sh.cap_top.load(Ordering::Relaxed);
    let r = sh.cap_right.load(Ordering::Relaxed);
    let b = sh.cap_bottom.load(Ordering::Relaxed);
    let margin = (32.0 * scale()).round() as i32;
    let near = px >= l - margin && px <= r + margin && py >= t - margin && py <= b + margin;
    if near && sh.dormant.load(Ordering::Relaxed) {
        refresh();
    }
}

/// Exact capsule visual-rectangle hit test in screen pixels (NEVER matches transparent stage pixels!).
/// Returns `false` when hidden or while holding `Ctrl` click-through.
pub fn contains_point(px: i32, py: i32) -> bool {
    let sh = shared();
    if !sh.visible.load(Ordering::Relaxed) || !sh.actually_shown.load(Ordering::Relaxed) {
        return false;
    }
    if sh.ctrl_pass.load(Ordering::Relaxed) || sh.aside.load(Ordering::Relaxed) {
        return false;
    }
    if sh.dragging.load(Ordering::Relaxed) {
        return true;
    }
    let l = sh.cap_left.load(Ordering::Relaxed);
    let t = sh.cap_top.load(Ordering::Relaxed);
    let r = sh.cap_right.load(Ordering::Relaxed);
    let b = sh.cap_bottom.load(Ordering::Relaxed);
    px >= l && px < r && py >= t && py < b
}

/// Screen pixel `(center_x, bottom_y)` of the current capsule so the Quick Text Input bar
/// anchors neatly right underneath the Dynamic Island.
pub fn anchor_bottom_center() -> (i32, i32) {
    let sh = shared();
    let l = sh.cap_left.load(Ordering::Relaxed);
    let r = sh.cap_right.load(Ordering::Relaxed);
    let b = sh.cap_bottom.load(Ordering::Relaxed);
    if r > l && b > 0 {
        ((l + r) / 2, b)
    } else {
        let s = scale();
        let wa = work_area_for(None, s);
        let cx = ((wa.left + wa.width * 0.5) * s).round() as i32;
        let by = ((wa.top + 52.0) * s).round() as i32;
        (cx, by)
    }
}

/// Explicitly stops the dedicated island thread, frees COM/D2D/GDI resources, and destroys the window.
pub fn destroy() {
    shared().visible.store(false, Ordering::SeqCst);
    shared().actually_shown.store(false, Ordering::SeqCst);
    shared().dragging.store(false, Ordering::SeqCst);
    let raw = shared().hwnd.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_ISLAND_DESTROY, WPARAM(0), LPARAM(0));
        }
    }
}

// ------------------------------------------------------------------ Island thread state

struct ThreadState {
    hwnd: HWND,
    surface: Box<dyn IslandSurface>,
    dib: Option<Dib>,
    spring: Spring2D,
    stage: StageGeometry,
    prev_cap_local: Option<RectF>,
    mode: IslandMode,
    hub_snap: HubSnapshot,
    hub_open: bool,
    dormant: DormantPolicy,
    approval: ApprovalTracker,
    waveform: WaveformBuffer,
    captions: CaptionLayers,
    crossfade: TextCrossfade,
    last_header_key: String,
    listen_started: Option<f64>,
    reply_expanded: bool,
    reply_scroll_y: f64,
    reply_full_text: String,
    copied_until: f64,
    hovered: UpgradedHit,
    pressed: UpgradedHit,
    pointer_inside_capsule: bool,
    tracking_leave: bool,
    drag_active: bool,
    drag_moved: bool,
    drag_start_cursor: (i32, i32),
    drag_start_origin: (f64, f64),
    mic_taps: Taps,
    body_taps: Taps,
    phase: f64,
    last_tick: f64,
    last_present: f64,
    animating: bool,
    dirty: bool,
    exiting: bool,
}

thread_local! {
    static STATE: RefCell<Option<ThreadState>> = const { RefCell::new(None) };
}

fn k(v: f64, s: f64) -> i32 {
    (v * s).round() as i32
}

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

fn work_area_for(custom_pos: Option<[f64; 2]>, s: f64) -> WorkArea {
    unsafe {
        let monitor = match custom_pos {
            Some([x, y]) => MonitorFromPoint(
                POINT {
                    x: (x * s).round() as i32,
                    y: (y * s).round() as i32,
                },
                MONITOR_DEFAULTTONEAREST,
            ),
            None => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let r = info.rcWork;
        WorkArea {
            left: r.left as f64 / s,
            top: r.top as f64 / s,
            width: ((r.right - r.left) as f64 / s).max(IDLE_SIZE.0),
            height: ((r.bottom - r.top) as f64 / s).max(IDLE_SIZE.1),
        }
    }
}

/// Detects whether another application has an exclusive/borderless fullscreen window covering the primary monitor.
fn is_fullscreen_app_active() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls) as usize;
        if n > 0 {
            let name = String::from_utf16_lossy(&cls[..n]);
            if matches!(name.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                return false;
            }
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

fn copy_to_clipboard(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(hmem.0))).is_ok()
            } else {
                false
            }
        } else {
            false
        };
        let _ = CloseClipboard();
        ok
    }
}

fn island_thread_main(ready_tx: std::sync::mpsc::SyncSender<()>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let s = scale();
    let custom_pos = *shared().custom_pos.lock().unwrap();
    let wa = work_area_for(custom_pos, s);
    let stage = StageGeometry::compute(custom_pos, IDLE_SIZE, wa);
    let (px_x, px_y) = (k(stage.stage_origin_dp.0, s), k(stage.stage_origin_dp.1, s));
    let (px_w, px_h) = (k(STAGE_WIDTH, s).max(1), k(STAGE_HEIGHT, s).max(1));

    let surface: Box<dyn IslandSurface> = match D2dSurface::new() {
        Ok(d2d) => Box::new(d2d),
        Err(e) => {
            crate::place::log(&format!("Direct2D island init failed ({e}); falling back to GDI"));
            Box::new(GdiSurface)
        }
    };

    let hwnd = unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: instance,
            lpszClassName: w!("KalinoIsland"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("KalinoIsland"),
            w!("Kalino"),
            WS_POPUP,
            px_x,
            px_y,
            px_w,
            px_h,
            None,
            None,
            Some(instance),
            None,
        ) else {
            let _ = ready_tx.send(());
            CoUninitialize();
            return;
        };
        if let Err(e) = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) {
            crate::place::log(&format!("the dynamic island may show in pictures: {e}"));
        }
        let _ = SetPropW(h, w!("NonRudeHWND"), Some(HANDLE(1 as *mut _)));
        shared().hwnd.store(h.0 as isize, Ordering::Release);
        h
    };

    let now = monotonic();
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(ThreadState {
            hwnd,
            surface,
            dib: Dib::new(px_w, px_h).ok(),
            spring: Spring2D::new(IDLE_SIZE),
            stage,
            prev_cap_local: None,
            mode: IslandMode::Idle { connected: false },
            hub_snap: HubSnapshot::default(),
            hub_open: false,
            dormant: DormantPolicy {
                idle_since: Some(now),
                ..DormantPolicy::default()
            },
            approval: ApprovalTracker::default(),
            waveform: WaveformBuffer::default(),
            captions: CaptionLayers::default(),
            crossfade: TextCrossfade::default(),
            last_header_key: String::new(),
            listen_started: None,
            reply_expanded: false,
            reply_scroll_y: 0.0,
            reply_full_text: String::new(),
            copied_until: 0.0,
            hovered: UpgradedHit::None,
            pressed: UpgradedHit::None,
            pointer_inside_capsule: false,
            tracking_leave: false,
            drag_active: false,
            drag_moved: false,
            drag_start_cursor: (0, 0),
            drag_start_origin: (0.0, 0.0),
            mic_taps: Taps::default(),
            body_taps: Taps::default(),
            phase: 0.0,
            last_tick: now,
            last_present: 0.0,
            animating: false,
            dirty: true,
            exiting: false,
        });
    });

    let _ = ready_tx.send(());

    // Dedicated render + message loop:
    // - When animating: drain messages via PeekMessageW -> DwmFlush -> cap at 120fps -> render dirty rect.
    // - When settled: block cleanly in GetMessageW with 0% idle CPU.
    unsafe {
        let mut msg = MSG::default();
        loop {
            let (animating, dirty, exiting) = STATE.with(|c| {
                c.borrow()
                    .as_ref()
                    .map_or((false, false, true), |st| (st.animating, st.dirty, st.exiting))
            });
            if exiting {
                break;
            }
            if animating || dirty {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.exiting = true;
                            }
                        });
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if STATE.with(|c| c.borrow().as_ref().map_or(true, |st| st.exiting)) {
                    break;
                }
                if animating {
                    let _ = DwmFlush();
                    let now = monotonic();
                    let skip = STATE.with(|c| {
                        c.borrow()
                            .as_ref()
                            .map_or(false, |st| now - st.last_present < MIN_FRAME_INTERVAL * 0.92)
                    });
                    if skip {
                        continue;
                    }
                }
                render_frame();
            } else {
                if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                // Drain any coalesced follow-up messages before rendering once.
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        STATE.with(|c| {
                            if let Some(st) = c.borrow_mut().as_mut() {
                                st.exiting = true;
                            }
                        });
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if STATE.with(|c| c.borrow().as_ref().map_or(false, |st| st.dirty && !st.exiting)) {
                    render_frame();
                }
            }
        }
    }

    STATE.with(|c| {
        *c.borrow_mut() = None;
    });
    unsafe {
        CoUninitialize();
    }
}

fn schedule_wake_timer(h: HWND, delay_secs: Option<f64>) {
    unsafe {
        match delay_secs {
            Some(sec) => {
                let ms = ((sec * 1000.0).ceil() as u32).clamp(50, 10_000);
                SetTimer(Some(h), WAKE_TIMER, ms, None);
            }
            None => {
                let _ = KillTimer(Some(h), WAKE_TIMER);
            }
        }
    }
}

fn render_frame() {
    shared().voice_pending.store(false, Ordering::Release);
    if !shared().visible.load(Ordering::Relaxed) {
        STATE.with(|c| {
            if let Some(st) = c.borrow_mut().as_mut() {
                st.animating = false;
                st.dirty = false;
                schedule_wake_timer(st.hwnd, None);
            }
        });
        return;
    }
    let Some(asks) = shared().asks.get() else { return };
    let now = monotonic();
    let snap = (asks.snapshot)(now);
    let s = scale();
    let reduced = less_motion();
    let custom_pos = *shared().custom_pos.lock().unwrap();
    let wa = work_area_for(custom_pos, s);
    let fs_active = is_fullscreen_app_active();
    let ctrl_held = unsafe { ((GetAsyncKeyState(VK_CONTROL.0 as i32) as u16) & 0x8000) != 0 };

    let mut approval_fire: Option<(String, bool)> = None;

    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(st) = guard.as_mut() else { return };
        st.dirty = false;

        let dt = (now - st.last_tick).clamp(0.001, 0.05);
        st.last_tick = now;
        st.last_present = now;
        st.phase = (st.phase + dt) % (std::f64::consts::TAU * 64.0);

        // Sync Ctrl click-through state
        st.dormant.ctrl_held = ctrl_held;
        let prev_ctrl = shared().ctrl_pass.swap(ctrl_held, Ordering::Relaxed);
        if prev_ctrl != ctrl_held {
            if ctrl_held {
                set_ex_transparent(true);
            } else if !shared().aside.load(Ordering::Relaxed) {
                set_ex_transparent(false);
            }
        }

        // Sync approval card & tick 600ms hold completion
        st.approval.set_card(snap.approval.clone());
        if let ApprovalOutcome::Confirmed(id) = st.approval.tick(now) {
            approval_fire = Some((id, true));
        }

        // Sync reply full text change (reset scroll & expansion when a brand new reply arrives)
        if let Some(ref bf) = snap.reply {
            let src = if bf.full_text.is_empty() { &bf.text } else { &bf.full_text };
            if *src != st.reply_full_text {
                st.reply_full_text = src.clone();
                st.reply_expanded = false;
                st.reply_scroll_y = 0.0;
                st.copied_until = 0.0;
            }
        } else if !st.reply_full_text.is_empty() {
            st.reply_full_text.clear();
            st.reply_expanded = false;
            st.reply_scroll_y = 0.0;
            st.copied_until = 0.0;
        }

        // Sync listening elapsed timer
        let hearing_now = snap.listening || !snap.caption.trim().is_empty();
        if hearing_now {
            st.listen_started.get_or_insert(now);
        } else {
            st.listen_started = None;
            st.captions.clear();
        }
        let listen_elapsed = st.listen_started.map_or(0.0, |t0| (now - t0).max(0.0));

        // Check pointer proximity for dormant wake
        let px = shared().pointer_x.load(Ordering::Relaxed);
        let py = shared().pointer_y.load(Ordering::Relaxed);
        st.dormant.pointer_near = st.pointer_inside_capsule
            || st.drag_active
            || st.stage.pointer_near_capsule(px, py, s);
        st.dormant.fullscreen_app = fs_active;

        let is_standby = !st.approval.is_active()
            && !st.hub_open
            && !snap.thinking
            && !snap.acting
            && snap.reply.is_none()
            && !snap.listening
            && snap.caption.trim().is_empty()
            && snap.line.trim().is_empty()
            && !(snap.always && snap.connected && snap.loudness >= SPEAKING_THRESHOLD);
        let dormant_now = st.dormant.evaluate_dormant(is_standby, now);

        let mode = derive_mode(&ModeInputs {
            connected: snap.connected,
            listening: snap.listening,
            always: snap.always,
            acting: snap.acting,
            thinking: snap.thinking,
            thinking_meta: snap.thinking_meta.as_ref(),
            loudness: snap.loudness,
            listen_elapsed,
            line: &snap.line,
            caption: &snap.caption,
            reply: snap.reply.as_ref(),
            reply_expanded: st.reply_expanded,
            reply_scroll_y: st.reply_scroll_y,
            reply_copied: now < st.copied_until,
            approval: st.approval.card(),
            approval_armed: st.approval.is_armed(now),
            approval_hold_progress: st.approval.hold_progress(now),
            hub_open: st.hub_open,
            dormant: dormant_now,
        });

        // Fullscreen auto-hide (except Approval / Thinking / Acting / Hub)
        let hide_for_fs = st.dormant.hidden_by_fullscreen(&mode);
        let was_shown = shared().actually_shown.load(Ordering::Relaxed);
        if hide_for_fs {
            if was_shown {
                shared().actually_shown.store(false, Ordering::SeqCst);
                unsafe {
                    let _ = ShowWindow(st.hwnd, SW_HIDE);
                }
            }
            st.animating = false;
            // Re-check fullscreen periodically when hidden by fullscreen app
            schedule_wake_timer(st.hwnd, Some(1.0));
            return;
        } else if !was_shown {
            shared().actually_shown.store(true, Ordering::SeqCst);
            unsafe {
                let _ = ShowWindow(st.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    st.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }

        // Update spring target if target changed (preserving velocity on interruption!)
        let target = mode_target_size(&mode);
        if (target.0 - st.spring.target().0).abs() > 0.1 || (target.1 - st.spring.target().1).abs() > 0.1 {
            let preset = spring_preset_for(st.spring.value(), &mode);
            st.spring.set_target(target, preset);
        }
        let spring_moving = st.spring.step(dt, reduced);
        let cur_size = st.spring.value();

        // Update text crossfade when compact header text changes
        let header_key = match &mode {
            IslandMode::Idle { connected } => format!("idle:{connected}"),
            IslandMode::AlwaysListening { connected } => format!("always:{connected}"),
            IslandMode::Thinking { text, .. } => format!("think:{text}"),
            IslandMode::Working { text, acting, .. } => format!("work:{acting}:{text}"),
            _ => String::new(),
        };
        if header_key != st.last_header_key {
            st.last_header_key = header_key.clone();
            st.crossfade.set_text(&header_key, reduced);
        }
        let fade_moving = st.crossfade.step(dt, reduced);

        // Update rolling waveform and layered caption
        let bars = if matches!(mode, IslandMode::Listening { .. }) {
            st.waveform.update(snap.loudness, dt, st.phase)
        } else {
            st.waveform.bars()
        };
        let (cap_stable, cap_live) = match &mode {
            IslandMode::Listening { text, .. } => {
                let (a, b) = st.captions.split(text);
                (a.to_string(), b.to_string())
            }
            _ => (String::new(), String::new()),
        };

        // Compute fixed stage & exact capsule visual rectangle
        let stage = StageGeometry::compute(custom_pos, cur_size, wa);
        st.stage = stage;
        let (cl, ct, cr, cb) = stage.capsule_pixel_rect(s);
        let sh = shared();
        sh.cap_left.store(cl, Ordering::Relaxed);
        sh.cap_top.store(ct, Ordering::Relaxed);
        sh.cap_right.store(cr, Ordering::Relaxed);
        sh.cap_bottom.store(cb, Ordering::Relaxed);
        sh.dormant.store(mode.is_dormant(), Ordering::Relaxed);
        sh.hub_open.store(st.hub_open, Ordering::Relaxed);

        let stage_w_px = k(STAGE_WIDTH, s).max(1);
        let stage_h_px = k(STAGE_HEIGHT, s).max(1);
        let need_dib = st
            .dib
            .as_ref()
            .map_or(true, |d| d.w != stage_w_px || d.h != stage_h_px);
        if need_dib {
            st.dib = None;
            st.dib = Dib::new(stage_w_px, stage_h_px).ok();
            st.prev_cap_local = None;
        }
        st.mode = mode;
        st.hub_snap = snap.hub;

        let (_, (_, fade_in_a)) = st.crossfade.layers();
        let master_alpha = if ctrl_held { CTRL_PASS_ALPHA } else { 1.0 };
        let hover_hint = st.pointer_inside_capsule
            && matches!(st.mode, IslandMode::Idle { .. } | IslandMode::AlwaysListening { .. })
            && st.hovered == UpgradedHit::Body;

        if let Some(dib) = st.dib.as_ref() {
            let ctx = RenderContext {
                mode: &st.mode,
                hub_snap: &st.hub_snap,
                stage: st.stage,
                scale: s,
                phase: st.phase,
                wave_bars: bars,
                caption_stable: &cap_stable,
                caption_live: &cap_live,
                hovered: st.hovered,
                pressed: st.pressed,
                master_alpha,
                hover_hint,
                text_fade_in: fade_in_a,
            };
            if let Err(err) = st.surface.paint(dib, &ctx) {
                crate::place::log(&format!("island paint error: {err}"));
            }
            let dirty_rect = dirty_rect_for_capsule(
                st.prev_cap_local,
                st.stage.capsule_local,
                s,
                dib.w,
                dib.h,
            );
            let at = (k(st.stage.stage_origin_dp.0, s), k(st.stage.stage_origin_dp.1, s));
            put_dirty(st.hwnd, dib, at, Some(dirty_rect));
            st.prev_cap_local = Some(st.stage.capsule_local);
        }

        // Decide whether continuous 120fps DwmFlush loop is needed, or block with zero CPU!
        let continuous = spring_moving
            || fade_moving
            || matches!(
                st.mode,
                IslandMode::Listening { .. }
                    | IslandMode::Thinking { .. }
                    | IslandMode::Working { acting: true, .. }
            )
            || st.approval.is_holding()
            || snap.reply_needs_fast_timer
            || matches!(
                st.mode,
                IslandMode::Replying {
                    final_progress: Some(_),
                    ..
                }
            );
        st.animating = continuous;

        if continuous {
            schedule_wake_timer(st.hwnd, None);
        } else {
            // Compute exact next one-shot wake timer (arm guard expiry, dormant countdown, reply final 1s, copied badge).
            let mut next_wake: Option<f64> = None;
            let mut push_wake = |sec: f64| {
                if sec > 0.0 {
                    next_wake = Some(next_wake.map_or(sec, |cur| cur.min(sec)));
                }
            };
            if let Some(card) = st.approval.card() {
                if !card.is_armed(now) {
                    push_wake(card.arm_remaining(now) + 0.02);
                }
            }
            if let Some(dorm) = st.dormant.seconds_until_dormant(now) {
                push_wake(dorm + 0.05);
            }
            if let Some(ref bf) = snap.reply {
                if !bf.paused && bf.remaining > 1.05 {
                    push_wake((bf.remaining - 1.02).max(0.05));
                }
            }
            if now < st.copied_until {
                push_wake((st.copied_until - now) + 0.02);
            }
            schedule_wake_timer(st.hwnd, next_wake);
        }
    });

    if let Some((id, yes)) = approval_fire {
        (asks.answer_approval)(id, yes);
    }
}

// ------------------------------------------------------------------ Window procedure & security input filtering

fn lparam_point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Converts client pixel `(px, py)` inside the fixed stage window into capsule-local logical dp.
fn stage_client_to_capsule_dp(st: &ThreadState, px: i32, py: i32) -> (f64, f64) {
    let s = scale();
    let sx = px as f64 / s;
    let sy = py as f64 / s;
    (sx - st.stage.capsule_local.x, sy - st.stage.capsule_local.y)
}

fn ensure_mouse_leave(h: HWND, st: &mut ThreadState) {
    if !st.tracking_leave {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: h,
            dwHoverTime: 0,
        };
        if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
            st.tracking_leave = true;
        }
    }
}

fn menu_anchor_for(st: &ThreadState) -> (i32, i32) {
    let s = scale();
    let r = st.stage.capsule_screen;
    (
        ((r.x + r.w - 16.0) * s).round() as i32,
        ((r.y + r.h + 4.0) * s).round() as i32,
    )
}

/// Checks whether the current Win32 message came from agent `SendInput` (`MARK`) — strictly dropped!
fn is_injected_agent_input() -> bool {
    unsafe { GetMessageExtraInfo().0 as usize == MARK }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Hard security barrier: drop any mouse/keyboard message injected by the agent itself.
    if matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_MOUSEMOVE
            | WM_MOUSEWHEEL
            | WM_KEYDOWN
            | WM_SYSKEYDOWN
    ) && is_injected_agent_input()
    {
        return LRESULT(0);
    }

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            // Transparent stage pixels outside the real visual capsule (or when Ctrl is held)
            // return HTTRANSPARENT so clicks pass straight through to browser tabs underneath.
            if shared().ctrl_pass.load(Ordering::Relaxed) || shared().aside.load(Ordering::Relaxed) {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let (sx, sy) = lparam_point(l);
            let inside = STATE.with(|c| {
                c.borrow().as_ref().map_or(false, |st| {
                    st.stage.contains_screen_pixel(sx, sy, scale(), true, false)
                })
            });
            LRESULT(if inside { HTCLIENT as isize } else { HTTRANSPARENT as isize })
        }
        WM_ISLAND_REFRESH | WM_TIMER | WM_DISPLAYCHANGE => {
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.dirty = true;
                }
            });
            LRESULT(0)
        }
        WM_ISLAND_SHOW => {
            let on = w.0 != 0;
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    if on {
                        st.dormant.wake(monotonic());
                        st.dirty = true;
                    } else {
                        shared().actually_shown.store(false, Ordering::SeqCst);
                        st.hub_open = false;
                        st.animating = false;
                        st.dirty = false;
                        schedule_wake_timer(h, None);
                        unsafe {
                            let _ = ShowWindow(h, SW_HIDE);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_ISLAND_WAKE => {
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.dormant.wake(monotonic());
                    st.dirty = true;
                }
            });
            LRESULT(0)
        }
        WM_ISLAND_CLOSE_HUB => {
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    if st.hub_open {
                        st.hub_open = false;
                        st.dirty = true;
                    }
                }
            });
            LRESULT(0)
        }
        WM_ISLAND_DESTROY => {
            schedule_wake_timer(h, None);
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.exiting = true;
                    st.animating = false;
                }
            });
            let _ = unsafe { DestroyWindow(h) };
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hand = STATE.with(|c| {
                c.borrow().as_ref().map_or(false, |st| {
                    !matches!(st.hovered, UpgradedHit::None | UpgradedHit::Body)
                        || matches!(
                            st.mode,
                            IslandMode::Idle { .. }
                                | IslandMode::AlwaysListening { .. }
                                | IslandMode::Dormant { .. }
                        )
                })
            });
            let id = if hand { IDC_HAND } else { IDC_ARROW };
            if let Ok(cur) = unsafe { LoadCursorW(None, id) } {
                unsafe { SetCursor(Some(cur)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(h, msg, w, l) }
        }
        WM_MOUSEMOVE => {
            let (px, py) = lparam_point(l);
            let mut reply_hover_changed: Option<bool> = None;
            let mut drag_pos_update: Option<[f64; 2]> = None;

            STATE.with(|c| {
                let mut guard = c.borrow_mut();
                let Some(st) = guard.as_mut() else { return };
                ensure_mouse_leave(h, st);

                if st.drag_active {
                    let mut cur = POINT::default();
                    if unsafe { GetCursorPos(&mut cur) }.is_ok() {
                        let dx = cur.x - st.drag_start_cursor.0;
                        let dy = cur.y - st.drag_start_cursor.1;
                        if !st.drag_moved
                            && (dx.abs() >= DRAG_THRESHOLD_PX || dy.abs() >= DRAG_THRESHOLD_PX)
                        {
                            st.drag_moved = true;
                        }
                        if st.drag_moved {
                            let s = scale();
                            let raw_x = st.drag_start_origin.0 + dx as f64 / s;
                            let raw_y = st.drag_start_origin.1 + dy as f64 / s;
                            let wa = work_area_for(Some([raw_x, raw_y]), s);
                            let cap_size = st.spring.value();
                            let clamped = clamp_origin(raw_x, raw_y, cap_size.0, cap_size.1, wa);
                            drag_pos_update = Some([clamped.0, clamped.1]);
                            st.dirty = true;
                        }
                    }
                    return;
                }

                let (cx, cy) = stage_client_to_capsule_dp(st, px, py);
                let cap_size = st.spring.value();
                let hit = hit_test_mode(cx, cy, cap_size.0, cap_size.1, &st.mode, &st.hub_snap);
                let inside = hit != UpgradedHit::None;
                let prev_inside = st.pointer_inside_capsule;
                st.pointer_inside_capsule = inside;
                if prev_inside != inside && matches!(st.mode, IslandMode::Replying { .. }) {
                    reply_hover_changed = Some(inside || st.reply_expanded);
                }
                if st.approval.is_holding() && hit != UpgradedHit::ApproveConfirm {
                    st.approval.cancel_press();
                }
                if st.hovered != hit || prev_inside != inside {
                    st.hovered = hit;
                    st.dirty = true;
                }
            });

            if let Some(pos) = drag_pos_update {
                *shared().custom_pos.lock().unwrap() = Some(pos);
            }
            if let Some(paused) = reply_hover_changed {
                if let Some(asks) = shared().asks.get() {
                    (asks.reply_hover)(paused);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let mut reply_unpause = false;
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.tracking_leave = false;
                    let was_inside = st.pointer_inside_capsule;
                    st.pointer_inside_capsule = false;
                    st.hovered = UpgradedHit::None;
                    st.approval.cancel_press();
                    if was_inside && !st.reply_expanded && matches!(st.mode, IslandMode::Replying { .. }) {
                        reply_unpause = true;
                    }
                    st.dirty = true;
                }
            });
            if reply_unpause {
                if let Some(asks) = shared().asks.get() {
                    (asks.reply_hover)(false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((w.0 >> 16) as i16) as f64 / 120.0;
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    if let IslandMode::Replying {
                        preview_lines,
                        all_lines,
                        expanded: true,
                        ..
                    } = &st.mode
                    {
                        let sz = st.spring.value();
                        let layout = crate::island::ReplyLayout::compute(
                            sz.0,
                            sz.1,
                            preview_lines.len(),
                            all_lines.len(),
                            true,
                        );
                        st.reply_scroll_y = (st.reply_scroll_y - delta * 36.0)
                            .clamp(0.0, layout.max_scroll);
                        st.dirty = true;
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = lparam_point(l);
            let mut cur = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cur) };
            let now = monotonic();
            let mut started_drag = false;

            STATE.with(|c| {
                let mut guard = c.borrow_mut();
                let Some(st) = guard.as_mut() else { return };
                let (cx, cy) = stage_client_to_capsule_dp(st, px, py);
                let sz = st.spring.value();
                let hit = hit_test_mode(cx, cy, sz.0, sz.1, &st.mode, &st.hub_snap);
                st.hovered = hit;
                match hit {
                    UpgradedHit::Body => {
                        st.drag_active = true;
                        st.drag_moved = false;
                        st.drag_start_cursor = (cur.x, cur.y);
                        st.drag_start_origin = (st.stage.capsule_screen.x, st.stage.capsule_screen.y);
                        st.pressed = UpgradedHit::None;
                        started_drag = true;
                    }
                    UpgradedHit::ApproveConfirm => {
                        st.pressed = hit;
                        let _ = st.approval.on_confirm_down(now);
                        if st.approval.is_holding() {
                            st.animating = true;
                        }
                    }
                    other if other != UpgradedHit::None => {
                        st.pressed = other;
                    }
                    _ => {}
                }
                st.dirty = true;
            });
            if started_drag {
                shared().dragging.store(true, Ordering::SeqCst);
            }
            unsafe {
                SetCapture(h);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
            shared().dragging.store(false, Ordering::SeqCst);
            let (px, py) = lparam_point(l);
            let now = monotonic();

            enum PostAction {
                None,
                Mic(bool),
                Stop,
                Menu(i32, i32),
                SavePos(Option<[f64; 2]>),
                Approval(String, bool),
                Hub(HubAction),
                ReplyHover(bool),
            }

            let action = STATE.with(|c| {
                let mut guard = c.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return PostAction::None;
                };
                let (cx, cy) = stage_client_to_capsule_dp(st, px, py);
                let sz = st.spring.value();
                let release_hit = hit_test_mode(cx, cy, sz.0, sz.1, &st.mode, &st.hub_snap);

                if st.drag_active {
                    let moved = st.drag_moved;
                    let origin = (st.stage.capsule_screen.x, st.stage.capsule_screen.y);
                    st.drag_active = false;
                    st.drag_moved = false;
                    st.dirty = true;
                    if moved {
                        return PostAction::SavePos(Some([origin.0, origin.1]));
                    }
                    // Double-click resets custom position; single click on standby toggles Control Hub!
                    if st.body_taps.tap(now) == Outcome::Twice && shared().custom_pos.lock().unwrap().is_some() {
                        return PostAction::SavePos(None);
                    }
                    if matches!(
                        st.mode,
                        IslandMode::Dormant { .. }
                            | IslandMode::Idle { .. }
                            | IslandMode::AlwaysListening { .. }
                    ) {
                        st.dormant.wake(now);
                        st.hub_open = true;
                    }
                    return PostAction::None;
                }

                let pressed = std::mem::replace(&mut st.pressed, UpgradedHit::None);
                st.dirty = true;

                if pressed == UpgradedHit::ApproveConfirm {
                    match st.approval.on_confirm_up(release_hit == UpgradedHit::ApproveConfirm, now) {
                        ApprovalOutcome::Confirmed(id) => return PostAction::Approval(id, true),
                        _ => return PostAction::None,
                    }
                }
                if pressed != release_hit {
                    return PostAction::None;
                }
                match release_hit {
                    UpgradedHit::Mic => {
                        let twice = st.mic_taps.tap(now) == Outcome::Twice;
                        PostAction::Mic(twice)
                    }
                    UpgradedHit::Stop => PostAction::Stop,
                    UpgradedHit::Menu => {
                        if !st.hub_open {
                            st.hub_open = true;
                            PostAction::None
                        } else {
                            let (ax, ay) = menu_anchor_for(st);
                            PostAction::Menu(ax, ay)
                        }
                    }
                    UpgradedHit::ApproveDeny => {
                        match st.approval.on_deny_click(now) {
                            ApprovalOutcome::Denied(id) => PostAction::Approval(id, false),
                            _ => PostAction::None,
                        }
                    }
                    UpgradedHit::ReplyCopy => {
                        if copy_to_clipboard(&st.reply_full_text) {
                            st.copied_until = now + 1.6;
                        }
                        PostAction::None
                    }
                    UpgradedHit::ReplyToggleExpand => {
                        st.reply_expanded = !st.reply_expanded;
                        if !st.reply_expanded {
                            st.reply_scroll_y = 0.0;
                        }
                        PostAction::ReplyHover(st.reply_expanded || st.pointer_inside_capsule)
                    }
                    UpgradedHit::Hub(hub_hit) => {
                        if hub_hit == HubHit::Close {
                            st.hub_open = false;
                            return PostAction::None;
                        }
                        if hub_hit == HubHit::MoreMenu {
                            let (ax, ay) = menu_anchor_for(st);
                            st.hub_open = false;
                            return PostAction::Menu(ax, ay);
                        }
                        if matches!(
                            hub_hit,
                            HubHit::QuickInput | HubHit::Hotkey(_) | HubHit::Quit
                        ) {
                            st.hub_open = false;
                        }
                        PostAction::Hub(action_for_hit(hub_hit, &st.hub_snap))
                    }
                    _ => PostAction::None,
                }
            });

            if let Some(asks) = shared().asks.get() {
                match action {
                    PostAction::None => {}
                    PostAction::Mic(twice) => (asks.mic_tap)(twice),
                    PostAction::Stop => (asks.stop)(),
                    PostAction::Menu(ax, ay) => (asks.menu_at)(ax, ay),
                    PostAction::SavePos(pos) => {
                        *shared().custom_pos.lock().unwrap() = pos;
                        (asks.placed)(pos);
                    }
                    PostAction::Approval(id, yes) => (asks.answer_approval)(id, yes),
                    PostAction::Hub(act) => (asks.hub_action)(act),
                    PostAction::ReplyHover(paused) => (asks.reply_hover)(paused),
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(asks) = shared().asks.get() {
                let anchor = STATE.with(|c| {
                    c.borrow().as_ref().map(menu_anchor_for).unwrap_or((0, 0))
                });
                (asks.menu_at)(anchor.0, anchor.1);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            shared().dragging.store(false, Ordering::SeqCst);
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.drag_active = false;
                    st.drag_moved = false;
                    st.pressed = UpgradedHit::None;
                    st.approval.cancel_press();
                    st.dirty = true;
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}
