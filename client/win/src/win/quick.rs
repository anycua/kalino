//! Native Win32 `EDIT` quick text input bar (`KalinoQuickInput`):
//! - Anchored directly below the Dynamic Island (`Ctrl+Alt+Enter` by default).
//! - Uses a real Win32 multiline `EDIT` control for flawless Microsoft Pinyin / IME composition.
//! - `Enter` submits `{"kind": "typed", "text": ...}` via inbox and restores previous foreground focus;
//!   `Shift+Enter` inserts a newline; `Esc` closes and restores previous foreground focus.
//! - Excluded from capture (`WDA_EXCLUDEFROMCAPTURE`) and exempted from global keyboard/mouse takeover hooks.

use super::island;
use super::paint::font;
use super::screen::scale;
use crate::lang;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

const EDIT_ID: i32 = 101;
const HINT_ID: i32 = 102;
const BAR_WIDTH_DP: f64 = 440.0;
const BAR_HEIGHT_DP: f64 = 92.0;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const COLOR_BG: COLORREF = rgb(0x0E, 0x0F, 0x12);
const COLOR_EDIT_BG: COLORREF = rgb(0x18, 0x1A, 0x20);
const COLOR_BORDER: COLORREF = rgb(0x34, 0x39, 0x46);
const COLOR_TEXT: COLORREF = rgb(0xF4, 0xF6, 0xFA);
const COLOR_HINT: COLORREF = rgb(0x88, 0x92, 0xA4);

pub struct Asks {
    pub submit: fn(String),
}

struct QuickShared {
    hwnd: AtomicIsize,
    edit_hwnd: AtomicIsize,
    visible: AtomicBool,
    prev_foreground: AtomicIsize,
    asks: OnceLock<Asks>,
}

fn shared() -> &'static QuickShared {
    static S: OnceLock<QuickShared> = OnceLock::new();
    S.get_or_init(|| QuickShared {
        hwnd: AtomicIsize::new(0),
        edit_hwnd: AtomicIsize::new(0),
        visible: AtomicBool::new(false),
        prev_foreground: AtomicIsize::new(0),
        asks: OnceLock::new(),
    })
}

struct QuickResources {
    brush_bg: HBRUSH,
    brush_edit: HBRUSH,
    font_edit: HFONT,
    font_hint: HFONT,
    orig_edit_proc: isize,
}

thread_local! {
    static RES: RefCell<Option<QuickResources>> = const { RefCell::new(None) };
}

fn k(v: f64, s: f64) -> i32 {
    (v * s).round() as i32
}

/// True when the Quick Text Input window (or its child `EDIT`) currently holds foreground focus.
/// Used by the low-level keyboard hook so typing inside the quick bar never triggers user takeover.
pub fn is_focused() -> bool {
    let sh = shared();
    if !sh.visible.load(Ordering::Relaxed) {
        return false;
    }
    let root_raw = sh.hwnd.load(Ordering::Relaxed);
    if root_raw == 0 {
        return false;
    }
    let root = HWND(root_raw as *mut _);
    let fg = unsafe { GetForegroundWindow() };
    fg == root || unsafe { IsChild(root, fg).as_bool() }
}

/// True when screen pixel `(px, py)` hits the visible Quick Text Input window.
pub fn contains_point(px: i32, py: i32) -> bool {
    let sh = shared();
    if !sh.visible.load(Ordering::Relaxed) {
        return false;
    }
    let raw = sh.hwnd.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(HWND(raw as *mut _), &mut r) }.is_err() {
        return false;
    }
    px >= r.left && px < r.right && py >= r.top && py < r.bottom
}

