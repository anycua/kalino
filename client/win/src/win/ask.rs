//! A small box asking the user for one setting (model_menu::Question): its heading, a line under it, then a field
//! that hides what is typed for a secret, a list to pick from, or plain text with what is there now; OK and Cancel.
//! Enter is OK and Esc is Cancel. It runs its own message loop on the agent's thread until it is answered, as the
//! tray's menu does.

use super::paint::{font, font_weight};
use super::screen::scale;
use super::hotkey::{physical_key, set_capture_target, WM_RECORDED};
use crate::hotkey::{format_modifiers, is_modifier_vk, HotkeyError, HotkeySpec, VK_ESCAPE,
    MOD_CONTROL, MOD_ALT, MOD_SHIFT, MOD_WIN, VK_RCONTROL, VK_RMENU};
use crate::lang;
use crate::model_menu::Question;
use std::cell::RefCell;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Controls::{SetWindowTheme, DRAWITEMSTRUCT, ODS_SELECTED, ODS_FOCUS};
use windows::Win32::UI::Input::Ime::{ImmAssociateContext, HIMC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const FIELD: i32 = 10;
const IDOK_: i32 = 1;
const IDCANCEL_: i32 = 2;
const IDRESET_: i32 = 3;
const CAPTURE_BOX: i32 = 20;
const CAPTURE_STATUS: i32 = 21;
/// Win32 static control styles (`winuser.h`).
const SS_CENTER: u32 = 0x0001;
const SS_CENTERIMAGE: u32 = 0x0200;

const SURFACE: COLORREF = rgb(0x14, 0x16, 0x1b);
const EDGE: COLORREF = rgb(0x22, 0x26, 0x30);
const INK: COLORREF = rgb(0xf3, 0xf6, 0xff);

fn dark_frame(hwnd: HWND) {
    unsafe {
        for (attr, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
            (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32),
            (DWMWA_BORDER_COLOR, EDGE.0),
            (DWMWA_CAPTION_COLOR, SURFACE.0),
            (DWMWA_TEXT_COLOR, INK.0),
        ] {
            let _ = DwmSetWindowAttribute(hwnd, attr, (&value as *const u32).cast(), 4);
        }
    }
}

unsafe fn dark_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            let dc = HDC(w.0 as *mut _);
            let mut bounds = RECT::default();
            let _ = GetClientRect(hwnd, &mut bounds);
            SetDCBrushColor(dc, SURFACE);
            FillRect(dc, &bounds, HBRUSH(GetStockObject(DC_BRUSH).0));
            if let Ok(field) = GetDlgItem(Some(hwnd), FIELD) {
                let mut r = RECT::default();
                let _ = GetWindowRect(field, &mut r);
                let mut origin = POINT { x: r.left, y: r.top };
                let _ = ScreenToClient(hwnd, &mut origin);
                let inset = (scale() * 5.0).round() as i32;
                let saved = SaveDC(dc);
                SelectObject(dc, GetStockObject(DC_BRUSH));
                SelectObject(dc, GetStockObject(DC_PEN));
                SetDCBrushColor(dc, EDGE);
                SetDCPenColor(dc, rgb(62, 73, 94));
                let _ = RoundRect(dc, origin.x - inset, origin.y - inset,
                    origin.x + r.right - r.left + inset, origin.y + r.bottom - r.top + inset, inset*3, inset*3);
                let _ = RestoreDC(dc, saved);
            }
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let dc = HDC(w.0 as *mut _);
            let bg = if msg == WM_CTLCOLORSTATIC { SURFACE } else { EDGE };
            SetTextColor(dc, INK);
            SetBkColor(dc, bg);
            SetDCBrushColor(dc, bg);
            LRESULT(GetStockObject(DC_BRUSH).0 as isize)
        }
        WM_DRAWITEM if l.0 != 0 => {
            let item = &*(l.0 as *const DRAWITEMSTRUCT);
            let dc = item.hDC;
            let mut r = item.rcItem;
            let save = SaveDC(dc);
            let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
            let primary = item.CtlID == IDOK_ as u32;
            let color = match (primary, pressed) {
                (true, false) => rgb(50, 102, 202), (true, true) => rgb(39, 79, 166),
                (false, false) => EDGE, (false, true) => rgb(55, 63, 82),
            };
            SetDCBrushColor(dc, SURFACE);
            FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SelectObject(dc, GetStockObject(DC_PEN));
            SetDCBrushColor(dc, color);
            SetDCPenColor(dc, if item.itemState.0 & ODS_FOCUS.0 != 0 { COLOR_BORDER_PROMPT } else { color });
            let d = (r.bottom-r.top)/2;
            let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, d, d);
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(item.hwndItem, &mut buf).max(0) as usize;
            let f = SendMessageW(item.hwndItem, WM_GETFONT, None, None);
            SelectObject(dc, HGDIOBJ(f.0 as *mut _));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, INK);
            DrawTextW(dc, &mut buf[..len], &mut r, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
            let _ = RestoreDC(dc, save);
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

thread_local! {
    static ANSWER: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
}

fn field_text(hwnd: HWND) -> String {
    unsafe {
        let field = GetDlgItem(Some(hwnd), FIELD).unwrap_or_default();
        let n = GetWindowTextLengthW(field).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(field, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            if id == IDOK_ || id == IDCANCEL_ {
                let answer = if id == IDOK_ { Some(field_text(hwnd)) } else { None };
                ANSWER.with(|a| *a.borrow_mut() = Some(answer));
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            ANSWER.with(|a| *a.borrow_mut() = Some(None));
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        _ => unsafe { dark_proc(hwnd, msg, w, l) },
    }
}

/// What the user typed or picked; None when they cancel.
pub fn ask(q: &Question) -> Option<String> {
    let k = |v: f64| (v * scale()).round() as i32;
    let (width, pad) = (k(440.0), k(16.0));
    let note_h = if q.note.is_empty() { 0 } else { k(36.0) };
    let height = k(174.0) + note_h;
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: instance, lpszClassName: w!("KalinoAsk"),
                             hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&wc);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOPMOST | WS_EX_DLGMODALFRAME, w!("KalinoAsk"), &HSTRING::from("Kalino"),
                                       WS_POPUP | WS_CAPTION | WS_SYSMENU, (sw - width) / 2, (sh - height) / 2, width,
                                       height, None, None, Some(instance), None) else { return None };
        dark_frame(hwnd);
        if q.secret { let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE); }
        let f = font(k(14.0));
        let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, r: (i32, i32, i32, i32), id: i32| {
            let c = CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | WS_VISIBLE | style,
                                    r.0, r.1, r.2, r.3, Some(hwnd), Some(HMENU(id as isize as *mut _)), Some(instance), None)
                .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            c
        };
        let inner = width - pad * 2 - k(6.0);
        child(w!("STATIC"), &q.heading, WINDOW_STYLE(0), (pad, pad, inner, k(22.0)), 0);
        if !q.note.is_empty() {
            child(w!("STATIC"), &q.note, WINDOW_STYLE(0), (pad, pad + k(24.0), inner, note_h), 0);
        }
        let y = pad + k(36.0) + note_h;
        let field = if q.choices.is_empty() {
            let style = WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
                | if q.secret { WINDOW_STYLE(ES_PASSWORD as u32) } else { WINDOW_STYLE(0) };
            child(w!("EDIT"), &q.value, style, (pad, y, inner, k(20.0)), FIELD)
        } else {
            let c = child(w!("COMBOBOX"), "", WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                          (pad, y, inner, k(200.0)), FIELD);
            for (i, choice) in q.choices.iter().enumerate() {
                let wide: Vec<u16> = choice.encode_utf16().chain([0]).collect();
                SendMessageW(c, CB_ADDSTRING, None, Some(LPARAM(wide.as_ptr() as isize)));
                if *choice == q.value {
                    SendMessageW(c, CB_SETCURSEL, Some(WPARAM(i)), None);
                }
            }
            c
        };
        let _ = SetWindowTheme(field, w!("DarkMode_Explorer"), None);
        let (bw, bh, by) = (k(90.0), k(30.0), y + k(40.0));
        let btn = WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32);
        child(w!("BUTTON"), &lang::tr("Cancel", &[]), btn, (width - pad - bw - k(6.0), by, bw, bh), IDCANCEL_);
        child(w!("BUTTON"), &lang::tr("OK", &[]), btn,
              (width - pad - bw * 2 - k(14.0), by, bw, bh), IDOK_);
        ANSWER.with(|a| *a.borrow_mut() = None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(field));
        let mut msg = MSG::default();
        while ANSWER.with(|a| a.borrow().is_none()) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN && msg.hwnd == field && msg.wParam.0 == 13
                && (q.choices.is_empty() || SendMessageW(field, CB_GETDROPPEDSTATE, None, None).0 == 0) {
                SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(IDOK_ as usize)), None);
                continue;
            }
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DeleteObject(f.into());
        ANSWER.with(|a| a.borrow_mut().take()).flatten()
    }
}

