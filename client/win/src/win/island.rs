//! Native Win32 layered Dynamic Island window (`KalinoIsland`): borderless, non-activating,
//! always-on-top, excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`), rendered with
//! anti-aliased premultiplied BGRA via `canvas.rs` + `paint.rs` + `UpdateLayeredWindow`.

use super::paint::{lettered, put, Gdi};
use super::screen::{scale, Dib};
use crate::bubble::BubbleFrame;
use crate::canvas::{circle, fill, stroke, tint, tint_alpha, Rgb};
use crate::chat::Letters;
use crate::hand::{Outcome, Taps};
use crate::island::{
    button_rects, clamp_origin, derive_state, hit_test, pulse, resolve_origin, step_size,
    target_size, text_right_edge, timer_cadence, truncate_head, truncate_tail, wave_bars,
    IslandHit, IslandInputs, IslandState, TimerCadence, WorkArea, HEADER_HEIGHT, IDLE_SIZE,
    SPEAKING_THRESHOLD,
};
use crate::lang;
use crate::mark::Shape;
use crate::wire::monotonic;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_ISLAND_REFRESH: u32 = WM_APP + 30;
const WM_MOUSELEAVE: u32 = 0x02A3;
const ISLAND_TIMER: usize = 1;
const DRAG_THRESHOLD_PX: i32 = 3;

const ICON_MIC: char = '\u{E720}';  // Segoe MDL2 Assets: Microphone
const ICON_MORE: char = '\u{E712}'; // Segoe MDL2 Assets: More (…)

// Obsidian glass palette
const BG_OBS: Rgb = (20, 22, 26);
const WHITE: Rgb = (255, 255, 255);
const TEXT_PRIMARY: Rgb = (240, 244, 250);
const TEXT_MUTED: Rgb = (196, 204, 216);
const TEXT_SUBTLE: Rgb = (148, 156, 168);
const DOT_IDLE: Rgb = (148, 156, 168);
const DOT_OFFLINE: Rgb = (104, 110, 122);
const CYAN_GREEN: Rgb = (45, 212, 160);
const CYAN_BRIGHT: Rgb = (102, 240, 194);
const COBALT: Rgb = (82, 165, 255);
const AMBER: Rgb = (245, 178, 66);
const CORAL: Rgb = (236, 76, 76);
const CORAL_HOVER: Rgb = (248, 94, 94);
const CORAL_PRESS: Rgb = (210, 56, 56);

/// Read-only runtime snapshot provided by `ui.rs` on each render pass.
pub struct IslandSnapshot {
    pub connected: bool,
    pub listening: bool,
    pub always: bool,
    pub acting: bool,
    pub loudness: f64,
    pub line: String,
    pub caption: String,
    pub reply: Option<BubbleFrame>,
    pub reply_needs_fast_timer: bool,
}

/// Callbacks into `ui.rs`.
pub struct Asks {
    pub snapshot: fn(f64) -> IslandSnapshot,
    pub mic_tap: fn(bool),
    pub stop: fn(),
    pub menu_at: fn(i32, i32),
    pub placed: fn(Option<[f64; 2]>),
}

struct IslandShared {
    hwnd: AtomicIsize,
    visible: AtomicBool,
    dragging: AtomicBool,
    voice_pending: AtomicBool,
    asks: OnceLock<Asks>,
    custom_pos: Mutex<Option<[f64; 2]>>,
}

fn shared() -> &'static IslandShared {
    static S: OnceLock<IslandShared> = OnceLock::new();
    S.get_or_init(|| IslandShared {
        hwnd: AtomicIsize::new(0),
        visible: AtomicBool::new(false),
        dragging: AtomicBool::new(false),
        voice_pending: AtomicBool::new(false),
        asks: OnceLock::new(),
        custom_pos: Mutex::new(None),
    })
}

fn hwnd() -> Option<HWND> {
    let h = shared().hwnd.load(Ordering::Relaxed);
    (h != 0).then(|| HWND(h as *mut _))
}

