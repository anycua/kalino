//! The Kalino agent's window on Linux: the page (client/ui) in WebKitGTK's web view, through wry and tao, and the tray
//! icon with its menu, through tray-icon. A library of its own, which the agent loads as it starts where the system
//! has what it needs (crates/agent/src/window.rs says what passes between the two): the agent's program then names no
//! library a desktop without WebKitGTK lacks. The page comes from its folder alone, under its own scheme; the web view
//! goes nowhere else and opens no other window. Everything here runs on the thread the agent calls RUN on.

use kalino_agent_core::bridge;
use kalino_agent_core::window::{self as shared, Happened, Layout, Told};
use serde_json::Value;
use std::borrow::Cow;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{ElementState, Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::keyboard::Key;
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::platform::unix::{EventLoopBuilderExtUnix, EventLoopWindowTargetExtUnix, WindowExtUnix};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use wry::http::{Request, Response};
use wry::{NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtUnix};

/// What the agent asks of the window (DO), and a tray menu item picked, as the window's loop takes them.
enum Command {
    Eval(String),
    Show(Layout),
    Hide,
    Minimize,
    Drag,
    Folder(String, String),
    Menu(Vec<Value>),
    Quit,
    Picked(String),
}

/// The running window's loop, for DO from any thread; and what DO was asked before it ran, for it in order.
static LOOP: Mutex<(Option<EventLoopProxy<Command>>, Vec<Command>)> = Mutex::new((None, Vec::new()));

/// RUN (window::Run): the window made from its setup (window::setup), run on this thread until the agent quits it.
/// 0 once it has; 1 where it could not be made (no display, or a library missing) or failed.
///
/// # Safety
/// `setup` is `len` bytes of JSON text; `told` is called on this thread with each thing that happens.
#[no_mangle]
pub unsafe extern "C" fn kalino_window_run(setup: *const u8, len: usize, told: Told) -> i32 {
    let text = std::slice::from_raw_parts(setup, len);
    let Ok(Value::Object(setup)) = serde_json::from_slice::<Value>(text) else { return 1 };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&setup, told))).unwrap_or(1)
}

/// DO (window::Do): a command for the window (window::eval, show, hide, minimize, drag, choose_folder, menu_now, quit),
/// from any thread; one that comes before RUN has made the window waits for it.
///
/// # Safety
/// `command` is `len` bytes of JSON text.
#[no_mangle]
pub unsafe extern "C" fn kalino_window_do(command: *const u8, len: usize) {
    let text = std::slice::from_raw_parts(command, len);
    let Ok(Value::Object(c)) = serde_json::from_slice::<Value>(text) else { return };
    let command = if let Some(script) = c.get("eval").and_then(Value::as_str) {
        Command::Eval(script.into())
    } else if let Some(layout) = c.get("show").and_then(Value::as_str).and_then(Layout::named) {
        Command::Show(layout)
    } else if c.contains_key("hide") {
        Command::Hide
    } else if c.contains_key("minimize") {
        Command::Minimize
    } else if c.contains_key("drag") {
        Command::Drag
    } else if let Some(f) = c.get("folder") {
        let field = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Command::Folder(field("name"), field("at"))
    } else if let Some(items) = c.get("menu").and_then(Value::as_array) {
        Command::Menu(items.clone())
    } else if c.contains_key("quit") {
        Command::Quit
    } else {
        return;
    };
    let mut sent = LOOP.lock().unwrap();
    match &sent.0 {
        Some(proxy) => {
            let _ = proxy.send_event(command);
        }
        None => sent.1.push(command),
    }
}

