//! The agent's side of its window (window, bridge), the same on every agent in Rust that holds one: what the core shows
//! goes to the page, kept for a page that loads later (bridge::ShowLog); what the page and the tray menu ask is done, a
//! host event here and any other event in the inbox for the core; how the app stands goes to the page as it starts and
//! on every change, and the tray's menu with it. The first line normally opens the window. As the app the
//! user opened (kalino-agent --app) the agent runs the core as its child (child::Child) and stops it before it quits.
//! The platform gives it the window's DO, the keys that start and stop the listening, and its way out.

use crate::agent::Agent;
use crate::bridge::{self, HostEvent, HostView, Route, ShowLog, Shown, Standing};
use crate::child::{self, Backoff, Child};
use crate::window::{self, item, Happened, Layout};
use crate::wire::Json;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

/// How the window stands: its layout, whether it shows, and whether it has shown at all.
struct Seen {
    layout: Layout,
    shown: bool,
    opened: bool,
}

pub struct App {
    agent: Arc<Agent>,
    tell: Box<dyn Fn(&Json) + Send + Sync>,     // DO: a command for the window
    log: Mutex<ShowLog>,
    seen: Mutex<Seen>,
    core: Mutex<Option<Child>>,
    keys: String,                               // the keys that start and stop the listening; "" for none
    leave: Box<dyn Fn() + Send + Sync>,         // how the agent ends
}

impl App {
    /// The window's side for `agent`, commanding the window with `tell`; how the app stands goes out now (to the page
    /// once it has loaded) and each time it changes.
    pub fn new(agent: Arc<Agent>, tell: impl Fn(&Json) + Send + Sync + 'static, keys: &str,
               leave: impl Fn() + Send + Sync + 'static) -> Arc<App> {
        let app = Arc::new(App {
            agent: agent.clone(),
            tell: Box::new(tell),
            log: Mutex::new(ShowLog::new()),
            seen: Mutex::new(Seen { layout: Layout::Panel, shown: false, opened: false }),
            core: Mutex::new(None),
            keys: keys.to_string(),
            leave: Box::new(leave),
        });
        let weak: Weak<App> = Arc::downgrade(&app);
        *agent.on_change.lock().unwrap() = Some(Arc::new(move || {
            if let Some(app) = weak.upgrade() {
                app.changed();
            }
        }));
        app.standing();
        app
    }

    /// What the core shows (POST /show): to the page, as it comes or when it loads; the conversation's first line
    /// opens the window. Kalino's settings (config) are applied here too: whether the user is heard all the time.
    pub fn show(&self, message: &Json) {
        self.update(message);
        let first = bridge::kind(message) == Some(Shown::Chat) && !self.seen.lock().unwrap().opened;
        if first {
            self.open(None);
        }
    }

    /// Keep the page and settings up to date without covering the user's work.
    pub fn update(&self, message: &Json) {
        if let Some(always) = bridge::setting(message, bridge::ALWAYS_LISTEN).and_then(Value::as_bool) {
            if always != self.agent.ear.setting() {         // the setting changed, never the microphone off
                self.agent.ear.set_always(always);
            }
        }
        self.page(message);
    }

    /// The window shown, in `layout` (None: the one it had).
    pub fn open(&self, layout: Option<Layout>) {
        let now = {
            let mut s = self.seen.lock().unwrap();
            s.layout = layout.unwrap_or(s.layout);
            (s.shown, s.opened) = (true, true);
            s.layout
        };
        (self.tell)(&window::show(now));
        self.menu();
    }

    pub fn hide(&self) {
        self.seen.lock().unwrap().shown = false;
        (self.tell)(&window::hide());
        self.menu();
    }

    /// The window minimized to the taskbar: the tray and the keys show it again, as they show it when it is hidden.
    pub fn minimize(&self) {
        self.seen.lock().unwrap().shown = false;
        (self.tell)(&window::minimize());
        self.menu();
    }

    pub fn shown(&self) -> bool {
        self.seen.lock().unwrap().shown
    }

    /// What happened in the window (window::Told).
    pub fn happened(&self, h: Happened) {
        match h {
            Happened::Page(text) => match bridge::route(&text) {
                Route::Host(kind, event) => self.host(kind, &event),
                Route::Inbox(event) => self.agent.inbox.post(event),
                Route::Dropped => {}
            },
            Happened::Loaded => {
                let script = self.log.lock().unwrap().load();
                if let Some(s) = script {
                    (self.tell)(&window::eval(&s));
                }
            }
            Happened::Unloading => self.log.lock().unwrap().unload(),
            Happened::Menu(id) => self.picked(&id),
            Happened::Focused(yes) => {
                self.agent.desktop.window_focused(yes);
                // The taskbar can restore a minimized window without an open command.
                if yes && !self.shown() {
                    self.seen.lock().unwrap().shown = true;
                    self.menu();
                }
            }
            Happened::Hidden => {
                self.seen.lock().unwrap().shown = false;
                self.menu();
            }
            Happened::Chosen(name, folder) => {
                self.agent.inbox.post(bridge::configure(&name, json!(folder)));
            }
            Happened::Nothing => {}
        }
    }

