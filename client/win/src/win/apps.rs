//! The windows on the screen and the apps behind them: the list front to back, the focus, bringing an app to the
//! front (started as the Start menu does when it has no window), opening a file with an app.

use super::access;
use super::input::{send, MARK};
use super::screen::scale;
use crate::app_name::{pick, AppName};
use crate::lang;
use crate::wire::{unable, Error};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{mpsc::channel, Mutex};
use std::time::Duration;
use windows::core::{w, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY};
use windows::Win32::UI::Shell::{BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, ShellExecuteW,
    SE_ERR_ACCESSDENIED, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING};
use windows::Win32::UI::WindowsAndMessaging::*;

/// How long what is started may take before the agent goes on: the host waits a minute for an answer.
const ASKED: Duration = Duration::from_secs(20);
/// How long the window of an app just started is in front before it counts as there (stays).
const STAYS: Duration = Duration::from_millis(250);

/// A window as the host sees it.
pub struct Win {
    pub hwnd: HWND,
    pub pid: u32,
    pub exe: String,      // the program's file name without ".exe", in lower case
    pub app: String,
    pub title: String,
    pub rect: RECT,       // in pixels
}

pub fn id(h: HWND) -> String {
    format!("0x{:08x}", h.0 as usize)
}

fn text(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn class(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn process_path(pid: u32) -> String {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        if ok { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() }
    }
}

/// A program's own name for itself (its FileDescription: "Google Chrome", or Notepad's in the system's language).
fn description(path: &str) -> Option<String> {
    unsafe {
        let file = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, data.as_mut_ptr() as *mut _).ok()?;
        let mut p = std::ptr::null_mut();
        let mut n = 0u32;
        if !VerQueryValueW(data.as_ptr() as *const _, &HSTRING::from("\\VarFileInfo\\Translation"), &mut p, &mut n).as_bool()
            || n < 4 {
            return None;
        }
        let t = std::slice::from_raw_parts(p as *const u16, 2);
        let key = format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", t[0], t[1]);
        if !VerQueryValueW(data.as_ptr() as *const _, &HSTRING::from(key), &mut p, &mut n).as_bool() || n == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, n as usize));
        let s = s.trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Windows' own windows, which are no app's.
fn shell(class: &str) -> bool {
    matches!(class, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "KalinoOverlay" | "KalinoTray"
        | "Windows.UI.Core.CoreWindow" | "XamlExplorerHostIslandWindow" | "TopLevelWindowForOverflowXamlIsland")
}

pub struct Apps {
    names: Mutex<HashMap<String, String>>,     // a program's path: its name
}

/// Other names of the apps people ask for: what they are called, the programs behind their windows, and what
/// starts them. A name said in another language is first put in English (lang::english), whatever the system's
/// language.
fn known(target: &str) -> Option<(&'static [&'static str], &'static str)> {
    let said = target.trim().to_lowercase();
    let t = lang::english(&said).map_or(said, str::to_lowercase);
    Some(match t.as_str() {
        "chrome" | "google chrome" | "google" => (&["chrome"], "chrome"),
        "edge" | "microsoft edge" | "msedge" | "browser" => (&["msedge", "chrome"], "msedge"),
        "notepad" | "notes" | "textedit" => (&["notepad"], "notepad"),
        "finder" | "explorer" | "file explorer" | "files" | "this pc" => (&["explorer"], "explorer"),
        "terminal" | "windows terminal" | "command prompt" | "cmd" | "powershell" =>
            (&["windowsterminal", "powershell", "cmd", "openconsole"], "wt"),
        "calculator" | "calc" => (&["calculatorapp", "calc"], "calc"),
        "settings" | "system settings" | "system preferences" => (&["systemsettings"], "ms-settings:"),
        "paint" | "mspaint" => (&["mspaint"], "mspaint"),
        "word" | "microsoft word" => (&["winword"], "winword"),
        "excel" | "microsoft excel" => (&["excel"], "excel"),
        "powerpoint" | "microsoft powerpoint" => (&["powerpnt"], "powerpnt"),
        "wechat" | "weixin" => (&["weixin", "wechat"], "weixin"),
        "vscode" | "vs code" | "visual studio code" | "code" => (&["code"], "code"),
        "task manager" => (&["taskmgr"], "taskmgr"),
        _ => return None,
    })
}

impl Apps {
    pub fn new() -> Apps {
        Apps { names: Mutex::new(HashMap::new()) }
    }

