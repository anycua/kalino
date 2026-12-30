//! Linux X11 and Wayland adapters for Kalino's desktop protocol.
mod screen;
mod wayland;
#[cfg(test)]
mod test_bus;
mod audio;
mod access;
mod keymap;
mod control;
mod apps;
mod ime;
mod input;
mod ring;
mod marks;
mod shell;
mod desktop;
use crate::control::Control;
use crate::desktop::{Backend, Linux, X11};
use crate::screen::Screen;
use kalino_agent_core::app::App;
use kalino_agent_core::http::Server;
use kalino_agent_core::launch::{self, Started};
use kalino_agent_core::pose::Pose;
use kalino_agent_core::{agent::Agent, bridge, child, lang, mark, window};
use std::io::{Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The tray icon's side, in pixels, and its colour: Kalino's teal, which shows on a light bar and a dark one.
const ICON: u32 = 32;
const TEAL: [u8; 3] = [0x20, 0x9d, 0x93];

fn open_wayland() -> wayland::Wayland {
    if std::env::var_os(kalino_agent_core::parent::PARENT).is_none() {
        eprintln!("{}", lang::tr(kalino_agent_core::wire::wayland_prompt(), &[]));
    }
    wayland::Wayland::open().unwrap_or_else(|e| {
        eprintln!("Wayland: {e}");
        std::process::exit(2);
    })
}

fn main() {
    if std::env::args().skip(1).eq(["--check-wayland-text"]) {
        let access = access::Access::default();
        access.watch_activation();
        println!("Focus an empty text field within five seconds. This check sends no input.");
        std::thread::sleep(Duration::from_secs(5));
        match access.check_text() {
            Err(why) => launch::fail(&format!("AT-SPI: {why}")),
            Ok(true) => println!("AT-SPI found a focused editable field with EditableText, a valid caret and no selection."),
            Ok(false) if wayland::unicode_fallback() => println!(
                "AT-SPI found a focused field without EditableText. Unicode fallback is enabled. This check cannot verify Ctrl+Shift+U."
            ),
            Ok(false) => launch::fail("AT-SPI: focused control does not expose EditableText"),
        }
        return;
    }
    if std::env::args().skip(1).eq(["--check-wayland"]) {
        let desktop = open_wayland();
        let frame = desktop.grab().unwrap_or_else(|e| launch::fail(&format!("Wayland: {e}")));
        println!("Wayland: {} stream(s), {}x{} pixels, {}x{} logical, {} input ready", desktop.stream_count(),
                 frame.width, frame.height, desktop.size.0, desktop.size.1, desktop.input());
        if desktop.stream_count() > 1 {
            desktop.report_streams();
        }
        return;
    }
    let made: OnceLock<Arc<Linux>> = OnceLock::new();
    launch::start(
        || {
            let access = access::Access::default();
            let backend = if kalino_agent_core::wire::wayland_here() {
                // A second invocation should raise the running app without asking to share again.
                if std::env::args().any(|arg| arg == "--app") {
                    raise_existing();
                }
                access.watch_activation();
                Backend::Wayland(Arc::new(open_wayland()))
            } else {
                let screen = Arc::new(Screen::open().unwrap_or_else(|e| launch::fail(&format!("X11: {e}"))));
                let control = Control::open()
                    .unwrap_or_else(|e| launch::fail(&format!("XTEST and XI2 required: {e}")));
                Backend::X11(X11 { marks: marks::Marks::new(screen.clone()), screen, control })
            };
            made.get_or_init(|| Arc::new(Linux { backend, access, app: OnceLock::new() })).clone()
        },
        |s| eprintln!("{s}"),
        |agent, started, server| {
            let linux = made.get().unwrap();
            match &linux.backend {
                Backend::X11(x) => x.control.clone().watch(agent.clone()),
                Backend::Wayland(w) => {
                    // The window and tray feed /esc even though we cannot monitor global keys.
                    agent.hand.hearing();
                    w.watch(&agent);
                }
            }
            with_a_window(&agent, &started, &server, linux.clone());
            server.serve_forever();
        },
        false,
    );
}

fn raise_existing() {
    if asked_another() {
        eprintln!("Kalino is open already: its window comes to the front");
        std::process::exit(0);
    }
}

/// The agent's window where this system can show it (shell): the page from its folder, the tray; the first line of
/// the conversation opens it on X11. As the app the user opened (--app), it shows at once and the core runs as the agent's
/// child. Where the window cannot be had, said once, the agent goes on without it; the app has nothing to show then,
/// and ends.
fn with_a_window(agent: &Arc<Agent>, started: &Started, server: &Server, linux: Arc<Linux>) {
    if started.app && matches!(linux.backend, Backend::X11(_)) {
        raise_existing();
    }
    let program = kalino_agent_core::folder::program();
    let shell = match shell::load(&program) {
        Ok(s) => s,
        Err(why) => return without(started, &shell::missing(&why)),
    };
    let here = std::env::current_dir().unwrap_or_default();
    let folder = bridge::folder(std::env::var(bridge::UI_VARIABLE).ok().as_deref(), &program, &here);
    if !folder.join("index.html").is_file() {
        let path = folder.display();
        return without(started, &format!("The window's page is not at {path} (KALINO_UI names its folder): no window"));
    }
    let script = bridge::host(lang::code(), &lang::texts(lang::code()));
    let watching = match &linux.backend {
        Backend::X11(x) => Some((x.screen.clone(), x.control.clone())),
        Backend::Wayland(_) => None,
    };
    let app = App::new(agent.clone(), move |command| {
        shell.act(command);
        if command.contains_key("show") {
            if let Some((screen, control)) = &watching {
                watch_when_shown(screen.clone(), control.clone());
            }
        }
    }, "", || std::process::exit(0));
    let _ = linux.app.set(app.clone());
    let mut setup = window::setup(&folder.display().to_string(), &script, window::Layout::Panel, started.app,
                                  window::menu(&agent.menu_state(), started.app), &icon(), ICON);
    if matches!(linux.backend, Backend::Wayland(_)) {
        setup.insert("wayland".into(), true.into());
    }
    let told = app.clone();
    let said = std::sync::Once::new();
    shell.run(&setup, move |h| {
        if h == window::Happened::Loaded {
            said.call_once(|| eprintln!("kalino-agent: the window's page has loaded"));
        }
        told.happened(h)
    });
    hold(&app);
    if started.app {
        app.open(None);
        let home = kalino_agent_core::folder::user_home();
        let core = child::core(std::env::var(child::CORE_VARIABLE).ok().as_deref(), &program, &home);
        app.run_core(&core, &format!("http://127.0.0.1:{}", server.port()), &started.token_file.display().to_string());
    }
}

/// Where the agent that holds Kalino's window listens for a second start of the app (the desktop entry opened again),
/// which asks it to bring its window to the front: a socket of the system's own (abstract), named for the user's
/// runtime folder, so each user's is their own; it ends with the agent.
fn holding() -> std::io::Result<SocketAddr> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    let named = runtime.as_encoded_bytes().iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    SocketAddr::from_abstract_name(format!("kalino-window-{named:016x}"))
}

