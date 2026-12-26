//! Native Win32 `EDIT` quick text input bar (`SkyVoxQuickInput`):
//! - Anchored directly below the Dynamic Island (`Ctrl+Alt+Enter` by default).
//! - Uses a real Win32 multiline `EDIT` control for flawless Microsoft Pinyin / IME composition.
//! - `Enter` submits `{"kind": "typed", "text": ...}` via inbox and restores previous foreground focus;
//!   `Shift+Enter` inserts a newline; `Esc` closes and restores previous foreground focus.
//! - Excluded from capture (`WDA_EXCLUDEFROMCAPTURE`) and exempted from global keyboard/mouse takeover hooks.

use super::island;
use super::paint::font;
use super::screen::scale;
use crate::canvas::Rgb;
use crate::island::ascii::{generate_shell_particles, lerp_rgb, ShellPalette};
use crate::island::tokens::{
    ACCENT_NEBULA_DEEP, reading::{ACCENT_SHIMMER as ACCENT_EMBER, ACCENT_EMBER_GLOW,
        BG_OBSIDIAN, BG_OBSIDIAN_CARD, TEXT_PRIMARY, TEXT_SECONDARY},
};
use crate::lang;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::{ImmGetContext, ImmGetCompositionStringW, ImmReleaseContext, GCS_COMPSTR};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

const EDIT_ID: i32 = 101;
const HINT_ID: i32 = 102;
const BAR_WIDTH_DP: f64 = 472.0;
const BAR_HEIGHT_DP: f64 = 92.0;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const fn from_rgb(c: Rgb) -> COLORREF {
    rgb(c.0, c.1, c.2)
}

const COLOR_BG: COLORREF = from_rgb(BG_OBSIDIAN);
const COLOR_EDIT_BG: COLORREF = from_rgb(BG_OBSIDIAN_CARD);
const COLOR_DWM_BORDER: COLORREF = from_rgb(ACCENT_NEBULA_DEEP);
const COLOR_TEXT: COLORREF = from_rgb(TEXT_PRIMARY);
const COLOR_HINT: COLORREF = from_rgb(TEXT_SECONDARY);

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
    static COMPOSING: Cell<bool> = const { Cell::new(false) };
    static CONSUMED: Cell<usize> = const { Cell::new(0) };
}

fn composing(edit: HWND) -> bool {
    if COMPOSING.get() {
        return true;
    }
    unsafe {
        let context = ImmGetContext(edit);
        if context.is_invalid() {
            return false;
        }
        let active = ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0) > 0;
        let _ = ImmReleaseContext(edit, context);
        active
    }
}

fn shortcut(vk: usize, ime: bool, shift: bool, repeated: bool) -> bool {
    !ime && !repeated && (vk == 0x1B || (vk == 0x0D && !shift))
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

/// Creates the hidden `SkyVoxQuickInput` window on the UI thread.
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
            lpszClassName: w!("SkyVoxQuickInput"),
            hIcon: super::ui::app_icon_big().unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("SkyVoxQuickInput"),
            w!("SkyVox"),
            WS_POPUP | WS_CLIPCHILDREN,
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
        super::ui::apply_window_icon(hwnd);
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
        let border = COLOR_DWM_BORDER.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const _,
            std::mem::size_of_val(&border) as u32,
        );

        let pad = k(12.0, s);
        let hint_h = k(18.0, s);
        let edit_h = h_px - pad * 2 - hint_h - k(4.0, s);
        let font_edit = font(k(16.0, s).max(12));
        let font_hint = font(k(13.0, s).max(10));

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

        let hint_text = format!(
            "[ >_ ]  {}",
            lang::tr("Enter to send · Shift+Enter for new line · Esc to close", &[])
        );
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
    open_from(unsafe { GetForegroundWindow() });
}