fn run(setup: &serde_json::Map<String, Value>, told: Told) -> i32 {
    let tell = move |h: Happened| {
        let t = h.text();
        told(t.as_ptr(), t.len());
    };
    let text = |k: &str| setup.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut event_loop = EventLoopBuilder::<Command>::with_user_event().with_any_thread(true).build();
    // Use the agent's session even if GTK was explicitly started under XWayland.
    let wayland = setup.get("wayland").and_then(Value::as_bool).unwrap_or(false);
    let mut escape_down = false;
    let mut minimized = false;
    let mut layout = Layout::named(&text("layout")).unwrap_or(Layout::Panel);
    let Ok(window) = WindowBuilder::new().with_title(text("title")).with_visible(false).with_focused(false)
        .build(&event_loop) else { return 1 };
    let Some(webview) = page(&window, PathBuf::from(text("folder")), text("script"), tell) else { return 1 };
    let icon = setup.get("icon").cloned().unwrap_or_default();
    let tray_available = has_indicator() && (!wayland || has_tray_host());
    let items = setup.get("menu").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let mut tray = if tray_available { tray(items, &icon) } else { None };
    let proxy = Mutex::new(event_loop.create_proxy());
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        let _ = proxy.lock().unwrap().send_event(Command::Picked(e.id.0));
    })));
    if setup.get("shown").and_then(Value::as_bool).unwrap_or(false) {
        put(&window, layout, &event_loop);
        window.set_visible(true);
    }
    {
        let mut sent = LOOP.lock().unwrap();
        let proxy = event_loop.create_proxy();
        for waiting in sent.1.drain(..) {
            let _ = proxy.send_event(waiting);
        }
        sent.0 = Some(proxy);
    }
    event_loop.run_return(|event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Command::Eval(script)) => {
                let _ = webview.evaluate_script(&script);
            }
            Event::UserEvent(Command::Show(asked)) => {
                // Some Wayland compositors ignore deiconify. Remap a window
                // minimized by Kalino when the user explicitly asks for it.
                if minimized && target.is_wayland() {
                    window.set_visible(false);
                }
                minimized = false;
                if asked != layout || !window.is_visible() {
                    layout = asked;
                    put(&window, layout, target);
                }
                window.set_minimized(false);
                window.set_visible(true);
            }
            // Keep the taskbar entry if a tray is absent or might go away during a Wayland session.
            Event::UserEvent(Command::Hide) if !wayland && tray.is_some() => window.set_visible(false),
            Event::UserEvent(Command::Hide | Command::Minimize) => {
                minimized = true;
                window.set_minimized(true);
            }
            Event::UserEvent(Command::Drag) => {
                let _ = window.drag_window();
            }
            Event::UserEvent(Command::Folder(name, at)) => {
                if let Some(folder) = choose_folder(&window, &at) {
                    tell(Happened::Chosen(name, folder));
                }
            }
            Event::UserEvent(Command::Menu(items)) => match &tray {
                Some(t) => t.set_menu(Some(Box::new(menu(&items)))),
                None if tray_available => tray = self::tray(&items, &icon),
                None => {}
            },
            Event::UserEvent(Command::Quit) => *flow = ControlFlow::Exit,
            Event::UserEvent(Command::Picked(id)) => tell(Happened::Menu(id)),
            Event::WindowEvent { event: WindowEvent::Focused(yes), .. } if wayland => {
                if yes {
                    minimized = false;
                }
                escape_down = false;
                tell(Happened::Focused(yes));
            }
            // X11 already hears these through XI2. On Wayland this is a local
            // stop key only, and holding it down counts as one press.
            Event::WindowEvent { event: WindowEvent::KeyboardInput { event, .. }, .. }
                if wayland && event.logical_key == Key::Escape => {
                let pressed = event.state == ElementState::Pressed;
                if pressed && !escape_down {
                    tell(Happened::Menu(shared::item::STOP.into()));
                }
                escape_down = pressed;
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } if tray.is_none() => {
                tell(Happened::Menu(shared::item::QUIT.into()));
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                if wayland {
                    minimized = true;
                    window.set_minimized(true);
                } else {
                    window.set_visible(false);
                }
                tell(Happened::Hidden);
            }
            _ => {}
        }
    });
    drop(tray);
    0
}

/// The system's folder chooser over the window, opened at `at` ("" for where it likes), till the user answers: the
/// folder chosen, None when they cancel.
fn choose_folder(window: &Window, at: &str) -> Option<String> {
    use gtk::prelude::{FileChooserExt, NativeDialogExt};
    let chooser = gtk::FileChooserNative::new(None, Some(window.gtk_window()), gtk::FileChooserAction::SelectFolder,
                                              None, None);
    if !at.is_empty() {
        chooser.set_current_folder(at);
    }
    let chosen = if chooser.run() == gtk::ResponseType::Accept { chooser.filename() } else { None };
    chooser.destroy();
    chosen.map(|p| p.display().to_string())
}

/// The page in a web view filling the window: from its folder under the page's own scheme, window.kalino made in it
/// before its own scripts (`script`), what it posts and when it loads told; nowhere else to go, no window to open.
fn page(window: &Window, folder: PathBuf, script: String, tell: impl Fn(Happened) + Copy + 'static) -> Option<WebView> {
    let holder = window.default_vbox()?;
    WebViewBuilder::new()
        .with_custom_protocol(bridge::SCHEME.into(), move |_, request| served(&folder, &request))
        .with_url(bridge::PAGE)
        .with_initialization_script(script)
        .with_ipc_handler(move |request: Request<String>| tell(Happened::Page(request.into_body())))
        .with_navigation_handler(|url| url.starts_with(&format!("{}://", bridge::SCHEME)))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_on_page_load_handler(move |event, _| match event {
            PageLoadEvent::Started => tell(Happened::Unloading),
            PageLoadEvent::Finished => tell(Happened::Loaded),
        })
        .with_devtools(false)
        .build_gtk(holder)
        .ok()
}

