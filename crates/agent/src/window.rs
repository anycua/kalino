//! The agent's window: the page (client/ui) in a web view, and the tray icon with its menu, held by a library of their
//! own (client/tauri, the shell, built on the system's web view: WebKitGTK on Linux) that the agent loads as it
//! starts, where the system has what that needs. Without it the agent works as before. What passes between the two is
//! defined here once: two calls into the library (RUN, DO) and one back (Told), each with JSON text. The page itself
//! talks as protocol/ says (crate::bridge).

use crate::hand::MenuState;
use crate::lang;
use crate::wire::Json;
use serde_json::{json, Value};

/// The library's file, beside the agent's program.
pub const LIBRARY: &str = if cfg!(windows) { "kalino_window.dll" } else { "libkalino_window.so" };
/// The library's two calls, by name.
pub const RUN: &str = "kalino_window_run";
pub const DO: &str = "kalino_window_do";

/// RUN: the window made from its setup (`setup`), with the agent's function for what happens there (Told); runs it on
/// the calling thread until the agent quits it: 0, or 1 where it could not be made.
pub type Run = unsafe extern "C" fn(setup: *const u8, len: usize, told: Told) -> i32;
/// DO: what the agent asks of the window (`command`), from any thread, once RUN has begun.
pub type Do = unsafe extern "C" fn(command: *const u8, len: usize);
/// What happens in the window (`happened`), on the window's thread.
pub type Told = extern "C" fn(happened: *const u8, len: usize);

/// The two ways the window shows, by the names the page asks for them with (protocol/schema.json, layout): the panel,
/// docked at the right of the screen, and a large window to move and resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Panel,
    Window,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Panel => "panel",
            Layout::Window => "window",
        }
    }

    pub fn named(name: &str) -> Option<Layout> {
        [Layout::Panel, Layout::Window].into_iter().find(|l| l.name() == name)
    }
}

/// The panel's width, as the Mac's (WebPanel.width): the page fills what it is given.
pub const PANEL_WIDTH: f64 = 360.0;

