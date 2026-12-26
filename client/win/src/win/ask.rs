//! A small box asking the user for one setting (model_menu::Question): its heading, a line under it, then a field
//! that hides what is typed for a secret, a list to pick from, or plain text with what is there now; OK and Cancel.
//! Enter is OK and Esc is Cancel. It runs its own message loop on the agent's thread until it is answered, as the
//! tray's menu does.

use super::paint::{font, font_weight};
use super::screen::scale;
use super::hotkey::{physical_key, set_capture_target, WM_RECORDED};
use crate::canvas::Rgb;
use crate::hotkey::{
    format_modifiers, format_vk_name, is_modifier_vk, is_physical_modifier_vk, HotkeyError,
    HotkeySpec, MAX_HOTKEY_TAPS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_ESCAPE, VK_RCONTROL,
    VK_RMENU,
};
use crate::island::ascii::{generate_shell_particles, lerp_rgb};
use crate::island::tokens::{
    ACCENT_NEBULA, ACCENT_NEBULA_DEEP, ACCENT_NEBULA_SOFT,
    reading::{ACCENT_DANGER, ACCENT_DANGER as ACCENT_EMBER, ACCENT_EMBER_GLOW, ACCENT_LISTEN,
        BG_OBSIDIAN, BG_OBSIDIAN_CARD, BG_OBSIDIAN_RAISED, TEXT_PRIMARY, ACCENT_SHIMMER},
};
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
    SetFocus,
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
const SS_NOPREFIX: u32 = 0x0080;
const SS_CENTERIMAGE: u32 = 0x0200;

const fn from_rgb(c: Rgb) -> COLORREF {
    rgb(c.0, c.1, c.2)
}

const SURFACE: COLORREF = from_rgb(BG_OBSIDIAN);
const EDGE: COLORREF = from_rgb(BG_OBSIDIAN_CARD);
const RAISED: COLORREF = from_rgb(BG_OBSIDIAN_RAISED);
const DWM_BORDER: COLORREF = from_rgb(ACCENT_NEBULA_DEEP);
const INK: COLORREF = from_rgb(TEXT_PRIMARY);

unsafe fn draw_particle_border(
    dc: HDC,
    r: RECT,
    rad_dp: f64,
    base_bg: Rgb,
    core: Rgb,
    soft: Rgb,
    hi: Rgb,
    seed: u32,
) {
    let s = scale().max(1.0);
    let w_dp = ((r.right - r.left) as f64 / s).max(8.0);
    let h_dp = ((r.bottom - r.top) as f64 / s).max(8.0);
    let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
    for pt in generate_shell_particles(w_dp, h_dp, rad_dp, seed, false) {
        let raw = if pt.tone < 0.58 {
            lerp_rgb(core, soft, pt.tone / 0.58)
        } else {
            lerp_rgb(soft, hi, (pt.tone - 0.58) / 0.42)
        };
        let blended = lerp_rgb(base_bg, raw, pt.alpha.clamp(0.18, 0.96));
        SetDCBrushColor(dc, from_rgb(blended));
        let px = r.left + (pt.x * s).round() as i32;
        let py = r.top + (pt.y * s).round() as i32;
        let sz = ((pt.radius * 1.55 * s).round() as i32).clamp(1, (2.2 * s).round() as i32);
        let pr = RECT { left: px, top: py, right: px + sz, bottom: py + sz };
        let _ = FillRect(dc, &pr, brush);
    }
}

fn dark_frame(hwnd: HWND) {
    unsafe {
        super::ui::apply_window_icon(hwnd);
        for (attr, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
            (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32),
            (DWMWA_BORDER_COLOR, DWM_BORDER.0),
            (DWMWA_CAPTION_COLOR, SURFACE.0),
            (DWMWA_TEXT_COLOR, INK.0),
        ] {
            let _ = DwmSetWindowAttribute(hwnd, attr, (&value as *const u32).cast(), 4);
        }
    }
}