#[derive(Default)]
struct RenderCache {
    scale_bits: u64,
    dib: Option<Dib>,
    mic_icon: Option<Shape>,
    menu_icon: Option<Shape>,
    header_key: (String, i32),
    header_shape: Option<Shape>,
    reply_key: (String, i32, i32),
    reply_shape: Option<Shape>,
}

impl RenderCache {
    fn clear(&mut self) {
        self.dib = None;
        self.mic_icon = None;
        self.menu_icon = None;
        self.header_key = (String::new(), 0);
        self.header_shape = None;
        self.reply_key = (String::new(), 0, 0);
        self.reply_shape = None;
        self.scale_bits = 0;
    }

    fn ensure_icons(&mut self, s: f64) {
        let bits = s.to_bits();
        if self.scale_bits != bits {
            self.scale_bits = bits;
            self.mic_icon = Gdi.icon(ICON_MIC, k(12.5, s));
            self.menu_icon = Gdi.icon(ICON_MORE, k(13.0, s));
            self.header_shape = None;
            self.reply_shape = None;
        }
    }
}

struct LocalState {
    size: (f64, f64),
    origin: (f64, f64),
    show_stop: bool,
    last_tick: f64,
    phase: f64,
    cadence: TimerCadence,
    hovered: Option<IslandHit>,
    pressed: Option<IslandHit>,
    tracking_leave: bool,
    drag_active: bool,
    drag_moved: bool,
    drag_start_cursor: (i32, i32),
    drag_start_origin: (f64, f64),
    mic_taps: Taps,
    drag_taps: Taps,
    cache: RenderCache,
}

impl Default for LocalState {
    fn default() -> Self {
        Self {
            size: IDLE_SIZE,
            origin: (0.0, 0.0),
            show_stop: false,
            last_tick: 0.0,
            phase: 0.0,
            cadence: TimerCadence::Off,
            hovered: None,
            pressed: None,
            tracking_leave: false,
            drag_active: false,
            drag_moved: false,
            drag_start_cursor: (0, 0),
            drag_start_origin: (0.0, 0.0),
            mic_taps: Taps::default(),
            drag_taps: Taps::default(),
            cache: RenderCache::default(),
        }
    }
}

thread_local! {
    static LOCAL: RefCell<LocalState> = RefCell::new(LocalState::default());
}

fn k(v: f64, s: f64) -> i32 {
    (v * s).round() as i32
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

fn set_cadence(h: HWND, st: &mut LocalState, next: TimerCadence) {
    if st.cadence == next {
        return;
    }
    st.cadence = next;
    unsafe {
        match next.millis() {
            Some(ms) => {
                SetTimer(Some(h), ISLAND_TIMER, ms, None);
            }
            None => {
                let _ = KillTimer(Some(h), ISLAND_TIMER);
            }
        }
    }
}

/// Creates the hidden `KalinoIsland` layered window on the UI thread.
pub fn create(custom_pos: Option<[f64; 2]>, asks: Asks) {
    *shared().custom_pos.lock().unwrap() = custom_pos;
    let _ = shared().asks.set(asks);

    let s = scale();
    let wa = work_area_for(custom_pos, s);
    let (ox, oy) = resolve_origin(custom_pos, IDLE_SIZE.0, IDLE_SIZE.1, wa);
    let (px_x, px_y, px_w, px_h) = (k(ox, s), k(oy, s), k(IDLE_SIZE.0, s), k(IDLE_SIZE.1, s));

    LOCAL.with(|cell| {
        let mut st = cell.borrow_mut();
        st.size = IDLE_SIZE;
        st.origin = (ox, oy);
        st.last_tick = monotonic();
    });

    unsafe {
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
            return;
        };
        if let Err(e) = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) {
            crate::place::log(&format!("the dynamic island may show in pictures: {e}"));
        }
        let _ = SetPropW(h, w!("NonRudeHWND"), Some(HANDLE(1 as *mut _)));
        shared().hwnd.store(h.0 as isize, Ordering::SeqCst);
    }
}

