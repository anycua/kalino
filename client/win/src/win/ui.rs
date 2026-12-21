//! What the user sees and does on the agent's own thread, the one with the message loop: the overlay (a status
//! line at the top, a ring where the agent is about to act, a subtitle at the bottom with the words heard), the
//! tray icon and its menu, and the low-level hooks on the user's hand (their mouse moves and clicks; with --keys
//! their keys too, the key they tap to be heard and Esc). Without the keyboard hook a click on the tray icon starts
//! and stops the listening. The overlay lets every click through and is left out of the agent's own picture.

use super::input::{Input, MARK};
use super::screen::{pixels, scale, Dib};
use crate::agent::Agent;
use crate::hand::{CoreState, MenuState, Outcome, TriggerKey, RIGHT_CTRL};
use crate::keys;
use crate::lang;
use crate::wire::{monotonic, Json};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH: u32 = WM_APP + 2;
const WM_TOGGLE: u32 = WM_APP + 3;
const WM_ESCAPE: u32 = WM_APP + 4;
const WM_CAPTURED: u32 = WM_APP + 5;
const WM_SHOWN: u32 = WM_APP + 6;

const LINE_STAYS: f64 = 3.0;        // seconds a status line stays, but for acting and choosing
const RING_STAYS: f64 = 1.5;
const CAPTION_STAYS: f64 = 4.0;     // seconds the subtitle stays after the last words came
const MOVED: f64 = 3.0;             // logical units the pointer may be from where the last action left it
const EVERY: f64 = 0.03;            // a moving pointer counts at most this often

#[derive(Default)]
struct Shown {
    line: String,
    line_until: Option<f64>,        // None: stays
    ring: Option<(f64, f64)>,
    ring_until: f64,
    caption: String,
    caption_until: f64,
}

struct Settings {
    trigger: Vec<u16>,
    always: bool,
}

pub struct Ui {
    input: Arc<Input>,
    agent: OnceLock<Arc<Agent>>,
    shown: Mutex<Shown>,
    trigger: Mutex<TriggerKey>,
    settings: Mutex<Settings>,
    last_move: Mutex<f64>,
    keys_watched: AtomicBool,
    tray: AtomicIsize,
    overlay: AtomicIsize,
}

static UI: OnceLock<Ui> = OnceLock::new();

fn settings_file() -> std::path::PathBuf {
    crate::home().join("settings.json")
}

fn load() -> Settings {
    let v: Value = std::fs::read(settings_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let trigger: Vec<u16> = v["trigger"].as_array().map_or(vec![], |a| a.iter().filter_map(|k| k.as_u64()).map(|k| k as u16).collect());
    Settings { trigger: if trigger.is_empty() { vec![RIGHT_CTRL] } else { trigger }, always: v["always"].as_bool().unwrap_or(false) }
}

fn save(s: &Settings) {
    let _ = std::fs::create_dir_all(crate::home());
    let _ = std::fs::write(settings_file(), serde_json::to_vec_pretty(&json!({"trigger": s.trigger, "always": s.always})).unwrap_or_default());
}

pub fn init(input: Arc<Input>) {
    let s = load();
    let _ = UI.set(Ui { input, agent: OnceLock::new(), shown: Mutex::new(Shown::default()),
                        trigger: Mutex::new(TriggerKey::new(&s.trigger)), settings: Mutex::new(s),
                        last_move: Mutex::new(0.0), keys_watched: AtomicBool::new(false), tray: AtomicIsize::new(0),
                        overlay: AtomicIsize::new(0) });
}

fn ui() -> &'static Ui {
    UI.get().expect("ui::init first")
}

pub fn keys_watched() -> bool {
    UI.get().map_or(false, |u| u.keys_watched.load(Ordering::Relaxed))
}

fn post(to: &AtomicIsize, msg: u32, w: usize) {
    let h = to.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(w), LPARAM(0));
        }
    }
}