/// Creates the hidden `KalinoQuickInput` window on the UI thread.
pub fn create(asks: Asks) {
    let _ = shared().asks.set(asks);
    let s = scale();
    let w_px = k(BAR_WIDTH_DP, s);
    let h_px = k(BAR_HEIGHT_DP, s);

    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let brush_bg = CreateSolidBrush(COLOR_BG);
        let brush_edit = CreateSolidBrush(COLOR_EDIT_BG);

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            lpszClassName: w!("KalinoQuickInput"),
            hbrBackground: brush_bg,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("KalinoQuickInput"),
            w!("Kalino"),
            WS_POPUP,
            0,
            0,
            w_px,
            h_px,
            None,
            None,
            Some(instance),
            None,
        ) else {
            let _ = DeleteObject(brush_bg.into());
            let _ = DeleteObject(brush_edit.into());
            return;
        };

        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );

        let pad = k(12.0, s);
        let hint_h = k(18.0, s);
        let edit_h = h_px - pad * 2 - hint_h - k(4.0, s);
        let font_edit = font(k(14.5, s).max(12));
        let font_hint = font(k(11.0, s).max(10));

        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            pad + k(4.0, s),
            pad + k(2.0, s),
            w_px - pad * 2 - k(8.0, s),
            edit_h.max(k(30.0, s)),
            Some(hwnd),
            Some(HMENU(EDIT_ID as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default();
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font_edit.0 as usize)), Some(LPARAM(1)));

        let hint_text = lang::tr("Enter to send · Shift+Enter for new line · Esc to close", &[]);
        let hint = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            &HSTRING::from(hint_text),
            WS_CHILD | WS_VISIBLE,
            pad + k(2.0, s),
            h_px - pad - hint_h + k(2.0, s),
            w_px - pad * 2 - k(4.0, s),
            hint_h,
            Some(hwnd),
            Some(HMENU(HINT_ID as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default();
        SendMessageW(hint, WM_SETFONT, Some(WPARAM(font_hint.0 as usize)), Some(LPARAM(1)));

        let orig_edit_proc = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_subclass_proc as *const () as isize);

        RES.with(|r| {
            *r.borrow_mut() = Some(QuickResources {
                brush_bg,
                brush_edit,
                font_edit,
                font_hint,
                orig_edit_proc,
            });
        });

        shared().hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
        shared().edit_hwnd.store(edit.0 as isize, Ordering::SeqCst);
    }
}

/// Toggles the Quick Text Input bar directly beneath the Dynamic Island; must be called on UI thread.
pub fn toggle() {
    if shared().visible.load(Ordering::Relaxed) {
        hide(true);
    } else {
        open();
    }
}

/// Opens and focuses the Quick Text Input bar right below the Dynamic Island.
pub fn open() {
    let sh = shared();
    let raw = sh.hwnd.load(Ordering::Relaxed);
    let edit_raw = sh.edit_hwnd.load(Ordering::Relaxed);
    if raw == 0 || edit_raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let edit = HWND(edit_raw as *mut _);
    let s = scale();
    let w_px = k(BAR_WIDTH_DP, s);
    let h_px = k(BAR_HEIGHT_DP, s);

    unsafe {
        // Remember foreground window before taking focus so we can restore it cleanly.
        let fg = GetForegroundWindow();
        if !fg.is_invalid() && fg != hwnd {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid != std::process::id() {
                sh.prev_foreground.store(fg.0 as isize, Ordering::SeqCst);
            }
        }

        let (cx, island_bottom) = island::anchor_bottom_center();
        let mon = MonitorFromPoint(POINT { x: cx, y: island_bottom }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let x = (cx - w_px / 2).clamp(wa.left + k(8.0, s), (wa.right - w_px - k(8.0, s)).max(wa.left));
        let y = (island_bottom + k(8.0, s)).clamp(wa.top + k(8.0, s), (wa.bottom - h_px - k(8.0, s)).max(wa.top));

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w_px,
            h_px,
            SWP_SHOWWINDOW,
        );
        sh.visible.store(true, Ordering::SeqCst);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
    }
}

/// Hides the Quick Text Input bar and optionally restores focus to the prior foreground window.
pub fn hide(restore_focus: bool) {
    let sh = shared();
    let raw = sh.hwnd.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    if !sh.visible.swap(false, Ordering::SeqCst) {
        return;
    }
    unsafe {
        let _ = ShowWindow(HWND(raw as *mut _), SW_HIDE);
        if restore_focus {
            let prev = sh.prev_foreground.swap(0, Ordering::SeqCst);
            if prev != 0 {
                let target = HWND(prev as *mut _);
                if IsWindow(Some(target)).as_bool() {
                    let _ = SetForegroundWindow(target);
                }
            }
        }
    }
}