    fn app_name(&self, path: &str, title: &str) -> String {
        let stem = Path::new(path).file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned());
        if stem.eq_ignore_ascii_case("ApplicationFrameHost") && !title.is_empty() {
            return title.to_string();                  // a Store app's frame: the app is in its title
        }
        if let Some(n) = self.names.lock().unwrap().get(path) {
            return n.clone();
        }
        let name = description(path).unwrap_or_else(|| stem.clone());
        self.names.lock().unwrap().insert(path.to_string(), name.clone());
        name
    }

    fn describe(&self, h: HWND) -> Win {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let path = process_path(pid);
        let title = text(h);
        let exe = Path::new(&path).file_stem().map_or(String::new(), |s| s.to_string_lossy().to_lowercase());
        let mut rect = RECT::default();
        unsafe {
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut rect as *mut _ as *mut _,
                                     std::mem::size_of::<RECT>() as u32).is_err() {
                let _ = GetWindowRect(h, &mut rect);
            }
        }
        Win { hwnd: h, pid, exe, app: self.app_name(&path, &title), title, rect }
    }

    /// The app windows on the screen, front to back.
    pub fn windows(&self) -> Vec<Win> {
        unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
            unsafe { (*(l.0 as *mut Vec<HWND>)).push(h) };
            BOOL(1)
        }
        let mut all: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize));
        }
        let mut out = Vec::new();
        for h in all {
            unsafe {
                if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                    continue;
                }
                let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
                if ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0 {
                    continue;
                }
                let mut cloaked = 0u32;
                if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
                    continue;
                }
            }
            if shell(&class(h)) {
                continue;
            }
            let w = self.describe(h);
            if w.rect.right - w.rect.left < 8 || w.rect.bottom - w.rect.top < 8 || (w.title.is_empty() && w.app.is_empty()) {
                continue;
            }
            out.push(w);
            if out.len() >= 40 {
                break;
            }
        }
        out
    }

    pub fn list(&self) -> Vec<Value> {
        let s = scale();
        let l = |v: i32| (v as f64 / s).round() as i64;
        self.windows().iter().map(|w| json!({"id": id(w.hwnd), "app": w.app, "title": w.title,
            "x": l(w.rect.left), "y": l(w.rect.top), "w": l(w.rect.right - w.rect.left),
            "h": l(w.rect.bottom - w.rect.top), "pid": w.pid})).collect()
    }

    /// The focused window's id ("" when none) and its app's name.
    pub fn focus(&self) -> (String, String) {
        let h = unsafe { GetForegroundWindow() };
        if h.is_invalid() {
            return (String::new(), String::new());
        }
        let w = self.describe(h);
        (id(h), w.app)
    }

    /// The first window, front to back, of the app `target` names, by its program, then its name, either of them in
    /// another language or in English.
    fn find(&self, target: &str) -> Option<HWND> {
        let said = target.trim().to_lowercase();
        let t = said.strip_suffix(".exe").unwrap_or(&said);
        let programs = known(target).map_or(&[][..], |k| k.0);
        let english = |n: &str| lang::english(n).map_or(n.to_string(), str::to_lowercase);
        let all = self.windows();
        let by = |f: &dyn Fn(&Win) -> bool| all.iter().find(|w| f(w)).map(|w| w.hwnd);
        by(&|w| programs.contains(&w.exe.as_str()) || w.exe == t)
            .or_else(|| by(&|w| english(&w.app.to_lowercase()) == english(t)))
            .or_else(|| by(&|w| t.chars().count() >= 2 && w.app.to_lowercase().contains(t)))
    }

    /// The first window, front to back, with `words` in its title.
    fn titled(&self, words: &str) -> Option<HWND> {
        let t = words.trim().to_lowercase();
        self.windows().iter().find(|w| t.chars().count() >= 2 && w.title.to_lowercase().contains(&t)).map(|w| w.hwnd)
    }

    /// The app in front: its frontmost window raised, or the app started when it has none. An app installed by that name
    /// comes before a window that only has it in its title (a web page about the app).
    pub fn activate(&self, target: &str) -> Result<(), Error> {
        if let Some(h) = self.find(target) {
            return front(h);
        }
        let mut name = target.trim().to_string();
        if !known(target).is_some_and(|k| run(k.1, "").is_ok()) {
            if let Some(app) = listed(&name)? {
                if let Some(h) = self.find(&app.name) {
                    return front(h);
                }
                run(&app.starts, "")?;
                name = app.name;
            } else if let Some(h) = self.titled(&name) {
                return front(h);
            } else {
                run(&name, "")?;                       // a program by its file's name, a folder, a link
            }
        }
        for _ in 0..40 {                               // its window, once it has one, in front
            std::thread::sleep(Duration::from_millis(100));
            if self.find(&name).or_else(|| self.titled(&name)).is_some_and(|h| front(h).is_ok() && stays(h)) {
                break;
            }
        }
        Ok(())
    }

    /// A file opened with an app (its own default one when `app` is "").
    pub fn open(&self, file: &str, app: &str) -> Result<(), Error> {
        if app.trim().is_empty() {
            return run(file, "");
        }
        let start = known(app).map_or(app.trim().to_string(), |k| k.1.to_string());
        run(&start, &format!("\"{file}\""))
    }
}

/// An app in the Start menu: what it is called there, and what starts it.
struct Listed {
    name: String,
    starts: String,
}

