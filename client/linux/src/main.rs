//! Linux adapter for Kalino's desktop protocol: an X11 session's (desktop), or a Wayland one's (wayland), picked at
//! the start by the session's type.
mod dl;
mod screen;
mod audio;
mod access;
mod stage;
mod portal;
mod eis;
mod pipewire;
mod keymap;
mod control;
mod apps;
mod ime;
mod keysyms;
mod input;
mod ring;
mod marks;
mod shell;
mod desktop;
mod wayland;
use crate::control::Control;
use crate::desktop::Linux;
use crate::screen::Screen;
use crate::wayland::Wayland;
use kalino_agent_core::app::App;
use kalino_agent_core::http::Server;
use kalino_agent_core::launch::{self, Started};
use kalino_agent_core::{agent::Agent, bridge, child, lang, session, window};
use std::io::{Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The desktop made at the start: an X11 session's, or a Wayland one's.
enum Made {
    X11(Arc<Linux>),
    Wayland(Arc<Wayland>),
}

/// Whether this is GNOME's Wayland session (the X11 agent would see only XWayland's empty screen there); another
/// Wayland desktop ends the agent with why.
fn on_wayland() -> bool {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let (kind, desktop) = (var("XDG_SESSION_TYPE"), var("XDG_CURRENT_DESKTOP"));
    if let Some(named) = session::not_gnome(&kind, &desktop) {
        launch::fail(&lang::tr(session::WAYLAND, &[("desktop", named)]));
    }
    session::gnome_on_wayland(&kind, &desktop)
}

/// WebKitGTK's switch from GPU buffers to its older drawing.
const NO_DMABUF: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";

fn main() {
    let wayland = on_wayland();
    if wayland && std::env::var_os("GDK_BACKEND").is_none() {
        // the window under XWayland, where it can be placed and kept above (GNOME has no layer for it); set while
        // this is the one thread
        std::env::set_var("GDK_BACKEND", "x11");
        apps::OWN_ENV.lock().unwrap_or_else(|e| e.into_inner()).push("GDK_BACKEND");
    }
    if std::env::var_os(NO_DMABUF).is_none() {
        std::env::set_var(NO_DMABUF, "1");    // NVIDIA refuses WebKitGTK's GPU buffers and the window stays blank
        apps::OWN_ENV.lock().unwrap_or_else(|e| e.into_inner()).push(NO_DMABUF);
    }
    if launch::as_app() && asked_another() {
        eprintln!("Kalino is open already: its window comes to the front");
        std::process::exit(0);
    }
    let made: OnceLock<Made> = OnceLock::new();
    launch::start(
        || {
            if wayland {
                let w = Arc::new(Wayland::open().unwrap_or_else(|why| launch::fail(&why)));
                made.get_or_init(|| Made::Wayland(w.clone()));
                return w;
            }
            let screen = Screen::open().unwrap_or_else(|e| launch::fail(&format!("X11: {e}")));
            let screen = Arc::new(screen);
            let control = Control::open()
                .unwrap_or_else(|e| launch::fail(&format!("XTEST and XI2 required: {e}")));
            let linux = Arc::new(Linux {
                marks: marks::Marks::new(screen.clone()),
                screen,
                control,
                access: Default::default(),
                app: OnceLock::new(),
            });
            made.get_or_init(|| Made::X11(linux.clone()));
            linux
        },
        |s| eprintln!("{s}"),
        |agent, started, server| {
            match made.get() {
                Some(Made::X11(linux)) => {
                    linux.control.clone().watch(agent.clone());
                    let (screen, control) = (linux.screen.clone(), linux.control.clone());
                    let shown = move || watch_when_shown(screen.clone(), control.clone());
                    with_a_window(&agent, &started, &server, &linux.app, shown);
                }
                Some(Made::Wayland(w)) => {
                    w.clone().watch(agent.clone());
                    with_a_window(&agent, &started, &server, &w.app, || {});
                }
                None => {}
            }
            server.serve_forever();
        },
        false,
    );
}

/// The agent's window where this system can show it (shell): the page from its folder, the tray; the first line of
/// the conversation opens it. As the app the user opened (--app), it shows at once and the core runs as the agent's
/// child. Where the window cannot be had, said once, the agent goes on without it; the app has nothing to show then,
/// and ends. A second start of the app asked the first to show its window before it began (main).
fn with_a_window(agent: &Arc<Agent>, started: &Started, server: &Server, shows: &OnceLock<Arc<App>>,
                 shown: impl Fn() + Send + Sync + 'static) {
    let program = kalino_agent_core::folder::program();
    let shell = match shell::load(&program) {
        Ok(s) => s,
        Err(why) => return without(started, &shell::missing(&why)),
    };
    let here = std::env::current_dir().unwrap_or_default();
    let folder = bridge::folder(std::env::var(bridge::UI_VARIABLE).ok().as_deref(), &program, &here);
    if let Err(why) = bridge::page_there(&folder) {
        return without(started, &why);
    }
    let script = bridge::host(lang::code(), &lang::texts(lang::code()));
    let app = App::new(agent.clone(), move |command| {
        shell.act(command);
        if command.contains_key("show") {
            shown();
        }
    }, "", || std::process::exit(0));
    let _ = shows.set(app.clone());
    // the island shows; the window waits until it is asked for
    let setup = window::setup(&folder.display().to_string(), &script, window::Layout::Panel, false,
                              window::menu(&agent.menu_state(), false), &window::icon(), window::ICON);
    let told = app.clone();
    let said = std::sync::Once::new();
    shell.run(&setup, move |h| {
        if h == window::Happened::Loaded {
            said.call_once(|| eprintln!("kalino-agent: the window's page has loaded"));
        }
        told.happened(h)
    }, || eprintln!("{}", shell::missing("it could not be made on this display")));
    hold(&app);
    if started.app {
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