/// Shows or hides the Dynamic Island without activating it; must be called on the UI thread.
pub fn show(on: bool) {
    let Some(h) = hwnd() else { return };
    shared().visible.store(on, Ordering::SeqCst);
    if on {
        LOCAL.with(|cell| {
            let mut st = cell.borrow_mut();
            st.last_tick = monotonic();
        });
        render(h);
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    } else {
        shared().dragging.store(false, Ordering::SeqCst);
        LOCAL.with(|cell| {
            let mut st = cell.borrow_mut();
            st.hovered = None;
            st.pressed = None;
            st.drag_active = false;
            st.drag_moved = false;
            set_cadence(h, &mut st, TimerCadence::Off);
        });
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Whether the Dynamic Island window is currently visible.
pub fn shown() -> bool {
    shared().visible.load(Ordering::Relaxed)
        && hwnd().map_or(false, |h| unsafe { IsWindowVisible(h).as_bool() })
}

/// Requests an asynchronous redraw on the UI thread; safe to call from any thread.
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

/// Wakes the Dynamic Island when live voice audio arrives, coalescing redundant messages.
pub fn on_voice(level: f64) {
    if !shared().visible.load(Ordering::Relaxed) || level < SPEAKING_THRESHOLD {
        return;
    }
    if !shared().voice_pending.swap(true, Ordering::AcqRel) {
        refresh();
    }
}

/// True when screen pixel point `(px, py)` hits the visible Dynamic Island (or while dragging it),
/// allowing the global mouse hook in `ui.rs` to ignore user interactions with the island itself.
pub fn contains_point(px: i32, py: i32) -> bool {
    if !shown() {
        return false;
    }
    if shared().dragging.load(Ordering::Relaxed) {
        return true;
    }
    let Some(h) = hwnd() else { return false };
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return false;
    }
    px >= r.left && px < r.right && py >= r.top && py < r.bottom
}

/// Explicitly stops timers, frees cached GDI resources, and destroys the window before exit.
pub fn destroy() {
    shared().visible.store(false, Ordering::SeqCst);
    shared().dragging.store(false, Ordering::SeqCst);
    let raw = shared().hwnd.swap(0, Ordering::SeqCst);
    LOCAL.with(|cell| {
        let mut st = cell.borrow_mut();
        st.cadence = TimerCadence::Off;
        st.cache.clear();
    });
    if raw != 0 {
        let h = HWND(raw as *mut _);
        unsafe {
            let _ = KillTimer(Some(h), ISLAND_TIMER);
            let _ = DestroyWindow(h);
        }
    }
}

// ------------------------------------------------------------------ rendering

fn render(h: HWND) {
    shared().voice_pending.store(false, Ordering::Release);
    if !shared().visible.load(Ordering::Relaxed) {
        return;
    }
    let Some(asks) = shared().asks.get() else { return };

    let now = monotonic();
    let snap = (asks.snapshot)(now);
    let state = derive_state(&IslandInputs {
        connected: snap.connected,
        listening: snap.listening,
        always: snap.always,
        acting: snap.acting,
        loudness: snap.loudness,
        line: &snap.line,
        caption: &snap.caption,
        reply: snap.reply.as_ref(),
    });
    let target = target_size(&state);
    let s = scale();
    let custom_pos = *shared().custom_pos.lock().unwrap();
    let wa = work_area_for(custom_pos, s);

    LOCAL.with(|cell| {
        let mut st = cell.borrow_mut();
        let dt = if st.last_tick > 0.0 {
            (now - st.last_tick).clamp(0.0, 0.25)
        } else {
            0.033
        };
        st.last_tick = now;
        st.phase = (st.phase + dt) % (std::f64::consts::TAU * 16.0);

        let (next_size, moving) = step_size(st.size, target, dt);
        st.size = next_size;
        st.show_stop = state.show_stop();

        let (ox, oy) = resolve_origin(custom_pos, st.size.0, st.size.1, wa);
        st.origin = (ox, oy);

        let next_cadence = timer_cadence(&state, moving, snap.reply_needs_fast_timer);
        set_cadence(h, &mut st, next_cadence);

        let w = k(st.size.0, s).max(1);
        let h_px = k(st.size.1, s).max(1);
        let at = (k(ox, s), k(oy, s));

        let need_dib = st
            .cache
            .dib
            .as_ref()
            .map_or(true, |d| d.w != w || d.h != h_px);
        if need_dib {
            st.cache.dib = None;
            st.cache.dib = Dib::new(w, h_px).ok();
        }
        st.cache.ensure_icons(s);

        let hovered = st.hovered;
        let pressed = st.pressed;
        let phase = st.phase;
        let size_dp = st.size;

        // Paint into cached DIB, then atomically present position + size + premultiplied pixels.
        let (dib, mic_icon, menu_icon, header_key, header_shape, reply_key, reply_shape) = {
            let c = &mut st.cache;
            (
                &c.dib,
                &c.mic_icon,
                &c.menu_icon,
                &mut c.header_key,
                &mut c.header_shape,
                &mut c.reply_key,
                &mut c.reply_shape,
            )
        };
        let Some(d) = dib.as_ref() else { return };
        let px = d.pixels();
        px.fill(0);

        paint_capsule(
            px,
            w,
            h_px,
            size_dp,
            s,
            &state,
            &snap,
            phase,
            hovered,
            pressed,
            mic_icon.as_ref(),
            menu_icon.as_ref(),
            header_key,
            header_shape,
            reply_key,
            reply_shape,
        );
        put(h, d, at);
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_capsule(
    px: &mut [u8],
    w: i32,
    h: i32,
    size_dp: (f64, f64),
    s: f64,
    state: &IslandState,
    snap: &IslandSnapshot,
    phase: f64,
    hovered: Option<IslandHit>,
    pressed: Option<IslandHit>,
    mic_icon: Option<&Shape>,
    menu_icon: Option<&Shape>,
    header_key: &mut (String, i32),
    header_shape: &mut Option<Shape>,
    reply_key: &mut (String, i32, i32),
    reply_shape: &mut Option<Shape>,
) {
    let radius_dp = if size_dp.1 <= 44.0 {
        size_dp.1 * 0.5
    } else {
        18.0
    };
    let radius = k(radius_dp, s).min(h / 2).min(w / 2);

    // 1. Deep obsidian translucent background
    let bg_alpha = match state {
        IslandState::Idle { connected: false } => 0.86,
        _ => 0.90,
    };
    fill(px, w, h, (0, 0, w, h), radius, BG_OBS, bg_alpha);

    // 2. Subtle 1px anti-aliased border highlight
    let p = pulse(phase);
    let (border_color, border_alpha) = match state {
        IslandState::Idle { .. } => (WHITE, 0.14),
        IslandState::AlwaysListening { connected: true } => (CYAN_GREEN, 0.20 + 0.08 * p),
        IslandState::AlwaysListening { connected: false } => (WHITE, 0.14),
        IslandState::Listening { .. } => (CYAN_GREEN, 0.34),
        IslandState::Working { acting: true, .. } => (COBALT, 0.34 + 0.08 * p),
        IslandState::Working { acting: false, .. } => (AMBER, 0.28),
        IslandState::Replying { .. } => (WHITE, 0.16),
    };
    stroke(
        px,
        w,
        h,
        (0, 0, w, h),
        radius,
        (1.0 * s).max(1.0),
        border_color,
        border_alpha,
    );

    // Top bar height (full height in compact modes, fixed HEADER_HEIGHT when expanded for reply)
    let bar_h_dp = if size_dp.1 > 44.0 {
        HEADER_HEIGHT
    } else {
        size_dp.1
    };
    let bar_cy = (bar_h_dp * 0.5) * s;

    // 3. Left indicator (dot / breathing dot / 4 animated wave bars / pulse)
    let text_left_dp = paint_indicator(px, w, h, s, bar_cy, state, phase, p);

    // 4. Right micro-interaction buttons ([Mic] [Stop?] [Menu])
    let show_stop = state.show_stop();
    let rects = button_rects(size_dp.0, size_dp.1, show_stop);

    // Mic button
    {
        let r = rects.mic;
        let cx = (r.x + r.w * 0.5) * s;
        let cy = (r.y + r.h * 0.5) * s;
        let rad = (r.w * 0.5) * s;
        let is_hover = hovered == Some(IslandHit::Mic);
        let is_press = pressed == Some(IslandHit::Mic);
        let (btn_bg, btn_icon) = if snap.listening {
            let a = if is_press {
                0.42
            } else if is_hover {
                0.34
            } else {
                0.24
            };
            (Some((CYAN_GREEN, a)), CYAN_BRIGHT)
        } else if snap.always {
            let a = if is_press {
                0.30
            } else if is_hover {
                0.22
            } else {
                0.13
            };
            (Some((CYAN_GREEN, a)), CYAN_GREEN)
        } else if is_press {
            (Some((WHITE, 0.22)), WHITE)
        } else if is_hover {
            (Some((WHITE, 0.14)), WHITE)
        } else {
            (None, TEXT_MUTED)
        };
        if let Some((col, a)) = btn_bg {
            circle(px, w, h, cx, cy, rad, col, a);
        }
        if let Some(icon) = mic_icon {
            tint(
                px,
                w,
                h,
                icon,
                (cx - icon.w as f64 * 0.5).round() as i32,
                (cy - icon.h as f64 * 0.5).round() as i32,
                btn_icon,
            );
        }
    }

    // Stop button (only when executing)
    if let Some(r) = rects.stop {
        let cx = (r.x + r.w * 0.5) * s;
        let cy = (r.y + r.h * 0.5) * s;
        let rad = (r.w * 0.5) * s;
        let is_hover = hovered == Some(IslandHit::Stop);
        let is_press = pressed == Some(IslandHit::Stop);
        let (bg, alpha) = if is_press {
            (CORAL_PRESS, 0.98)
        } else if is_hover {
            (CORAL_HOVER, 0.98)
        } else {
            (CORAL, 0.88)
        };
        circle(px, w, h, cx, cy, rad, bg, alpha);
        let sq = k(8.0, s).max(4);
        let sx = (cx - sq as f64 * 0.5).round() as i32;
        let sy = (cy - sq as f64 * 0.5).round() as i32;
        fill(px, w, h, (sx, sy, sq, sq), k(2.0, s).max(1), WHITE, 0.96);
    }

    // Menu (…) button
    {
        let r = rects.menu;
        let cx = (r.x + r.w * 0.5) * s;
        let cy = (r.y + r.h * 0.5) * s;
        let rad = (r.w * 0.5) * s;
        let is_hover = hovered == Some(IslandHit::Menu);
        let is_press = pressed == Some(IslandHit::Menu);
        if is_press {
            circle(px, w, h, cx, cy, rad, WHITE, 0.22);
        } else if is_hover {
            circle(px, w, h, cx, cy, rad, WHITE, 0.14);
        }
        if let Some(icon) = menu_icon {
            tint(
                px,
                w,
                h,
                icon,
                (cx - icon.w as f64 * 0.5).round() as i32,
                (cy - icon.h as f64 * 0.5).round() as i32,
                if is_hover || is_press { WHITE } else { TEXT_MUTED },
            );
        }
    }

    // 5. Top-bar label text (clipped safely to avoid buttons)
    let avail_dp = (text_right_edge(size_dp.0, size_dp.1, show_stop) - text_left_dp).max(0.0);
    let max_units = (avail_dp / 6.8).floor().max(2.0) as usize;
    let (raw_label, text_color, head_clip) = match state {
        IslandState::Idle { connected: true } => (
            format!("Kalino · {}", lang::tr("Ready", &[])),
            TEXT_PRIMARY,
            false,
        ),
        IslandState::Idle { connected: false } => (
            format!("Kalino · {}", lang::tr("Offline", &[])),
            TEXT_SUBTLE,
            false,
        ),
        IslandState::AlwaysListening { connected: true } => {
            (lang::tr("Always listening", &[]), TEXT_PRIMARY, false)
        }
        IslandState::AlwaysListening { connected: false } => (
            format!("Kalino · {}", lang::tr("Offline", &[])),
            TEXT_SUBTLE,
            false,
        ),
        IslandState::Listening { text, .. } => {
            if text.is_empty() {
                (lang::tr("Listening…", &[]), TEXT_PRIMARY, false)
            } else {
                (text.clone(), TEXT_PRIMARY, true)
            }
        }
        IslandState::Working { text, .. } => {
            if text.is_empty() {
                (lang::tr("Working…", &[]), TEXT_PRIMARY, false)
            } else {
                (text.clone(), TEXT_PRIMARY, false)
            }
        }
        IslandState::Replying { status, .. } => {
            let title = if status.is_empty() {
                "Kalino".to_string()
            } else {
                status.clone()
            };
            (title, TEXT_MUTED, false)
        }
    };

    let display_label = if head_clip {
        truncate_head(&raw_label, max_units)
    } else {
        truncate_tail(&raw_label, max_units)
    };
    let font_px = k(13.0, s).max(10);
    if header_key.0 != display_label || header_key.1 != font_px {
        *header_key = (display_label.clone(), font_px);
        *header_shape = if display_label.is_empty() {
            None
        } else {
            lettered(&display_label, font_px, (0, 0))
        };
    }
    if let Some(shape) = header_shape.as_ref() {
        let tx = k(text_left_dp, s);
        let ty = (bar_cy - shape.h as f64 * 0.5).round() as i32;
        let max_px = k(avail_dp, s);
        if shape.w <= max_px {
            tint(px, w, h, shape, tx, ty, text_color);
        } else {
            // Clip cleanly to the right text boundary so nothing can ever overlap buttons.
            let clipped = Shape {
                w: max_px.max(0),
                h: shape.h,
                cover: (0..shape.h)
                    .flat_map(|row| {
                        let start = (row * shape.w) as usize;
                        let end = start + max_px.max(0) as usize;
                        shape.cover[start..end].iter().copied()
                    })
                    .collect(),
            };
            tint(px, w, h, &clipped, tx, ty, text_color);
        }
    }

    // 6. Expanded reply body (up to 3 wrapped lines with smooth fade-out)
    if let IslandState::Replying { lines, alpha, .. } = state {
        if size_dp.1 > HEADER_HEIGHT + 12.0 && *alpha > 0.01 {
            let pad_x = k(14.0, s);
            let div_y = k(HEADER_HEIGHT, s);
            fill(
                px,
                w,
                h,
                (pad_x, div_y, (w - pad_x * 2).max(1), (1.0 * s).round().max(1.0) as i32),
                0,
                WHITE,
                0.09 * *alpha,
            );

            let body_w = (w - pad_x * 2).max(k(120.0, s));
            let body_font = k(13.0, s).max(10);
            let joined = lines.join("\n");
            if reply_key.0 != joined || reply_key.1 != body_font || reply_key.2 != body_w {
                *reply_key = (joined.clone(), body_font, body_w);
                *reply_shape = Gdi.wrapped(&joined, body_font, body_w, false);
            }
            if let Some(words) = reply_shape.as_ref() {
                let body_top = div_y + k(6.0, s);
                let avail_h = (h - body_top - k(6.0, s)).max(0);
                if avail_h > 0 {
                    let draw_h = words.h.min(avail_h);
                    let clipped = if draw_h < words.h {
                        Shape {
                            w: words.w,
                            h: draw_h,
                            cover: words.cover[..(draw_h * words.w) as usize].to_vec(),
                        }
                    } else {
                        words.clone()
                    };
                    tint_alpha(px, w, h, &clipped, pad_x, body_top, TEXT_PRIMARY, *alpha);
                }
            }
        }
    }
}

/// Draws the left visual indicator and returns the x-offset (in logical dp) where text starts.
fn paint_indicator(
    px: &mut [u8],
    w: i32,
    h: i32,
    s: f64,
    bar_cy: f64,
    state: &IslandState,
    phase: f64,
    p: f64,
) -> f64 {
    match state {
        IslandState::Idle { connected } => {
            let cx = 16.0 * s;
            let col = if *connected { DOT_IDLE } else { DOT_OFFLINE };
            circle(px, w, h, cx, bar_cy, 3.6 * s, col, 0.92);
            26.0
        }
        IslandState::AlwaysListening { connected } => {
            let cx = 16.0 * s;
            if *connected {
                circle(px, w, h, cx, bar_cy, (6.2 + 1.8 * p) * s, CYAN_GREEN, 0.16 + 0.14 * p);
                circle(px, w, h, cx, bar_cy, 3.6 * s, CYAN_BRIGHT, 0.95);
            } else {
                circle(px, w, h, cx, bar_cy, 3.6 * s, DOT_OFFLINE, 0.90);
            }
            27.0
        }
        IslandState::Listening { loudness, connected, .. } => {
            let bars = wave_bars(*loudness, phase);
            let bar_col = if *connected { CYAN_BRIGHT } else { AMBER };
            let bar_w = (2.6 * s).round().max(2.0) as i32;
            let bar_gap = (2.4 * s).round().max(1.0) as i32;
            let start_x = k(12.0, s);
            let max_bar_h = 16.0 * s;
            for (i, level) in bars.iter().enumerate() {
                let bh = (level * max_bar_h).round().max(3.0 * s) as i32;
                let bx = start_x + i as i32 * (bar_w + bar_gap);
                let by = (bar_cy - bh as f64 * 0.5).round() as i32;
                fill(px, w, h, (bx, by, bar_w, bh), bar_w / 2, bar_col, 0.96);
            }
            38.0
        }
        IslandState::Working { acting, .. } => {
            let cx = 16.0 * s;
            let (col, halo) = if *acting { (COBALT, COBALT) } else { (AMBER, AMBER) };
            circle(px, w, h, cx, bar_cy, (6.5 + 2.2 * p) * s, halo, 0.18 + 0.18 * p);
            circle(px, w, h, cx, bar_cy, 3.8 * s, col, 0.98);
            27.0
        }
        IslandState::Replying { show_stop, .. } => {
            let cx = 16.0 * s;
            let col = if *show_stop { COBALT } else { CYAN_GREEN };
            circle(px, w, h, cx, bar_cy, 3.6 * s, col, 0.94);
            26.0
        }
    }
}

// ------------------------------------------------------------------ window procedure & mouse interaction

fn lparam_point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32)
}

fn local_hit(l: LPARAM) -> IslandHit {
    let (px, py) = lparam_point(l);
    let s = scale();
    LOCAL.with(|cell| {
        let st = cell.borrow();
        hit_test(px as f64 / s, py as f64 / s, st.size.0, st.size.1, st.show_stop)
    })
}

fn menu_anchor(h: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
        let s = scale();
        let x = (r.right - k(16.0, s)).max(r.left);
        let y = r.bottom + k(4.0, s);
        (x, y)
    } else {
        let mut p = POINT::default();
        let _ = unsafe { GetCursorPos(&mut p) };
        (p.x, p.y)
    }
}

fn ensure_mouse_leave(h: HWND, st: &mut LocalState) {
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

unsafe extern "system" fn proc_(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ISLAND_REFRESH | WM_TIMER | WM_DISPLAYCHANGE => {
            render(h);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over_btn = LOCAL.with(|cell| {
                matches!(
                    cell.borrow().hovered,
                    Some(IslandHit::Mic | IslandHit::Stop | IslandHit::Menu)
                )
            });
            let id = if over_btn { IDC_HAND } else { IDC_ARROW };
            if let Ok(cur) = unsafe { LoadCursorW(None, id) } {
                unsafe { SetCursor(Some(cur)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(h, msg, w, l) }
        }
        WM_MOUSEMOVE => {
            let mut needs_render = false;
            let mut drag_update: Option<(f64, f64)> = None;
            LOCAL.with(|cell| {
                let mut st = cell.borrow_mut();
                ensure_mouse_leave(h, &mut st);
                if st.drag_active {
                    let mut cur = POINT::default();
                    if unsafe { GetCursorPos(&mut cur) }.is_ok() {
                        let dx = cur.x - st.drag_start_cursor.0;
                        let dy = cur.y - st.drag_start_cursor.1;
                        if !st.drag_moved && (dx.abs() >= DRAG_THRESHOLD_PX || dy.abs() >= DRAG_THRESHOLD_PX) {
                            st.drag_moved = true;
                        }
                        if st.drag_moved {
                            let s = scale();
                            let raw_x = st.drag_start_origin.0 + dx as f64 / s;
                            let raw_y = st.drag_start_origin.1 + dy as f64 / s;
                            let wa = work_area_for(Some([raw_x, raw_y]), s);
                            let clamped = clamp_origin(raw_x, raw_y, st.size.0, st.size.1, wa);
                            st.origin = clamped;
                            drag_update = Some(clamped);
                            needs_render = true;
                        }
                    }
                    return;
                }
                let (px, py) = lparam_point(l);
                let s = scale();
                let hit = hit_test(px as f64 / s, py as f64 / s, st.size.0, st.size.1, st.show_stop);
                let next_hover = Some(hit);
                if st.hovered != next_hover {
                    st.hovered = next_hover;
                    needs_render = true;
                }
            });
            if let Some((x, y)) = drag_update {
                *shared().custom_pos.lock().unwrap() = Some([x, y]);
            }
            if needs_render {
                render(h);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = LOCAL.with(|cell| {
                let mut st = cell.borrow_mut();
                st.tracking_leave = false;
                let had = st.hovered.is_some();
                st.hovered = None;
                had
            });
            if changed {
                render(h);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let hit = local_hit(l);
            let mut cur = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cur) };
            LOCAL.with(|cell| {
                let mut st = cell.borrow_mut();
                st.hovered = Some(hit);
                match hit {
                    IslandHit::DragArea => {
                        st.drag_active = true;
                        st.drag_moved = false;
                        st.drag_start_cursor = (cur.x, cur.y);
                        st.drag_start_origin = st.origin;
                        st.pressed = None;
                    }
                    btn => {
                        st.drag_active = false;
                        st.drag_moved = false;
                        st.pressed = Some(btn);
                    }
                }
            });
            if hit == IslandHit::DragArea {
                shared().dragging.store(true, Ordering::SeqCst);
            }
            unsafe {
                SetCapture(h);
            }
            render(h);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
            shared().dragging.store(false, Ordering::SeqCst);
            let release_hit = local_hit(l);

            enum Action {
                None,
                Mic(bool),
                Stop,
                Menu,
                SavePos(Option<[f64; 2]>),
            }

            let action = LOCAL.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.drag_active {
                    let moved = st.drag_moved;
                    let origin = st.origin;
                    st.drag_active = false;
                    st.drag_moved = false;
                    if moved {
                        return Action::SavePos(Some([origin.0, origin.1]));
                    }
                    // Double-click on the drag/text area resets back to top-centre!
                    if st.drag_taps.tap(monotonic()) == Outcome::Twice {
                        return Action::SavePos(None);
                    }
                    return Action::None;
                }
                let pressed = st.pressed.take();
                if pressed == Some(release_hit) {
                    match release_hit {
                        IslandHit::Mic => {
                            let twice = st.mic_taps.tap(monotonic()) == Outcome::Twice;
                            Action::Mic(twice)
                        }
                        IslandHit::Stop => Action::Stop,
                        IslandHit::Menu => Action::Menu,
                        IslandHit::DragArea => Action::None,
                    }
                } else {
                    Action::None
                }
            });

            if let Some(asks) = shared().asks.get() {
                match action {
                    Action::None => {}
                    Action::Mic(twice) => (asks.mic_tap)(twice),
                    Action::Stop => (asks.stop)(),
                    Action::Menu => {
                        let (ax, ay) = menu_anchor(h);
                        (asks.menu_at)(ax, ay);
                    }
                    Action::SavePos(pos) => {
                        *shared().custom_pos.lock().unwrap() = pos;
                        (asks.placed)(pos);
                    }
                }
            }
            render(h);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(asks) = shared().asks.get() {
                let (ax, ay) = menu_anchor(h);
                (asks.menu_at)(ax, ay);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            shared().dragging.store(false, Ordering::SeqCst);
            let changed = LOCAL.with(|cell| {
                let mut st = cell.borrow_mut();
                let had = st.drag_active || st.pressed.is_some();
                st.drag_active = false;
                st.drag_moved = false;
                st.pressed = None;
                had
            });
            if changed {
                render(h);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}
