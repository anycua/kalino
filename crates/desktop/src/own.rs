//! This machine's own desktop, for kalino start. systems() is the one table of what differs from one system to the
//! next: where the agent is, what it needs first, how it is started, where its menu is and what the user is told on
//! the way. Nothing else asks which system this is; the rest takes this system's row (here()).
//!
//! The agent comes with the install: kalino-agent, built from client/mac/ on a Mac (inside Kalino.app there, the one
//! copy: MAC_AGENT), client/win/ on Windows and client/linux/ on Linux. It runs as a process of its own and
//! listens on 127.0.0.1 only; every request carries the token in places::agent_token(), made once and readable by the
//! user alone. On a Mac it works under the permissions the user grants what runs it: Kalino.app, which plain kalino
//! opens, or the terminal a kalino started there runs in (its /health names the missing ones). Processes started here
//! live as long as this one: they stop when their Agent is stopped or dropped, or when this process dies (on Linux the
//! kernel tells them, PR_SET_PDEATHSIG; elsewhere each watches for it, told which process by PARENT in its
//! environment).

use crate::link::{Fault, Link};
use kalino_base::lexicon::FOLDERS;
use kalino_base::{lang, places};
use kalino_voice::install;
use kalino_wire::parent::{self, PARENT};
use kalino_wire::route;
#[cfg(not(unix))]
use kalino_wire::signal;
use kalino_wire::wire::{base64, Json};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The oldest macOS the Mac agent runs on (client/mac/Package.swift).
pub const MAC_SINCE: u32 = 15;
/// What the agent is started with in a typed session (kalino --no-mic): it asks the user for no microphone then, where
/// it asks for the permissions it lacks as it starts (a Mac's: its Needed).
pub const TYPED_ONLY: (&str, &str) = ("KALINO_NO_MIC", "1");
/// How long the agent may take to answer /health once started.
pub const UP_WITHIN: Duration = Duration::from_secs(30);
/// Times it is started, each on another free port, when it ends before it answers.
pub const STARTS: u32 = 3;
/// How long a question to the agent being started may take.
const ASK_WITHIN: Duration = Duration::from_secs(2);
/// The characters of the agent's log said when it did not start.
const LOG_TAIL: usize = 1500;

// What the user is told, in English: each is put into the user's language where it is said (lang::tr).
pub const TOO_OLD: &str = "Kalino needs macOS {since} or later; this Mac has {version}";
pub const NO_DISPLAY: &str = "No graphical desktop (no Wayland session or DISPLAY): run this in a terminal opened in the desktop session";
pub const NOT_DRIVEN: &str = "Kalino drives a Mac, Windows or a Linux desktop; this is {platform}";
pub const NO_AGENT: &str = "This install has no {program}: install kalino again, or build it from {source} (its \
                            README.md says how)";
/// The places it was looked for in, each on a line of its own after this one.
pub const LOOKED_IN: &str = "Looked for it in:";
pub const DID_NOT_START: &str = "Kalino's agent did not start:";

// ---------------------------------------------------------------------------------------------- the systems

/// What the table's rows are told of this machine: its environment, the macOS version (empty elsewhere) and the
/// operating system's name.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub vars: HashMap<String, String>,
    pub macos: String,
    pub os: String,
}

impl Env {
    pub fn current() -> Env {
        Env { vars: std::env::vars().collect(), macos: macos_version(), os: std::env::consts::OS.into() }
    }

    /// A variable's value, empty when it is unset.
    pub fn var(&self, name: &str) -> &str {
        self.vars.get(name).map_or("", String::as_str)
    }
}

/// The version the Mac says it runs, from the file macOS keeps it in; empty on any other system.
fn macos_version() -> String {
    let plist = fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").unwrap_or_default();
    plist.split("<key>ProductVersion</key>").nth(1)
        .and_then(|rest| rest.split("<string>").nth(1))
        .and_then(|rest| rest.split("</string>").next())
        .unwrap_or("").trim().to_string()
}

fn a_mac_new_enough(env: &Env) -> Vec<String> {
    let version = env.macos.trim();
    let major = version.split('.').next().unwrap_or("");
    let new_enough = !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit())
        && major.parse::<u64>().map_or(true, |m| m >= MAC_SINCE as u64);
    if new_enough {
        return vec![];
    }
    let since = MAC_SINCE.to_string();
    vec![lang::tr(TOO_OLD, &[("since", &since), ("version", if version.is_empty() { "?" } else { version })])]
}