/// What the page's scheme answers for a request: the file from the page's folder (bridge::page_file), sent with the
/// page's rules (bridge::PAGE_POLICY); else nothing there.
fn served(folder: &Path, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let made = match bridge::page_file(folder, request.uri().path()) {
        Some((bytes, kind)) => Response::builder().header("Content-Type", kind)
            .header("Content-Security-Policy", bridge::PAGE_POLICY).header("Cache-Control", "no-store")
            .body(Cow::Owned(bytes)),
        None => Response::builder().status(404).body(Cow::Borrowed(&b""[..])),
    };
    made.unwrap_or_else(|_| Response::new(Cow::Borrowed(&b""[..])))
}

/// The window in a layout, where it opens on the screen it is on (window::placed): the panel docked, without a frame,
/// over other windows; the large one framed, to move and resize, as any window. Both stay in the task bar: a desktop
/// with no tray (GNOME's own) has nothing else to bring the window back with once it is minimized (as it is while
/// the user signs in to ChatGPT in the browser).
fn put(window: &Window, layout: Layout, target: &EventLoopWindowTarget<Command>) {
    let screen = window.current_monitor().or_else(|| target.primary_monitor());
    let free = screen.map_or((0.0, 0.0, 1280.0, 800.0), |m| {
        let (p, s) = (m.position().to_logical::<f64>(m.scale_factor()), m.size().to_logical::<f64>(m.scale_factor()));
        (p.x, p.y, s.width, s.height)
    });
    let (x, y, w, h) = shared::placed(layout, free);
    let docked = layout == Layout::Panel;
    let size = LogicalSize::new(w, h);
    window.set_decorations(!docked);
    if !target.is_wayland() {
        window.set_always_on_top(docked);
    }
    // the panel held at its size (a window that may not be resized keeps the size GTK gives it first)
    window.set_min_inner_size(Some(if docked { size } else { LogicalSize::new(280.0, 240.0) }));
    window.set_max_inner_size(docked.then_some(size));
    window.set_inner_size(size);
    if !target.is_wayland() {
        window.set_outer_position(LogicalPosition::new(x, y));
    }
}

/// The AppIndicator libraries tray-icon makes its icon with, in the order libappindicator-sys looks for them; where
/// neither loads it panics, so the tray is asked for only where one does.
const INDICATORS: [&CStr; 2] = [c"libayatana-appindicator3.so.1", c"libappindicator3.so.1"];

extern "C" {
    fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

const RTLD_LAZY: c_int = 1;

/// Whether this system has an AppIndicator library (INDICATORS), looked for once.
fn has_indicator() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| INDICATORS.iter().any(|name| {
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_LAZY) };
        if !handle.is_null() {
            unsafe { dlclose(handle) };
        }
        !handle.is_null()
    }))
}

/// A library on disk does not imply that a panel displays its icons. Avoid
/// AppIndicator's legacy tray fallback on Wayland. Never start a tray service.
fn has_tray_host() -> bool {
    use gtk::{gio, glib::{variant::ToVariant, Variant}};
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    let cancel = None::<&gio::Cancellable>;
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, cancel) else { return false };
    let property = (WATCHER, "IsStatusNotifierHostRegistered").to_variant();
    bus.call_sync(Some(WATCHER), "/StatusNotifierWatcher", "org.freedesktop.DBus.Properties", "Get",
                  Some(&property), None, gio::DBusCallFlags::NO_AUTO_START, 300, cancel)
        .ok().and_then(|r| r.get::<(Variant,)>()).and_then(|(v,)| v.get::<bool>()).unwrap_or(false)
}

/// The tray icon with its menu, where the system can show one.
fn tray(items: &[Value], icon: &Value) -> Option<TrayIcon> {
    let size = icon.get("size").and_then(Value::as_u64).unwrap_or(0) as u32;
    let rgba = icon.get("rgba").and_then(Value::as_str).and_then(shared::unhex).unwrap_or_default();
    let mut made = TrayIconBuilder::new().with_tooltip("Kalino").with_menu(Box::new(menu(items)));
    if let Ok(i) = Icon::from_rgba(rgba, size, size) {
        made = made.with_icon(i);
    }
    made.build().ok()
}

/// The tray's menu from its items (window::menu): an item to pick by its id, one with "checked" to turn on or off, a
/// line to read where there is no id, and a line between groups.
fn menu(items: &[Value]) -> Menu {
    let m = Menu::new();
    for i in items {
        let label = i.get("label").and_then(Value::as_str).unwrap_or("");
        let _ = match (i.get("id").and_then(Value::as_str), i.get("checked").and_then(Value::as_bool)) {
            _ if i.get("separator").is_some() => m.append(&PredefinedMenuItem::separator()),
            (Some(id), Some(on)) => m.append(&CheckMenuItem::with_id(id, label, true, on, None)),
            (Some(id), None) => m.append(&MenuItem::with_id(id, label, true, None)),
            (None, _) => m.append(&MenuItem::new(label, false, None)),
        };
    }
    m
}