fn read_and_clear_edit() -> String {
    let edit_raw = shared().edit_hwnd.load(Ordering::Relaxed);
    if edit_raw == 0 {
        return String::new();
    }
    let edit = HWND(edit_raw as *mut _);
    unsafe {
        let n = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(edit, &mut buf).max(0) as usize;
        let text = String::from_utf16_lossy(&buf[..got]).trim().to_string();
        let _ = SetWindowTextW(edit, w!(""));
        text
    }
}

fn submit_current() {
    let text = read_and_clear_edit();
    hide(true);
    if !text.is_empty() {
        if let Some(asks) = shared().asks.get() {
            (asks.submit)(text);
        }
    }
}

/// Destroys the Quick Text Input window and releases GDI brushes/fonts on shutdown.
pub fn destroy() {
    shared().visible.store(false, Ordering::SeqCst);
    let raw = shared().hwnd.swap(0, Ordering::SeqCst);
    shared().edit_hwnd.store(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(raw as *mut _));
        }
    }
    RES.with(|r| {
        if let Some(res) = r.borrow_mut().take() {
            unsafe {
                let _ = DeleteObject(res.brush_bg.into());
                let _ = DeleteObject(res.brush_edit.into());
                let _ = DeleteObject(res.font_edit.into());
                let _ = DeleteObject(res.font_hint.into());
            }
        }
    });
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    match msg {
        WM_KEYDOWN => {
            let vk = w.0 as u32;
            if vk == 0x1B {
                // Esc: close and return focus to previous window
                hide(true);
                return LRESULT(0);
            }
            if vk == 0x0D {
                // Enter sends; Shift+Enter inserts a newline cleanly
                let shift = ((unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16) & 0x8000) != 0;
                if !shift {
                    submit_current();
                    return LRESULT(0);
                }
            }
        }
        WM_CHAR => {
            let ch = w.0 as u32;
            if ch == 0x1B {
                return LRESULT(0);
            }
            if ch == 0x0D {
                let shift = ((unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16) & 0x8000) != 0;
                if !shift {
                    return LRESULT(0);
                }
            }
        }
        _ => {}
    }
    let orig = RES.with(|r| r.borrow().as_ref().map_or(0, |x| x.orig_edit_proc));
    if orig != 0 {
        let proc_: WNDPROC = unsafe { std::mem::transmute(orig) };
        unsafe { CallWindowProcW(proc_, hwnd, msg, w, l) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE => {
            let active = (w.0 & 0xFFFF) as u32;
            if active == WA_INACTIVE {
                hide(false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut r = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut r) };
            let s = scale();
            let pad = k(10.0, s);
            let hint_h = k(20.0, s);
            RES.with(|res| {
                if let Some(res) = res.borrow().as_ref() {
                    unsafe {
                        let _ = FillRect(hdc, &r, res.brush_bg);
                        // Subtle dark inset card behind native EDIT
                        let pen = CreatePen(PS_SOLID, 1, COLOR_BORDER);
                        let old_pen = SelectObject(hdc, pen.into());
                        let old_brush = SelectObject(hdc, res.brush_edit.into());
                        let _ = RoundRect(
                            hdc,
                            pad,
                            pad,
                            r.right - pad,
                            r.bottom - pad - hint_h,
                            k(10.0, s),
                            k(10.0, s),
                        );
                        SelectObject(hdc, old_brush);
                        SelectObject(hdc, old_pen);
                        let _ = DeleteObject(pen.into());
                    }
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(w.0 as *mut _);
            unsafe {
                SetTextColor(hdc, COLOR_TEXT);
                SetBkColor(hdc, COLOR_EDIT_BG);
            }
            let brush = RES.with(|r| r.borrow().as_ref().map_or(0, |x| x.brush_edit.0 as isize));
            LRESULT(brush)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(w.0 as *mut _);
            unsafe {
                SetTextColor(hdc, COLOR_HINT);
                SetBkMode(hdc, TRANSPARENT);
            }
            let brush = RES.with(|r| r.borrow().as_ref().map_or(0, |x| x.brush_bg.0 as isize));
            LRESULT(brush)
        }
        WM_CLOSE => {
            hide(true);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}