    /// A host event from the page: stopping (as Esc), quitting, hiding, minimizing, the layout, hearing the user, a
    /// folder chosen for a setting (the chooser's answer goes to the core as that setting, Happened::Chosen). The permissions
    /// are the Mac's: a Rust agent's system asks for none.
    fn host(&self, kind: HostEvent, event: &Json) {
        let on = event.get("on").and_then(Value::as_bool).unwrap_or(false);
        match kind {
            HostEvent::Stop => self.agent.stop_action(),
            HostEvent::Quit => self.quit(),
            HostEvent::Hide => self.hide(),
            HostEvent::Minimize => self.minimize(),
            HostEvent::Layout => {
                if let Some(l) = event.get("as").and_then(Value::as_str).and_then(Layout::named) {
                    self.open(Some(l));
                }
            }
            HostEvent::Permissions => {}
            HostEvent::Listen => self.agent.ear.listen(on),
            HostEvent::Drag => (self.tell)(&window::drag()),
            HostEvent::Folder => {
                let text = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or("");
                if !text("name").is_empty() {
                    (self.tell)(&window::choose_folder(text("name"), text("at")));
                }
            }
        }
    }

    /// A tray menu item picked (window::item).
    fn picked(&self, id: &str) {
        let ear = &self.agent.ear;
        match id {
            item::SETTINGS => self.settings(),
            item::LISTEN => ear.listen(!ear.hears()),
            item::ALWAYS => {                   // at once here, and kept by the core, which says it back (config)
                let all = !ear.always();
                ear.set_always(all);
                self.agent.inbox.post(bridge::configure(bridge::ALWAYS_LISTEN, json!(all)));
            }
            item::STOP => self.agent.stop_action(),
            item::SHOW if self.shown() => self.hide(),
            item::SHOW => self.open(None),
            item::UPDATE => {
                let mut update = Json::new();
                update.insert("kind".into(), json!("update"));
                self.agent.inbox.post(update);
                self.settings();
            }
            item::QUIT => self.quit(),
            _ => {}
        }
    }

    /// The window shown at its settings.
    fn settings(&self) {
        self.page(&bridge::view(HostView::Settings));
        self.open(None);
    }

    /// A message to the page, now where it has loaded, else once it has.
    fn page(&self, message: &Json) {
        let script = self.log.lock().unwrap().take(message);
        if let Some(s) = script {
            (self.tell)(&window::eval(&s));
        }
    }

    fn changed(&self) {
        self.standing();
        self.menu();
    }

    /// How the app stands, to the page: no permission missing, whether anything is heard (all the time included: what
    /// reaches the core) and whether all the time, the keys, and the core where the app runs it.
    pub fn standing(&self) {
        let ear = &self.agent.ear;
        let core = self.core.lock().unwrap().as_ref().map(|c| (c.running(), c.lines()));
        self.page(&bridge::standing(&Standing { missing: Some(Vec::new()), listening: Some(ear.hears()),
                                                always: Some(ear.always()),
                                                keys: (!self.keys.is_empty()).then(|| self.keys.clone()), core }));
    }

    /// The tray's menu as things stand now.
    pub fn menu(&self) {
        (self.tell)(&window::menu_now(window::menu(&self.agent.menu_state(), self.shown())));
    }

    /// The agent as the app the user opened: the core at `program` run as its child, on this agent (`url`, its token in
    /// `token_file`), started again whenever it ends; how it runs goes to the page.
    pub fn run_core(self: &Arc<Self>, program: &Path, url: &str, token_file: &str) {
        let weak = Arc::downgrade(self);
        let told = move |_running: bool| {
            if let Some(app) = weak.upgrade() {
                app.standing();
            }
        };
        let core = Child::new(program, &child::arguments(url, token_file), &[], Backoff::default(), false, told, |_| {});
        *self.core.lock().unwrap() = Some(core.clone());
        core.start();
        self.standing();
    }

    /// Kalino quits: the core it runs stopped first, then the window, then the agent.
    pub fn quit(&self) {
        // Cancel any gesture before waiting for the core process to exit.
        self.agent.desktop.interrupt();
        let core = self.core.lock().unwrap().clone();
        if let Some(c) = core {
            c.stop(3.0);
        }
        (self.tell)(&window::quit());
        (self.leave)();
    }
}

#[cfg(test)]
#[path = "../../../tests/rust/app.rs"]
mod tests;