/// The overlay: {"status", "label", "ring": [x, y], "box": [x, y, w, h]} in logical units from the top left; {}
/// clears; {"caption"} alone sets the subtitle and leaves the rest as it is. From any thread.
pub fn show(what: &Json) {
    let Some(u) = UI.get() else { return };
    if what.contains_key("chat") {
        return;                                     // the conversation panel is the Mac's for now
    }
    let now = monotonic();
    {
        let mut s = u.shown.lock().unwrap();
        if let Some(text) = what.get("caption").and_then(Value::as_str) {
            s.caption = text.to_string();
            s.caption_until = now + CAPTION_STAYS;
            if what.len() == 1 {
                drop(s);
                post(&u.overlay, WM_SHOWN, 0);
                return;
            }
        } else if what.is_empty() {
            s.caption.clear();
        }
        let status = what.get("status").and_then(Value::as_str).unwrap_or("");
        let label = what.get("label").and_then(Value::as_str).unwrap_or("");
        let state = what.get("state").and_then(Value::as_str).unwrap_or("");
        s.line = if CoreState::idle(state) && label.is_empty() { String::new() } else {
            [status, label].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(&lang::tr(": ", &[]))
        };
        let acting = CoreState::acts(state);
        s.line_until = if !s.line.is_empty() && !acting { Some(now + LINE_STAYS) } else { None };
        let num = |k: &str| what.get(k).and_then(Value::as_array).map_or(vec![], |a| a.iter().filter_map(Value::as_f64).collect::<Vec<f64>>());
        let (ring, boxed) = (num("ring"), num("box"));
        s.ring = if ring.len() == 2 { Some((ring[0], ring[1])) } else if boxed.len() == 4 {
            Some((boxed[0] + boxed[2] / 2.0, boxed[1] + boxed[3] / 2.0))
        } else { None };
        s.ring_until = now + RING_STAYS;
    }
    post(&u.overlay, WM_SHOWN, 0);
}

fn caption(text: &str) {
    let mut m = Json::new();
    m.insert("caption".into(), json!(text));
    show(&m);
}

// ------------------------------------------------------------------ drawing

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

fn font(px: i32) -> HFONT {
    unsafe {
        CreateFontW(-px, 0, 0, 0, 500, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY, 0, w!("Microsoft YaHei UI"))
    }
}

/// Text as white on black, its coverage, in a bitmap of its own, `pad` pixels round it.
fn lettered(text: &str, px: i32, pad: (i32, i32)) -> Option<Dib> {
    unsafe {
        let f = font(px);
        let probe = Dib::new(1, 1).ok()?;
        let old = SelectObject(probe.dc, f.into());
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(probe.dc, &units, &mut size);
        SelectObject(probe.dc, old);
        let d = Dib::new(size.cx + pad.0 * 2, size.cy + pad.1 * 2).ok()?;
        let old = SelectObject(d.dc, f.into());
        SetBkMode(d.dc, TRANSPARENT);
        SetTextColor(d.dc, rgb(255, 255, 255));
        let _ = ExtTextOutW(d.dc, pad.0, pad.1, ETO_OPTIONS(0), None, PCWSTR(units.as_ptr()), units.len() as u32, None);
        let _ = GdiFlush();
        SelectObject(d.dc, old);
        let _ = DeleteObject(f.into());
        Some(d)
    }
}

fn text_width(text: &str, px: i32) -> i32 {
    lettered(text, px, (0, 0)).map_or(0, |d| d.w)
}

/// Lettering on a dark rounded box, laid onto the overlay's premultiplied pixels with its top left at (x, y).
fn lay(canvas: &mut [u8], cw: i32, ch: i32, l: &Dib, x: i32, y: i32, radius: i32) {
    let src = l.pixels();
    let r = radius as f64;
    for j in 0..l.h {
        let py = y + j;
        if py < 0 || py >= ch {
            continue;
        }
        for i in 0..l.w {
            let px = x + i;
            if px < 0 || px >= cw {
                continue;
            }
            // outside the rounded corners: nothing
            let (dx, dy) = ((r - i as f64 - 0.5).max(i as f64 + 0.5 - (l.w as f64 - r)).max(0.0),
                            (r - j as f64 - 0.5).max(j as f64 + 0.5 - (l.h as f64 - r)).max(0.0));
            let edge = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            if edge <= 0.0 {
                continue;
            }
            let c = src[((j * l.w + i) * 4 + 2) as usize] as f64 / 255.0;
            let back = 0.72 * edge;
            let a = c * edge + back * (1.0 - c);
            let v = (255.0 * c * edge).round() as u8;
            let o = ((py * cw + px) * 4) as usize;
            canvas[o..o + 4].copy_from_slice(&[v, v, v, (a * 255.0).round() as u8]);
        }
    }
}

