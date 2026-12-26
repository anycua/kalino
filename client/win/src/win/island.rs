//! Dedicated render-thread Win32 layered Dynamic Island (`SkyVoxIsland`):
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

fn palette_for_mode(mode: &IslandMode) -> crate::island::ascii::ShellPalette {
    use crate::island::ascii::ShellPalette;
    match mode {
        IslandMode::Dormant { connected: false, .. } | IslandMode::Idle { connected: false }
        | IslandMode::AlwaysListening { connected: false } => ShellPalette::Offline,
        IslandMode::Dormant { always: true, .. } | IslandMode::AlwaysListening { .. } => ShellPalette::Emerald,
        IslandMode::Listening { .. } => ShellPalette::Listening,
        IslandMode::Approving { .. } => ShellPalette::Approval,
        IslandMode::Hub => ShellPalette::Panel,
        _ => ShellPalette::Nebula,
    }
}

use self::d2d::D2dSurface;
use self::gdi::GdiSurface;
use self::surface::{dirty_rect_for_capsule, put_dirty, IslandSurface, RenderContext};
use super::input::MARK;
use super::screen::{monitor_scale, scale, Dib};
use crate::bubble::BubbleFrame;
use crate::hand::{Outcome, Taps};
use crate::island::approval::{ApprovalCard, ApprovalOutcome, ApprovalTracker};
use crate::island::hub::{action_for_hit, HubAction, HubHit, HubSnapshot, HubPage, SettingsLayout};
use crate::island::physics::{
    allows_press_squash, compute_snap, drag_origin_from_cursor_px, jelly_presets_for_travel,
    needs_continuous_render, normalize_persist_origin, project_flick, resolve_docked_origin,
    BodyDownEffect, BodyUpEffect, ClickCoordinator, DockAnchor, JellyDeform, PersistPos,
    PositionSpring, VelocityTracker, VoiceBreath, DOUBLE_CLICK_WINDOW_MS,
};
use crate::model_menu::Act;
use crate::island::spring::{CaptionLayers, Spring2D, TextCrossfade, WaveformBuffer};
use crate::island::tokens::{
    CTRL_PASS_ALPHA, MIN_FRAME_INTERVAL, SAFE_MAX_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_WIDTH,
    SAFE_MIN_CAPSULE_HEIGHT, SAFE_MIN_CAPSULE_WIDTH, STAGE_HEIGHT, STAGE_WIDTH,
};
use crate::island::{
    default_origin, derive_mode, hit_test_mode, mode_target_size, DormantPolicy, IslandMode,
    ModeInputs, RectF, StageGeometry, ThinkingMeta, UpgradedHit, WorkArea, IDLE_SIZE,
    SPEAKING_THRESHOLD,
};
use crate::wire::monotonic;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_LBUTTON, VK_ESCAPE, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_ISLAND_REFRESH: u32 = WM_APP + 30;
const WM_ISLAND_SHOW: u32 = WM_APP + 31;
const WM_ISLAND_WAKE: u32 = WM_APP + 32;
const WM_ISLAND_CLOSE_HUB: u32 = WM_APP + 33;
const WM_ISLAND_DESTROY: u32 = WM_APP + 34;
const WM_ISLAND_STYLE: u32 = WM_APP + 35;
const WM_ISLAND_CANCEL: u32 = WM_APP + 36;
const INPUT_TIMER: usize = 2;
const HUB_CLICK_TIMER: usize = 3;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WAKE_TIMER: usize = 1;
const DRAG_THRESHOLD_DP: f64 = 4.0;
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
    pub line_until: Option<f64>,
    pub caption: String,
    pub reply: Option<BubbleFrame>,
    pub reply_needs_fast_timer: bool,
    pub approval: Option<ApprovalCard>,
    pub hub: Option<HubSnapshot>,
}

/// Cross-thread callbacks dispatched from the island render thread back into `ui.rs`.
pub struct Asks {
    pub snapshot: fn(f64, bool) -> IslandSnapshot,
    pub mic_tap: fn(bool),
    pub stop: fn(),
    pub menu_at: fn(i32, i32),
    pub placed: fn(Option<[f64; 2]>),
    pub answer_approval: fn(ApprovalCard, bool),
    pub hub_action: fn(HubAction),
    pub model: fn(Act),
    pub reply_hover: fn(bool),
}