/// The agent that holds the window, where another one runs, asked to bring it to the front: whether one was.
fn asked_another() -> bool {
    holding().and_then(|at| UnixStream::connect_addr(&at)).and_then(|mut s| s.write_all(OPEN)).is_ok()
}

/// What a second start says to the agent that holds the window.
const OPEN: &[u8] = b"open\n";

/// This agent holds the window: it listens where a second start asks (holding), and brings the window to the front
/// for each that does.
fn hold(app: &Arc<App>) {
    let Ok(listening) = holding().and_then(|at| UnixListener::bind_addr(&at)) else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        for asked in listening.incoming().flatten() {
            let mut said = [0u8; 16];
            let n = (&asked).read(&mut said).unwrap_or(0);
            if said[..n] == *OPEN {
                app.open(None);
            }
        }
    });
}

/// No window to be had: said once; the app the user opened then has nothing to show, and ends.
fn without(started: &Started, why: &str) {
    eprintln!("{why}");
    if started.app {
        std::process::exit(2);
    }
}

/// Once the window shows on the screen, the user's pointer over it takes nothing over (Control::watch_window).
fn watch_when_shown(screen: Arc<Screen>, control: Arc<Control>) {
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            let largest = screen.own().into_iter().max_by_key(|(_, r)| u32::from(r.width) * u32::from(r.height));
            if let Some((id, _)) = largest {         // the window itself, not a tooltip of its
                let _ = control.watch_window(id);
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

/// The tray's icon: Kalino's mark in teal, ICON pixels square, as RGBA.
fn icon() -> Vec<u8> {
    let shape = mark::shape(ICON as i32, ICON as i32, &Pose::default());
    shape.cover.iter().flat_map(|&a| [TEAL[0], TEAL[1], TEAL[2], a]).collect()
}