/// A ring of `radius` and `width` pixels round (cx, cy), in system blue.
fn ring(canvas: &mut [u8], cw: i32, ch: i32, cx: f64, cy: f64, radius: f64, width: f64) {
    let reach = (radius + width) as i32 + 2;
    for y in (cy as i32 - reach).max(0)..(cy as i32 + reach).min(ch) {
        for x in (cx as i32 - reach).max(0)..(cx as i32 + reach).min(cw) {
            let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
            let a = (width / 2.0 + 0.5 - (d - radius).abs()).clamp(0.0, 1.0);
            if a > 0.0 {
                let o = ((y * cw + x) * 4) as usize;
                canvas[o..o + 4].copy_from_slice(&[(255.0 * a) as u8, (122.0 * a) as u8, 0, (255.0 * a) as u8]);
            }
        }
    }
}

thread_local! {
    static CANVAS: std::cell::RefCell<Option<Dib>> = const { std::cell::RefCell::new(None) };
}

/// The overlay drawn anew as things stand; on the agent's thread.
fn render(hwnd: HWND) {
    let u = ui();
    let now = monotonic();
    let (w, h) = pixels();
    let s = scale();
    let (line, ring_at, cap) = {
        let mut sh = u.shown.lock().unwrap();
        if sh.line_until.map_or(false, |t| now >= t) {
            sh.line.clear();
            sh.line_until = None;
        }
        if now >= sh.ring_until {
            sh.ring = None;
        }
        if now >= sh.caption_until {
            sh.caption.clear();
        }
        (sh.line.clone(), sh.ring, sh.caption.clone())
    };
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
            let size = k(15.0);
            let mut text = line.clone();
            while text_width(&text, size) > w * 4 / 5 && text.chars().count() > 2 {
                text = text.chars().take(text.chars().count() - 2).collect::<String>() + "…";
                text = text.replacen("……", "…", 1);
            }
            if let Some(l) = lettered(&text, size, (k(12.0), k(6.0))) {
                lay(px, w, h, &l, (w - l.w) / 2, k(36.0), k(8.0));
            }
        }
        if !cap.is_empty() {
            let size = k(22.0);
            let mut text = cap.clone();
            let mut cut = false;
            while text_width(&text, size) > w * 3 / 4 && text.chars().count() > 1 {
                text = text.chars().skip(2).collect();     // a long sentence shows its latest words
                cut = true;
            }
            if cut {
                text = format!("…{text}");
            }
            if let Some(l) = lettered(&text, size, (k(16.0), k(8.0))) {
                lay(px, w, h, &l, (w - l.w) / 2, h - k(90.0) - l.h, k(10.0));
            }
        }
        if let Some((x, y)) = ring_at {
            ring(px, w, h, x * s, y * s, 18.0 * s, 3.0 * s);
        }
        unsafe {
            let screen = GetDC(None);
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255,
                                        AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(hwnd, Some(screen), Some(&POINT { x: 0, y: 0 }), Some(&SIZE { cx: w, cy: h }),
                                        Some(d.dc), Some(&POINT { x: 0, y: 0 }), COLORREF(0), Some(&blend), ULW_ALPHA);
            ReleaseDC(None, screen);
        }
    });
}

// ------------------------------------------------------------------ the tray icon

/// A round icon in the state's colour: red while the user is heard, blue while acting, amber when paused or stuck,
/// grey with no core connected, a white dot in the middle while heard.
fn icon(state: &MenuState) -> HICON {
    let n = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, (scale() * 96.0) as u32) }.max(16);
    let (r, g, b) = if state.hears() { (229, 57, 53) } else if state.acting() { (0, 122, 255) }
        else if state.paused() || state.stuck() { (255, 160, 0) } else if !state.connected { (140, 140, 140) }
        else { (60, 60, 67) };
    let mut px = vec![0u8; (n * n * 4) as usize];
    let c = n as f64 / 2.0;
    let (outer, dot) = (n as f64 * 0.44, n as f64 * 0.17);
    for y in 0..n {
        for x in 0..n {
            let d = ((x as f64 + 0.5 - c).powi(2) + (y as f64 + 0.5 - c).powi(2)).sqrt();
            let a = (outer + 0.5 - d).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let white = if state.hears() || state.connected { (dot + 0.5 - d).clamp(0.0, 1.0) } else { 0.0 };
            let mix = |v: u8| (v as f64 * (1.0 - white) + 255.0 * white).round() as u8;
            let o = ((y * n + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&[mix(b), mix(g), mix(r), (a * 255.0) as u8]);
        }
    }
    unsafe {
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: n,
            biHeight: -n, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else { return HICON::default() };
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

thread_local! {
    static ICON: std::cell::Cell<HICON> = const { std::cell::Cell::new(HICON(std::ptr::null_mut())) };
}

/// The tray icon added, or drawn anew.
fn tray(hwnd: HWND, add: bool) {
    let Some(agent) = ui().agent.get() else { return };
    let s = agent.menu_state();
    let h = icon(&s);
    let data = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE, uCallbackMessage: WM_TRAY, hIcon: h,
        szTip: wide(&lang::tr("Kalino: {line}", &[("line", &s.line())])), ..Default::default() };
    unsafe {
        let _ = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &data);
    }
    let old = ICON.with(|c| c.replace(h));
    if !old.is_invalid() {
        unsafe {
            let _ = DestroyIcon(old);
        }
    }
}