/// The apps the Start menu lists, those of the Store among them, which have no program of their own to run by name.
fn start_menu() -> windows::core::Result<Vec<Listed>> {
    unsafe fn said(item: &IShellItem, how: SIGDN) -> windows::core::Result<String> {
        let p = item.GetDisplayName(how)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s)
    }
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let (mut out, mut one) = (Vec::new(), [None]);
        while items.Next(&mut one, None).is_ok() {
            let Some(item) = one[0].take() else { break };
            if let (Ok(name), Ok(id)) = (said(&item, SIGDN_NORMALDISPLAY), said(&item, SIGDN_PARENTRELATIVEPARSING)) {
                out.push(Listed { name, starts: format!("shell:AppsFolder\\{id}") });
            }
        }
        Ok(out)
    }
}

/// The app of the Start menu that `name` means (app_name.rs), said in its language or in English.
fn listed(name: &str) -> Result<Option<Listed>, Error> {
    let read = std::thread::spawn(|| unsafe {              // on a thread of its own: the shell's objects belong to one
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let apps = start_menu();
        CoUninitialize();
        apps
    });
    let mut apps = read.join().ok().and_then(|r| r.ok()).unwrap_or_default();
    let english = |n: &str| lang::english(&n.to_lowercase()).map(str::to_string);
    let names: Vec<Vec<String>> = apps.iter().map(|a| [Some(a.name.clone()), english(&a.name)].into_iter().flatten().collect())
        .collect();
    let found = match pick(name, &names) {
        AppName::None => pick(&english(name).unwrap_or_default(), &names),
        found => found,
    };
    match found {
        AppName::One(i) => Ok(Some(apps.swap_remove(i))),
        AppName::Several(fits) => {
            let which: Vec<&str> = fits.iter().map(|&i| apps[i].name.as_str()).collect();
            unable(format!("{name} may be any of these apps: {}", which.join(", ")))
        }
        AppName::None => Ok(None),
    }
}

/// ShellExecute: a program by name (the App Paths Windows keeps), a file, or a link such as ms-settings:. It comes back
/// only once the user has answered when Windows asks them first (a program to be run as administrator), and they may take
/// their time: past ASKED it is left to them, on the thread it is on.
fn run(what: &str, params: &str) -> Result<(), Error> {
    let (file, given) = (HSTRING::from(what), HSTRING::from(params));
    let (told, answer) = channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let given = if given.is_empty() { PCWSTR::null() } else { PCWSTR(given.as_ptr()) };
        let started = ShellExecuteW(None, w!("open"), &file, given, PCWSTR::null(), SW_SHOWNORMAL);
        let _ = told.send(started.0 as isize);
        CoUninitialize();
    });
    match answer.recv_timeout(ASKED) {
        Ok(n) if n == SE_ERR_ACCESSDENIED as isize => unable("it was not allowed to start: the user or Windows said no"),
        Ok(n) if n <= 32 => unable(format!("no app or file named {what}")),
        _ => Ok(()),
    }
}

fn alt(down: bool) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0x12), wScan: 0,
        dwFlags: if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP }, time: 0, dwExtraInfo: MARK } } }
}

/// Whether a window is in front, given a moment: Windows may say yes before it is.
fn came(h: HWND) -> bool {
    (0..30).any(|n| {
        std::thread::sleep(Duration::from_millis(if n > 0 { 10 } else { 0 }));
        unsafe { GetForegroundWindow() == h }
    })
}

/// Whether what was brought to the front is still there a moment later, that window or another of its program's: an app
/// just started may show a window that goes again before its own comes.
fn stays(h: HWND) -> bool {
    let program = |h: HWND| {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        pid
    };
    let started = program(h);
    std::thread::sleep(STAYS);
    started != 0 && program(unsafe { GetForegroundWindow() }) == started
}

/// A window brought to the front and given the focus. Windows lets a program do that only in some cases; when it
/// refuses, the input queues are joined for a moment, then an Alt press is sent, as other tools do.
pub fn front(h: HWND) -> Result<(), Error> {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h).as_bool() && came(h) {
            return Ok(());
        }
        let fg = GetForegroundWindow();
        let theirs = GetWindowThreadProcessId(fg, None);
        let mine = GetCurrentThreadId();
        if theirs != 0 && theirs != mine {
            let _ = AttachThreadInput(mine, theirs, true);
            let _ = BringWindowToTop(h);
            let let_in = SetForegroundWindow(h).as_bool();
            let _ = AttachThreadInput(mine, theirs, false);
            if let_in && came(h) {
                return Ok(());
            }
        }
        send(&[alt(true), alt(false), alt(true), alt(false)])?;
        let _ = SetForegroundWindow(h);
        if came(h) {
            return Ok(());
        }
    }
    access::check(None)?;                                    // why, where it is known
    unable("Windows did not let the window come to the front")
}