struct IslandShared {
    hwnd: AtomicIsize,
    visible: AtomicBool,
    actually_shown: AtomicBool,
    dormant: AtomicBool,
    hub_open: AtomicBool,
    dragging: AtomicBool,
    aside: AtomicUsize,
    near: AtomicBool,
    margin: AtomicI32,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    stopping: AtomicBool,
    fs_hidden: AtomicBool,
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
        aside: AtomicUsize::new(0),
        near: AtomicBool::new(false),
        margin: AtomicI32::new(28),
        thread: Mutex::new(None),
        stopping: AtomicBool::new(false),
        fs_hidden: AtomicBool::new(false),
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
pub struct StandAsideGuard;

impl Drop for StandAsideGuard {
    fn drop(&mut self) {
        if shared().aside.fetch_sub(1, Ordering::AcqRel) == 1 {
            post_style();
        }
    }
}

/// Temporarily sets `WS_EX_TRANSPARENT` on the island window so agent clicks pass straight through.
pub fn stand_aside() -> StandAsideGuard {
    shared().aside.fetch_add(1, Ordering::AcqRel);
    let guard = StandAsideGuard;
    if let Some(h) = hwnd() {
        unsafe {
            // Apply on the HWND owner, without ever blocking a low-level hook.
            let _ = SendMessageTimeoutW(h, WM_ISLAND_STYLE, WPARAM(0), LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK, 150, None);
        }
    }
    guard
}

fn passing() -> bool {
    shared().aside.load(Ordering::Acquire) != 0 || shared().ctrl_pass.load(Ordering::Acquire)
}

fn post_style() {
    if let Some(h) = hwnd() {
        let _ = unsafe { PostMessageW(Some(h), WM_ISLAND_STYLE, WPARAM(0), LPARAM(0)) };
    }
}

pub fn update_ctrl(held: bool) {
    if shared().ctrl_pass.swap(held, Ordering::AcqRel) != held {
        post_style();
        refresh();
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

/// Spawns the dedicated `skyvox-island` render thread and creates the hidden fixed-stage layered window.
pub fn create(custom_pos: Option<[f64; 2]>, asks: Asks) {
    *shared().custom_pos.lock().unwrap() = custom_pos;
    let _ = shared().asks.set(asks);

    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
    *shared().thread.lock().unwrap() = std::thread::Builder::new()
        .name("skyvox-island".into())
        .spawn(move || {
            island_thread_main(ready_tx);
        }).ok();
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

pub fn enabled() -> bool {
    shared().visible.load(Ordering::Acquire)
}

pub fn suppressed() -> bool {
    enabled() && shared().fs_hidden.load(Ordering::Acquire)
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
pub fn close_hub_if_open() -> bool {
    if shared().hub_open.load(Ordering::Relaxed) {
        if let Some(h) = hwnd() {
            unsafe {
                return PostMessageW(Some(h), WM_ISLAND_CLOSE_HUB, WPARAM(0), LPARAM(0)).is_ok();
            }
        }
    }
    false
}

/// Requests an asynchronous render pass on the dedicated island thread; safe from any thread.
pub fn refresh() {
    if !shared().visible.load(Ordering::Relaxed) {
        return;
    }
    if let Some(h) = hwnd() {
        if !shared().voice_pending.swap(true, Ordering::AcqRel)
            && unsafe { PostMessageW(Some(h), WM_ISLAND_REFRESH, WPARAM(0), LPARAM(0)) }.is_err() {
            shared().voice_pending.store(false, Ordering::Release);
        }
    }
}

/// Wakes the Dynamic Island when live microphone audio arrives, coalescing redundant messages.
pub fn on_voice(level: f64) {
    if !shared().visible.load(Ordering::Relaxed) || level < SPEAKING_THRESHOLD {
        return;
    }
    refresh();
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
    if !super::ui::hook_active() {
        update_ctrl(unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 });
    }
    // Wake dormant island as soon as cursor enters proximity zone around the top bar.
    let l = sh.cap_left.load(Ordering::Relaxed);
    let t = sh.cap_top.load(Ordering::Relaxed);
    let r = sh.cap_right.load(Ordering::Relaxed);
    let b = sh.cap_bottom.load(Ordering::Relaxed);
    let margin = sh.margin.load(Ordering::Relaxed);
    let near = px >= l - margin && px <= r + margin && py >= t - margin && py <= b + margin;
    if sh.near.swap(near, Ordering::Relaxed) != near {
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
    if passing() {
        return false;
    }
    if sh.dragging.load(Ordering::Relaxed) {
        return true;
    }
    let l = sh.cap_left.load(Ordering::Relaxed);
    let t = sh.cap_top.load(Ordering::Relaxed);
    let r = sh.cap_right.load(Ordering::Relaxed);
    let b = sh.cap_bottom.load(Ordering::Relaxed);
    crate::island::capsule_contains((px-l) as f64, (py-t) as f64, (r-l) as f64, (b-t) as f64,
        sh.margin.load(Ordering::Relaxed) as f64 / crate::island::tokens::DORMANT_WAKE_MARGIN)
}

/// Screen pixel `(center_x, bottom_y)` of the current capsule so the Quick Text Input bar
/// anchors neatly right underneath the Dynamic Island.
pub fn anchor_bottom_center() -> (i32, i32) {
    let sh = shared();
    let l = sh.cap_left.load(Ordering::Relaxed);
    let r = sh.cap_right.load(Ordering::Relaxed);
    let b = sh.cap_bottom.load(Ordering::Relaxed);
    if shown() && r > l {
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
    shared().stopping.store(true, Ordering::Release);
    shared().visible.store(false, Ordering::SeqCst);
    shared().actually_shown.store(false, Ordering::SeqCst);
    shared().dragging.store(false, Ordering::SeqCst);
    let raw = shared().hwnd.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_ISLAND_DESTROY, WPARAM(0), LPARAM(0));
        }
    }
    let worker = shared().thread.lock().unwrap().take();
    if let Some(worker) = worker {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while !worker.is_finished() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if worker.is_finished() {
            let _ = worker.join();
        } else {
            crate::place::log("island shutdown exceeded 500 ms");
        }
    }
}

// ------------------------------------------------------------------ Island thread state

struct ThreadState {
    hwnd: HWND,
    scale: f64,
    input_timer: bool,
    surface: Box<dyn IslandSurface>,
    dib: Option<Dib>,
    spring: Spring2D,
    jelly: JellyDeform,
    voice_breath: VoiceBreath,
    vel_tracker: VelocityTracker,
    pos_spring: PositionSpring,
    dock: DockAnchor,
    glide_dest_saved: Option<[f64; 2]>,
    glide_dest_dock: DockAnchor,
    base_origin_primary: (f64, f64),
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
    grabbed_mid_glide: bool,
    drag_start_cursor: (i32, i32),
    drag_cursor_px: (i32, i32),
    drag_grab_ratio: (f64, f64),
    click_coord: ClickCoordinator,
    mic_taps: Taps,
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

fn work_area_for_monitor(monitor: HMONITOR, s: f64) -> WorkArea {
    unsafe {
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

/// Locates the monitor containing the capsule's centre point (expressed in primary-monitor DIPs),
/// and reports whether it is the primary monitor.
fn monitor_for_capsule_center(
    pos_primary: Option<[f64; 2]>,
    size_primary: (f64, f64),
    primary: f64,
) -> (HMONITOR, bool) {
    unsafe {
        let primary_mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let Some([x, y]) = pos_primary else {
            return (primary_mon, true);
        };
        let cx = k(x + size_primary.0 * 0.5, primary);
        let cy = k(y + size_primary.1 * 0.5, primary);
        let mon = MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONEAREST);
        (mon, mon == primary_mon)
    }
}

/// Unified helper to enter the 120fps animation loop without a stale `last_tick` causing
/// a 50ms first-frame jump (~6 skipped 120fps frames) when waking from idle.
fn kick_anim(st: &mut ThreadState, now: f64) {
    if !st.animating {
        st.last_tick = now;
        st.animating = true;
    }
    st.dirty = true;
}

/// Returns the bounding rectangle of the entire multi-monitor virtual desktop in physical pixels.
fn virtual_desktop_px() -> WorkArea {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN) as f64;
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN) as f64;
        let width = (GetSystemMetrics(SM_CXVIRTUALSCREEN) as f64).max(1.0);
        let height = (GetSystemMetrics(SM_CYVIRTUALSCREEN) as f64).max(1.0);
        WorkArea { left, top, width, height }
    }
}

/// Cancels any deferred 220ms custom-position single-click Hub-open timer.
fn cancel_deferred_hub_click(h: HWND, st: &mut ThreadState) {
    st.click_coord.cancel();
    unsafe {
        let _ = KillTimer(Some(h), HUB_CLICK_TIMER);
    }
}

/// Extracts any unpersisted glide destination so hiding or destroying the island mid-glide never loses it.
fn flush_pending_persist(st: &mut ThreadState) -> Option<Option<[f64; 2]>> {
    st.pos_spring.take_pending_persist().map(|p| match p {
        PersistPos::TopCenter => None,
        PersistPos::Custom(xy) => Some(xy),
    })
}

/// Launches a smooth 2D fly-back to the primary monitor's top-center from the undeformed `base_origin_primary`.
fn start_fly_home(h: HWND, st: &mut ThreadState, now: f64, reduced: bool) {
    cancel_deferred_hub_click(h, st);
    st.hub_open = false;
    let primary = scale();
    let primary_mon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let primary_wa = work_area_for_monitor(primary_mon, primary);
    let cur_size = st.spring.value();
    let top_center = default_origin(cur_size.0, cur_size.1, primary_wa);
    st.dock = DockAnchor::TOP_CENTER;
    st.glide_dest_saved = None;
    st.glide_dest_dock = DockAnchor::TOP_CENTER;
    st.pos_spring
        .fly_to_top_center(st.base_origin_primary, top_center, reduced);
    kick_anim(st, now);
}

/// Computes omnidirectional magnetic snapping from the undeformed `base_origin_primary` and `vel_primary`,
/// normalizes docked persistence against `IDLE_SIZE` on the destination monitor, and starts the 2D glide.
fn start_snap_from_current(st: &mut ThreadState, vel_primary: (f64, f64), now: f64, reduced: bool) {
    let primary = scale();
    let cur_primary = st.base_origin_primary;
    let (bw, bh) = st.spring.value();
    let cap_primary = (bw * st.scale / primary, bh * st.scale / primary);
    let projected_primary = project_flick(cur_primary, vel_primary);
    let (mon, is_primary) = monitor_for_capsule_center(
        Some([projected_primary.0, projected_primary.1]),
        cap_primary,
        primary,
    );
    let mon_s = monitor_scale(mon);
    let wa_mon = work_area_for_monitor(mon, mon_s);
    let origin_mon = (
        cur_primary.0 * primary / mon_s,
        cur_primary.1 * primary / mon_s,
    );
    let vel_mon = (
        vel_primary.0 * primary / mon_s,
        vel_primary.1 * primary / mon_s,
    );
    let size_mon = (bw * st.scale / mon_s, bh * st.scale / mon_s);
    let snap = compute_snap(origin_mon, vel_mon, size_mon, wa_mon);
    let dock = snap.dock_anchor();
    st.dock = dock;

    let target_primary = (
        snap.target.0 * mon_s / primary,
        snap.target.1 * mon_s / primary,
    );
    // Normalize persisted origin against IDLE_SIZE on the destination monitor so restarts across
    // mixed DPIs or while expanded into Hub still infer the exact same DockAnchor.
    let persist_mon = normalize_persist_origin(snap.target, dock, wa_mon);
    let persist_primary = [
        persist_mon.0 * mon_s / primary,
        persist_mon.1 * mon_s / primary,
    ];
    let (persist, dest_saved) = if is_primary && snap.is_top_center {
        (PersistPos::TopCenter, None)
    } else {
        (PersistPos::Custom(persist_primary), Some(persist_primary))
    };
    st.glide_dest_saved = dest_saved;
    st.glide_dest_dock = dock;

    let impact_x = snap.snapped_x.map(|edge| {
        let spd = if snap.hit_wall_x {
            vel_mon.0.abs().max(900.0)
        } else {
            vel_mon.0.abs()
        };
        (edge, spd)
    });
    let impact_y = snap.snapped_y.map(|edge| {
        let spd = if snap.hit_wall_y {
            vel_mon.1.abs().max(900.0)
        } else {
            vel_mon.1.abs()
        };
        (edge, spd)
    });
    st.pos_spring.start_glide(
        cur_primary,
        target_primary,
        vel_primary,
        impact_x,
        impact_y,
        Some(persist),
        reduced,
    );
    kick_anim(st, now);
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
        work_area_for_monitor(monitor, s)
    }
}

/// Detects whether another application has a true exclusive/borderless fullscreen window covering
/// `island_monitor` (e.g., F11 video/browser fullscreen or fullscreen game).
/// Regular maximized desktop apps (such as T3 Code, Edge, Chrome, VS Code—even with auto-hide
/// taskbar) keep `WS_MAXIMIZE` + `WS_CAPTION`/`WS_THICKFRAME` and must NOT hide the island.
fn is_fullscreen_app_active(island_monitor: HMONITOR) -> bool {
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
        // Standard maximized desktop windows (Electron/Chromium/Win32 apps with titlebar or resize
        // frame) are NOT exclusive fullscreen even when taskbar auto-hide lets them span rcMonitor.
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        let has_chrome = (style & (WS_CAPTION.0 | WS_THICKFRAME.0)) != 0;
        if IsZoomed(fg).as_bool() && has_chrome {
            return false;
        }
        let mut r = RECT::default();
        let got_dwm = DwmGetWindowAttribute(
            fg,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !got_dwm && GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if mon != island_monitor {
            return false;
        }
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

fn copy_to_clipboard(owner: HWND, text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else { return false };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        if OpenClipboard(Some(owner)).is_err() {
            let _ = GlobalFree(Some(hmem));
            return false;
        }
        let ok = EmptyClipboard().is_ok() && SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(hmem.0))).is_ok();
        let _ = CloseClipboard();
        if !ok {
            let _ = GlobalFree(Some(hmem));
        }
        ok
    }
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK, event: u32, window: HWND, object: i32, child: i32, _: u32, _: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        super::ui::on_foreground_change();
        refresh();
    } else if object == OBJID_WINDOW.0 && child == 0 && window == unsafe { GetForegroundWindow() } {
        refresh();
    }
}