fn key_names() -> String {
    let codes = ui().settings.lock().unwrap().trigger.clone();
    codes.iter().map(|&c| keys::display_name(c)).collect::<Vec<_>>().join(&lang::tr(" or ", &[]))
}

fn hint() -> String {
    if keys_watched() {
        lang::tr("Tap {keys} or the tray dot to start speaking and again to stop; Esc stops what is under way",
                 &[("keys", &key_names())])
    } else {
        lang::tr("Click the tray dot to start speaking and again to stop; right-click it for the menu", &[])
    }
}

fn listen(on: bool) {
    let Some(agent) = ui().agent.get() else { return };
    agent.ear.set_listening(on);
    let s = agent.menu_state();
    let stop = if keys_watched() { lang::tr("tap {keys} again to stop", &[("keys", &key_names())]) } else {
        lang::tr("click the tray dot again to stop", &[])
    };
    caption(&if !on { String::new() } else if s.connected { lang::tr("Listening… ({stop})", &[("stop", &stop)]) } else {
        lang::tr("Core not connected; nothing said is heard", &[])
    });
}

fn set_keys(codes: Vec<u16>) {
    let u = ui();
    u.trigger.lock().unwrap().codes = codes.iter().copied().collect();
    {
        let mut s = u.settings.lock().unwrap();
        s.trigger = codes;
        save(&s);
    }
    caption(&lang::tr("Shortcut: {keys}", &[("keys", &key_names())]));
}

fn menu(hwnd: HWND) {
    let Some(agent) = ui().agent.get() else { return };
    let s = agent.menu_state();
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let add = |flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let _ = AppendMenuW(m, flags, id, &HSTRING::from(text));
        };
        add(MF_STRING | MF_GRAYED, 0, &hint());
        add(MF_STRING | MF_GRAYED, 0, &s.line());
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING, 1, &s.listen_title());
        add(MF_STRING | if s.always { MF_CHECKED } else { MF_UNCHECKED }, 2, &lang::tr("Always listen (no key)", &[]));
        add(MF_STRING, 3, &lang::tr("Stop what is under way", &[]));
        add(MF_SEPARATOR, 0, "");
        if keys_watched() {
            add(MF_STRING, 4, &lang::tr("Change the shortcut…", &[]));
            add(MF_STRING, 5, &lang::tr("Reset the shortcut to Right Ctrl", &[]));
            add(MF_SEPARATOR, 0, "");
        }
        add(MF_STRING, 6, &lang::tr("Quit Kalino", &[]));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        match id {
            1 => listen(!agent.ear.listening()),
            2 => {
                let always = !agent.ear.always();
                agent.ear.set_always(always);
                let mut st = ui().settings.lock().unwrap();
                st.always = always;
                save(&st);
            }
            3 => {
                listen(false);
                agent.hand.escaped(monotonic());              // as Esc: the core stops what is under way
            }
            4 => {
                caption(&lang::tr("Press the key you want to start speaking with (Esc gives up)", &[]));
                ui().trigger.lock().unwrap().capturing = true;
            }
            5 => set_keys(vec![RIGHT_CTRL]),
            6 => {
                let data = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1,
                                             ..Default::default() };
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                crate::log("quit from the tray menu");
                std::process::exit(0);
            }
            _ => {}
        }
    }
}

