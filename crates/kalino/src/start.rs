//! kalino start: from the command typed to the first words said. The agent comes up on this desktop and the
//! recognizer on this CPU, both behind the questions; what can stop the start is found out before any is asked; the
//! model is the one named, the one in use or one picked here, and is kept as soon as it is picked; then the user is
//! told where what is heard and seen goes, and the session runs until Ctrl-C. Started by an app (--agent), it lives as
//! long as the app, reads the app's window from the start, and takes the model the window has once the ears are there.

use crate::choose::{self, Chosen};
use crate::menu::{self, Providers};
use crate::prompt::{done, note, say, ticking, under_way};
use crate::providers::{api_names, capped, defined, gaps, goes_to, in_use, keep_in_use, left_out_line, model_arg, name,
                       no_provider_line, provider, provider_of, providers_file, saved, value, Cfg, SettingsError};
use crate::screen;
use crate::hearing;
use crate::session::{Begun, Engine, Options, Window};
use kalino_voice::gateway::Ears;
use kalino_base::lang::tr;
use kalino_base::{locks, places, py};
use kalino_desktop::agent::{lacks, AgentDesktop, Options as Reach};
use kalino_desktop::drive::Desktop;
use kalino_desktop::own;
use kalino_models::chatgpt;
use kalino_models::spend::{cap_of, Ledger};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What the user hears once Kalino was quit from its menu.
fn quit_line() -> String {
    tr("Kalino was quit from its menu; stopped.", &[])
}

/// The records of the sessions, a folder each, named by when it began: where the setting records says.
pub fn runs() -> PathBuf {
    crate::config::records()
}

/// Days a session's record stays at all.
pub const KEEP_DAYS: u32 = 14;

/// Held while a kalino start runs: one at a time on a desktop.
pub fn start_lock() -> PathBuf {
    places::kalino().join("start.lock")
}

/// The start lock, held until the file goes, its folder made first: an error of kind WouldBlock when another kalino
/// start holds it, and any other when it cannot be held at all (a folder that may not be written, a folder where its
/// file should be).
fn hold_start() -> std::io::Result<fs::File> {
    let lock = start_lock();
    if let Some(folder) = lock.parent() {
        places::private_folder(folder)?;
    }
    locks::held(&lock, false)
}

/// What the user is told when this start does not get the start lock: that another start holds it, or why it cannot
/// be held, which no other start would help.
fn not_held(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::WouldBlock {
        return tr("Kalino is already running, one at a time: kalino stop quits it", &[]);
    }
    tr("Kalino cannot use {file} ({error}): let it write there, or set KALINO_HOME to a folder it can write.",
       &[("file", &start_lock().display().to_string()), ("error", &e.to_string())])
}