fn linux_session(env: &Env) -> Vec<String> {
    if env.var("DISPLAY").is_empty() && !kalino_wire::wire::wayland(env.var("XDG_SESSION_TYPE"), env.var("WAYLAND_DISPLAY")) {
        return vec![lang::tr(NO_DISPLAY, &[])];
    }
    vec![]
}

#[test]
fn linux_displays() {
    let mut env = Env::default();
    assert!(!linux_session(&env).is_empty());
    env.vars.insert("WAYLAND_DISPLAY".into(), "wayland-0".into());
    assert!(linux_session(&env).is_empty());
    env.vars.insert("XDG_SESSION_TYPE".into(), "x11".into());
    assert!(!linux_session(&env).is_empty());
    env.vars.insert("DISPLAY".into(), ":0".into());
    assert!(linux_session(&env).is_empty());
    env.vars.insert("XDG_SESSION_TYPE".into(), "wayland".into());
    assert!(kalino_wire::wire::wayland(env.var("XDG_SESSION_TYPE"), env.var("WAYLAND_DISPLAY")));
    env.vars.remove("DISPLAY");
    env.vars.remove("WAYLAND_DISPLAY");
    assert!(linux_session(&env).is_empty());
}

fn nothing_needed(_: &Env) -> Vec<String> {
    vec![]
}

fn none_of_these(env: &Env) -> Vec<String> {
    vec![lang::tr(NOT_DRIVEN, &[("platform", &env.os)])]
}

/// How a child is kept out of reach of the terminal's Ctrl-C (this process stops it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Apart {
    /// A session of its own (setsid).
    Session,
    /// A process group of its own, with these creation flags (Windows).
    Group(u32),
}