static TASKBAR_CREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let event = (l.0 & 0xFFFF) as u32;
            if event == WM_RBUTTONUP {
                menu(hwnd);
            } else if event == WM_LBUTTONUP {
                if let Some(a) = ui().agent.get() {
                    listen(!a.ear.listening());
                }
            }
        }
        WM_REFRESH => tray(hwnd, false),
        WM_TOGGLE => {
            if let Some(a) = ui().agent.get() {
                listen(!a.ear.listening());
            }
        }
        WM_ESCAPE => {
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

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if k.dwExtraInfo != MARK {
            seen_key(k.vkCode as u16, matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN));
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn seen_key(vk: u16, down: bool) {
    let u = ui();
    let Some(agent) = u.agent.get() else { return };
    let now = monotonic();
    let (outcome, repeat) = {
        let mut t = u.trigger.lock().unwrap();
        let repeat = down && t.repeating(vk);
        (if down { t.key_down(vk, now) } else { t.key_up(vk, now) }, repeat)
    };
    match outcome {
        Outcome::Fired => post(&u.tray, WM_TOGGLE, 0),
        Outcome::Captured(vk) => post(&u.tray, WM_CAPTURED, vk as usize),
        Outcome::Mine => {}
        Outcome::None => {
            if !down || repeat || keys::is_modifier_vk(vk) {
                return;                                 // a modifier alone changes nothing on the screen
            }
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
    match event {
        WM_MOUSEMOVE => {
            let now = monotonic();
            {
                let mut last = u.last_move.lock().unwrap();
                if now - *last < EVERY {
                    return;
                }
                let s = scale();
                let (x, y) = (pt.x as f64 / s, pt.y as f64 / s);
                let left = u.input.placed();
                if (x - left.0).abs() <= MOVED && (y - left.1).abs() <= MOVED {
                    return;
                }
                *last = now;
            }
            agent.hand.moved(false);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            agent.hand.moved(true);
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ the loop

fn window(class: PCWSTR, proc_: WNDPROC, ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, size: (i32, i32)) -> HWND {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW { lpfnWndProc: proc_, hInstance: instance, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(ex, class, w!("Kalino"), style, 0, 0, size.0, size.1, None, None, Some(instance), None)
            .unwrap_or_default()
    }
}

/// The agent's thread: the overlay, the tray icon and the hooks (the keyboard's only with `keys`: enterprise
/// antivirus takes a program that watches every key for a key logger), then the message loop. Never returns.
pub fn run(agent: Arc<Agent>, keys: bool) -> ! {
    let u = ui();
    let _ = u.agent.set(agent.clone());
    agent.ear.set_always(u.settings.lock().unwrap().always);
    let (w, h) = pixels();
    let overlay = window(w!("KalinoOverlay"), Some(overlay_proc),
                         WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                         WS_POPUP, (w, h));
    let tray_window = window(w!("KalinoTray"), Some(tray_proc), WINDOW_EX_STYLE(0), WS_OVERLAPPED, (0, 0));
    u.overlay.store(overlay.0 as isize, Ordering::Relaxed);
    u.tray.store(tray_window.0 as isize, Ordering::Relaxed);
    unsafe {
        if let Err(e) = SetWindowDisplayAffinity(overlay, WDA_EXCLUDEFROMCAPTURE) {
            crate::log(&format!("the overlay may show in the pictures: {e}"));
        }
        let _ = ShowWindow(overlay, SW_SHOWNOACTIVATE);
        SetTimer(Some(overlay), 1, 250, None);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        if keys {
            if SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), Some(instance), 0).is_ok() {
                u.keys_watched.store(true, Ordering::Relaxed);
                agent.hand.hearing();
            } else {
                crate::log("the keyboard hook could not be set: no trigger key, no Esc");
            }
        }
        let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), Some(instance), 0);
        if m.is_err() {
            crate::log("the mouse hook could not be set: the user's hand is not watched");
        }
    }
    let tw = tray_window.0 as isize;
    *agent.on_change.lock().unwrap() = Some(Arc::new(move || unsafe {
        let _ = PostMessageW(Some(HWND(tw as *mut _)), WM_REFRESH, WPARAM(0), LPARAM(0));
    }));
    tray(tray_window, true);
    caption(&lang::tr("Kalino is running: {hint}", &[("hint", &hint())]));
    crate::log(&format!("the screen is {w} by {h} pixels at {:.2} pixels a unit", scale()));
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    crate::log("the message loop ended");
    std::process::exit(0);
}