/// Whether a kalino start is under way on this desktop, in another terminal.
pub fn running() -> bool {
    matches!(hold_start(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// How long kalino stop waits for the Kalino running to end.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// kalino stop: the Kalino running on this desktop (the process its start lock names) quit. Where the app runs it
/// (its parent is the app's agent, kalino-agent), the app quits, its window and menu with it, and its core ends with
/// it; else the core stops as Ctrl-C stops it, and its agent with it. Ok(false) where none runs; why not where it did
/// not end.
pub fn stop_running() -> Result<bool, String> {
    if !running() {
        return Ok(false);
    }
    match agent_asked_to_quit() {
        // on Windows: the agent asked to quit; a core that has not ended with it in QUIT_WAIT (one still starting, or
        // one from before 0.2.3, whose agent takes no quit) is ended outright, found as the agent's parent
        Some(agent) => {
            let until = std::time::Instant::now() + QUIT_WAIT;
            while running() && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
            }
            if running() {
                if let Some(core) = core_of(agent) {
                    stop_process(core).map_err(|e| tr("Kalino could not be stopped ({why})", &[("why", &e.to_string())]))?;
                }
            }
        }
        None => {
            let core: u32 = fs::read_to_string(start_lock()).ok().and_then(|t| t.trim().parse().ok())
                .ok_or_else(|| tr("The Kalino running does not say which process it is (an earlier version): quit it \
                                   from its menu", &[]))?;
            stop_process(core).map_err(|e| tr("Kalino could not be stopped ({why})", &[("why", &e.to_string())]))?;
        }
    }
    let until = std::time::Instant::now() + STOP_WAIT;
    while running() {
        if std::time::Instant::now() > until {
            return Err(tr("Kalino did not stop within {seconds} seconds", &[("seconds", &STOP_WAIT.as_secs().to_string())]));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(true)
}

/// The core `core` stopped: its app quit where its parent is one (TERM), else the core as Ctrl-C does (INT).
#[cfg(unix)]
fn stop_process(core: u32) -> std::io::Result<()> {
    let ps = |field: &str, pid: u32| std::process::Command::new("ps").args(["-o", &format!("{field}="), "-p", &pid.to_string()])
        .output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let parent: u32 = ps("ppid", core).parse().unwrap_or(0);
    let app = parent > 1 && Path::new(&ps("comm", parent)).file_name().is_some_and(|n| n == "kalino-agent");
    let (pid, signal) = if app { (parent, "-TERM") } else { (core, "-INT") };
    let status = std::process::Command::new("kill").args([signal, &pid.to_string()]).status()?;
    if status.success() { Ok(()) } else { Err(std::io::Error::other(format!("kill {signal} {pid}: {status}"))) }
}

/// Seconds a core is given to end with its agent once the agent is asked to quit (Windows), before it is ended outright.
const QUIT_WAIT: Duration = Duration::from_secs(4);

/// On Windows the agent of the Kalino running asked to quit, as its menu's Quit does (signal), which takes its icon out
/// of the tray and ends the core with it: the agent's process id where one was asked (a core there holds its start lock
/// so that nobody reads the process it names in it). None elsewhere.
fn agent_asked_to_quit() -> Option<u32> {
    if cfg!(windows) { kalino_wire::signal::ask(kalino_wire::signal::QUIT, None) } else { None }
}

/// The core that started the agent `agent`: the agent's parent, where that is a kalino.exe.
#[cfg(windows)]
fn core_of(agent: u32) -> Option<u32> {
    #[repr(C)]
    struct Entry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(snapshot: isize, entry: *mut Entry) -> i32;
        fn Process32NextW(snapshot: isize, entry: *mut Entry) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const PROCESSES: u32 = 0x2;
    let snapshot = unsafe { CreateToolhelp32Snapshot(PROCESSES, 0) };
    if snapshot == -1 {
        return None;
    }
    let mut all: Vec<(u32, u32, String)> = Vec::new();
    let mut e: Entry = unsafe { std::mem::zeroed() };
    e.size = std::mem::size_of::<Entry>() as u32;
    let mut more = unsafe { Process32FirstW(snapshot, &mut e) } != 0;
    while more {
        let end = e.exe.iter().position(|&c| c == 0).unwrap_or(e.exe.len());
        all.push((e.pid, e.parent, String::from_utf16_lossy(&e.exe[..end])));
        more = unsafe { Process32NextW(snapshot, &mut e) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    let parent = all.iter().find(|(pid, ..)| *pid == agent).map(|(_, parent, _)| *parent)?;
    all.iter().find(|(pid, _, exe)| *pid == parent && exe.eq_ignore_ascii_case("kalino.exe")).map(|(pid, ..)| *pid)
}

/// None elsewhere: an agent there is not asked to quit (agent_asked_to_quit).
#[cfg(not(windows))]
fn core_of(_agent: u32) -> Option<u32> {
    None
}

/// The core `core` stopped, and what it started with it (its agent), ended outright: an agent from before 0.2.3 takes
/// no quit (agent_asked_to_quit).
#[cfg(windows)]
fn stop_process(core: u32) -> std::io::Result<()> {
    let status = std::process::Command::new("taskkill").args(["/PID", &core.to_string(), "/T", "/F"]).status()?;
    if status.success() { Ok(()) } else { Err(std::io::Error::other(format!("taskkill {core}: {status}"))) }
}

/// A session as kalino start has it: it plans while the screen still settles, thinks a bounded while, lasts a day,
/// goes over to the model that kalino login picks meanwhile, and shows the user a conversation. ahead: as early model
/// asks, when the user picks it (--early model).
///
/// The bounded while: a Qwen on the user's server thinks 256 tokens at most, its server ending the thinking
/// (think_cap); DeepSeek 1024, its reply cut off there and asked for again without thinking (api_think_cap). The
/// second request is what a cut costs, so DeepSeek's cap is set for its long tail alone: about one in twenty of its
/// thinking steps in Realtime-Bench's runs thinks past 1024 tokens, and at 256 most of the steps cut took longer than
/// thinking to the end would have. --think-cap sets both.
///
/// Its steps: those of one reply without the screen coming to rest before each where none is needed (blind), up to the
/// setting steps in one act call (act_most, 30 unless the user chooses; 12 until 12-27, when 8 of 558 replies on the
/// Mac had reached it: a long sum on a calculator, points of a path in Photopea; 15 until 12-28), a reply's actions
/// running once it is read whole, so that its first step
/// looks early and goes blind as 0.2.0's did. Read as it was written (stream_acts, the default until 12-25), DeepSeek's
/// actions come at its reply's end, so little was gained, and the first step lost its early look and its blind.
/// --stream-acts turns that on, --no-blind the blind off (cli's START_OFF), --act-most sets the most.
pub fn start_session() -> Options {
    Options { look: true, jpeg: true, think_cap: 256, api_think_cap: 1024, stream_acts: false, blind: true,
              act_most: crate::config::steps(), timeout: 86400.0, follow: true, conversation: true, ahead: 1, hold: 0.5,
              effort: crate::config::effort(), fast: crate::config::fast(), ..Options::default() }
}

/// What kalino is asked for on its command line: a model for this time, how it is set up, the agent already running
/// to use (an app's: `agent`, its address; none, one is started) and the file of the agent's token, and the session
/// itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub api: String,
    pub model: String,
    pub model_url: String,
    pub key_file: String,
    pub no_mic: bool,
    pub threads: i64,
    pub port: i64,
    pub out: String,
    pub agent: String,
    pub agent_token_file: String,
    pub settled: bool,                   // the model has just been picked and said, by kalino login
    pub session: Options,
}

impl Default for Asked {
    fn default() -> Asked {
        Asked { api: String::new(), model: String::new(), model_url: String::new(), key_file: String::new(),
                no_mic: false, threads: 4, port: 0, out: String::new(), agent: String::new(),
                agent_token_file: String::new(), settled: false, session: start_session() }
    }
}

impl Asked {
    pub fn names_a_model(&self) -> bool {
        !self.api.is_empty() || !self.model.is_empty() || !self.model_url.is_empty()
    }

    /// Whether an app started kalino, its agent running already (--agent): the app's window is where the user types
    /// to Kalino and picks the model.
    pub fn by_app(&self) -> bool {
        !self.agent.is_empty()
    }

    /// The file of the agent's token: the one given, else the one Kalino keeps (places::agent_token).
    pub fn token_file(&self) -> PathBuf {
        if self.agent_token_file.is_empty() { places::agent_token() } else { PathBuf::from(&self.agent_token_file) }
    }
}

/// How a session's folder is named: when it began.
pub const NAMED: &str = "%Y%m%d-%H%M%S";
/// The sessions, the latest, whose screenshots stay on disk.
pub const KEEP_SHOTS: usize = 3;
/// Seconds with no more of the permissions after which the user is told what else to do.
pub const STILL_MISSING: f64 = 30.0;

/// Seconds between two looks at whether the app that started kalino (KALINO_PARENT) is there still.
pub const PARENT_EVERY: f64 = 1.0;

/// This desktop, a model and (by the engine) its microphone in one go, then the session until Ctrl-C. One at a time: a
/// second would drive the same screen and answer the same key. What this desktop needs for an agent to run on it is
/// not asked when an app's agent runs already; started by an app, kalino ends once that app is gone (own::follow: the
/// app names itself in KALINO_PARENT), letting go of the start lock with the rest.
/// Whether this start is plain kalino in a Mac's terminal (`args`, those after the program's name: none), which opens
/// Kalino.app in place of running here: the app's window is where Kalino works, and the Mac's permissions are then the
/// app's alone, given once (a start here would have them be the terminal's). A request, an option or a command runs
/// here as before (a bench's kalino "...", --no-mic, kalino login, kalino start), and so does a start by the app.
pub fn opens_the_app(args: &[String], os: &str, by_app: bool) -> bool {
    os == "macos" && !by_app && args.is_empty()
}

/// Kalino.app put in place (its agent's --place-app, as the installer does: the newest beside this program, run by it)
/// and opened; false where either fails (no app beside this program, no desktop to open it on: a login over ssh), and
/// kalino runs here then.
fn open_the_app() -> bool {
    let Some(agent) = own::here().agent() else {
        return false;
    };
    let mut place = std::process::Command::new(&agent);
    place.arg("--place-app");
    place.arg("--core").arg(crate::update::program());
    let quiet = |c: &mut std::process::Command| c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .status().is_ok_and(|s| s.success());
    quiet(&mut place) && quiet(std::process::Command::new("open").args(["-b", own::MAC_APP]))
}

/// Kalino put among a Linux desktop's applications where an install that ran no installer (uv's, pipx's) has it
/// nowhere yet: the installer it carries makes the entry (KALINO_ENTRY) and says so, which is said here in the user's
/// language; nothing where the entry is there already. A Mac's app is put in place by its agent (open_the_app).
fn among_applications() {
    if std::env::consts::OS != "linux" {
        return;
    }
    let (Some(agent), Some(installer)) = (own::here().agent(), crate::update::installer(&crate::update::program()))
    else {
        return;
    };
    let Some(folder) = agent.parent() else { return };
    let quiet = std::process::Stdio::null;
    let made = std::process::Command::new("sh").arg(&installer).env("KALINO_ENTRY", folder)
        .stdin(quiet()).stderr(quiet()).output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());
    if made {
        say(&tr("Kalino is among your applications: open it there", &[]));
    }
}

pub fn start(asked: &Asked, engine: &dyn Engine) -> Result<i32, SettingsError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if opens_the_app(&args, std::env::consts::OS, asked.by_app()) && open_the_app() {
        say(&tr("Kalino is open in its window", &[]));
        return Ok(0);
    }
    if !asked.by_app() {
        among_applications();
    }
    let vars: std::collections::HashMap<String, String> = std::env::vars().collect();
    let _following = asked.by_app().then(|| own::follow(&vars, Duration::from_secs_f64(PARENT_EVERY))).flatten();
    let trouble = if asked.by_app() { Vec::new() } else { own::problems() };
    if !trouble.is_empty() {
        say(&trouble.join("\n"));
        return Ok(2);
    }
    let mut held = match hold_start() {
        Ok(f) => f,
        Err(e) => {
            say(&not_held(&e));
            return Ok(2);
        }
    };
    {
        use std::io::Write;                       // which process holds it, for kalino stop
        let _ = held.set_len(0).and_then(|_| writeln!(held, "{}", std::process::id()));
    }
    let _held = held;
    started(asked, engine)
}

fn started(asked: &Asked, engine: &dyn Engine) -> Result<i32, SettingsError> {
    let key = if asked.key_file.is_empty() {
        String::new()
    } else {
        let read = fs::read_to_string(&asked.key_file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        match read.as_ref().and_then(|v| v.get("key")).filter(|k| !k.is_null()) {
            Some(k) => py::str_of(k).trim().to_string(),
            None => {
                say(&tr("--key-file takes a JSON file with a key field, such as {example}; {file} is not one",
                        &[("example", "{\"key\": \"…\"}"), ("file", &asked.key_file)]));
                return Ok(2);
            }
        }
    };
    let names = api_names(&providers_file())?;    // read now: a settings file that cannot be is said before anything
    if !asked.api.is_empty() && !names.contains(&asked.api) {
        say(&no_provider_line(&asked.api, &names));
        return Ok(2);
    }
    if asked.no_mic && untyped(&asked.session.text, asked.by_app()) {
        return Ok(2);
    }
    let missing = if asked.no_mic { String::new() } else { hearing::missing() };
    if !missing.is_empty() {
        say(&missing);
        return Ok(2);
    }
    let out = if asked.out.is_empty() { new_run(&runs()) } else { PathBuf::from(&asked.out) };
    let _ = fs::create_dir_all(&out);
    let agent = if asked.by_app() {
        Arc::new(own::Agent::at(&asked.agent, &asked.token_file(), &out.join(kalino_wire::folder::AGENT_LOG)))
    } else {
        match own::Agent::new(&out.join(kalino_wire::folder::AGENT_LOG), asked.port as u16, &asked.token_file()) {
            Ok(a) => Arc::new(a.envs(&agent_vars(asked))),
            Err(e) => {
                say(&e.to_string());
                return Ok(2);
            }
        }
    };
    behind(asked, &key, &out, agent, engine)
}

/// What the agent is started with besides this process's environment: in a typed session, that it is one, so it asks
/// the user for no microphone (own::TYPED_ONLY).
fn agent_vars(asked: &Asked) -> Vec<(&'static str, &'static str)> {
    if asked.no_mic { vec![own::TYPED_ONLY] } else { Vec::new() }
}

/// The start once its agent is made: the agent comes up behind (an app's is waited for), and the ears load behind
/// unless typing only (from the cache at once, their models fetched first once the agent says a microphone is there),
/// both while the model is picked; then the session. However it ends, the agent is stopped, the ears let go, and an
/// app's window read no more.
fn behind(asked: &Asked, key: &str, out: &Path, agent: Arc<own::Agent>, engine: &dyn Engine)
          -> Result<i32, SettingsError> {
    let starting = agent.clone();
    let up = Behind::start("start-behind", move || starting.start().map_err(|why| if starting.app() {
        tr("Kalino's agent at {url} does not answer: {error}", &[("url", &starting.url()), ("error", &why)])
    } else {
        why
    }));
    let ears = (!asked.no_mic).then(|| Loading::start(asked.threads.max(1) as usize));
    let over = Arc::new(AtomicBool::new(false));
    let code = with_agent(asked, key, out, &agent, &up, ears.as_ref(), &over, engine);
    over.store(true, Ordering::SeqCst);
    agent.stop();
    up.finished(Duration::from_secs(30));        // one that came up after it was stopped: stopped now
    agent.stop();
    up.end();
    if let Some(ears) = ears {
        ears.end();
    }
    code
}

/// The ears loading behind (hearing::load), and what the start and they tell each other: how far their models'
/// download is, and whether they are wanted.
struct Loading {
    behind: Behind<Arc<Ears>>,
    coming: Arc<hearing::Coming>,
    wanted: Arc<hearing::Wanted>,
}

impl Loading {
    /// Begun at once: what the cache has is loaded meanwhile; what it lacks is fetched once they are wanted.
    fn start(threads: usize) -> Loading {
        let (coming, wanted) = (Arc::new(hearing::Coming::default()), Arc::new(hearing::Wanted::default()));
        let (told, asked) = (coming.clone(), wanted.clone());
        Loading { behind: Behind::start("ears-behind", move || hearing::load(threads, &told, &asked)), coming, wanted }
    }

    /// Not wanted: nothing more of their models is fetched, what was loaded goes now, and the thread ends once the
    /// part under way is done.
    fn let_go(&self) {
        self.wanted.say(false);
        self.behind.let_go();
    }

    /// Not wanted, as the start ends: let go, and their thread ended here where its work is over (Behind::end).
    fn end(&self) {
        self.wanted.say(false);
        self.behind.end();
    }

    /// Wanted: their models are fetched now where the cache lacks them, the download shown in the agent's window as it
    /// goes until the Shown given back goes.
    fn wanted(&self, agent: &Arc<own::Agent>) -> Shown {
        self.wanted.say(true);
        Shown::start(agent.clone(), self.coming.clone())
    }
}

/// The voice models fetched again where the cache lacks them, as the window asks once their download failed (retry),
/// the download shown in the agent's window as at the start (Shown); Ok once they are all here.
pub fn fetch_again(agent: &Arc<own::Agent>) -> Result<(), String> {
    let coming = Arc::new(hearing::Coming::default());
    let _shown = Shown::start(agent.clone(), coming.clone());
    hearing::fetch_ears(&coming)
}

/// The window of the app that started kalino, read from now on (menu::read), until `over`: what is picked and set up
/// there while the start goes on (the permissions, the voice models' download) is kept for the session, whose menu it
/// becomes (Begun's window), and what is typed there is kept for its run. It fetches the voice models again when asked.
/// None (and why, said) when the agent cannot be asked.
fn window(agent: &Arc<own::Agent>, out: &Path, over: &Arc<AtomicBool>) -> Result<Option<Window>, SettingsError> {
    let shots = out.join("shots");
    let desk = match agent.key().and_then(|token| AgentDesktop::new(&agent.url(), &shots,
                                                                    Reach { token, here: true, ..Reach::default() })) {
        Ok(desk) => desk,
        Err(e) => {
            say(&e.to_string());
            return Ok(None);
        }
    };
    let _ = desk.health();                      // the routes it serves
    let store = providers_file();
    let fetching = agent.clone();
    let menu = Providers::early(menu::served(&store, Box::new(|line: &str| say(line))), &store, &chatgpt::store(),
                                Box::new(|line: &str| say(line)))?
        .on(Arc::new(desk)).retry(Arc::new(move || fetch_again(&fetching)));
    let window: Window = Arc::new(Mutex::new(menu));
    menu::read(window.clone(), over.clone());
    Ok(Some(window))
}

/// Seconds at least between two words to the agent's window on how far the voice models' download is.
pub const SHOWN_EVERY: f64 = 0.5;

/// The voice models' download shown in the agent's window as it goes (hearing's Coming::message), on a thread of its
/// own: how far it is, at most every SHOWN_EVERY seconds while it runs and only when that changed, then once how it
/// ended (done, or failed and why). Nothing while nothing has to come. Once this goes, an end not said yet is said, and
/// the thread ends; the terminal's own lines on the download are the start's, as before.
struct Shown {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Shown {
    fn start(agent: Arc<own::Agent>, coming: Arc<hearing::Coming>) -> Shown {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new().name("download-shown".into()).spawn(move || {
            let mut said = Value::Null;
            let mut show = |ending: bool| -> bool {
                let over = coming.ended();        // read first: the message then is that end, or the same
                if let Some(now) = coming.message().filter(|now| *now != said && (over || !ending)) {
                    let _ = agent.show(&now);     // one missed is no harm: the next carries all of it
                    said = now;
                }
                over
            };
            while !show(false) {
                if !matches!(stopped.recv_timeout(Duration::from_secs_f64(SHOWN_EVERY)),
                             Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                    show(true);
                    return;
                }
            }
        }).ok();
        Shown { stop: Some(stop), thread }
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The start once the agent is under way: the agent first, since what it finds missing is to be said before anything
/// is asked; then the model; then the engine, with the agent and the model. With no microphone it goes on typed, as
/// kalino --no-mic does, until the next start; the ears loading behind are let go, nothing of their models fetched.
/// The voice models' download is shown in the agent's window too, until the ears are there or not (Shown). Started by
/// an app, its window is read from here on (window), and the model is the one in use once the ears are there, as the
/// window has it by then; in a terminal it is picked before, while they load.
#[allow(clippy::too_many_arguments)]
fn with_agent(asked: &Asked, key: &str, out: &Path, agent: &Arc<own::Agent>, up: &Behind<()>, ears: Option<&Loading>,
              over: &Arc<AtomicBool>, engine: &dyn Engine) -> Result<i32, SettingsError> {
    let connecting = if !agent.app() && kalino_wire::wire::wayland_here() {
        tr(kalino_wire::wire::wayland_prompt(), &[])
    } else {
        tr("Connecting to the screen, mouse and keyboard", &[])
    };
    if let Err(why) = up.wait(&|| connecting.clone(), &String::new, &Vec::new) {
        say(&why);
        return Ok(2);
    }
    if agent.health().get("session").and_then(Value::as_str) == Some("wayland") {
        say(&tr("Wayland cannot detect global Esc or manual input. To stop, use Stop in Kalino or end desktop sharing.", &[]));
    }
    let window = if asked.by_app() {
        let Some(window) = window(agent, out, over)? else { return Ok(2) };
        Some(window)
    } else {
        None
    };
    let mut ears = ears;
    let mut shown = None;
    if let Some(loading) = ears {
        if agent.health().get("mic").is_some_and(py::truthy) {
            shown = Some(loading.wanted(agent));
        } else {
            say(&tr(own::here().recorder, &[]));
            loading.let_go();
            if untyped(&asked.session.text, asked.by_app()) {
                return Ok(2);
            }
            ears = None;
        }
    }
    let mut voice = ears.is_some();
    if let Err(why) = permitted(agent, voice) {
        say(&why);
        return Ok(2);
    }
    done(&tr("Connected to the screen, mouse and keyboard", &[]), Some(up.seconds()));
    let picked = if asked.by_app() {
        None
    } else {
        let Some(picked) = model(asked, key, agent, out)? else { return Ok(2) };
        Some(picked)
    };
    let ears = match ears {
        Some(loading) => {
            let coming = &loading.coming;
            let label = || if coming.now().is_none() { tr("Loading speech recognition", &[]) }
                           else { tr("Getting the voice models (once)", &[]) };
            let loaded = loading.behind.wait(&label, &|| hearing::far(coming.now()), &|| coming.news());
            drop(shown);                            // how the download ended, said in the window first
            match loaded {
                Ok(ears) => {
                    done(&tr("Speech recognition is ready, on this computer", &[]), Some(loading.behind.seconds()));
                    Some(ears)
                }
                Err(why) => {                       // the session goes on typed, as with no microphone found
                    say(&why);
                    if untyped(&asked.session.text, asked.by_app()) {
                        return Ok(2);
                    }
                    say(&tr(NO_EARS_NOW, &[]));
                    voice = false;
                    None
                }
            }
        }
        None => None,
    };
    let picked = match picked {
        Some(picked) => picked,
        None => {
            let Some(picked) = model(asked, key, agent, out)? else { return Ok(2) };
            picked
        }
    };
    let (kind, cfg, mut session) = picked;
    if ears.is_some() {
        session.mic = agent.url();
        let dock: Vec<String> = agent.health().get("dock").and_then(Value::as_array).into_iter().flatten()
            .map(py::str_of).collect();
        session.hotwords = own::vocabulary(&dock);
    }
    Ok(engine.start(Begun { session, agent: agent.clone(), kind, cfg, voice, ears, window }))
}

/// The model the session begins with, and the session made for it on this agent: the one the command line names, else
/// the one in use (usual), kept in use unless named for this time only. None (and why) where there is none to begin
/// with and none can be picked later.
fn model(asked: &Asked, key: &str, agent: &own::Agent, out: &Path)
         -> Result<Option<(String, Cfg, Options)>, SettingsError> {
    let chosen = if asked.names_a_model() { named(asked, key)? } else { usual(asked.settled, asked.by_app())? };
    let Some((kind, cfg)) = chosen else { return Ok(None) };
    let store = providers_file();
    if !kind.is_empty() {
        let need = gaps(&kind, &cfg, &chatgpt::store(), &store)?;
        if !need.is_empty() {
            say(&choose::needs(&kind, &cfg, &need)?);
            return Ok(None);
        }
    }
    if !kind.is_empty() && asked.names_a_model() {     // this time only: what kalino starts with stays as it is
        done(&tr("Model: {name}, this time only. For every time: {command}",
                 &[("name", &name(&kind, &cfg, &store)?), ("command", &choose::for_good(&kind, &cfg)?)]), None);
    } else if !kind.is_empty() {                        // kept now, whatever comes after: not asked for again
        keep_in_use(&kind, &cfg, &store, &|line| screen::print(line))?;
    }
    let reach = agent.reach();
    let mut session = Options { computer: reach.computer, computer_token_file: reach.token_file.display().to_string(),
                                here: reach.here, out: out.display().to_string(), pick_model: kind.is_empty(),
                                window: asked.by_app(), ..asked.session.clone() };
    if !kind.is_empty() {
        session.model = model_arg(&kind, &cfg, &store)?;
        session.key = value(&cfg, "key");
        if kind == "server" {
            session.model_url = value(&cfg, "url");
            session.terse = true;
        }
        if capped(&kind, &store)? {
            session.spend_cap = cap_of(&value(&cfg, "cap")).unwrap_or(0.0);
        }
    }
    Ok(Some((kind, cfg, session)))
}

/// What the start says when the ears it wanted did not come (their models not fetched, offline, or not loaded): the
/// session goes on typed, and the next start fetches them again. The review of 12-25: offline, with a recorder that
/// finds no sound card, the start ended before the task it was given.
const NO_EARS_NOW: &str = "Speech recognition is not here this time: type what to do for now.";

/// Whether a start that only reads what is typed has nothing to read: off a terminal, with nothing put after the
/// command (`text`; said so), and no window of an app's to type in (`window`: an app started it).
pub fn untyped(text: &str, window: bool) -> bool {
    if !text.is_empty() || window || screen::input_tty() {
        return false;
    }
    say(&tr("Typing only: put what to do after it: kalino --no-mic \"open the calculator\"", &[]));
    true
}

/// Whether the start may ask the user something in the terminal: its input and its output are both one. An app that
/// starts kalino gives it neither, and nothing is asked: what is missing is picked in its window.
pub fn asks_here() -> bool {
    screen::input_tty() && screen::tty()
}

/// The model the command line names, over its kept settings; None (and why) when that is not one to use.
fn named(asked: &Asked, key: &str) -> Chosen {
    if !asked.api.is_empty() {                  // an API: its key kept, else its environment's, else asked for
        return choose::api(&asked.api, &asked.model, asks_here(), false);
    }
    let url = if asked.model_url.is_empty() { String::new() } else { choose::address(&asked.model_url) };
    let store = providers_file();
    if !asked.model.is_empty() {
        let (kind, own_model) = provider_of(&asked.model, &store)?;
        let mut cfg = saved(&kind, &store)?;
        for (k, v) in [("model", own_model), ("url", if kind == "server" { url.clone() } else { String::new() }),
                       ("key", key.to_string())] {
            if !v.is_empty() {
                cfg.insert(k.into(), json!(v));
            }
        }
        return Ok(Some((kind, cfg)));
    }
    let key = if key.is_empty() { choose::server_key(&url)? } else { key.to_string() };
    let chosen = choose::local_server(Some(&[url]), &key);
    if chosen.is_none() {
        say(&tr("No model answers at {url} (its key: --key-file)", &[("url", &asked.model_url)]));
    }
    Ok(chosen)
}

/// The model kalino starts with: the one in use (said, unless `quiet`), else one picked here (else, where nothing is
/// asked, a server found on this computer). Kind "" when none is and the agent's menu, or the `window` of the app that
/// started kalino, can pick one later; None when neither can.
fn usual(quiet: bool, window: bool) -> Chosen {
    let store = providers_file();
    for said in defined(&store)?.1 {
        say(&left_out_line(&store, &said));
    }
    let mut chosen = in_use(&store, &chatgpt::store())?;
    if let Some((kind, cfg)) = chosen.clone().filter(|(kind, _)| kind == "server") {
        let now = choose::following(&cfg);          // the model is the server's to say: the one it serves now
        if now.is_none() {                          // stopped since: asked again, as when nothing was picked
            say(&tr("The server used last time does not answer: {url}", &[("url", &value(&cfg, "url"))]));
        }
        chosen = now.map(|c| (kind, c));
    }
    if let Some((kind, cfg)) = &chosen {
        if !quiet {
            done(&tr("Model: {name}, as last time (kalino login changes it)", &[("name", &name(kind, cfg, &store)?)]), None);
        }
        return Ok(chosen);
    }
    let (terminal, menu) = (asks_here(), own::here().menu);
    let chosen = if terminal { choose::setup()? } else { choose::local_server(None, "") };
    if let Some((kind, cfg)) = &chosen {
        done(&tr("Model: {name}, remembered (kalino login changes it)", &[("name", &name(kind, cfg, &store)?)]), None);
    } else if !menu.is_empty() || window {
        return Ok(Some((String::new(), Cfg::new())));
    } else if terminal {
        say(&tr("Nothing picked", &[]));
    } else {
        choose::no_model();
    }
    Ok(chosen)
}

/// Waits while the user grants what the system asks them for (a Mac's four): looked at every second by a new process
/// of the agent, as a running one never sees some of them granted, and each ticked once it is there. Then the agent
/// is started anew, so that it begins with them all. Why it stopped, when the agent was quit meanwhile. An app's agent
/// is asked itself (own::Agent::granted), and its app starts it anew when it has to.
fn permitted(agent: &own::Agent, voice: bool) -> Result<(), String> {
    if lacks(&agent.health(), voice).is_empty() {
        return Ok(());
    }
    say(&format!("\n{}\n{}\n", tr("Kalino needs these permissions for the terminal you are using.", &[]),
                 tr("Turn each of them on in {where}:", &[("where", &tr(own::here().allow, &[]))])));
    loop {
        let missing = lacks(&agent.health(), voice);
        if missing.is_empty() {
            break;
        }
        let health = agent.health();
        let keys: Vec<String> = health.get("missing").and_then(Value::as_array).into_iter().flatten().map(py::str_of).collect();
        let called: Vec<String> = health.get("missing_names").and_then(Value::as_array).into_iter().flatten().map(py::str_of).collect();
        let names: Vec<(String, String)> = missing.iter().map(|p| {
            let at = keys.iter().position(|k| k == p);
            (p.clone(), at.and_then(|i| called.get(i).cloned()).unwrap_or_else(|| p.clone()))
        }).collect();
        let mut there: Vec<String> = Vec::new();
        let mut quit = false;
        let since = std::cell::Cell::new(Instant::now());    // when one of them last came
        ticking(&mut || {
            if agent.ended().is_some() {
                quit = true;
                return names.iter().map(|(_, n)| (n.clone(), true)).collect();
            }
            let pairs: Vec<(&str, &str)> = names.iter().map(|(k, n)| (k.as_str(), n.as_str())).collect();
            let came: Vec<String> = agent.granted(&pairs).into_iter().filter(|k| !there.contains(k)).collect();
            if !came.is_empty() {
                there.extend(came);
                since.set(Instant::now());
            }
            names.iter().map(|(k, n)| (n.clone(), there.contains(k))).collect()
        }, &|| if since.get().elapsed().as_secs_f64() > STILL_MISSING {
            tr("On, and still no ✓? Quit the terminal app, open it again and run kalino.", &[])
        } else {
            tr("If asked to quit the terminal, choose Later. This goes on by itself.", &[])
        }, 1.0);
        if quit {
            return Err(quit_line());
        }
        agent.again()?;
    }
    screen::print("");
    Ok(())
}

/// How a model is picked once Kalino runs, as the user is told it: in the window's settings when an app started kalino
/// (`window`); else in the agent's menu, as the system says it (its row's pick).
pub fn how_to_pick(system: &own::System, window: bool) -> &'static str {
    if window { WINDOW_PICK } else { system.pick }
}

/// How a model is picked in the window of the app that started kalino.
pub const WINDOW_PICK: &str = "open Settings in Kalino's window, then pick a model";

/// The last lines before the session, for the engine to say once speech recognition is ready: what to do now, where
/// what is heard and seen goes, what it may cost, and how to stop it. `hears`: the agent listens from the start;
/// `window`: an app started kalino, whose window is where a model is picked.
pub fn ready(kind: &str, cfg: &Cfg, voice: bool, hears: bool, text: &str, window: bool) -> Result<(), SettingsError> {
    let (store, system) = (providers_file(), own::here());
    let hears = voice && hears;
    screen::print("");
    if kind.is_empty() {
        say(&tr("No model yet: {how}.", &[("how", &tr(how_to_pick(system, window), &[]))]));
    }
    say(&if voice && !hears {
        tr("Ready. {wake}", &[("wake", &tr(system.wake, &[]))])
    } else if voice && screen::input_tty() {
        tr("Ready: just speak, or type here.", &[])
    } else if voice {
        tr("Ready: just speak.", &[])
    } else if !text.is_empty() {
        tr("On it.", &[])
    } else {
        tr("Ready.", &[])
    });
    if !kind.is_empty() {
        let where_ = goes_to(kind, cfg, &store)?;
        note(&if voice {
            tr("What it hears (people nearby too), as text, and screenshots go to {where}.", &[("where", &where_)])
        } else {
            tr("What you type and screenshots go to {where}.", &[("where", &where_)])
        });
        if capped(kind, &store)? {
            let cap = cap_of(&value(cfg, "cap")).unwrap_or(0.0);
            let prices = provider(kind, &store)?.and_then(|b| b.prices);
            let spent = Ledger::new(places::spend_in(&places::kalino(), kind), cap, prices).spent()
                .unwrap_or(0.0);
            note(&tr("Spending: ${spent} of at most ${cap} (kalino login {kind} --cap 10 changes it).",
                     &[("cap", &general(cap)), ("spent", &format!("{spent:.2}")), ("kind", kind)]));
        } else if kind != "server" && kind != "chatgpt" {
            note(&tr("What it costs, it bills you itself; there is no cap here.", &[]));
        }
    }
    note(&if !hears {
        tr("Ctrl-C quits.", &[])
    } else if !system.hush.is_empty() {
        tr("{hush} Ctrl-C quits.", &[("hush", &tr(system.hush, &[]))])
    } else {
        tr("It listens until you quit with Ctrl-C.", &[])
    });
    screen::print("");
    Ok(())
}

/// A number as Python's format(x, "g") writes it: six significant digits, no zeros at the end, an exponent past them.
pub fn general(x: f64) -> String {
    if x == 0.0 || !x.is_finite() {
        return if x.is_nan() { "nan".into() } else if x.is_infinite() { if x > 0.0 { "inf" } else { "-inf" }.into() } else { "0".into() };
    }
    let exp = x.abs().log10().floor() as i32;
    let rounded: f64 = format!("{x:.5e}").parse().unwrap_or(x);
    let exp = if rounded.abs() >= 10f64.powi(exp + 1) { exp + 1 } else { exp };
    if !(-4..6).contains(&exp) {
        let text = format!("{x:.5e}");
        let (mantissa, power) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        let power: i32 = power.parse().unwrap_or(0);
        return format!("{mantissa}e{}{:02}", if power < 0 { '-' } else { '+' }, power.abs());
    }
    let text = format!("{x:.*}", (5 - exp).max(0) as usize);
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text }
}

/// What is said when the agent ended before the session (quit from its menu, or it failed): its exit code, and the end
/// of its log; the code kalino then ends with.
pub fn agent_gone(code: i32, log: &str) -> i32 {
    if code == 0 {
        say(&quit_line());
        return 0;
    }
    let said: String = log.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
    let said = said.trim();
    let mut line = tr("Kalino's agent stopped (exit {code}); stopped too.", &[("code", &code.to_string())]);
    if !said.is_empty() {
        line = format!("{line}\n{}\n{said}", tr("Its log:", &[]));
    }
    say(&line);
    2
}

/// A new session's folder under runs, it and they readable by the user alone. What was said, typed and seen in the
/// ones before does not stay for good: their screenshots go but for the latest KEEP_SHOTS - 1 (one is written for
/// every step), and after KEEP_DAYS all of it. Called with this desktop held, so no session under way loses its own.
/// Only the sessions' own folders (named as NAMED names them) are touched: runs may be a folder of the user's (the
/// setting records), whose other folders stay as they are, and which keeps its own permissions unless made here.
pub fn new_run(runs: &Path) -> PathBuf {
    if !runs.exists() {
        let _ = fs::create_dir_all(runs);
        private(runs);
    }
    let mut older: Vec<PathBuf> = fs::read_dir(runs).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.is_dir() && !p.is_symlink() && began(p).is_some()).collect();
    older.sort();
    for d in &older {
        private(d);
    }
    for d in &older[..older.len().saturating_sub(KEEP_SHOTS - 1)] {
        let _ = fs::remove_dir_all(d.join("shots"));
    }
    let old = chrono::Local::now().timestamp() - KEEP_DAYS as i64 * 86400;
    for d in &older {
        if began(d).is_some_and(|t| t < old) {
            let _ = fs::remove_dir_all(d);
        }
    }
    let out = runs.join(chrono::Local::now().format(NAMED).to_string());
    let _ = fs::create_dir_all(&out);
    private(&out);
    out
}

/// When a session began, by its folder's name; a folder named otherwise is none of ours, and never old.
fn began(run: &Path) -> Option<i64> {
    let name = run.file_name()?.to_str()?;
    let at = chrono::NaiveDateTime::parse_from_str(name, NAMED).ok()?;
    use chrono::TimeZone;
    chrono::Local.from_local_datetime(&at).earliest().map(|t| t.timestamp())
}

#[cfg(unix)]
fn private(folder: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn private(_: &Path) {}

/// When the work behind ended and what it gave, once it has, and what is told when it has.
type Outcome<T> = Arc<(Mutex<Option<(Instant, Result<T, String>)>>, Condvar)>;

/// Work begun in a thread as kalino starts, under way while the model is picked (the agent coming up, speech
/// recognition loading): when it began and ended, and what it gave, until whoever waits for it takes it, or it is let
/// go. The thread stays until release(): on Linux a process it started ends with it (the parent-death signal follows
/// the thread that started the process, not the process).
pub struct Behind<T> {
    began: Instant,
    state: Outcome<T>,
    release: std::sync::mpsc::Sender<()>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    worked: Arc<AtomicBool>,                // its work is over, what it gave kept or let go
}

/// What a Behind holds once what it gave was taken, or let go.
const TAKEN: &str = "taken";
const LET_GO: &str = "let go";

impl<T: Send + 'static> Behind<T> {
    /// `work` begun in a thread of its own.
    pub fn start(name: &str, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Behind<T> {
        let state: Outcome<T> = Arc::new((Mutex::new(None), Condvar::new()));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let shared = state.clone();
        let worked = Arc::new(AtomicBool::new(false));
        let over = worked.clone();
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || {
            let got = work();
            over.store(true, Ordering::SeqCst);
            let (lock, cv) = &*shared;
            let mut ended = lock.lock().unwrap_or_else(|e| e.into_inner());
            match *ended {
                None => *ended = Some((Instant::now(), got)),
                Some(_) => drop(got),            // let go meanwhile: what it gave goes now
            }
            drop(ended);
            cv.notify_all();
            let _ = held.recv();                 // until what it started is stopped
        }).expect("a thread for the work behind");
        Behind { began: Instant::now(), state, release, thread: Mutex::new(Some(thread)), worked }
    }

    fn is_finished(&self) -> bool {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// What it gave, once done, taken (nothing of it stays here); `label` said meanwhile (as it is by then), how
    /// `far` it is, and the lines `news` gives as they come.
    pub fn wait(&self, label: &dyn Fn() -> String, far: &dyn Fn() -> String, news: &dyn Fn() -> Vec<String>)
                -> Result<T, String> {
        under_way(label, &|| self.is_finished(), self.began, far, news);
        let (lock, cv) = &*self.state;
        let mut done = cv.wait_while(lock.lock().unwrap_or_else(|e| e.into_inner()), |s| s.is_none())
            .unwrap_or_else(|e| e.into_inner());
        done.as_mut().map_or_else(|| Err("not done".into()), |(_, got)| std::mem::replace(got, Err(TAKEN.into())))
    }

    /// Not wanted any more: what it gave goes now, and what it gives later as soon as it does, not kept until this
    /// goes; its thread ends once its work does.
    pub fn let_go(&self) {
        let (lock, cv) = &*self.state;
        let mut ended = lock.lock().unwrap_or_else(|e| e.into_inner());
        let at = ended.as_ref().map_or_else(Instant::now, |(at, _)| *at);
        let gave = ended.replace((at, Err(LET_GO.into())));
        drop(ended);
        drop(gave);
        cv.notify_all();
        self.release();
    }

    /// Waits until it is done, at most `within`.
    pub fn finished(&self, within: Duration) {
        let (lock, cv) = &*self.state;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cv.wait_timeout_while(guard, within, |s| s.is_none());
    }

    /// Seconds it took.
    pub fn seconds(&self) -> f64 {
        self.state.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .map_or(0.0, |(ended, _)| ended.duration_since(self.began).as_secs_f64())
    }

    /// Lets the thread end, once what it started is stopped.
    pub fn release(&self) {
        let _ = self.release.send(());
    }

    /// Let go and its thread released, as the start ends: where its work is over, the thread ended here (it ends at
    /// once), so that nothing of it runs on once the start is over; work still under way (a download) is not waited
    /// for, and its thread ends when that is done.
    pub fn end(&self) {
        self.let_go();
        if self.worked.load(Ordering::SeqCst) {
            let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
        }
    }
}