/// Where an agent may be: relative to the folder of this program, or to share/kalino beside that folder (where kalino's
/// wheel puts what goes with the program), or to the checkout it was built in, or to the share/kalino
/// of the environment uv keeps kalino in (on Windows uv copies the program out of it), or to Kalino's folder (one built
/// by hand put there).
#[derive(Clone, Copy, Debug)]
enum Spot {
    Beside(&'static str),
    Shared(&'static str),
    Checkout(&'static str),
    UvTool(&'static str),
    Folder(&'static str),
}

/// One system Kalino runs on: all that differs from the others. Its lines are English, put into the user's language
/// (lang::tr) where they are shown; one that is empty is not said there.
#[derive(Clone, Debug)]
pub struct System {
    /// What its agent calls it in /health.
    pub platform: &'static str,
    /// A program's file, around its own name ("{}" is the name).
    pub program: &'static str,
    /// A shared library's.
    pub library: &'static str,
    /// Where the agent may be, each place once: the one the install carries, then one built here.
    pub agents: Vec<PathBuf>,
    /// Where in the sources it is built from.
    pub source: &'static str,
    /// Why it cannot run here, by what this machine is.
    pub needs: fn(&Env) -> Vec<String>,
    pub apart: Apart,
    /// The kernel ends a child with the thread that started it.
    pub ends_children: bool,
    /// The place of the agent's menu, where a model can be picked; it may have none.
    pub menu: &'static str,
    /// How a model is picked once Kalino runs.
    pub pick: &'static str,
    /// How the user stops being heard, and is heard again.
    pub hush: &'static str,
    /// How the user begins to be heard, when the agent does not listen from the start.
    pub wake: &'static str,
    /// Where the user grants the agent its permissions, on a system that asks for them.
    pub allow: &'static str,
    /// What the user is told when nothing records the microphone; the start goes on typed, as with kalino --no-mic.
    pub recorder: &'static str,
    /// What the user is told where the folder an install keeps its agent in is there without the agent: what may
    /// have taken it out, and where to see; nothing where none is told.
    pub quarantine: &'static str,
    /// How a page is opened in the user's browser: the program and its words before the page's address; none where
    /// there is no way.
    pub browser: &'static [&'static str],
    /// The key the user taps to be heard until they choose another (the setting listen_key), as its agent reads keys;
    /// none where its agent watches no key (Linux's: the window's microphone and the tray do it), and the setting is
    /// none of this system's then.
    pub listen_key: Option<u16>,
}

impl System {
    /// The agent this install has, the one it carries first; None without one.
    pub fn agent(&self) -> Option<PathBuf> {
        self.agents.iter().find(|p| p.is_file() && (p.extension().is_some() || runnable(p))).cloned()
    }

    /// A program's file name here.
    pub fn program_file(&self, name: &str) -> String {
        self.program.replace("{}", name)
    }

    /// A shared library's file name here.
    pub fn library_file(&self, name: &str) -> String {
        self.library.replace("{}", name)
    }

    /// Why the agent cannot run on this desktop, in words for the user; empty when it can. Where this install has no
    /// agent: where it was looked for, and, where a folder an install lays out is there without it, what may have
    /// taken it out (quarantine).
    pub fn problems(&self, env: &Env) -> Vec<String> {
        let mut out = (self.needs)(env);
        if let (Some(first), None) = (self.agents.first(), self.agent()) {
            let program = first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(lang::tr(NO_AGENT, &[("program", &program), ("source", self.source)]));
            let places: Vec<String> = self.agents.iter().map(|p| format!("  {}", p.display())).collect();
            out.push(format!("{}\n{}", lang::tr(LOOKED_IN, &[]), places.join("\n")));
            let kept = install::shared(Path::new(""));          // what an install laid out, the agent gone from it
            let emptied = self.agents.iter().filter_map(|p| p.parent()).any(|f| f.ends_with(&kept) && f.is_dir());
            if emptied && !self.quarantine.is_empty() {
                out.push(lang::tr(self.quarantine, &[]));
            }
        }
        out
    }
}

#[cfg(unix)]
fn runnable(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = p.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    unsafe { libc::access(bytes.as_ptr().cast(), libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn runnable(_: &Path) -> bool {
    false
}

/// The folder of this program (install::program_folder), and the checkout above it when it was built in one.
fn spots() -> (PathBuf, Option<PathBuf>) {
    let folder = install::program_folder();
    let checkout = folder.ancestors().find(|a| a.join("client").is_dir() && a.join("crates").is_dir()).map(Path::to_path_buf);
    (folder, checkout)
}

/// Where `spots_` are, by this program's `folder`, the `checkout` it was built in, the environment uv keeps kalino in
/// as a tool and Kalino's folder (`kalino`): each place once, in order. Two spots are one place where kalino
/// was started from inside uv's tool environment: its share/kalino is then both the program's own and the tool's.
fn agent_paths(spots_: &[Spot], folder: &Path, checkout: Option<&Path>, tool: Option<&Path>,
               kalino: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in spots_.iter().filter_map(|s| match *s {
        Spot::Beside(name) => Some(folder.join(name)),
        Spot::Shared(name) => folder.parent().map(|up| install::shared(up).join(name)),
        Spot::Checkout(path) => checkout.map(|c| c.join(path)),
        Spot::UvTool(name) => tool.map(|t| install::shared(t).join(name)),
        Spot::Folder(path) => Some(kalino.join(path)),
    }) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn row(platform: &'static str, program: &'static str, library: &'static str, spots_: &[Spot], source: &'static str,
       needs: fn(&Env) -> Vec<String>) -> System {
    let (folder, checkout) = spots();
    let agents = agent_paths(spots_, &folder, checkout.as_deref(), install::uv_tool().as_deref(), &places::kalino());
    System { platform, program, library, agents, source, needs, apart: Apart::Session, ends_children: false, menu: "",
             pick: "", hush: "", wake: "", allow: "", recorder: "No microphone found: type what to do for now.",
             quarantine: "", browser: &[], listen_key: Some(kalino_wire::wire::RIGHT_CTRL) }
}

/// Where a Mac's agent is in an install, beside the core or in its share/kalino: inside Kalino.app, the app it is the
/// program of (the Mac's packaging builds it so; kalino-agent --place-app puts it in Applications).
pub const MAC_AGENT: &str = "Kalino.app/Contents/MacOS/kalino-agent";

/// The Mac app's identifier with the system (client/mac's AppBundle.identifier), which plain kalino opens it by once
/// it is in place (registered there).
pub const MAC_APP: &str = "com.anycua.kalino";

/// Every system, by the name Rust gives it (std::env::consts::OS).
pub fn systems() -> &'static [(&'static str, System)] {
    static SYSTEMS: LazyLock<Vec<(&'static str, System)>> = LazyLock::new(|| vec![
        ("macos", System {
            menu: "the menu bar",
            pick: "click the icon at the top right of the menu bar, then Connect a model",
            hush: "Tap right Command to stop listening, twice to listen again.",
            wake: "Tap right Command, then speak; tap it again to stop listening.",
            allow: "System Settings > Privacy & Security",
            browser: &["open"],
            listen_key: Some(kalino_wire::wire::RIGHT_COMMAND),
            ..row("macOS", "{}", "lib{}.dylib",
                  &[Spot::Beside(MAC_AGENT), Spot::Shared(MAC_AGENT),
                    Spot::Checkout("client/mac/.build/release/kalino-agent")],
                  "client/mac/", a_mac_new_enough)
        }),
        ("windows", System {
            // its own group, which the console's Ctrl-C does not reach, and no window (CREATE_NEW_PROCESS_GROUP and
            // CREATE_NO_WINDOW)
            apart: Apart::Group(0x0000_0200 | 0x0800_0000),
            menu: "the tray",
            // Windows 11 keeps a new icon behind the ^ until the user takes it out
            pick: "right-click the Kalino icon at the bottom right of the taskbar (behind the ^ if it is not there), \
                   then Connect a model",
            hush: "Click the Kalino icon at the bottom right of the taskbar (behind the ^ if it is not there) to stop \
                   listening, twice to listen again.",
            wake: "Click the Kalino icon at the bottom right of the taskbar (behind the ^ if it is not there), then \
                   speak; click it again to stop listening.",
            // without a shell between, which would take the & of a page's address for its own
            browser: &["rundll32", "url.dll,FileProtocolHandler"],
            quarantine: "An antivirus may have taken it out (quarantined it): Windows Security shows it under Protection \
                         history, where it can be allowed",
            ..row("Windows", "{}.exe", "{}.dll",
                  &[Spot::Beside("kalino-agent.exe"), Spot::Shared("kalino-agent.exe"),
                    Spot::Checkout("crates/target/x86_64-pc-windows-gnu/agent/kalino-agent.exe"),
                    Spot::UvTool("kalino-agent.exe"),
                    Spot::Folder("kalino-agent.exe")],                  // one built by hand, put in Kalino's folder
                  "client/win/", nothing_needed)
        }),
        ("linux", System {
            ends_children: true,
            pick: "run kalino login in another terminal",
            recorder: "Nothing here can record the microphone: install pulseaudio-utils (it has parec), then run \
                       kalino again.",
            browser: &["xdg-open"],
            listen_key: None,
            ..row("Linux", "{}", "lib{}.so",
                  &[Spot::Beside("kalino-agent"), Spot::Shared("kalino-agent"),
                    Spot::Checkout("crates/target/agent/kalino-agent")],
                  "client/linux/", linux_session)
        }),
    ]);
    &SYSTEMS
}

/// The row of a system by the name Rust gives it; on one Kalino does not drive, Linux's with no agent, saying so.
pub fn system(os: &str) -> System {
    match systems().iter().find(|(name, _)| *name == os) {
        Some((_, s)) => s.clone(),
        None => System { agents: vec![], needs: none_of_these, ..system("linux") },
    }
}

/// This machine's row.
pub fn here() -> &'static System {
    static HERE: LazyLock<System> = LazyLock::new(|| system(std::env::consts::OS));
    &HERE
}

/// The row of the system an agent says it runs on (/health's platform); this machine's when it says none.
pub fn system_of(platform: &str) -> &'static System {
    systems().iter().map(|(_, s)| s).find(|s| s.platform == platform).unwrap_or(here())
}

/// Why the agent cannot run on this desktop, in words for the user; empty when it can.
pub fn problems() -> Vec<String> {
    here().problems(&Env::current())
}

/// The page opened in the user's browser on this machine, when it has a way to; nothing is said when it has not, nor
/// when the browser does not open (the page's address is shown to the user anyway).
pub fn open_page(url: &str) {
    let Some((program, words)) = here().browser.split_first() else { return };
    let quiet = Stdio::null;
    if let Ok(mut opener) = Command::new(program).args(words).arg(url).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn() {
        std::thread::spawn(move || opener.wait());
    }
}

// ---------------------------------------------------------------------------------------------- the words to listen for

/// The words worth naming to the recognizer: the folders, then the dock's apps as the agent names them (/health's
/// dock). Few on purpose: the small model loses a word in a long list (all 105 names of one desktop's menus put
/// Preview's Chinese name at 3.4% CER, where 8 words gave 1.5%), and the recognizer keeps the first words of a long
/// one.
pub fn vocabulary(named: &[String]) -> Vec<String> {
    let folders = FOLDERS.iter().flat_map(|path| lang::translations(path.rsplit('/').next().unwrap_or(path)));
    let mut out: Vec<String> = Vec::new();
    for word in folders.chain(named.iter().cloned()) {
        if !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------- processes beside this one

/// The agent's token, made the first time (its folder and the file readable by the user alone): 32 random bytes,
/// URL-safe base64. It is written whole beside the token's place and then linked there, so a start cut short leaves
/// no empty token behind; an empty one an older start left is made anew (read as it was, the token was empty for
/// good, and an agent with an empty token checks none). Two starts at once take whichever token was linked first.
pub fn token(path: &Path) -> io::Result<String> {
    let kept = kept_token(path)?;
    if !kept.is_empty() {
        return Ok(kept);
    }
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        places::private_folder(folder)?;
    }
    let mut bytes = [0u8; 32];
    getrandom(&mut bytes)?;
    let text = base64(&bytes).replace('+', "-").replace('/', "_").trim_end_matches('=').to_string();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let fresh = path.with_file_name(format!("{name}.{}.new", std::process::id()));
    {
        let mut open = OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut f = open.open(&fresh)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    let placed = if path.exists() {
        fs::rename(&fresh, path)                        // an empty one: replaced whole
    } else {
        match fs::hard_link(&fresh, path) {
            Ok(()) => fs::remove_file(&fresh),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => fs::remove_file(&fresh),   // another start's came first
            Err(_) => fs::rename(&fresh, path),         // a file system with no links
        }
    };
    if let Err(e) = placed {
        let _ = fs::remove_file(&fresh);
        return Err(e);
    }
    kept_token(path)
}

/// The token kept in a file, without the spaces around it; empty when there is no file.
fn kept_token(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text.trim().to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

fn getrandom(bytes: &mut [u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open("/dev/urandom")?.read_exact(bytes)
    }
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            #[link_name = "SystemFunction036"]
            fn rtl_gen_random(buffer: *mut u8, length: u32) -> u8;
        }
        if unsafe { rtl_gen_random(bytes.as_mut_ptr(), bytes.len() as u32) } == 0 {
            return Err(io::Error::other("no random bytes"));
        }
        Ok(())
    }
}

/// A port nothing holds now; whoever comes first may take it before the process it is meant for listens on it.
pub fn free_port() -> io::Result<u16> {
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// A process that lives as long as this one, its output in `log`, out of reach of the terminal's Ctrl-C (this process
/// stops it), with these variables besides this process's environment. Where the kernel ends a child with its parent
/// (Linux), it is the thread that started it whose end ends the child: start it from a thread that lives as long.
pub fn beside(system: &System, cmd: &[OsString], log: &Path, vars: &[(String, String)]) -> io::Result<Child> {
    let (program, args) = cmd.split_first().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no program"))?;
    if let Some(folder) = log.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(folder)?;
    }
    let out = OpenOptions::new().create(true).append(true).open(log)?;
    let mut c = Command::new(program);
    c.args(args).envs(vars.iter().map(|(k, v)| (k, v))).env(PARENT, std::process::id().to_string())
        .stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    apart(&mut c, system.apart, system.ends_children);
    c.spawn()
}

#[cfg(unix)]
fn apart(c: &mut Command, how: Apart, ends: bool) {
    use std::os::unix::process::CommandExt;
    unsafe {
        c.pre_exec(move || {
            if how == Apart::Session && libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            if ends && libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(io::Error::last_os_error());
            }
            let _ = ends;
            Ok(())
        });
    }
}

#[cfg(windows)]
fn apart(c: &mut Command, how: Apart, _ends: bool) {
    use std::os::windows::process::CommandExt;
    if let Apart::Group(flags) = how {
        c.creation_flags(flags);
    }
}

/// In a child beside started, where the kernel does not end it with its parent: a thread that ends this process once
/// that parent is gone (follow). None where there is nothing to watch.
pub fn follow_parent(system: &System, vars: &HashMap<String, String>, every: Duration) -> Option<JoinHandle<()>> {
    if system.ends_children {
        return None;
    }
    follow(vars, every)
}

/// A thread that ends this process once the process PARENT names in `vars` is gone, looking every `every`, whoever
/// started this one and named itself there: kalino the children it starts beside it, an app the kalino it starts
/// (kalino start --agent), which no kernel ends with it (parent::follow, the one rule). None where PARENT names none.
pub fn follow(vars: &HashMap<String, String>, every: Duration) -> Option<JoinHandle<()>> {
    parent::follow(vars.get(PARENT).map(String::as_str), every)
}

/// The agent, a child, asked to end (SIGTERM; on Windows the QUIT of its tray window, which takes its icon away with it:
/// signal), and ended outright when it has not within 5 s, or where it cannot be asked.
pub fn stop(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    if signal::ask(signal::QUIT, Some(child.id())).is_none() {
        let _ = child.kill();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

// ---------------------------------------------------------------------------------------------- the agent

/// How a session reaches the agent on this machine: its address, the file of its token, and that it is here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    pub computer: String,
    pub token_file: PathBuf,
    pub here: bool,
}

struct Up {
    port: u16,
    starts: u32,
    proc: Option<Child>,
    health: Json,
}

/// The agent on this desktop for as long as it is up: started with start(), stopped with stop() or when dropped.
/// stop() may come from another thread while start() waits for the agent to answer. Or one that was running already
/// (at()): an app's, which started this process; start() waits for it to answer, and nothing starts or stops it here.
pub struct Agent {
    pub log: PathBuf,
    pub token_file: PathBuf,
    system: System,
    asked: bool,                     // a port asked for by number is not swapped for another
    up: Mutex<Up>,
    stopped: AtomicBool,
    extra: Vec<(String, String)>,    // variables it is started with besides this process's and the language's
    given: Option<String>,           // the address of one running already (at)
}

impl Agent {
    /// This machine's agent, its output in `log`, on `port` (0: a free one) with the token in `token_file`.
    pub fn new(log: &Path, port: u16, token_file: &Path) -> io::Result<Agent> {
        Agent::on(here().clone(), log, port, token_file)
    }

    /// The agent of the system `system` describes.
    pub fn on(system: System, log: &Path, port: u16, token_file: &Path) -> io::Result<Agent> {
        Ok(Agent::with(system, log, if port != 0 { port } else { free_port()? }, port != 0, token_file))
    }

    /// On `port`, asked for by number or picked.
    fn with(system: System, log: &Path, port: u16, asked: bool, token_file: &Path) -> Agent {
        Agent { log: log.into(), token_file: token_file.into(), system, asked,
                up: Mutex::new(Up { port, starts: 0, proc: None, health: Json::new() }), stopped: AtomicBool::new(false),
                extra: Vec::new(), given: None }
    }

    /// The agent running already at `url` (http://host:port, or host:port; its port AGENT_PORT when it names none),
    /// reached with the token in `token_file` as it is there (its app made it): an app's, which started this process
    /// and keeps the agent running. Nothing is started for it, nor started again; `log` is kept for none.
    pub fn at(url: &str, token_file: &Path, log: &Path) -> Agent {
        let link = Link::new(url, places::AGENT_PORT, "", ASK_WITHIN);    // the address made whole
        let mut agent = Agent::with(here().clone(), log, link.port, true, token_file);
        agent.given = Some(link.url());
        agent
    }

    /// Whether it is an app's, running already (at): the app holds the window the user types to Kalino in and picks
    /// the model in, and outlives this process.
    pub fn app(&self) -> bool {
        self.given.is_some()
    }

    /// The same agent, started with these variables besides this process's environment (a display of its own).
    pub fn envs(mut self, vars: &[(&str, &str)]) -> Agent {
        self.extra.extend(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self
    }

    pub fn port(&self) -> u16 {
        self.up.lock().unwrap().port
    }

    pub fn url(&self) -> String {
        match &self.given {
            Some(url) => url.clone(),
            None => format!("http://127.0.0.1:{}", self.port()),
        }
    }

    /// What /health said last.
    pub fn health(&self) -> Json {
        self.up.lock().unwrap().health.clone()
    }

    /// The process's id, once started.
    pub fn pid(&self) -> Option<u32> {
        self.up.lock().unwrap().proc.as_ref().map(Child::id)
    }

    /// How the process ended (its exit code, -1 for a signal); None while it runs or before it starts.
    pub fn ended(&self) -> Option<i32> {
        let mut up = self.up.lock().unwrap();
        match up.proc.as_mut()?.try_wait() {
            Ok(Some(status)) => Some(exit_code(status)),
            _ => None,
        }
    }

    /// The languages file, written where the run keeps its records, for an agent that reads it from a file.
    fn texts(&self) -> PathBuf {
        let file = self.log.with_file_name("languages.json");
        if fs::read_to_string(&file).map_or(true, |had| had != lang::TEXT) {
            let _ = fs::write(&file, lang::TEXT);
        }
        file
    }

    fn vars(&self) -> Vec<(String, String)> {
        let mut vars: Vec<(String, String)> = lang::agent_env(&self.texts()).into_iter().map(|(k, v)| (k.to_string(), v))
            .collect();
        vars.extend(self.extra.iter().cloned());
        vars
    }

    /// Starts the agent's process, to listen on the port.
    fn begin(&self, up: &mut Up) -> Result<(), String> {
        up.starts = up.starts.saturating_sub(1);
        let did_not = |e: &dyn std::fmt::Display| format!("{}\n{e}", lang::tr(DID_NOT_START, &[]));
        let Some(program) = self.system.agent() else {
            let named = self.system.agents.first().map(|p| p.display().to_string()).unwrap_or_default();
            return Err(did_not(&format!("no such program: {named}")));
        };
        let cmd: Vec<OsString> = vec![program.into(), "--port".into(), up.port.to_string().into(),
                                      "--token-file".into(), self.token_file.clone().into()];
        // Not a program this system runs (a Mac agent on an Intel Mac), or taken away.
        up.proc = Some(beside(&self.system, &cmd, &self.log, &self.vars()).map_err(|e| did_not(&e))?);
        Ok(())
    }

    /// The token every request carries: made the first time for an agent this process starts (token), and as it is in
    /// its file for one running already, whose app made it (none when there is no file).
    pub fn key(&self) -> io::Result<String> {
        if self.app() { kept_token(&self.token_file) } else { token(&self.token_file) }
    }

    /// The link a question to the agent goes by.
    fn link(&self) -> Result<Link, Fault> {
        Ok(Link::new(&self.url(), self.port(), &self.key()?, ASK_WITHIN))
    }

    /// What the agent answers on one of its routes that take no body (the agents' route).
    pub fn ask(&self, on: &'static str) -> Result<Json, Fault> {
        let (method, path) = route::parts(on);
        self.link()?.once(method, path, None, ASK_WITHIN)?.json()
    }

    /// A message for what the agent shows (POST /show, one a call: the core's messages to its window, as
    /// protocol/schema.json defines them).
    pub fn show(&self, what: &serde_json::Value) -> Result<(), Fault> {
        let (method, path) = route::parts(route::SHOW);
        self.link()?.once(method, path, Some(what), ASK_WITHIN).map(|_| ())
    }

    /// Wait for /health. On Wayland allow time for a single portal prompt. Elsewhere retry early exits on
    /// another free port unless a specific port was requested or the agent was stopped.
    pub fn start(&self) -> Result<(), String> {
        if self.app() {
            return self.reached();
        }
        // A new process would open another consent dialog, even after an explicit cancellation.
        let portal = self.system.platform == "Linux" && kalino_wire::wire::wayland_here();
        token(&self.token_file).map_err(|e| format!("{}\n{e}", lang::tr(DID_NOT_START, &[])))?;
        {
            let mut up = self.up.lock().unwrap();
            up.starts = if self.asked || portal { 1 } else { STARTS };
            self.begin(&mut up)?;
        }
        let timeout = if portal {
            Duration::from_secs(if kalino_wire::wire::separate_wayland_grants() { 270 } else { 150 })
        } else {
            UP_WITHIN
        };
        let deadline = Instant::now() + timeout;
        loop {
            match self.ask(route::HEALTH) {
                Ok(health) => {
                    self.up.lock().unwrap().health = health;
                    return Ok(());
                }
                Err(_) => {
                    let mut up = self.up.lock().unwrap();
                    let ended = up.proc.as_mut().map_or(true, |p| !matches!(p.try_wait(), Ok(None)));
                    if ended && up.starts > 0 && !self.stopped.load(Ordering::SeqCst) {
                        up.port = free_port().map_err(|e| e.to_string())?;
                        self.begin(&mut up)?;
                    } else if ended || Instant::now() > deadline {
                        if let Some(p) = up.proc.as_mut() {
                            stop(p);
                        }
                        return Err(format!("{}\n{}", lang::tr(DID_NOT_START, &[]), self.log_tail()));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// One running already (at), until it answers /health, at most UP_WITHIN, or it is stopped meanwhile: its health
    /// kept. One that does not take its token says so at once, the token's file named (asking it again changes
    /// nothing).
    fn reached(&self) -> Result<(), String> {
        let deadline = Instant::now() + UP_WITHIN;
        loop {
            match self.ask(route::HEALTH) {
                Ok(health) => {
                    self.up.lock().unwrap().health = health;
                    return Ok(());
                }
                Err(e @ (Fault::Token | Fault::Refused)) => return Err(format!("{e}: {}", self.token_file.display())),
                Err(e) if Instant::now() > deadline || self.stopped.load(Ordering::SeqCst) => return Err(e.to_string()),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    /// The end of the agent's log, as much as is said when it did not start.
    pub fn log_tail(&self) -> String {
        let text = fs::read(&self.log).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let n = text.chars().count();
        text.chars().skip(n.saturating_sub(LOG_TAIL)).collect()
    }

    /// The agent stopped and started anew: one that came up without a permission stays without it. One running
    /// already is asked again how it is (its app starts it anew when it has to).
    pub fn again(&self) -> Result<(), String> {
        if let Some(p) = self.up.lock().unwrap().proc.as_mut() {
            stop(p);
        }
        self.start()
    }

    /// Those of these permissions (key, the name /health gives it) that a new process of the agent finds granted (its
    /// --check prints a line for each): one already running keeps the answer it got at first for some. Of one running
    /// already (at), those its /health no longer names missing: there is no process of it to start here.
    pub fn granted(&self, names: &[(&str, &str)]) -> HashSet<String> {
        if self.app() {
            let Ok(health) = self.ask(route::HEALTH) else { return HashSet::new() };
            let missing = health.get("missing").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
            return names.iter().map(|(key, _)| key.to_string())
                .filter(|key| !missing.iter().any(|m| m.as_str() == Some(key.as_str()))).collect();
        }
        let Some(program) = self.system.agent() else {
            return HashSet::new();
        };
        let said = run_for(&program, &["--check"], &self.vars(), Duration::from_secs(10)).unwrap_or_default();
        names.iter().filter(|(_, name)| said.contains(&format!("\u{2713} {name}:"))).map(|(k, _)| k.to_string()).collect()
    }

    /// Whether the user is heard as it stands (/listen): some agents wait to be told.
    pub fn hears(&self) -> bool {
        self.ask(route::HEARS).map_or(true, |d| d.get("hears") != Some(&serde_json::Value::Bool(false)))
    }

    /// How a session reaches this agent.
    pub fn reach(&self) -> Reach {
        Reach { computer: self.url(), token_file: self.token_file.clone(), here: true }
    }

    /// Stops the agent; a start under way then fails, without starting it again.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(p) = self.up.lock().unwrap().proc.as_mut() {
            stop(p);
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How a process ended, as Python's Popen.returncode says it: its exit code, or minus the signal that ended it.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return -signal;
    }
    status.code().unwrap_or(-1)
}

/// What a program prints, run with these args and variables for at most `within`; None when it cannot run or takes
/// longer.
fn run_for(program: &Path, args: &[&str], vars: &[(String, String)], within: Duration) -> Option<String> {
    let mut child = Command::new(program).args(args).envs(vars.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = out.read_to_end(&mut said);
        said
    });
    let deadline = Instant::now() + within;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}