unsafe fn fill_round_rect(dc: HDC, r: RECT, rad_dp: f64, color: COLORREF) {
    let saved = SaveDC(dc);
    let dia = (rad_dp * 2.0 * scale().max(1.0)).round() as i32;
    let _ = SelectObject(dc, GetStockObject(NULL_PEN));
    let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, color);
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, dia, dia);
    let _ = RestoreDC(dc, saved);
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
                let inset = (scale() * 6.0).round() as i32;
                let well = RECT {
                    left: origin.x - inset,
                    top: origin.y - inset,
                    right: origin.x + r.right - r.left + inset,
                    bottom: origin.y + r.bottom - r.top + inset,
                };
                let saved = SaveDC(dc);
                fill_round_rect(dc, well, 10.0, EDGE);
                draw_particle_border(
                    dc,
                    well,
                    10.0,
                    BG_OBSIDIAN,
                    ACCENT_NEBULA_DEEP,
                    ACCENT_NEBULA,
                    ACCENT_NEBULA_SOFT,
                    613,
                );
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
            let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
            let primary = item.CtlID == IDOK_ as u32;
            let fill_color = match (primary, pressed) {
                (true, false) => from_rgb(lerp_rgb(BG_OBSIDIAN, ACCENT_SHIMMER, 0.14)),
                (true, true) => from_rgb(lerp_rgb(BG_OBSIDIAN, ACCENT_SHIMMER, 0.22)),
                (false, false) => EDGE,
                (false, true) => RAISED,
            };
            SetDCBrushColor(dc, SURFACE);
            FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
            let inner = RECT { left: r.left + 1, top: r.top + 1, right: r.right - 1, bottom: r.bottom - 1 };
            fill_round_rect(dc, inner, 10.0, fill_color);
            let (core, soft, hi) = if primary {
                (ACCENT_NEBULA, ACCENT_NEBULA_SOFT, TEXT_PRIMARY)
            } else if focused {
                (ACCENT_NEBULA_SOFT, ACCENT_EMBER_GLOW, TEXT_PRIMARY)
            } else {
                (ACCENT_NEBULA_DEEP, ACCENT_NEBULA, ACCENT_NEBULA_SOFT)
            };
            draw_particle_border(dc, inner, 10.0, BG_OBSIDIAN, core, soft, hi, 821 + item.CtlID);
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(item.hwndItem, &mut buf).max(0) as usize;
            let label = format!("[ {} ]", String::from_utf16_lossy(&buf[..len]));
            let mut wide: Vec<u16> = label.encode_utf16().collect();
            let f = SendMessageW(item.hwndItem, WM_GETFONT, None, None);
            SelectObject(dc, HGDIOBJ(f.0 as *mut _));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, if primary { from_rgb(ACCENT_SHIMMER) } else { INK });
            DrawTextW(dc, &mut wide, &mut r, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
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
        let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: instance, lpszClassName: w!("SkyVoxAsk"),
                             hIcon: super::ui::app_icon_big().unwrap_or_default(),
                             hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&wc);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOPMOST | WS_EX_DLGMODALFRAME, w!("SkyVoxAsk"), &HSTRING::from("SkyVox"),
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
        child(w!("STATIC"), &format!("// {}", crate::island::ascii::rebrand(&q.heading)),
            WINDOW_STYLE(SS_NOPREFIX), (pad, pad, inner, k(22.0)), 0);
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