pub fn open_from(fg: HWND) {
    let sh = shared();
    let raw = sh.hwnd.load(Ordering::Relaxed);
    let edit_raw = sh.edit_hwnd.load(Ordering::Relaxed);
    if raw == 0 || edit_raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let edit = HWND(edit_raw as *mut _);
    unsafe {
        // Remember foreground window before taking focus so we can restore it cleanly.
        if !sh.visible.load(Ordering::Acquire) {
            sh.prev_foreground.store(0, Ordering::Release);
        }
        if !fg.is_invalid() && fg != hwnd {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid != std::process::id() {
                sh.prev_foreground.store(fg.0 as isize, Ordering::SeqCst);
            }
        }

        let (cx, island_bottom) = island::anchor_bottom_center();
        let mon = MonitorFromPoint(POINT { x: cx, y: island_bottom }, MONITOR_DEFAULTTONEAREST);
        let s = super::screen::monitor_scale(mon);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let pad = k(8.0, s);
        let w_px = k(BAR_WIDTH_DP, s).min((wa.right - wa.left - 2 * pad).max(1));
        let h_px = k(BAR_HEIGHT_DP, s).min((wa.bottom - wa.top - 2 * pad).max(1));
        let x = (cx - w_px / 2).clamp(wa.left + pad, (wa.right - w_px - pad).max(wa.left + pad));
        let y = (island_bottom + pad).clamp(wa.top + pad, (wa.bottom - h_px - pad).max(wa.top + pad));

        if SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w_px,
            h_px,
            SWP_SHOWWINDOW,
        ).is_err() {
            return;
        }
        sh.visible.store(true, Ordering::SeqCst);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            let _ = SetFocus(Some(edit));
        } else {
            hide(false);
        }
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
        let hwnd = HWND(raw as *mut _);
        let prev = sh.prev_foreground.swap(0, Ordering::SeqCst);
        if restore_focus && prev != 0 && GetForegroundWindow() == hwnd {
            let target = HWND(prev as *mut _);
            if IsWindow(Some(target)).as_bool() && IsWindowVisible(target).as_bool() {
                let _ = SetForegroundWindow(target);
            }
        }
        let _ = ShowWindow(hwnd, SW_HIDE);
        COMPOSING.set(false);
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
    if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN | WM_CHAR | WM_SYSCHAR | WM_PASTE)
        && unsafe { GetMessageExtraInfo().0 as usize } == super::input::MARK
    {
        return LRESULT(0);
    }
    match msg {
        WM_IME_STARTCOMPOSITION => {
            COMPOSING.set(true);
            CONSUMED.set(0);
        }
        WM_IME_ENDCOMPOSITION | WM_KILLFOCUS => COMPOSING.set(false),
        WM_KEYDOWN => {
            CONSUMED.set(0);
            if matches!(w.0, 0x1B | 0x0D) && is_focused()
                && shortcut(w.0, composing(hwnd), unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0, l.0 & (1 << 30) != 0)
            {
                CONSUMED.set(w.0);
                if w.0 == 0x1B { hide(true); } else { submit_current(); }
                return LRESULT(0);
            }
        }
        // TranslateMessage already queued this character. Never swallow an IME's own character.
        WM_CHAR if CONSUMED.replace(0) == w.0 && matches!(w.0, 0x0D | 0x1B) && !composing(hwnd) => return LRESULT(0),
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
        WM_DPICHANGED => {
            let r = unsafe { &*(l.0 as *const RECT) };
            let _ = unsafe { SetWindowPos(hwnd, None, r.left, r.top, r.right-r.left, r.bottom-r.top, SWP_NOACTIVATE | SWP_NOZORDER) };
            layout_children(hwnd);
            LRESULT(0)
        }
        WM_SIZE => {
            layout_children(hwnd);
            LRESULT(0)
        }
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
            let s = unsafe { GetDpiForWindow(hwnd) }.max(96) as f64 / 96.0;
            let pad = k(10.0, s);
            let hint_h = k(20.0, s);
            RES.with(|res| {
                if let Some(res) = res.borrow().as_ref() {
                    unsafe {
                        let _ = FillRect(hdc, &r, res.brush_bg);
                        let well = RECT {
                            left: pad,
                            top: pad,
                            right: r.right - pad,
                            bottom: r.bottom - pad - hint_h,
                        };
                        let saved = SaveDC(hdc);
                        let _ = SelectObject(hdc, GetStockObject(NULL_PEN));
                        let _ = SelectObject(hdc, res.brush_edit.into());
                        let well_dia = k(24.0, s);
                        let _ = RoundRect(hdc, well.left, well.top, well.right, well.bottom, well_dia, well_dia);
                        let _ = RestoreDC(hdc, saved);

                        let dc_brush = HBRUSH(GetStockObject(DC_BRUSH).0);
                        let dot_px = (1.6 * s).round().max(1.0) as i32;
                        let paint_particles = |rect: RECT, rad_dp: f64, seed: u32, core: Rgb, soft: Rgb, hi: Rgb| {
                            let w_dp = ((rect.right - rect.left) as f64 / s).max(8.0);
                            let h_dp = ((rect.bottom - rect.top) as f64 / s).max(8.0);
                            for pt in generate_shell_particles(w_dp, h_dp, rad_dp, seed, false) {
                                let raw = if pt.tone < 0.58 {
                                    lerp_rgb(core, soft, pt.tone / 0.58)
                                } else {
                                    lerp_rgb(soft, hi, (pt.tone - 0.58) / 0.42)
                                };
                                let blended = lerp_rgb(BG_OBSIDIAN, raw, pt.alpha.clamp(0.15, 0.95));
                                SetDCBrushColor(hdc, from_rgb(blended));
                                let px = rect.left + k(pt.x, s);
                                let py = rect.top + k(pt.y, s);
                                let sz = ((pt.radius * 1.6 * s).round() as i32).clamp(1, dot_px + 1);
                                let pr = RECT { left: px, top: py, right: px + sz, bottom: py + sz };
                                let _ = FillRect(hdc, &pr, dc_brush);
                            }
                        };

                        // Silver registration points on the frame and the rounded edit well.
                        let (core, soft, hi) = ShellPalette::Nebula.colors();
                        let outer = RECT {
                            left: k(2.0, s),
                            top: k(2.0, s),
                            right: r.right - k(2.0, s),
                            bottom: r.bottom - k(2.0, s),
                        };
                        paint_particles(outer, 12.0, 411, core, soft, hi);

                        // The native edit retains its IME focus and selection.
                        paint_particles(well, 12.0, 733, ACCENT_NEBULA_DEEP, core, ACCENT_EMBER_GLOW);

                        // Fiery ember energy anchor sparks on left rim of input well
                        for i in 0..4 {
                            let sy = well.top + k(8.0 + i as f64 * 8.0, s);
                            if sy < well.bottom - k(6.0, s) {
                                let col = if i == 0 { ACCENT_EMBER } else { ACCENT_EMBER_GLOW };
                                SetDCBrushColor(hdc, from_rgb(col));
                                let pr = RECT {
                                    left: well.left - k(1.0, s),
                                    top: sy,
                                    right: well.left + k(1.5, s),
                                    bottom: sy + dot_px,
                                };
                                let _ = FillRect(hdc, &pr, dc_brush);
                            }
                        }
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

fn layout_children(hwnd: HWND) {
    unsafe {
        let (Ok(edit), Ok(hint)) = (GetDlgItem(Some(hwnd), EDIT_ID), GetDlgItem(Some(hwnd), HINT_ID)) else { return };
        let mut r = RECT::default();
        if GetClientRect(hwnd, &mut r).is_err() || RES.with(|res| res.borrow().is_none()) {
            return;
        }
        let s = GetDpiForWindow(hwnd).max(96) as f64 / 96.0;
        let fonts = [font(k(16.0, s)), font(k(13.0, s))];
        let old = RES.with(|res| {
            let mut res = res.borrow_mut();
            let res = res.as_mut().unwrap();
            [std::mem::replace(&mut res.font_edit, fonts[0]), std::mem::replace(&mut res.font_hint, fonts[1])]
        });
        for (i, child) in [edit, hint].into_iter().enumerate() {
            let x = k(if i == 0 { 16.0 } else { 14.0 }, s);
            let (y, height) = if i == 0 {
                (k(14.0, s), r.bottom - k(48.0, s))
            } else {
                (r.bottom - k(28.0, s), k(18.0, s))
            };
            SendMessageW(child, WM_SETFONT, Some(WPARAM(fonts[i].0 as usize)), Some(LPARAM(0)));
            let _ = MoveWindow(child, x, y, (r.right - 2*x).max(1), height.max(1), true);
            let _ = DeleteObject(old[i].into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_hidden_edit_tracks_composition_and_survives_relayout() {
        create(Asks { submit: |_| {} });
        let root = HWND(shared().hwnd.load(Ordering::Acquire) as *mut _);
        let edit = HWND(shared().edit_hwnd.load(Ordering::Acquire) as *mut _);
        assert!(!root.is_invalid() && !edit.is_invalid());
        unsafe {
            assert!(!IsWindowVisible(root).as_bool());
            SetWindowTextW(edit, w!("保留草稿")).unwrap();
            SendMessageW(edit, WM_IME_STARTCOMPOSITION, None, None);
            assert!(COMPOSING.get());
            assert!(!shortcut(0x0D, composing(edit), false, false));
            assert!(!shortcut(0x1B, composing(edit), false, false));
            SendMessageW(edit, WM_IME_ENDCOMPOSITION, None, None);
            assert!(!COMPOSING.get());
            layout_children(root);
            assert_eq!(read_and_clear_edit(), "保留草稿");
        }
        destroy();
        assert!(!unsafe { IsWindow(Some(edit)).as_bool() });
    }
    #[test]
    fn ime_owns_return_escape_processkey_and_repeats() {
        for vk in [0x0D, 0x1B] {
            assert!(!shortcut(vk, true, false, false));
            assert!(!shortcut(vk, false, false, true));
            assert!(shortcut(vk, false, false, false));
        }
        assert!(!shortcut(0xE5, false, false, false));
        assert!(!shortcut(0x0D, false, true, false));
    }
}