struct ComApartment(bool);
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn island_thread_main(ready_tx: std::sync::mpsc::SyncSender<()>) {
    let _com = ComApartment(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());

    let primary = scale();
    let custom_pos = *shared().custom_pos.lock().unwrap();
    let (init_mon, _) = monitor_for_capsule_center(custom_pos, IDLE_SIZE, primary);
    let s = monitor_scale(init_mon);
    let wa = work_area_for_monitor(init_mon, s);
    let local_pos = custom_pos.map(|[x, y]| [x * primary / s, y * primary / s]);
    let initial_dock = DockAnchor::infer(local_pos, IDLE_SIZE, wa);
    let init_origin_local = resolve_docked_origin(local_pos, initial_dock, IDLE_SIZE, wa);
    let stage = StageGeometry::compute(
        if local_pos.is_none() { None } else { Some([init_origin_local.0, init_origin_local.1]) },
        IDLE_SIZE,
        wa,
    );
    let (px_x, px_y) = (k(stage.stage_origin_dp.0, s), k(stage.stage_origin_dp.1, s));
    let (px_w, px_h) = (k(STAGE_WIDTH, s).max(1), k(STAGE_HEIGHT, s).max(1));

    let surface: Box<dyn IslandSurface> = match D2dSurface::new() {
        Ok(d2d) => Box::new(d2d),
        Err(e) => {
            crate::place::log(&format!("Direct2D island init failed ({e}); falling back to GDI"));
            Box::new(GdiSurface::default())
        }
    };

    let hwnd = unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: instance,
            lpszClassName: w!("SkyVoxIsland"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("SkyVoxIsland"),
            w!("SkyVox"),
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
    let init_base_primary = (init_origin_local.0 * s / primary, init_origin_local.1 * s / primary);
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(ThreadState {
            hwnd,
            scale: s,
            input_timer: false,
            surface,
            dib: Dib::new(px_w, px_h).ok(),
            spring: Spring2D::new(IDLE_SIZE),
            jelly: JellyDeform::default(),
            voice_breath: VoiceBreath::default(),
            vel_tracker: VelocityTracker::default(),
            pos_spring: PositionSpring::default(),
            dock: initial_dock,
            glide_dest_saved: custom_pos,
            glide_dest_dock: initial_dock,
            base_origin_primary: init_base_primary,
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
            grabbed_mid_glide: false,
            drag_start_cursor: (0, 0),
            drag_cursor_px: (0, 0),
            drag_grab_ratio: (0.5, 0.5),
            click_coord: ClickCoordinator::default(),
            mic_taps: Taps::default(),
            phase: 0.0,
            last_tick: now,
            last_present: 0.0,
            animating: false,
            dirty: true,
            exiting: false,
        });
    });

    let hooks = [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_LOCATIONCHANGE].map(|event| unsafe {
        SetWinEventHook(event, event, None, Some(foreground_changed), 0, 0,
            WINEVENT_OUTOFCONTEXT | if event == EVENT_SYSTEM_FOREGROUND { 0 } else { WINEVENT_SKIPOWNPROCESS })
    });
    set_ex_transparent(passing());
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
            if exiting || shared().stopping.load(Ordering::Acquire) {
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
                    let before = monotonic();
                    let flushed = DwmFlush().is_ok();
                    let now = monotonic();
                    let skip = STATE.with(|c| {
                        c.borrow()
                            .as_ref()
                            .is_some_and(|st| now - st.last_present < MIN_FRAME_INTERVAL - 0.00035)
                    });
                    if skip {
                        if !flushed || now - before < 0.0005 {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        continue;
                    }
                }
                render_frame();
            } else {
                if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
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

    unsafe {
        for hook in hooks {
            if !hook.is_invalid() {
                let _ = UnhookWinEvent(hook);
            }
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    shared().hwnd.store(0, Ordering::Release);
    let state = STATE.with(|c| c.borrow_mut().take());
    drop(state);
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

fn retry_frame(st: &mut ThreadState) -> bool {
    // An unpresented layout must never receive clicks meant for the old pixels.
    let release = cancel_press(st);
    st.approval.clear();
    st.prev_cap_local = None;
    st.animating = false;
    if shared().actually_shown.swap(false, Ordering::AcqRel) {
        let _ = unsafe { ShowWindow(st.hwnd, SW_HIDE) };
    }
    schedule_wake_timer(st.hwnd, Some(0.25));
    release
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
    let Some(h) = hwnd() else { return };
    let (hub_open, dragging_moved, drag_cursor_px, active_glide_pos) = STATE.with(|c| {
        c.borrow().as_ref().map_or((false, false, (0, 0), None), |st| {
            (
                st.hub_open,
                st.drag_active && st.drag_moved,
                st.drag_cursor_px,
                st.pos_spring.is_active().then(|| {
                    let p = st.pos_spring.value();
                    [p.0, p.1]
                }),
            )
        })
    });
    let snap = (asks.snapshot)(now, hub_open);
    let reduced = less_motion();
    // Persisted coordinates are primary-monitor DIPs.
    // - While dragging: select the monitor directly under the pointer cursor (no seam wall).
    // - While idle/expanded: always use the stable IDLE_SIZE reference so expanding Hub near a
    //   right/bottom edge never spills its centre into an adjacent display.
    // - Always derive DPI from monitor_scale(monitor) so overhanging transparent stage pixels never misreport DPI.
    let primary = scale();
    let saved = *shared().custom_pos.lock().unwrap();
    let monitor = if dragging_moved {
        unsafe {
            MonitorFromPoint(
                POINT { x: drag_cursor_px.0, y: drag_cursor_px.1 },
                MONITOR_DEFAULTTONEAREST,
            )
        }
    } else {
        let lookup_pos = active_glide_pos.or(saved);
        monitor_for_capsule_center(lookup_pos, IDLE_SIZE, primary).0
    };
    let s = monitor_scale(monitor);
    let mut wa = work_area_for_monitor(monitor, s);
    // Small, highly scaled displays can have less than one hub of usable DIPs.
    // Keep drawing, hit testing and the persisted monitor anchor on the same scale.
    let s = if hub_open {
        let (w, h) = mode_target_size(&IslandMode::Hub);
        let fit = (wa.width / (w + 12.0)).min(wa.height / (h + 16.0)).min(1.0);
        if fit < 1.0 {
            wa = work_area_for_monitor(monitor, s * fit);
        }
        s * fit
    } else {
        s
    };
    let to_local_pos = |pos_primary: [f64; 2]| [pos_primary[0] * primary / s, pos_primary[1] * primary / s];
    let fs_active = is_fullscreen_app_active(monitor);
    let ctrl_held = if super::ui::hook_active() { shared().ctrl_pass.load(Ordering::Acquire) }
        else { unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 } };
    update_ctrl(ctrl_held);

    let mut approval_fire = None;
    let mut release_capture = false;
    let mut reply_pause = None;
    let mut persist_now: Option<Option<[f64; 2]>> = None;

    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(st) = guard.as_mut() else { return };
        st.dirty = false;

        let dt = if st.animating { (now - st.last_tick).clamp(0.001, 0.05) } else { MIN_FRAME_INTERVAL };
        st.last_tick = now;
        st.last_present = now;
        st.phase = (st.phase + dt) % (std::f64::consts::TAU * 64.0);

        // Sync Ctrl click-through state
        st.dormant.ctrl_held = ctrl_held;
        let changed = st.approval.card() != snap.approval.as_ref();
        let reset_guard = changed || (st.scale != s && !st.drag_active);
        if reset_guard {
            release_capture = cancel_press(st);
            st.approval.set_card(snap.approval.clone());
            if st.approval.is_active() {
                st.approval.start_guard(now);
                st.hub_open = false;
            }
        }
        st.scale = s;
        if st.approval.is_holding() {
            if !hold_valid(st) {
                release_capture = cancel_press(st);
            } else if let ApprovalOutcome::Confirmed(_) = st.approval.tick(now) {
                approval_fire = snap.approval.clone();
                release_capture = cancel_press(st);
            }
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
        st.dormant.pointer_near = st.drag_active
            || st.stage.pointer_near_capsule(px, py, s);
        shared().near.store(st.dormant.pointer_near, Ordering::Relaxed);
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
        shared().fs_hidden.store(hide_for_fs, Ordering::Release);
        if let Some(bf) = &snap.reply {
            let pause = !hide_for_fs && matches!(mode, IslandMode::Replying { .. })
                && (st.reply_expanded || st.pointer_inside_capsule);
            if pause != bf.paused {
                reply_pause = Some(pause);
            }
        }
        let poll = !hide_for_fs && !super::ui::hook_active() &&
            (st.hub_open || ctrl_held || st.stage.contains_screen_pixel(px, py, s, true, false));
        if st.input_timer != poll {
            st.input_timer = poll;
            unsafe {
                if poll { SetTimer(Some(h), INPUT_TIMER, 30, None); }
                else { let _ = KillTimer(Some(h), INPUT_TIMER); }
            }
        }
        let was_shown = shared().actually_shown.load(Ordering::Relaxed);
        if hide_for_fs {
            if was_shown {
                shared().actually_shown.store(false, Ordering::SeqCst);
                unsafe {
                    let _ = ShowWindow(st.hwnd, SW_HIDE);
                }
            }
            st.animating = false;
            release_capture |= cancel_press(st);
            schedule_wake_timer(st.hwnd, None);
            return;
        }

        // Update travel-adaptive Q-bouncy size spring (overshoot capped <= 4dp, preserving velocity on interruption).
        let target = mode_target_size(&mode);
        if (target.0 - st.spring.target().0).abs() > 0.1 || (target.1 - st.spring.target().1).abs() > 0.1 {
            let (pw, ph) = jelly_presets_for_travel(st.spring.value(), &mode);
            st.spring.set_target_per_axis(target, pw, ph);
        }
        let spring_moving = st.spring.step_clamped(
            dt,
            reduced,
            (SAFE_MIN_CAPSULE_WIDTH, SAFE_MAX_CAPSULE_WIDTH),
            (SAFE_MIN_CAPSULE_HEIGHT, SAFE_MAX_CAPSULE_HEIGHT),
        );
        let cur_base_size = st.spring.value();

        // Decay drag stretch back to zero if the user pauses pointer movement mid-drag.
        if st.drag_active && st.drag_moved && st.vel_tracker.idle_since_last(now) > 0.045 {
            st.jelly.release_drag(reduced);
        }

        // Advance 2D relative-offset position spring tracking the live docked destination for `cur_base_size`
        // so concurrent size morphs (e.g. closing Hub into AlwaysListening) land with 0dp jump.
        let mut pos_moving = false;
        let mut live_pos_primary = saved;
        if st.pos_spring.is_active() {
            let live_target_primary = if st.glide_dest_saved.is_none() && st.glide_dest_dock.is_top_center() {
                let primary_mon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
                let primary_wa = work_area_for_monitor(primary_mon, primary);
                default_origin(cur_base_size.0, cur_base_size.1, primary_wa)
            } else {
                let (dest_mon, _) = monitor_for_capsule_center(st.glide_dest_saved, IDLE_SIZE, primary);
                let dest_s = monitor_scale(dest_mon);
                let dest_wa = work_area_for_monitor(dest_mon, dest_s);
                let dest_local = st.glide_dest_saved.map(|[x, y]| [x * primary / dest_s, y * primary / dest_s]);
                let dest_mon_dp = resolve_docked_origin(dest_local, st.glide_dest_dock, cur_base_size, dest_wa);
                (dest_mon_dp.0 * dest_s / primary, dest_mon_dp.1 * dest_s / primary)
            };
            let step = st.pos_spring.step_tracking(dt, reduced, live_target_primary, &mut st.jelly);
            pos_moving = step.moving;
            if let Some(persist) = step.settled_persist {
                let next_saved = match persist {
                    PersistPos::TopCenter => None,
                    PersistPos::Custom(xy) => Some(xy),
                };
                live_pos_primary = next_saved;
                persist_now = Some(next_saved);
            } else {
                live_pos_primary = Some([step.pos.0, step.pos.1]);
            }
        }

        // Advance subtle voice-energy width breathing (Listening mode only) and jelly deformation springs.
        let voice_moving = st.voice_breath.step(
            matches!(mode, IslandMode::Listening { .. }),
            snap.loudness,
            st.phase,
            dt,
            reduced,
        );
        let deform_moving = st.jelly.step(dt, reduced);

        // Final rendered size after squash/stretch + voice breathing, clamped inside safe shadow bounds.
        let render_size = st.jelly.apply_to_size(cur_base_size, st.voice_breath.width_delta());

        // Update text crossfade when compact header text changes
        let (prefix, text) = match &mode {
            IslandMode::Idle { connected } => ("idle:", if *connected { "on" } else { "off" }),
            IslandMode::AlwaysListening { connected } => ("always:", if *connected { "on" } else { "off" }),
            IslandMode::Thinking { text, .. } => ("think:", text.as_str()),
            IslandMode::Working { text, acting, .. } => (if *acting { "act:" } else { "work:" }, text.as_str()),
            IslandMode::Hub => match st.hub_snap.nav.page {
                HubPage::Main => ("hub:", "main"),
                HubPage::More => ("hub:", "more"),
                HubPage::Models => ("models:", st.hub_snap.nav.current_title().unwrap_or("")),
            },
            _ => ("", ""),
        };
        if st.last_header_key.strip_prefix(prefix) != Some(text) {
            st.last_header_key.clear();
            st.last_header_key.push_str(prefix);
            st.last_header_key.push_str(text);
            st.crossfade.set_text(&st.last_header_key, reduced);
        }
        let fade_moving = st.crossfade.step(dt, reduced);

        // Update rolling waveform and layered caption
        let bars = if matches!(mode, IslandMode::Listening { .. }) {
            st.waveform.update(snap.loudness, dt, st.phase)
        } else {
            st.waveform.bars()
        };

        // Compute anchor origin: bypass DockAnchor ONLY during active movement (drag_moved or pos_moving),
        // never on a stationary press! During live drags allow spanning monitor seams seamlessly.
        let local_pos = live_pos_primary.map(to_local_pos);
        let actively_dragging = st.drag_active && st.drag_moved;
        let base_origin = if actively_dragging || pos_moving {
            match local_pos {
                Some([x, y]) => (x, y),
                None => default_origin(cur_base_size.0, cur_base_size.1, wa),
            }
        } else {
            resolve_docked_origin(local_pos, st.dock, cur_base_size, wa)
        };
        // Persist the exact undeformed base origin in primary DIPs so press/release/fly-home never jump by stretch delta.
        st.base_origin_primary = (base_origin.0 * s / primary, base_origin.1 * s / primary);

        let centered_origin = (
            base_origin.0 - (render_size.0 - cur_base_size.0) * 0.5,
            base_origin.1 - (render_size.1 - cur_base_size.1) * 0.5,
        );
        let stage = if actively_dragging || pos_moving {
            // Do not clamp to a single monitor's rcWork while crossing between monitors during drag/glide.
            let stage_w = STAGE_WIDTH;
            let stage_h = STAGE_HEIGHT;
            let cap_local_x = (stage_w - render_size.0) * 0.5;
            let cap_local_y = crate::island::tokens::STAGE_PAD_TOP;
            StageGeometry {
                stage_origin_dp: (centered_origin.0 - cap_local_x, centered_origin.1 - cap_local_y),
                stage_size_dp: (stage_w, stage_h),
                capsule_local: RectF {
                    x: cap_local_x,
                    y: cap_local_y,
                    w: render_size.0,
                    h: render_size.1,
                },
                capsule_screen: RectF {
                    x: centered_origin.0,
                    y: centered_origin.1,
                    w: render_size.0,
                    h: render_size.1,
                },
            }
        } else if local_pos.is_none() && (render_size.1 - cur_base_size.1).abs() < 0.05 {
            StageGeometry::compute(None, render_size, wa)
        } else {
            StageGeometry::compute(Some([centered_origin.0, centered_origin.1]), render_size, wa)
        };
        st.stage = stage;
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
        let (cap_stable, cap_live) = match &st.mode {
            IslandMode::Listening { text, .. } => st.captions.split(text),
            _ => ("", ""),
        };
        if let Some(hub) = snap.hub {
            if st.hub_snap.refresh_from(hub) && matches!(st.pressed, UpgradedHit::Hub(HubHit::Model(_))) {
                st.pressed = UpgradedHit::None;
            }
        } else {
            st.hub_snap.listening = snap.listening;
            st.hub_snap.always = snap.always;
        }

        let (_, (_, fade_in_a)) = st.crossfade.layers();
        let master_alpha = if ctrl_held { CTRL_PASS_ALPHA } else { 1.0 };
        let hover_hint = st.pointer_inside_capsule
            && matches!(st.mode, IslandMode::Idle { .. } | IslandMode::AlwaysListening { .. })
            && st.hovered == UpgradedHit::Body;

        if let Some(dib) = st.dib.as_ref() {
            let dirty = st.prev_cap_local.map(|prev| dirty_rect_for_capsule(
                Some(prev), st.stage.capsule_local, s, dib.w, dib.h,
            ));
            let ctx = RenderContext {
                dirty,
                mode: &st.mode,
                hub_snap: &st.hub_snap,
                stage: st.stage,
                scale: s,
                phase: if matches!(st.mode, IslandMode::Idle { .. } | IslandMode::AlwaysListening { .. }) {
                    now
                } else { st.phase },
                wave_bars: bars,
                caption_stable: cap_stable,
                caption_live: cap_live,
                hovered: st.hovered,
                pressed: st.pressed,
                master_alpha: 1.0,
                hover_hint,
                text_fade_in: fade_in_a,
                reduced_motion: reduced,
            };
            if let Err(err) = st.surface.paint(dib, &ctx) {
                crate::place::log(&format!("island paint error: {err}, switching to GDI"));
                st.surface = Box::new(GdiSurface::default());
                if st.surface.paint(dib, &ctx).is_err() {
                    release_capture |= retry_frame(st);
                    return;
                }
            }
            let at = (k(st.stage.stage_origin_dp.0, s), k(st.stage.stage_origin_dp.1, s));
            if !put_dirty(st.hwnd, dib, at, dirty, master_alpha) {
                release_capture |= retry_frame(st);
                return;
            }
            st.prev_cap_local = Some(st.stage.capsule_local);
            let (cl, ct, cr, cb) = stage.capsule_pixel_rect(s);
            let sh = shared();
            sh.margin.store(k(crate::island::tokens::DORMANT_WAKE_MARGIN, s), Ordering::Relaxed);
            sh.cap_left.store(cl, Ordering::Relaxed);
            sh.cap_top.store(ct, Ordering::Relaxed);
            sh.cap_right.store(cr, Ordering::Relaxed);
            sh.cap_bottom.store(cb, Ordering::Relaxed);
            sh.dormant.store(st.mode.is_dormant(), Ordering::Relaxed);
            sh.hub_open.store(st.hub_open, Ordering::Relaxed);
            if !was_shown && enabled() {
                unsafe {
                    let _ = ShowWindow(st.hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(st.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                sh.actually_shown.store(true, Ordering::Release);
            }
            if st.approval.is_active() && reset_guard {
                st.approval.start_guard(monotonic());
            }
        } else {
            release_capture |= retry_frame(st);
            return;
        }

        // Decide whether continuous 120fps DwmFlush loop is needed, or block with ~0% idle CPU.
        // Also keeps ticking during steady drags while stretch target is non-zero so pausing mid-drag
        // decays cleanly after 45ms, and disables 120fps spin for Thinking/Listening/Working under reduced motion.
        let drag_stretch_pending = st.drag_active
            && st.drag_moved
            && (st.jelly.has_target_stretch() || !st.jelly.is_settled());
        let continuous = needs_continuous_render(
            &st.mode,
            reduced,
            spring_moving,
            deform_moving,
            voice_moving,
            pos_moving,
            fade_moving,
            drag_stretch_pending,
            st.approval.is_holding(),
            snap.reply_needs_fast_timer,
        );
        st.animating = continuous;

        if continuous {
            schedule_wake_timer(st.hwnd, None);
        } else {
            // Compute exact next one-shot wake timer (arm guard expiry, dormant countdown, reply final 1s, copied badge, reduced-motion listening clock).
            let mut next_wake: Option<f64> = None;
            let mut push_wake = |sec: f64| {
                if sec > 0.0 {
                    next_wake = Some(next_wake.map_or(sec, |cur| cur.min(sec)));
                }
            };
            if reduced && matches!(st.mode, IslandMode::Listening { ref text, .. } if text.is_empty()) {
                push_wake(1.0);
            }
            // A low-rate pulse while awake. Dormant and reduced-motion states stay event driven.
            if !reduced && matches!(st.mode, IslandMode::Idle { connected: true }
                | IslandMode::AlwaysListening { connected: true }) {
                push_wake(0.20);
            }
            if let Some(until) = snap.line_until {
                push_wake(until - now);
            }
            if st.approval.is_active() && !st.approval.is_armed(now) {
                push_wake(st.approval.arm_remaining(now) + 0.02);
            }
            if let Some(dorm) = st.dormant.seconds_until_dormant(now) {
                push_wake(dorm + 0.05);
            }
            if let Some(ref bf) = snap.reply {
                if !bf.paused && bf.remaining > crate::bubble::PROGRESS_WINDOW {
                    push_wake(bf.remaining - crate::bubble::PROGRESS_WINDOW);
                }
            }
            if now < st.copied_until {
                push_wake((st.copied_until - now) + 0.02);
            }
            schedule_wake_timer(st.hwnd, next_wake);
        }
    });

    if release_capture {
        release_if_owned(h);
    }
    if let Some(pos) = persist_now {
        *shared().custom_pos.lock().unwrap() = pos;
        (asks.placed)(pos);
    }
    if let Some(pause) = reply_pause {
        (asks.reply_hover)(pause);
    }
    if let Some(card) = approval_fire {
        (asks.answer_approval)(card, true);
    }
}

// ------------------------------------------------------------------ Window procedure & security input filtering

fn lparam_point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Converts client pixel `(px, py)` inside the fixed stage window into capsule-local logical dp.
fn stage_client_to_capsule_dp(st: &ThreadState, px: i32, py: i32) -> (f64, f64) {
    let s = st.scale;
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
    let s = st.scale;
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

fn cancel_press(st: &mut ThreadState) -> bool {
    let had_press = st.drag_active || st.pressed != UpgradedHit::None || st.approval.is_holding();
    let reduced = less_motion();
    st.drag_active = false;
    st.drag_moved = false;
    st.grabbed_mid_glide = false;
    st.pressed = UpgradedHit::None;
    st.approval.cancel_press();
    st.vel_tracker.reset();
    cancel_deferred_hub_click(st.hwnd, st);
    st.jelly.press_release(false, reduced);
    st.jelly.release_drag(reduced);
    shared().dragging.store(false, Ordering::Release);
    had_press
}

fn release_if_owned(h: HWND) {
    unsafe {
        if GetCapture() == h {
            let _ = ReleaseCapture();
        }
    }
}

fn hold_valid(st: &ThreadState) -> bool {
    let mut p = POINT::default();
    unsafe {
        if passing() || !shown() || GetCapture() != st.hwnd
            || GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0
            || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0
            || GetCursorPos(&mut p).is_err() || !ScreenToClient(st.hwnd, &mut p).as_bool() {
            return false;
        }
    }
    let (x, y) = stage_client_to_capsule_dp(st, p.x, p.y);
    let cap = st.stage.capsule_local;
    hit_test_mode(x, y, cap.w, cap.h, &st.mode, &st.hub_snap) == UpgradedHit::ApproveConfirm
}

// Use enqueue time for the arming boundary, dispatch time for the start of a hold.
// Both Win32 ticks wrap every 49.7 days.
fn input_time(now: f64, tick: u32, queued: u32) -> f64 {
    now - tick.wrapping_sub(queued) as f64 * 0.001
}

#[cfg(test)]
mod preview;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_input_and_guard_nesting() {
        assert!((input_time(1.0, 50, u32::MAX - 49) - 0.9).abs() < 1e-9);
        let first = stand_aside();
        let other = stand_aside();
        drop(first);
        assert!(passing());
        drop(other);
        assert!(!passing());
        let _ = std::panic::catch_unwind(|| {
            let _guard = stand_aside();
            panic!("simulated agent error");
        });
        assert!(!passing());
    }

    #[test]
    fn dirty_region_covers_all_shadow_layers() {
        use crate::island::tokens::SHADOW_LAYERS;
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let old = RectF { x: 40.0, y: 12.0, w: 460.0, h: 560.0 };
            let new = RectF { x: 234.0, y: 12.0, w: 72.0, h: 8.0 };
            for (a,b) in [(old,new), (new,old)] {
                let dirty = dirty_rect_for_capsule(Some(a), b, scale, k(STAGE_WIDTH, scale), k(STAGE_HEIGHT, scale));
                for cap in [a,b] {
                    for (dy, spread, _) in SHADOW_LAYERS {
                        assert!(dirty.left as f64 <= (cap.x - spread) * scale);
                        assert!(dirty.right as f64 >= (cap.x + cap.w + spread) * scale);
                        assert!(dirty.top as f64 <= (cap.y + dy - 0.35 * spread) * scale);
                        assert!(dirty.bottom as f64 >= (cap.y + cap.h + dy + 1.05 * spread) * scale);
                    }
                }
            }
        }
    }

    #[test]
    fn hidden_layered_window_accepts_full_and_partial_presents() {
        unsafe {
            let h = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"), w!(""), WS_POPUP, 0, 0, 64, 48, None, None, None, None,
            ).unwrap();
            let dib = Dib::new(64,48).unwrap();
            dib.pixels().fill(0);
            let full = put_dirty(h, &dib, (0,0), None, 1.0);
            let partial = put_dirty(h, &dib, (1,1), Some(RECT {
                left: 8, top: 4, right: 60, bottom: 32
            }), CTRL_PASS_ALPHA);
            let hidden = !IsWindowVisible(h).as_bool();
            DestroyWindow(h).unwrap();
            assert!(full && partial && hidden);
        }
    }

    // Count Rust allocations only on the rendering test thread. System D2D/DWrite allocations
    // are outside this allocator. Other tests run concurrently and must not affect the result.
    struct Counted;
    thread_local! {
        static ALLOCS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    #[global_allocator]
    static ALLOCATOR: Counted = Counted;
    unsafe impl std::alloc::GlobalAlloc for Counted {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            let _ = ALLOCS.try_with(|n| n.set(n.get().map(|v| v + 1)));
            std::alloc::System.alloc(layout)
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            std::alloc::System.dealloc(ptr, layout)
        }
    }

    #[test]
    fn warmed_direct2d_frames_reuse_rust_storage() {
        let _com = ComApartment(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
        let mut d2d = D2dSurface::new().unwrap();
        let dib = Dib::new(STAGE_WIDTH as i32, STAGE_HEIGHT as i32).unwrap();
        let wa = WorkArea { left: 0.0, top: 0.0, width: 1920.0, height: 1080.0 };
        let mut snap = HubSnapshot::default();
        snap.asr_backend = crate::settings::AsrBackend::Qwen3Torch;
        snap.hotkeys.listen_alt = "2x Right Shift".into();
        for (mode, page) in [
            (IslandMode::Idle { connected: true }, HubPage::Main),
            (IslandMode::Dormant { connected: true, always: true }, HubPage::Main),
            (IslandMode::Listening { text: "测试 Edge".into(), connected: true, loudness: 0.8, elapsed_secs: 1.0 }, HubPage::Main),
            (IslandMode::Thinking { text: "Thinking".into(), meta: ThinkingMeta { effort: "medium".into(), fast: true, step: 2 } }, HubPage::Main),
            (IslandMode::Working { text: "已暂停".into(), acting: false, step: 2 }, HubPage::Main),
            (IslandMode::Working { text: "Done".into(), acting: false, step: 0 }, HubPage::Main),
            (IslandMode::Working { text: "执行中".into(), acting: true, step: 2 }, HubPage::Main),
            (IslandMode::AlwaysListening { connected: true }, HubPage::Main),
            (IslandMode::Approving { card: ApprovalCard {
                id: "test".into(), kind: crate::island::approval::ApprovalKind::Delete,
                why: "Confirm".into(), preview: "{}".into(), target: "test".into(), shown_at: 0.0,
            }, armed: true, hold_progress: 0.5 }, HubPage::Main),
            (IslandMode::Replying { status: "Done".into(), preview_lines: vec!["text".into()],
                all_lines: vec!["text".into()], full_text: "text".into(), alpha: 1.0,
                final_progress: Some(0.5), expanded: false, scroll_y: 0.0, copied: false, show_stop: false }, HubPage::Main),
            (IslandMode::Hub, HubPage::Main),
            (IslandMode::Hub, HubPage::More),
            (IslandMode::Hub, HubPage::Models),
        ] {
            snap.nav.page = page;
            let mut ctx = RenderContext {
                dirty: None, mode: &mode, hub_snap: &snap,
                stage: StageGeometry::compute(None, mode_target_size(&mode), wa), scale: 1.0, phase: 0.0,
                wave_bars: [0.8; crate::island::spring::WAVE_BARS], caption_stable: "测试 ", caption_live: "Edge",
                hovered: UpgradedHit::None, pressed: UpgradedHit::None, master_alpha: 1.0,
                hover_hint: false, text_fade_in: 1.0, reduced_motion: false,
            };
            for _ in 0..3 { d2d.paint(&dib, &ctx).unwrap(); }
            ALLOCS.set(Some(0));
            for i in 1..=4 {
                ctx.phase = i as f64 / 120.0;
                d2d.paint(&dib, &ctx).unwrap();
            }
            assert_eq!(ALLOCS.replace(None), Some(0), "{mode:?}, page {page:?}");
        }
    }

    #[test]
    fn real_dibs_are_premultiplied_and_shrink_clears_old_shadow() {
        let _com = ComApartment(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
        let mut d2d = D2dSurface::new().unwrap();
        let mut gdi = GdiSurface::default();
        let wa = WorkArea { left: 0.0, top: 0.0, width: 1920.0, height: 1080.0 };
        for backend in [&mut d2d as &mut dyn IslandSurface, &mut gdi] {
            for s in [1.25, 1.5, 2.0] {
                let dib = Dib::new(k(STAGE_WIDTH, s), k(STAGE_HEIGHT, s)).unwrap();
                let mut prev = None;
                let hub = mode_target_size(&IslandMode::Hub);
                for (mode, size, page, phase) in [
                    (IslandMode::Hub, hub, HubPage::Main, 0.0),
                    (IslandMode::Hub, hub, HubPage::More, 0.0),
                    (IslandMode::Hub, hub, HubPage::Models, 0.0),
                    (
                        IslandMode::Thinking {
                            text: "Thinking".into(),
                            meta: ThinkingMeta { effort: "medium".into(), fast: true, step: 2 },
                        },
                        (380.0, 44.0),
                        HubPage::Main,
                        0.9,
                    ),
                    (IslandMode::Idle { connected: true }, IDLE_SIZE, HubPage::Main, 0.5),
                    (IslandMode::Dormant { connected: true, always: true }, (72.0, 8.0), HubPage::Main, 0.5),
                ] {
                    let mut snap = HubSnapshot::default();
                    snap.nav.page = page;
                    snap.models = std::sync::Arc::new(crate::model_menu::entries(&Default::default()));
                    let stage = StageGeometry::compute(None, size, wa);
                    let dirty = prev.map(|p| dirty_rect_for_capsule(Some(p), stage.capsule_local, s, dib.w, dib.h));
                    let ctx = RenderContext {
                        dirty, mode: &mode, hub_snap: &snap, stage, scale: s, phase,
                        wave_bars: [0.0; crate::island::spring::WAVE_BARS], caption_stable: "", caption_live: "",
                        hovered: UpgradedHit::None, pressed: UpgradedHit::None, master_alpha: 1.0,
                        hover_hint: false, text_fade_in: 1.0, reduced_motion: false,
                    };
                    backend.paint(&dib, &ctx).unwrap();
                    let _ = unsafe { GdiFlush() };
                    let px = dib.pixels();
                    let alpha = |x,y| px[((k(y,s)*dib.w + k(x,s))*4 + 3) as usize];
                    assert_eq!(alpha(0.0, 0.0), 0);
                    assert!(alpha(270.0, 16.0) > 170);
                    let (dy, spread, _) = crate::island::tokens::SHADOW_LAYERS[0];
                    let shadow = dy + spread - 2.0;
                    assert!(alpha(270.0, stage.capsule_local.y + size.1 + shadow) > 0);
                    assert!(px.chunks_exact(4).all(|p| p[..3].iter().all(|&v| v <= p[3])));
                    if let Some(old) = prev.filter(|r| r.h > size.1) {
                        assert_eq!(alpha(270.0, old.y + old.h + shadow), 0);
                    }
                    prev = Some(stage.capsule_local);
                }
            }
        }
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Hard security barrier: drop any mouse/keyboard message injected by the agent itself.
    if matches!(
        msg,
        WM_MOUSEFIRST..=WM_MOUSELAST | WM_KEYFIRST..=WM_KEYLAST
    ) && (is_injected_agent_input() || passing() || !shown())
    {
        return LRESULT(0);
    }

    // ShowWindow, changes to capture/style and layered updates can synchronously reenter.
    // Never borrow the TLS state twice across the Win32 ABI.
    if STATE.with(|c| c.try_borrow_mut().is_err()) {
        match msg {
            WM_NCHITTEST => {
                let (x,y) = lparam_point(l);
                return LRESULT(if contains_point(x,y) { HTCLIENT as isize } else { HTTRANSPARENT as isize });
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                let _ = unsafe { PostMessageW(Some(h), WM_ISLAND_CANCEL, WPARAM(0), LPARAM(0)) };
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => refresh(),
            WM_ISLAND_STYLE => post_style(),
            _ => return unsafe { DefWindowProcW(h, msg, w, l) },
        }
        return LRESULT(0);
    }
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            // Transparent stage pixels outside the real visual capsule (or when Ctrl is held)
            // return HTTRANSPARENT so clicks pass straight through to browser tabs underneath.
            if passing() || is_injected_agent_input() {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let (sx, sy) = lparam_point(l);
            let inside = contains_point(sx, sy);
            LRESULT(if inside { HTCLIENT as isize } else { HTTRANSPARENT as isize })
        }
        WM_ISLAND_STYLE => {
            set_ex_transparent(passing());
            if passing() {
                STATE.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        st.dirty |= cancel_press(st) || st.pointer_inside_capsule;
                        st.pointer_inside_capsule = false;
                        st.hovered = UpgradedHit::None;
                    }
                });
                release_if_owned(h);
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == INPUT_TIMER => {
            update_ctrl(unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 });
            if !passing() && !super::quick::is_focused() && unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 } {
                close_hub_if_open();
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == HUB_CLICK_TIMER => {
            let _ = unsafe { KillTimer(Some(h), HUB_CLICK_TIMER) };
            let now = monotonic();
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    if st.click_coord.on_timer(now)
                        && !st.drag_active
                        && !st.pos_spring.is_active()
                        && !st.approval.is_active()
                        && matches!(
                            st.mode,
                            IslandMode::Dormant { .. }
                                | IslandMode::Idle { .. }
                                | IslandMode::AlwaysListening { .. }
                        )
                    {
                        st.dormant.wake(now);
                        st.hub_snap.nav = Default::default();
                        st.hub_open = true;
                        kick_anim(st, now);
                    }
                }
            });
            LRESULT(0)
        }
        WM_ISLAND_REFRESH | WM_TIMER | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.dirty = true;
                }
            });
            LRESULT(0)
        }
        WM_ISLAND_SHOW => {
            let on = enabled();
            let mut pending_save = None;
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    if on {
                        st.dormant.wake(monotonic());
                        st.dirty = true;
                    } else {
                        shared().actually_shown.store(false, Ordering::SeqCst);
                        shared().hub_open.store(false, Ordering::Release);
                        shared().voice_pending.store(false, Ordering::Release);
                        pending_save = flush_pending_persist(st);
                        cancel_press(st);
                        st.approval.clear();
                        st.pos_spring.cancel();
                        st.jelly.snap_zero();
                        st.vel_tracker.reset();
                        st.pointer_inside_capsule = false;
                        st.reply_expanded = false;
                        st.input_timer = false;
                        let _ = unsafe { KillTimer(Some(h), INPUT_TIMER) };
                        st.hub_open = false;
                        st.animating = false;
                        st.dirty = false;
                        schedule_wake_timer(h, None);
                    }
                }
            });
            if let Some(pos) = pending_save {
                *shared().custom_pos.lock().unwrap() = pos;
                if let Some(asks) = shared().asks.get() {
                    (asks.placed)(pos);
                }
            }
            if !on {
                release_if_owned(h);
                let _ = unsafe { ShowWindow(h, SW_HIDE) };
                if let Some(asks) = shared().asks.get() {
                    (asks.reply_hover)(false);
                }
            }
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
            shared().hub_open.store(false, Ordering::Release);
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    cancel_deferred_hub_click(h, st);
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
            let _ = unsafe { KillTimer(Some(h), HUB_CLICK_TIMER) };
            let mut pending_save = None;
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    pending_save = flush_pending_persist(st);
                    st.pos_spring.cancel();
                    st.exiting = true;
                    st.animating = false;
                }
            });
            if let Some(pos) = pending_save {
                *shared().custom_pos.lock().unwrap() = pos;
                if let Some(asks) = shared().asks.get() {
                    (asks.placed)(pos);
                }
            }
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
            let mut cancelled = false;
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
                        let thresh = (DRAG_THRESHOLD_DP * st.scale).round().max(2.0) as i32;
                        let reduced = less_motion();
                        if !st.drag_moved && (dx.abs() >= thresh || dy.abs() >= thresh) {
                            st.drag_moved = true;
                            st.grabbed_mid_glide = false;
                            st.dock = DockAnchor::default();
                            cancel_deferred_hub_click(h, st);
                            st.jelly.press_release(false, reduced);
                        }
                        if st.drag_moved {
                            let primary = scale();
                            let now = monotonic();
                            st.drag_cursor_px = (cur.x, cur.y);
                            // Pick the monitor under the live pointer cursor and apply relative grab ratio
                            // so crossing 150% -> 100% DPI boundaries never oscillates or hits a seam wall.
                            let mon = unsafe { MonitorFromPoint(cur, MONITOR_DEFAULTTONEAREST) };
                            let mon_s = monitor_scale(mon);
                            let (cw, ch) = st.spring.value();
                            let vdesk = virtual_desktop_px();
                            let (raw_px, clamped_px) = drag_origin_from_cursor_px(
                                (cur.x as f64, cur.y as f64),
                                st.drag_grab_ratio,
                                (cw, ch),
                                mon_s,
                                vdesk,
                            );
                            // Feed unclamped pointer intent to velocity tracker so edge flicks stay crisp.
                            let (vx_p, vy_p) =
                                st.vel_tracker.push(raw_px.0 / primary, raw_px.1 / primary, now);
                            st.jelly.set_drag_velocity(
                                vx_p * primary / mon_s,
                                vy_p * primary / mon_s,
                                reduced,
                            );
                            drag_pos_update = Some([clamped_px.0 / primary, clamped_px.1 / primary]);
                            kick_anim(st, now);
                        }
                    }
                    return;
                }

                let (cx, cy) = stage_client_to_capsule_dp(st, px, py);
                let cap_size = (st.stage.capsule_local.w, st.stage.capsule_local.h);
                let hit = hit_test_mode(cx, cy, cap_size.0, cap_size.1, &st.mode, &st.hub_snap);
                let inside = hit != UpgradedHit::None;
                let prev_inside = st.pointer_inside_capsule;
                st.pointer_inside_capsule = inside;
                if prev_inside != inside && matches!(st.mode, IslandMode::Replying { .. }) {
                    reply_hover_changed = Some(inside || st.reply_expanded);
                }
                if matches!(st.pressed, UpgradedHit::ApproveConfirm | UpgradedHit::ApproveDeny) && hit != st.pressed {
                    st.approval.cancel_press();
                    st.pressed = UpgradedHit::None;
                    cancelled = true;
                    st.dirty = true;
                }
                if st.hovered != hit || prev_inside != inside {
                    st.hovered = hit;
                    st.dirty = true;
                }
            });

            if cancelled {
                release_if_owned(h);
            }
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
                    st.pressed = UpgradedHit::None;
                    if was_inside && !st.reply_expanded && matches!(st.mode, IslandMode::Replying { .. }) {
                        reply_unpause = true;
                    }
                    st.dirty = true;
                }
            });
            if !shared().dragging.load(Ordering::Acquire) {
                release_if_owned(h);
            }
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
                    if matches!(st.mode, IslandMode::Hub) && st.hub_snap.nav.page != HubPage::Main {
                        let (width, height) = st.spring.value();
                        let layout = SettingsLayout::compute(width, height, &st.hub_snap);
                        st.hub_snap.nav.scroll = (layout.offset - delta * 40.0).clamp(0.0, layout.max_scroll);
                        st.hovered = UpgradedHit::None;
                        st.pressed = UpgradedHit::None;
                        st.dirty = true;
                        return;
                    }
                    if let IslandMode::Replying {
                        preview_lines,
                        all_lines,
                        expanded,
                        ..
                    } = &st.mode
                    {
                        if !expanded {
                            if delta < 0.0 && all_lines.len() > preview_lines.len() {
                                st.reply_expanded = true;
                                st.dirty = true;
                            }
                            return;
                        }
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
            let down_at = input_time(now, unsafe { GetTickCount() }, unsafe { GetMessageTime() } as u32);
            let has_saved_custom = shared().custom_pos.lock().unwrap().is_some();
            let mut started_drag = false;
            let mut mid_glide_grab_pos: Option<[f64; 2]> = None;

            STATE.with(|c| {
                let mut guard = c.borrow_mut();
                let Some(st) = guard.as_mut() else { return };
                let (cx, cy) = stage_client_to_capsule_dp(st, px, py);
                let cap = st.stage.capsule_local;
                let hit = hit_test_mode(cx, cy, cap.w, cap.h, &st.mode, &st.hub_snap);
                let reduced = less_motion();
                let compact_squash = allows_press_squash(&st.mode);
                st.hovered = hit;
                match hit {
                    UpgradedHit::Body => {
                        let at_top_center = !has_saved_custom && !st.pos_spring.is_active();
                        // Second click within 220ms on a custom-positioned body: intercept on DOWN
                        // and fly straight to top center without ever flashing Hub or misclicking Quit!
                        if st.click_coord.on_body_down(now, at_top_center) == BodyDownEffect::FlyHome {
                            start_fly_home(h, st, now, reduced);
                            return;
                        }
                        let was_gliding = st.pos_spring.is_active();
                        if was_gliding {
                            let cur_pos = st.base_origin_primary;
                            st.pos_spring.cancel();
                            st.dock = DockAnchor::default();
                            st.grabbed_mid_glide = true;
                            mid_glide_grab_pos = Some([cur_pos.0, cur_pos.1]);
                        } else {
                            st.grabbed_mid_glide = false;
                        }
                        st.drag_active = true;
                        st.drag_moved = false;
                        st.drag_start_cursor = (cur.x, cur.y);
                        st.drag_cursor_px = (cur.x, cur.y);
                        st.drag_grab_ratio = (
                            (cx / cap.w.max(1.0)).clamp(0.0, 1.0),
                            (cy / cap.h.max(1.0)).clamp(0.0, 1.0),
                        );
                        st.vel_tracker.reset();
                        st.vel_tracker.push(st.base_origin_primary.0, st.base_origin_primary.1, now);
                        if compact_squash {
                            st.jelly.press_down(reduced);
                            kick_anim(st, now);
                        }
                        st.pressed = UpgradedHit::None;
                        started_drag = true;
                    }
                    UpgradedHit::ApproveConfirm => {
                        if !st.approval.is_armed(down_at) { return; }
                        cancel_deferred_hub_click(h, st);
                        st.pressed = hit;
                        let _ = st.approval.on_confirm_down(now);
                        if st.approval.is_holding() {
                            kick_anim(st, now);
                        }
                    }
                    UpgradedHit::ApproveDeny if !st.approval.is_armed(down_at) => return,
                    other if other != UpgradedHit::None => {
                        cancel_deferred_hub_click(h, st);
                        st.pressed = other;
                        if compact_squash {
                            st.jelly.press_down(reduced);
                            kick_anim(st, now);
                        }
                    }
                    _ => {}
                }
                st.dirty = true;
            });
            if let Some(pos) = mid_glide_grab_pos {
                *shared().custom_pos.lock().unwrap() = Some(pos);
            }
            if started_drag {
                shared().dragging.store(true, Ordering::SeqCst);
            }
            if STATE.with(|c| c.borrow().as_ref().is_some_and(|st| st.drag_active || st.pressed != UpgradedHit::None)) {
                unsafe { SetCapture(h); }
                if unsafe { GetCapture() } != h {
                    STATE.with(|c| {
                        if let Some(st) = c.borrow_mut().as_mut() { cancel_press(st); }
                    });
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            shared().dragging.store(false, Ordering::SeqCst);
            let (px, py) = lparam_point(l);
            let now = monotonic();
            let has_saved_custom = shared().custom_pos.lock().unwrap().is_some();

            enum PostAction {
                None,
                Mic(bool),
                Stop,
                Menu(i32, i32),
                Approval(ApprovalCard, bool),
                Copy(String),
                Hub(HubAction),
                Model(Act),
                ReplyHover(bool),
            }

            let action = STATE.with(|c| {
                let mut guard = c.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return PostAction::None;
                };
                let reduced = less_motion();
                let compact_squash = allows_press_squash(&st.mode);
                let (cx, cy) = stage_client_to_capsule_dp(st, px, py);
                let cap = st.stage.capsule_local;
                let release_hit = hit_test_mode(cx, cy, cap.w, cap.h, &st.mode, &st.hub_snap);

                if st.drag_active {
                    let moved = st.drag_moved;
                    let grabbed_mid_glide = st.grabbed_mid_glide;
                    st.drag_active = false;
                    st.drag_moved = false;
                    st.grabbed_mid_glide = false;
                    st.dirty = true;

                    if moved {
                        st.jelly.release_drag(reduced);
                        let vel_primary = st.vel_tracker.release_velocity(now);
                        st.vel_tracker.reset();
                        start_snap_from_current(st, vel_primary, now, reduced);
                        return PostAction::None;
                    }

                    st.vel_tracker.reset();
                    if compact_squash {
                        st.jelly.press_release(true, reduced);
                        kick_anim(st, now);
                    }

                    // Caught mid-glide without dragging: settle cleanly with a short snap + persist.
                    if grabbed_mid_glide {
                        start_snap_from_current(st, (0.0, 0.0), now, reduced);
                        return PostAction::None;
                    }

                    let at_top_center = !has_saved_custom && !st.pos_spring.is_active();
                    let can_open_hub = matches!(
                        st.mode,
                        IslandMode::Dormant { .. }
                            | IslandMode::Idle { .. }
                            | IslandMode::AlwaysListening { .. }
                    );
                    match st.click_coord.on_body_tap_up(now, at_top_center, can_open_hub) {
                        BodyUpEffect::OpenHubNow => {
                            st.dormant.wake(now);
                            st.hub_snap.nav = Default::default();
                            st.hub_open = true;
                            kick_anim(st, now);
                        }
                        BodyUpEffect::DeferHubOpen => {
                            unsafe {
                                let _ = SetTimer(Some(h), HUB_CLICK_TIMER, DOUBLE_CLICK_WINDOW_MS, None);
                            }
                        }
                        BodyUpEffect::None => {}
                    }
                    return PostAction::None;
                }

                let pressed = std::mem::replace(&mut st.pressed, UpgradedHit::None);
                if compact_squash {
                    st.jelly.press_release(pressed == release_hit, reduced);
                    kick_anim(st, now);
                }
                st.dirty = true;

                if pressed == UpgradedHit::ApproveConfirm {
                    let Some(card) = st.approval.card().cloned() else { return PostAction::None };
                    if unsafe { GetCapture() } != h || unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 } {
                        st.approval.cancel_press();
                        return PostAction::None;
                    }
                    let up_at = input_time(now, unsafe { GetTickCount() }, unsafe { GetMessageTime() } as u32);
                    match st.approval.on_confirm_up(release_hit == UpgradedHit::ApproveConfirm, up_at) {
                        ApprovalOutcome::Confirmed(_) => return PostAction::Approval(card, true),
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
                            st.hub_snap.nav = Default::default();
                            st.hub_open = true;
                            kick_anim(st, now);
                            PostAction::None
                        } else {
                            let (ax, ay) = menu_anchor_for(st);
                            PostAction::Menu(ax, ay)
                        }
                    }
                    UpgradedHit::ApproveDeny => {
                        let Some(card) = st.approval.card().cloned() else { return PostAction::None };
                        match st.approval.on_deny_click(now) {
                            ApprovalOutcome::Denied(_) => PostAction::Approval(card, false),
                            _ => PostAction::None,
                        }
                    }
                    UpgradedHit::ReplyCopy => PostAction::Copy(st.reply_full_text.clone()),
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
                        let action = action_for_hit(hub_hit, &st.hub_snap);
                        if let HubAction::Navigate(hit) = action {
                            st.hovered = UpgradedHit::None;
                            return match st.hub_snap.navigate(hit) {
                                Some(choice) => {
                                    if matches!(choice, Act::Ask { .. }) { st.hub_open = false; }
                                    PostAction::Model(choice)
                                }
                                None => PostAction::None,
                            };
                        }
                        if hub_hit == HubHit::ResetPosition {
                            start_fly_home(h, st, now, reduced);
                            return PostAction::None;
                        }
                        if matches!(
                            hub_hit,
                            HubHit::QuickInput
                                | HubHit::Hotkey(_)
                                | HubHit::HotkeyAlt(_)
                                | HubHit::ConfigureCustomStt
                                | HubHit::Quit
                                | HubHit::ToggleIsland
                        ) {
                            st.hub_open = false;
                        }
                        PostAction::Hub(action)
                    }
                    _ => PostAction::None,
                }
            });

            // ReleaseCapture sends WM_CAPTURECHANGED synchronously. Consume the click first.
            release_if_owned(h);
            if let Some(asks) = shared().asks.get() {
                match action {
                    PostAction::Copy(text) => {
                        if copy_to_clipboard(h, &text) {
                            STATE.with(|c| {
                                if let Some(st) = c.borrow_mut().as_mut() {
                                    st.copied_until = now + 1.6;
                                    st.dirty = true;
                                }
                            });
                        }
                    }
                    PostAction::None => {}
                    PostAction::Mic(twice) => (asks.mic_tap)(twice),
                    PostAction::Stop => (asks.stop)(),
                    PostAction::Menu(ax, ay) => (asks.menu_at)(ax, ay),
                    PostAction::Approval(id, yes) => (asks.answer_approval)(id, yes),
                    PostAction::Hub(act) => (asks.hub_action)(act),
                    PostAction::Model(choice) => (asks.model)(choice),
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
        WM_CAPTURECHANGED | WM_CANCELMODE | WM_ISLAND_CANCEL | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            shared().dragging.store(false, Ordering::SeqCst);
            STATE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.dirty |= cancel_press(st);
                }
            });
            if msg != WM_CAPTURECHANGED {
                release_if_owned(h);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}