/// Obsidian particle-bordered native confirmation dialog (`OK` returns `true`, `Cancel` / Esc returns `false`).
pub fn confirm(heading: &str, note: &str, ok_label: &str) -> bool {
    let k = |v: f64| (v * scale()).round() as i32;
    let (width, pad) = (k(460.0), k(16.0));
    let note_h = if note.is_empty() { 0 } else { k(64.0) };
    let height = k(140.0) + note_h;
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: instance,
            lpszClassName: w!("SkyVoxAsk"),
            hIcon: super::ui::app_icon_big().unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_DLGMODALFRAME,
            w!("SkyVoxAsk"),
            &HSTRING::from("SkyVox"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            (sw - width) / 2,
            (sh - height) / 2,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        ) else {
            return false;
        };
        dark_frame(hwnd);
        let f = font(k(14.0));
        let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, r: (i32, i32, i32, i32), id: i32| {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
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
        let inner = width - pad * 2 - k(6.0);
        child(
            w!("STATIC"),
            &format!("// {}", crate::island::ascii::rebrand(heading)),
            WINDOW_STYLE(SS_NOPREFIX),
            (pad, pad, inner, k(22.0)),
            0,
        );
        if !note.is_empty() {
            child(
                w!("STATIC"),
                note,
                WINDOW_STYLE(SS_NOPREFIX),
                (pad, pad + k(28.0), inner, note_h),
                0,
            );
        }
        let by = pad + k(38.0) + note_h;
        let (cancel_w, ok_w, bh) = (k(92.0), k(156.0), k(32.0));
        let btn = WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32);
        child(
            w!("BUTTON"),
            &lang::tr("Cancel", &[]),
            btn,
            (width - pad - cancel_w - k(6.0), by, cancel_w, bh),
            IDCANCEL_,
        );
        let ok_btn = child(
            w!("BUTTON"),
            ok_label,
            btn,
            (width - pad - cancel_w - ok_w - k(14.0), by, ok_w, bh),
            IDOK_,
        );
        ANSWER.with(|a| *a.borrow_mut() = None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(ok_btn));
        let mut msg = MSG::default();
        while ANSWER.with(|a| a.borrow().is_none()) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 == 13 {
                    SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(IDOK_ as usize)), None);
                    continue;
                }
                if msg.wParam.0 == 27 {
                    SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(IDCANCEL_ as usize)), None);
                    continue;
                }
            }
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DeleteObject(f.into());
        ANSWER.with(|a| a.borrow_mut().take()).flatten().is_some()
    }
}

/// Result of the native press-to-record global hotkey dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Picked(HotkeySpec),
    Reset,
    Clear,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureTone {
    Prompt,
    Ready,
    Error,
}