/// Result of the native press-to-record global hotkey dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Picked(HotkeySpec),
    Reset,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureTone {
    Prompt,
    Ready,
    Error,
}

struct CaptureState {
    current: HotkeySpec,
    picked: Option<HotkeySpec>,
    tone: CaptureTone,
    box_rect: RECT,
    border_w: i32,
    radius: i32,
    brush_prompt: HBRUSH,
    brush_ready: HBRUSH,
    brush_error: HBRUSH,
    outcome: Option<CaptureOutcome>,
}

thread_local! {
    static CAPTURE: RefCell<Option<CaptureState>> = const { RefCell::new(None) };
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const COLOR_BORDER_PROMPT: COLORREF = rgb(93, 156, 255);
const COLOR_BG_PROMPT: COLORREF = rgb(26, 39, 61);
const COLOR_FG_PROMPT: COLORREF = rgb(207, 226, 255);
const COLOR_STATUS_PROMPT: COLORREF = rgb(166, 193, 234);

const COLOR_BORDER_READY: COLORREF = rgb(61, 220, 151);
const COLOR_BG_READY: COLORREF = rgb(20, 49, 43);
const COLOR_FG_READY: COLORREF = rgb(190, 255, 224);
const COLOR_STATUS_READY: COLORREF = COLOR_BORDER_READY;

const COLOR_BORDER_ERROR: COLORREF = rgb(255, 125, 133);
const COLOR_BG_ERROR: COLORREF = rgb(58, 30, 38);
const COLOR_FG_ERROR: COLORREF = rgb(255, 219, 223);
const COLOR_STATUS_ERROR: COLORREF = COLOR_BORDER_ERROR;

fn finish_capture(hwnd: HWND, result: CaptureOutcome) {
    CAPTURE.with(|c| {
        if let Some(st) = c.borrow_mut().as_mut() {
            st.outcome = Some(result);
        }
    });
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn set_ctrl_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
            let _ = SetWindowTextW(ctrl, &HSTRING::from(text));
        }
    }
}

