//! Windows as the agent's desktop: GDI's grabs of the primary screen, SendInput's hands, the window list and the
//! apps behind it, WASAPI's microphone, and the agent's own thread with the overlay, the tray icon and the hooks on
//! the user's hand. Positions are logical units (device-independent pixels) from the primary screen's top left;
//! the picture is one pixel a logical unit, as a Mac's is one pixel a point.

mod apps;
mod input;
mod mic;
mod screen;
mod ui;

use crate::action::Action;
use crate::agent::Agent;
use crate::desktop::Desktop;
use crate::frame::Frame;
use crate::keys;
use crate::picture::{encode, Format};
use crate::rest::Redraws;
use crate::wire::{bad, unable, Error, Json};
use input::Input;
use serde_json::{json, Value};
use std::sync::Arc;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

pub struct WinDesktop {
    screen: screen::Screen,
    input: Arc<Input>,
    apps: apps::Apps,
}

/// Before anything else: positions and sizes in pixels, each screen at its own scale.
pub fn init() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Whether this is the only agent running for the user.
pub fn first_instance() -> bool {
    unsafe {
        let h = CreateMutexW(None, true, w!("Local\\KalinoAgent"));
        let first = h.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS;
        std::mem::forget(h);                     // held until the process ends
        first
    }
}

pub fn desktop() -> Arc<dyn Desktop> {
    let input = Arc::new(Input::new());
    ui::init(input.clone());
    Arc::new(WinDesktop { screen: screen::Screen::new(), input, apps: apps::Apps::new() })
}

/// The agent's own thread, watching the user's keys too with `keys`: never returns.
pub fn run(agent: Arc<Agent>, keys: bool) -> ! {
    ui::run(agent, keys)
}

impl Desktop for WinDesktop {
    fn redraws(&self) -> Option<Arc<Redraws>> {
        None
    }

    fn grab(&self) -> Result<Frame, Error> {
        self.screen.grab()
    }

    fn perform(&self, a: &Action) -> Result<(), Error> {
        let at = a.point();
        let here = || at.unwrap_or_else(Input::pointer);
        let hold = keys::combo(&a.string("hold").unwrap_or_default()).0;
        let text = |k: &str| a.string(k).unwrap_or_default();
        match a.kind.as_str() {
            "click" => self.input.click(here(), &text("button"), a.int("count").unwrap_or(1), &hold),
            "mouse_down" | "mouse_up" => self.input.press(here(), a.kind == "mouse_down"),
            "move" => self.input.move_to(here(), 0.15),
            "drag" => self.input.drag(here(), 0.5),
            "keys" => self.input.combo(&text("combo")),
            "key_down" | "key_up" => self.input.key(&text("key"), a.kind == "key_down"),
            "type" => self.input.type_text(&text("text")),
            "scroll" => self.input.scroll(at, a.int("amount").unwrap_or(0), text("axis") == "h", &hold),
            "activate_app" => self.apps.activate(&a.target),
            "open_with" => self.apps.open(&a.target, &text("app")),
            "press" | "select" | "set_value" => unable("Windows has no element refs yet: click where it is"),
            other => bad(format!("this desktop does not run {other}")),
        }
    }

    fn composed(&self, frame: &Frame, width: usize) -> Result<Frame, Error> {
        self.screen.composed(frame, width)
    }

    fn encode(&self, picture: &Frame, format: Format) -> Result<Vec<u8>, Error> {
        encode(picture, format).map_err(Error::Unable)
    }

    fn windows(&self) -> Vec<Value> {
        self.apps.list()
    }

    fn focus(&self) -> (String, String) {
        self.apps.focus()
    }

    fn elements(&self) -> Vec<Value> {
        Vec::new()
    }

    fn screen(&self) -> (f64, f64, f64) {
        let (w, h) = screen::logical();
        (w, h, screen::scale())
    }

    fn health(&self) -> Json {
        let keys = ui::keys_watched();
        match json!({"windows": true, "permissions": {"screen": true, "input": true, "microphone": true},
                     "missing": [], "keys_watched": keys, "elements": false}) {
            Value::Object(m) => m,
            _ => Json::new(),
        }
    }

    fn show(&self, what: &Json) {
        ui::show(what);
    }

    fn has_microphone(&self) -> bool {
        true
    }

    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        mic::stream(take)
    }
}