/// Where the window of a layout first opens on a screen's free area (x, y, w, h, from its top left): the panel at its
/// right, seven tenths of it high, a tenth down; the large window in its middle, 820 by 720 at most. As the Mac's.
pub fn placed(layout: Layout, (x, y, w, h): (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    match layout {
        Layout::Panel => (x + w - PANEL_WIDTH - 16.0, y + h * 0.1, PANEL_WIDTH, h * 0.7),
        Layout::Window => {
            let (ww, wh) = (820f64.min(w - 80.0), 720f64.min(h - 80.0));
            (x + (w - ww) / 2.0, y + (h - wh) / 2.0, ww, wh)
        }
    }
}

/// The window's setup, for RUN: the page's folder and the script that makes window.kalino in it (bridge::host), the
/// title, the layout it shows in first and whether it shows at once, the tray's menu (menu) and its icon (RGBA pixels,
/// `size` by `size`). The page is served as bridge says (SCHEME, PAGE, PAGE_POLICY).
pub fn setup(folder: &str, script: &str, layout: Layout, shown: bool, menu: Vec<Value>, icon: &[u8], size: u32)
    -> Json {
    obj(json!({"folder": folder, "script": script, "title": "Kalino", "layout": layout.name(), "shown": shown,
               "menu": menu, "icon": {"size": size, "rgba": hex(icon)}}))
}

/// What the agent asks of the window (DO): a script run in the page; show it in a layout; hide it; minimize it; move it
/// with the pointer (drag); the system's folder chooser for a setting; the tray's menu as it is now; quit.
pub fn eval(script: &str) -> Json {
    obj(json!({"eval": script}))
}

pub fn show(layout: Layout) -> Json {
    obj(json!({"show": layout.name()}))
}

pub fn hide() -> Json {
    obj(json!({"hide": true}))
}

/// The window minimized to the taskbar: shown again (show) from the tray, or from the taskbar.
pub fn minimize() -> Json {
    obj(json!({"minimize": true}))
}

/// The window moved with the pointer while its button is down, as a title bar moves one.
pub fn drag() -> Json {
    obj(json!({"drag": true}))
}

/// The system's folder chooser over the window, for the folder setting `name`, opened at `at` ("" for where the
/// chooser likes): the folder chosen comes back as Happened::Chosen.
pub fn choose_folder(name: &str, at: &str) -> Json {
    obj(json!({"folder": {"name": name, "at": at}}))
}

pub fn menu_now(menu: Vec<Value>) -> Json {
    obj(json!({"menu": menu}))
}

pub fn quit() -> Json {
    obj(json!({"quit": true}))
}

/// What happens in the window (Told), as the agent reads it.
#[derive(Debug, PartialEq)]
pub enum Happened {
    Page(String),                               // what the page sent (bridge::route reads it)
    Loaded,                                     // the page has loaded (again)
    Unloading,                                  // the page is going: it loads again
    Menu(String),                               // a tray menu item picked, by its id
    Focused(bool),                              // the native window gained or lost keyboard focus
    Hidden,                                     // the user closed the window: it is hidden
    Chosen(String, String),                     // a folder chosen for a setting (choose_folder): its name, the folder
    Nothing,
}

impl Happened {
    /// The JSON text the library tells it with.
    pub fn text(&self) -> String {
        match self {
            Happened::Page(t) => json!({"page": t}),
            Happened::Loaded => json!({"loaded": true}),
            Happened::Unloading => json!({"unloading": true}),
            Happened::Menu(id) => json!({"menu": id}),
            Happened::Focused(yes) => json!({"focused": yes}),
            Happened::Hidden => json!({"hidden": true}),
            Happened::Chosen(name, folder) => json!({"chosen": {"name": name, "folder": folder}}),
            Happened::Nothing => json!({}),
        }.to_string()
    }

    pub fn read(text: &str) -> Happened {
        let Ok(Value::Object(m)) = serde_json::from_str::<Value>(text) else { return Happened::Nothing };
        if let Some(t) = m.get("page").and_then(Value::as_str) {
            Happened::Page(t.into())
        } else if m.contains_key("loaded") {
            Happened::Loaded
        } else if m.contains_key("unloading") {
            Happened::Unloading
        } else if let Some(id) = m.get("menu").and_then(Value::as_str) {
            Happened::Menu(id.into())
        } else if let Some(yes) = m.get("focused").and_then(Value::as_bool) {
            Happened::Focused(yes)
        } else if m.contains_key("hidden") {
            Happened::Hidden
        } else if let Some(c) = m.get("chosen") {
            let field = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            Happened::Chosen(field("name"), field("folder"))
        } else {
            Happened::Nothing
        }
    }
}

/// The tray menu's items, by their ids (Happened::Menu).
pub mod item {
    pub const SETTINGS: &str = "settings";
    pub const LISTEN: &str = "listen";
    pub const ALWAYS: &str = "always";
    pub const STOP: &str = "stop";
    pub const SHOW: &str = "show";
    pub const UPDATE: &str = "update";
    pub const QUIT: &str = "quit";
}

/// The tray's menu as things stand (`s`), with the window shown or not: Settings…, how things stand (a line to read),
/// listening, all the time, stopping what is under way, the window, updating and quitting; each {"id", "label"}, with
/// "checked" for one that is on or off, no id for the line to read, and {"separator": true} between groups. The lines
/// are the Mac's menu bar's.
pub fn menu(s: &MenuState, shown: bool) -> Vec<Value> {
    let tr = |line: &str| lang::tr(line, &[]);
    let between = json!({"separator": true});
    vec![
        json!({"id": item::SETTINGS, "label": tr("Settings…")}),
        json!({"label": s.line()}),
        between.clone(),
        json!({"id": item::LISTEN, "label": s.listen_title()}),
        json!({"id": item::ALWAYS, "label": tr("Always listen"), "checked": s.always}),
        json!({"id": item::STOP, "label": tr("Stop")}),
        between.clone(),
        json!({"id": item::SHOW, "label": tr(if shown { "Hide window" } else { "Show window" })}),
        between,
        json!({"id": item::UPDATE, "label": tr("Check for updates")}),
        json!({"id": item::QUIT, "label": tr("Quit Kalino")}),
    ]
}

fn obj(v: Value) -> Json {
    match v {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Bytes as hexadecimal text, two digits each.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hexadecimal text as bytes; None for text that is not.
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
#[path = "../../../tests/rust/window.rs"]
mod tests;