fn describe_capture_error(err: &HotkeyError) -> String {
    match err {
        HotkeyError::ModifierOnly => lang::tr("Press a main key along with the modifier", &[]),
        HotkeyError::ReservedKey(name) => {
            lang::tr("{key} is reserved by Windows and cannot be bound", &[("key", name)])
        }
        HotkeyError::NeedsModifier => {
            lang::tr("Use Ctrl, Alt or Win with this key", &[])
        }
        HotkeyError::UnknownToken(_) => lang::tr("This key is not supported as a global hotkey", &[]),
        other => other.to_string(),
    }
}

unsafe fn read_modifiers(lparam: isize) -> (bool, bool, bool, bool) {
    let down = |k: VIRTUAL_KEY| ((GetKeyState(k.0 as i32) as u16) & 0x8000) != 0;
    let ctrl = down(VK_CONTROL);
    let alt = down(VK_MENU) || (((lparam as usize) >> 29) & 1) != 0;
    let shift = down(VK_SHIFT);
    let win = down(VK_LWIN) || down(VK_RWIN);
    (ctrl, alt, shift, win)
}

fn handle_captured_key(hwnd: HWND, vk: u32, (ctrl, alt, shift, win): (bool, bool, bool, bool)) {
    // Bare Esc cancels and closes the dialog immediately.
    if vk == VK_ESCAPE && !ctrl && !alt && !shift && !win {
        finish_capture(hwnd, CaptureOutcome::Cancelled);
        return;
    }
    if is_modifier_vk(vk) && (ctrl || alt || shift || win) {
        let mods = format_modifiers(ctrl, alt, shift, win);
        let hint = if matches!(vk, VK_RCONTROL | VK_RMENU) {
            lang::tr("Release to record this key, or keep holding and press another key", &[])
        } else {
            lang::tr("Keep holding {mods} and press a main key", &[("mods", &mods)])
        };
        CAPTURE.with(|c| {
            if let Some(st) = c.borrow_mut().as_mut() {
                if st.tone == CaptureTone::Error {
                    st.tone = if st.picked.is_some() {
                        CaptureTone::Ready
                    } else {
                        CaptureTone::Prompt
                    };
                }
            }
        });
        set_ctrl_text(hwnd, CAPTURE_STATUS, &hint);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        return;
    }

    match HotkeySpec::from_key_event(vk, ctrl, alt, shift, win) {
        Ok(spec) => {
            let formatted = spec.format();
            CAPTURE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.picked = Some(spec);
                    st.tone = CaptureTone::Ready;
                }
            });
            set_ctrl_text(hwnd, CAPTURE_BOX, &formatted);
            set_ctrl_text(
                hwnd,
                CAPTURE_STATUS,
                &lang::tr("Recorded: {keys} — click Save to apply", &[("keys", &formatted)]),
            );
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
        }
        Err(err) => {
            CAPTURE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.tone = CaptureTone::Error;
                }
            });
            // Keep any previously recorded valid shortcut intact; only show why this key was rejected.
            set_ctrl_text(hwnd, CAPTURE_STATUS, &describe_capture_error(&err));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
        }
    }
}