struct CaptureState {
    current: Option<HotkeySpec>,
    allow_clear: bool,
    picked: Option<HotkeySpec>,
    tone: CaptureTone,
    box_rect: RECT,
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

const COLOR_BG_PROMPT: COLORREF = from_rgb(BG_OBSIDIAN_RAISED);
const COLOR_FG_PROMPT: COLORREF = from_rgb(TEXT_PRIMARY);
const COLOR_STATUS_PROMPT: COLORREF = from_rgb(ACCENT_NEBULA_SOFT);

const COLOR_BG_READY: COLORREF = rgb(24, 36, 35);
const COLOR_FG_READY: COLORREF = from_rgb(ACCENT_LISTEN);
const COLOR_STATUS_READY: COLORREF = from_rgb(ACCENT_LISTEN);

const COLOR_BG_ERROR: COLORREF = rgb(0x28, 0x12, 0x14);
const COLOR_FG_ERROR: COLORREF = from_rgb(ACCENT_EMBER_GLOW);
const COLOR_STATUS_ERROR: COLORREF = from_rgb(ACCENT_EMBER);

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

fn handle_captured_key(hwnd: HWND, spec: HotkeySpec) {
    let HotkeySpec { vk, mods: mods_bits, taps } = spec;
    let (ctrl, alt, shift, win) = (mods_bits & MOD_CONTROL != 0, mods_bits & MOD_ALT != 0,
        mods_bits & MOD_SHIFT != 0, mods_bits & MOD_WIN != 0);
    // Bare Esc cancels and closes the dialog immediately.
    if vk == VK_ESCAPE && !ctrl && !alt && !shift && !win {
        finish_capture(hwnd, CaptureOutcome::Cancelled);
        return;
    }
    let zh = lang::code() == "zh";
    if is_modifier_vk(vk) && (ctrl || alt || shift || win) {
        let mods = format_modifiers(ctrl, alt, shift, win);
        let hint = if matches!(vk, VK_RCONTROL | VK_RMENU) {
            if zh {
                "松开可录单键，连按 2~3 次录双击/三击，或按住加其他主键".into()
            } else {
                "Release to record solo, tap 2–3x for multi-tap, or hold + press a key".into()
            }
        } else if is_physical_modifier_vk(vk) {
            let name = format_vk_name(vk).unwrap_or(mods.clone());
            if zh {
                format!("按住 {mods} 加主键，或快速连按 {name} 2~3 次录为双击/三击")
            } else {
                format!("Hold {mods} + key, or tap {name} 2–3x quickly for multi-tap")
            }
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

    // Solo left/shift/win modifiers cannot be bound on 1 tap, so guide the user to tap a second time for 2x.
    if taps == 1 && mods_bits == 0 && is_physical_modifier_vk(vk) && !matches!(vk, VK_RCONTROL | VK_RMENU) {
        let key_name = format_vk_name(vk).unwrap_or_else(|| "key".into());
        let hint = if zh {
            format!("再快速按一次 {key_name} 即可录为双击（2x {key_name}）")
        } else {
            format!("Tap {key_name} once more quickly to record 2x {key_name}")
        };
        CAPTURE.with(|c| {
            if let Some(st) = c.borrow_mut().as_mut() {
                if st.tone == CaptureTone::Error {
                    st.tone = if st.picked.is_some() { CaptureTone::Ready } else { CaptureTone::Prompt };
                }
            }
        });
        set_ctrl_text(hwnd, CAPTURE_STATUS, &hint);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        return;
    }

    match HotkeySpec::from_key_event_taps(vk, ctrl, alt, shift, win, taps) {
        Ok(spec) => {
            let formatted = spec.format();
            CAPTURE.with(|c| {
                if let Some(st) = c.borrow_mut().as_mut() {
                    st.picked = Some(spec);
                    st.tone = CaptureTone::Ready;
                }
            });
            set_ctrl_text(hwnd, CAPTURE_BOX, &crate::island::ascii::hotkey_badge(&formatted));
            let status = if taps < MAX_HOTKEY_TAPS {
                if zh {
                    format!("已录制：{formatted} — 短按连敲可升至 {}x，或点击保存", taps + 1)
                } else {
                    format!("Recorded: {formatted} — tap again for {}x, or click Save", taps + 1)
                }
            } else if zh {
                format!("已录制：{formatted} — 点击保存生效")
            } else {
                format!("Recorded: {formatted} — click Save to apply")
            };
            set_ctrl_text(hwnd, CAPTURE_STATUS, &status);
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
            handle_captured_key(hwnd, HotkeySpec {
                vk: w.0 as u32 & 0xff,
                mods: l.0 as u32,
                taps: ((w.0 >> 8) & 3) as u8 + 1,
            });
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            match id {
                IDOK_ => {
                    let chosen = CAPTURE.with(|c| {
                        c.borrow()
                            .as_ref()
                            .and_then(|st| st.picked.or(st.current))
                    });
                    if let Some(spec) = chosen {
                        finish_capture(hwnd, CaptureOutcome::Picked(spec));
                    } else {
                        finish_capture(hwnd, CaptureOutcome::Cancelled);
                    }
                }
                IDRESET_ => {
                    let allow_clear = CAPTURE.with(|c| c.borrow().as_ref().is_some_and(|st| st.allow_clear));
                    finish_capture(hwnd, if allow_clear { CaptureOutcome::Clear } else { CaptureOutcome::Reset });
                }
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
                    let (bg_color, core, soft, hi, seed) = match st.tone {
                        CaptureTone::Prompt => (
                            COLOR_BG_PROMPT,
                            ACCENT_NEBULA,
                            ACCENT_NEBULA_SOFT,
                            TEXT_PRIMARY,
                            901,
                        ),
                        CaptureTone::Ready => (
                            COLOR_BG_READY,
                            ACCENT_LISTEN,
                            ACCENT_NEBULA_SOFT,
                            TEXT_PRIMARY,
                            902,
                        ),
                        CaptureTone::Error => (
                            COLOR_BG_ERROR,
                            ACCENT_EMBER,
                            ACCENT_EMBER_GLOW,
                            ACCENT_DANGER,
                            903,
                        ),
                    };
                    unsafe {
                        SetDCBrushColor(hdc, SURFACE);
                        let _ = FillRect(hdc, &st.box_rect, HBRUSH(GetStockObject(DC_BRUSH).0));
                        fill_round_rect(hdc, st.box_rect, 12.0, bg_color);
                        draw_particle_border(
                            hdc,
                            st.box_rect,
                            12.0,
                            BG_OBSIDIAN,
                            core,
                            soft,
                            hi,
                            seed,
                        );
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
pub fn capture_hotkey_slot(
    heading: &str,
    note: &str,
    current: Option<&HotkeySpec>,
    default: Option<&HotkeySpec>,
) -> CaptureOutcome {
    let k = |v: f64| (v * scale()).round() as i32;
    let pad = k(18.0);
    let client_w = k(500.0);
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
            lpszClassName: w!("SkyVoxCaptureHotkey"),
            hIcon: super::ui::app_icon_big().unwrap_or_default(),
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
                current: current.copied(),
                allow_clear: default.is_none(),
                picked: None,
                tone: CaptureTone::Prompt,
                box_rect,
                brush_prompt,
                brush_ready,
                brush_error,
                outcome: None,
            });
        });

        let Ok(hwnd) = CreateWindowExW(
            ex,
            w!("SkyVoxCaptureHotkey"),
            &HSTRING::from("SkyVox"),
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
        let f_body = font(k(14.0));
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

        child(w!("STATIC"), &format!("// {heading}"), WINDOW_STYLE(SS_NOPREFIX),
            (pad, pad, inner, heading_h), 0, f_heading);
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
        let zh = lang::code() == "zh";
        let current_label = match current {
            Some(spec) => crate::island::ascii::hotkey_badge(&spec.format()),
            None => if zh { "[ 未设置 — 请按键录制 ]".into() } else { "[ Unset — press a key ]".into() },
        };
        child(
            w!("STATIC"),
            &current_label,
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

        let initial_status = match default {
            Some(def) => lang::tr(
                "Press any shortcut now (Esc to cancel). Default: {keys}",
                &[("keys", &def.format())],
            ),
            None => if zh {
                "直接按下快捷键（短时间内连按 2~3 次可录双击/三击，Esc 取消）".into()
            } else {
                "Press any shortcut (tap 2–3x quickly for multi-tap; Esc to cancel)".into()
            },
        };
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
        let reset_label = if default.is_some() {
            lang::tr("Default", &[])
        } else if zh {
            "清除副键".into()
        } else {
            "Clear".into()
        };
        child(
            w!("BUTTON"),
            &reset_label,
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
        let mut fallback = crate::hotkey::KeyEdges::new();
        while CAPTURE.with(|c| c.borrow().as_ref().is_some_and(|st| st.outcome.is_none())) {
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                if msg.message == WM_QUIT { PostQuitMessage(msg.wParam.0 as i32); }
                finish_capture(hwnd, CaptureOutcome::Cancelled);
                break;
            }
            let belongs = msg.hwnd == hwnd || IsChild(hwnd, msg.hwnd).as_bool();
            if belongs {
                match msg.message {
                    WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                        // The low-level hook owns both edges when installed. Only use
                        // window messages as a fallback, never count both sources.
                        let down = matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN);
                        if super::ui::hook_active() || GetMessageExtraInfo().0 as usize == super::input::MARK
                            || (down && msg.lParam.0 & (1 << 30) != 0) {
                            continue;
                        }
                        let vk = physical_key(msg.wParam.0 as u32, (msg.lParam.0 >> 16) as u32,
                            msg.lParam.0 & (1 << 24) != 0);
                        if let crate::hotkey::Route::Record(spec) = fallback.route_at(
                            vk, down, msg.time, true, crate::hotkey::Bindings::default(),
                        ) {
                            handle_captured_key(hwnd, spec);
                        }
                        continue;
                    }
                    WM_SYSCHAR | WM_CHAR => continue,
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