unsafe extern "system" fn capture_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE => {
            set_capture_target(if w.0 & 0xffff != 0 { hwnd } else { HWND::default() });
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_DESTROY => {
            set_capture_target(HWND::default());
            LRESULT(0)
        }
        WM_RECORDED => {
            let m = l.0 as u32;
            handle_captured_key(hwnd, w.0 as u32,
                (m & MOD_CONTROL != 0, m & MOD_ALT != 0, m & MOD_SHIFT != 0, m & MOD_WIN != 0));
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            match id {
                IDOK_ => {
                    let chosen = CAPTURE.with(|c| {
                        c.borrow()
                            .as_ref()
                            .map(|st| st.picked.unwrap_or(st.current))
                    });
                    if let Some(spec) = chosen {
                        finish_capture(hwnd, CaptureOutcome::Picked(spec));
                    } else {
                        finish_capture(hwnd, CaptureOutcome::Cancelled);
                    }
                }
                IDRESET_ => finish_capture(hwnd, CaptureOutcome::Reset),
                IDCANCEL_ => finish_capture(hwnd, CaptureOutcome::Cancelled),
                _ => {}
            }
            LRESULT(0)
        }
        WM_SYSCOMMAND if (w.0 & 0xFFF0) == SC_KEYMENU as usize => LRESULT(0),
        WM_MENUCHAR => LRESULT((MNC_CLOSE << 16) as isize),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            CAPTURE.with(|c| {
                if let Some(st) = c.borrow().as_ref() {
                    let (border_color, bg_brush) = match st.tone {
                        CaptureTone::Prompt => (COLOR_BORDER_PROMPT, st.brush_prompt),
                        CaptureTone::Ready => (COLOR_BORDER_READY, st.brush_ready),
                        CaptureTone::Error => (COLOR_BORDER_ERROR, st.brush_error),
                    };
                    unsafe {
                        let pen = CreatePen(PS_SOLID, st.border_w, border_color);
                        let old_pen = SelectObject(hdc, pen.into());
                        let old_brush = SelectObject(hdc, bg_brush.into());
                        let _ = RoundRect(
                            hdc,
                            st.box_rect.left,
                            st.box_rect.top,
                            st.box_rect.right,
                            st.box_rect.bottom,
                            st.radius,
                            st.radius,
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
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(w.0 as *mut _);
            let ctrl = HWND(l.0 as *mut _);
            let box_hwnd = unsafe { GetDlgItem(Some(hwnd), CAPTURE_BOX).unwrap_or_default() };
            let status_hwnd = unsafe { GetDlgItem(Some(hwnd), CAPTURE_STATUS).unwrap_or_default() };
            if ctrl == box_hwnd {
                let res = CAPTURE.with(|c| {
                    c.borrow().as_ref().map(|st| match st.tone {
                        CaptureTone::Prompt => (COLOR_FG_PROMPT, COLOR_BG_PROMPT, st.brush_prompt),
                        CaptureTone::Ready => (COLOR_FG_READY, COLOR_BG_READY, st.brush_ready),
                        CaptureTone::Error => (COLOR_FG_ERROR, COLOR_BG_ERROR, st.brush_error),
                    })
                });
                if let Some((fg, bg, brush)) = res {
                    unsafe {
                        SetBkMode(hdc, OPAQUE);
                        SetBkColor(hdc, bg);
                        SetTextColor(hdc, fg);
                    }
                    return LRESULT(brush.0 as isize);
                }
            } else if ctrl == status_hwnd {
                let fg = CAPTURE.with(|c| {
                    c.borrow().as_ref().map_or(COLOR_STATUS_PROMPT, |st| match st.tone {
                        CaptureTone::Prompt => COLOR_STATUS_PROMPT,
                        CaptureTone::Ready => COLOR_STATUS_READY,
                        CaptureTone::Error => COLOR_STATUS_ERROR,
                    })
                });
                unsafe {
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, fg);
                    SetDCBrushColor(hdc, SURFACE);
                    return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
                }
            }
            unsafe { dark_proc(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            finish_capture(hwnd, CaptureOutcome::Cancelled);
            LRESULT(0)
        }
        _ => unsafe { dark_proc(hwnd, msg, w, l) },
    }
}

/// Shows a native modal press-to-record hotkey dialog. Intercepts `WM_KEYDOWN` and `WM_SYSKEYDOWN`
/// (including `Alt+...`) directly in its own message loop so keys never trigger system menu beeps
/// or accidentally activate dialog buttons.
pub fn capture_hotkey(
    heading: &str,
    note: &str,
    current: &HotkeySpec,
    default: &HotkeySpec,
) -> CaptureOutcome {
    let k = |v: f64| (v * scale()).round() as i32;
    let pad = k(18.0);
    let client_w = k(450.0);
    let inner = client_w - pad * 2;
    let heading_h = k(24.0);
    let note_h = if note.is_empty() { 0 } else { k(34.0) };
    let note_gap = if note.is_empty() { k(8.0) } else { k(40.0) };
    let box_h = k(56.0);
    let status_h = k(38.0);
    let btn_h = k(30.0);

    let box_top = pad + heading_h + note_gap;
    let box_rect = RECT {
        left: pad,
        top: box_top,
        right: pad + inner,
        bottom: box_top + box_h,
    };
    let status_top = box_rect.bottom + k(10.0);
    let btn_top = status_top + status_h + k(14.0);
    let client_h = btn_top + btn_h + pad;

    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(capture_proc),
            hInstance: instance,
            lpszClassName: w!("KalinoCaptureHotkey"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex = WS_EX_TOPMOST | WS_EX_DLGMODALFRAME;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        let _ = AdjustWindowRectEx(&mut wr, style, false, ex);
        let win_w = wr.right - wr.left;
        let win_h = wr.bottom - wr.top;
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));

        let brush_prompt = CreateSolidBrush(COLOR_BG_PROMPT);
        let brush_ready = CreateSolidBrush(COLOR_BG_READY);
        let brush_error = CreateSolidBrush(COLOR_BG_ERROR);

        CAPTURE.with(|c| {
            *c.borrow_mut() = Some(CaptureState {
                current: *current,
                picked: None,
                tone: CaptureTone::Prompt,
                box_rect,
                border_w: k(2.0).max(2),
                radius: k(10.0).max(6),
                brush_prompt,
                brush_ready,
                brush_error,
                outcome: None,
            });
        });

        let Ok(hwnd) = CreateWindowExW(
            ex,
            w!("KalinoCaptureHotkey"),
            &HSTRING::from("Kalino"),
            style,
            (sw - win_w) / 2,
            (sh - win_h) / 2,
            win_w,
            win_h,
            None,
            None,
            Some(instance),
            None,
        ) else {
            CAPTURE.with(|c| {
                *c.borrow_mut() = None;
            });
            let _ = DeleteObject(brush_prompt.into());
            let _ = DeleteObject(brush_ready.into());
            let _ = DeleteObject(brush_error.into());
            return CaptureOutcome::Cancelled;
        };

        dark_frame(hwnd);
        // windows-rs 0.101 takes a null HIMC (the native NULL association).
        ImmAssociateContext(hwnd, HIMC::default());
        let f_heading = font_weight(k(15.0), 650);
        let f_body = font(k(13.0));
        let f_key = font_weight(k(20.0), 700);
        let child = |class: PCWSTR, text: &str, cstyle: WINDOW_STYLE, r: (i32, i32, i32, i32), id: i32, f: HFONT| {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | cstyle,
                r.0,
                r.1,
                r.2,
                r.3,
                Some(hwnd),
                Some(HMENU(id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            c
        };

        child(w!("STATIC"), heading, WINDOW_STYLE(0), (pad, pad, inner, heading_h), 0, f_heading);
        if !note.is_empty() {
            child(
                w!("STATIC"),
                note,
                WINDOW_STYLE(0),
                (pad, pad + heading_h + k(4.0), inner, note_h),
                0,
                f_body,
            );
        }

        let inset = k(4.0).max(3);
        child(
            w!("STATIC"),
            &current.format(),
            WINDOW_STYLE(SS_CENTER | SS_CENTERIMAGE),
            (
                box_rect.left + inset,
                box_rect.top + inset,
                (box_rect.right - box_rect.left) - inset * 2,
                (box_rect.bottom - box_rect.top) - inset * 2,
            ),
            CAPTURE_BOX,
            f_key,
        );

        let initial_status = lang::tr(
            "Press any shortcut now (Esc to cancel). Default: {keys}",
            &[("keys", &default.format())],
        );
        child(
            w!("STATIC"),
            &initial_status,
            WINDOW_STYLE(0),
            (pad, status_top, inner, status_h),
            CAPTURE_STATUS,
            f_body,
        );

        let reset_w = k(108.0);
        let btn_w = k(88.0);
        let btn_gap = k(10.0);
        child(
            w!("BUTTON"),
            &lang::tr("Default", &[]),
            WINDOW_STYLE(BS_OWNERDRAW as u32),
            (pad, btn_top, reset_w, btn_h),
            IDRESET_,
            f_body,
        );
        child(
            w!("BUTTON"),
            &lang::tr("Save", &[]),
            WINDOW_STYLE(BS_OWNERDRAW as u32),
            (client_w - pad - btn_w * 2 - btn_gap, btn_top, btn_w, btn_h),
            IDOK_,
            f_body,
        );
        child(
            w!("BUTTON"),
            &lang::tr("Cancel", &[]),
            WINDOW_STYLE(BS_OWNERDRAW as u32),
            (client_w - pad - btn_w, btn_top, btn_w, btn_h),
            IDCANCEL_,
            f_body,
        );

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));

        let mut msg = MSG::default();
        while CAPTURE.with(|c| c.borrow().as_ref().map_or(false, |st| st.outcome.is_none()))
            && GetMessageW(&mut msg, None, 0, 0).as_bool()
        {
            let belongs = msg.hwnd == hwnd || IsChild(hwnd, msg.hwnd).as_bool();
            if belongs {
                match msg.message {
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        if GetMessageExtraInfo().0 as usize == super::input::MARK || msg.lParam.0 & (1 << 30) != 0 {
                            continue;
                        }
                        let vk = physical_key(msg.wParam.0 as u32, (msg.lParam.0 >> 16) as u32,
                            msg.lParam.0 & (1 << 24) != 0);
                        handle_captured_key(hwnd, vk, read_modifiers(msg.lParam.0));
                        continue;
                    }
                    WM_KEYUP | WM_SYSKEYUP | WM_SYSCHAR | WM_CHAR => {
                        // Swallow key-up and character messages to prevent system menu focus, beeps, or accidental button clicks.
                        continue;
                    }
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        set_capture_target(HWND::default());
        let outcome = CAPTURE
            .with(|c| c.borrow_mut().take())
            .and_then(|st| st.outcome)
            .unwrap_or(CaptureOutcome::Cancelled);
        let _ = DeleteObject(f_heading.into());
        let _ = DeleteObject(f_body.into());
        let _ = DeleteObject(f_key.into());
        let _ = DeleteObject(brush_prompt.into());
        let _ = DeleteObject(brush_ready.into());
        let _ = DeleteObject(brush_error.into());
        outcome
    }
}
