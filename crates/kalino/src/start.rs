//! kalino start: from the command typed to the first words said. The agent comes up on this desktop and the
//! recognizer on this CPU, both behind the questions; what can stop the start is found out before any is asked; the
//! model is the one named, the one in use or one picked here, and is kept as soon as it is picked; then the user is
//! told where what is heard and seen goes, and the session runs until Ctrl-C.

use crate::choose::{self, Chosen};
use crate::prompt::{done, note, say, ticking, under_way};
use crate::providers::{api_names, capped, defined, gaps, goes_to, in_use, keep_in_use, model_arg, name, provider,
                       provider_of, providers_file, saved, value, Cfg, SettingsError};
use crate::screen;
use crate::hearing;
use crate::session::{Begun, Engine, Options};
use kalino_voice::gateway::Ears;
use kalino_base::lang::tr;
use kalino_base::{locks, places, py};
use kalino_desktop::agent::lacks;
use kalino_desktop::own;
use kalino_models::chatgpt;
use kalino_models::spend::{cap_of, Ledger};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The records of the sessions, a folder each, named by when it began.
pub fn runs() -> PathBuf {
    places::data().join("runs")
}

/// Days a session's record stays at all.
pub const KEEP_DAYS: u32 = 14;

/// Held while a kalino start runs: one at a time on a desktop.
pub fn start_lock() -> PathBuf {
    places::data().join("start.lock")
}

/// The start lock, held until the file goes, its folder made first: an error of kind WouldBlock when another kalino
/// start holds it, and any other when it cannot be held at all (a folder that may not be written, a folder where its
/// file should be).
fn hold_start() -> std::io::Result<fs::File> {
    let lock = start_lock();
    if let Some(folder) = lock.parent() {
        fs::create_dir_all(folder)?;
    }
    locks::held(&lock, false)
}

/// What the user is told when this start does not get the start lock: that another start holds it, or why it cannot
/// be held, which no other start would help.
fn not_held(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::WouldBlock {
        return tr("SkyVox is already running (in another terminal?): one at a time", &[]);
    }
    tr("SkyVox cannot use {file} ({error}): let it write there, or set XDG_DATA_HOME to a folder it can write.",
       &[("file", &start_lock().display().to_string()), ("error", &e.to_string())])
}

/// Whether a kalino start is under way on this desktop, in another terminal.
pub fn running() -> bool {
    matches!(hold_start(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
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
/// Its steps: those of one reply without the screen coming to rest before each where none is needed (blind), up to 12
/// in one act call (act_most), a reply's actions running once it is read whole, so that its first step looks early and
/// goes blind as 0.2.0's did. Read as it was written (stream_acts, the default until 12-25), DeepSeek's actions come
/// at its reply's end, so little was gained, and the first step lost its early look and its blind. --stream-acts turns
/// that on, --no-blind the blind off (cli's START_OFF), --act-most sets the most.
pub fn start_session() -> Options {
    Options { look: true, jpeg: true, think_cap: 256, api_think_cap: 1024, stream_acts: false, blind: true, act_most: 12,
              timeout: 86400.0, follow: true, conversation: true, ahead: 1, hold: 0.5, ..Options::default() }
}

/// What kalino is asked for on its command line: a model for this time, how it is set up, and the session itself.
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
    pub settled: bool,                   // the model has just been picked and said, by kalino login
    pub session: Options,
}

impl Default for Asked {
    fn default() -> Asked {
        Asked { api: String::new(), model: String::new(), model_url: String::new(), key_file: String::new(),
                no_mic: false, threads: kalino_voice::hear::default_threads() as i64, port: 0, out: String::new(), settled: false, session: start_session() }
    }
}

impl Asked {
    pub fn names_a_model(&self) -> bool {
        !self.api.is_empty() || !self.model.is_empty() || !self.model_url.is_empty()
    }
}

/// How a session's folder is named: when it began.
pub const NAMED: &str = "%Y%m%d-%H%M%S";
/// The sessions, the latest, whose screenshots stay on disk.
pub const KEEP_SHOTS: usize = 3;
/// Seconds with no more of the permissions after which the user is told what else to do.
pub const STILL_MISSING: f64 = 30.0;

/// This desktop, a model and (by the engine) its microphone in one go, then the session until Ctrl-C. One at a time: a
/// second would drive the same screen and answer the same key.
pub fn start(asked: &Asked, engine: &dyn Engine) -> Result<i32, SettingsError> {
    let trouble = own::problems();
    if !trouble.is_empty() {
        say(&trouble.join("\n"));
        return Ok(2);
    }
    let _held = match hold_start() {
        Ok(f) => f,
        Err(e) => {
            say(&not_held(&e));
            return Ok(2);
        }
    };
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
        say(&tr("No provider is named {name}: one of {names}", &[("name", &asked.api), ("names", &names.join(", "))]));
        return Ok(2);
    }
    if asked.no_mic && untyped(&asked.session.text) {
        return Ok(2);
    }
    let missing = match asked.session.speech_source(!asked.no_mic) {
        crate::session::SpeechSource::Embedded => hearing::missing(),
        _ => String::new(),
    };
    if !missing.is_empty() {
        say(&missing);
        return Ok(2);
    }
    let out = if asked.out.is_empty() { new_run(&runs()) } else { PathBuf::from(&asked.out) };
    let _ = fs::create_dir_all(&out);
    let agent = match own::Agent::new(&out.join("agent.log"), asked.port as u16, &places::agent_token()) {
        Ok(a) => Arc::new(a.envs(&agent_vars(asked))),
        Err(e) => {
            say(&e.to_string());
            return Ok(2);
        }
    };
    let mut asked = asked.clone();
    if asked.session.speech_source(!asked.no_mic) == crate::session::SpeechSource::Embedded {
        crate::providers::speech(&providers_file(), &mut asked.session)?;
    }
    behind(&asked, &key, &out, agent, engine)
}

/// What the agent is started with besides this process's environment: in a typed session, that it is one, so it asks
/// the user for no microphone (own::TYPED_ONLY).
fn agent_vars(asked: &Asked) -> Vec<(&'static str, &'static str)> {
    if asked.no_mic { vec![own::TYPED_ONLY, own::LEGACY_TYPED_ONLY] } else { Vec::new() }
}

/// The start once its agent is made: the agent comes up behind, and the ears load behind unless typing only (from the
/// cache at once, their models fetched first once the agent says a microphone is there), both while the model is
/// picked; then the session. However it ends, the agent is stopped and the ears let go.
fn behind(asked: &Asked, key: &str, out: &Path, agent: Arc<own::Agent>, engine: &dyn Engine)
          -> Result<i32, SettingsError> {
    let starting = agent.clone();
    let up = Behind::start("start-behind", move || starting.start());
    let ears = (asked.session.speech_source(!asked.no_mic) == crate::session::SpeechSource::Embedded)
        .then(|| Loading::start(asked.threads.max(1) as usize, asked.session.local_asr.clone(), asked.session.stt.clone()));
    let code = with_agent(asked, key, out, &agent, &up, ears.as_ref(), engine);
    agent.stop();
    up.finished(Duration::from_secs(30));        // one that came up after it was stopped: stopped now
    agent.stop();
    up.release();
    if let Some(ears) = ears {
        ears.let_go();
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
    fn start(threads: usize, local: kalino_voice::hear::LocalAsr, stt: crate::stt::Config) -> Loading {
        let (coming, wanted) = (Arc::new(hearing::Coming::default()), Arc::new(hearing::Wanted::default()));
        let (told, asked) = (coming.clone(), wanted.clone());
        Loading { behind: Behind::start("ears-behind", move || hearing::load_with(threads, &told, &asked, &local, &stt)), coming, wanted }
    }

    /// Not wanted: nothing more of their models is fetched, what was loaded goes now, and the thread ends once the
    /// part under way is done.
    fn let_go(&self) {
        self.wanted.say(false);
        self.behind.let_go();
    }
}

/// The start once the agent is under way: the agent first, since what it finds missing is to be said before anything
/// is asked; then the model; then the engine, with the agent and the model. With no microphone it goes on typed, as
/// kalino --no-mic does, until the next start; the ears loading behind are let go, nothing of their models fetched.
fn with_agent(asked: &Asked, key: &str, out: &Path, agent: &Arc<own::Agent>, up: &Behind<()>, ears: Option<&Loading>,
              engine: &dyn Engine) -> Result<i32, SettingsError> {
    let connecting = tr("Connecting to the screen, mouse and keyboard", &[]);
    if let Err(why) = up.wait(&|| connecting.clone(), &String::new, &Vec::new) {
        say(&why);
        return Ok(2);
    }
    let mut ears = ears;
    let mut voice = !asked.no_mic;
    if voice {
        if agent.health().get("mic").is_some_and(py::truthy) {
            if let Some(loading) = ears { loading.wanted.say(true); }
        } else {
            say(&tr(own::here().recorder, &[]));
            if let Some(loading) = ears { loading.let_go(); }
            voice = false;
            if untyped(&asked.session.text) {
                return Ok(2);
            }
            ears = None;
        }
    }

    if let Err(why) = permitted(agent, voice) {
        say(&why);
        return Ok(2);
    }
    done(&tr("Connected to the screen, mouse and keyboard", &[]), Some(up.seconds()));
    let chosen = if asked.names_a_model() { named(asked, key)? } else { usual(asked.settled)? };
    let Some((kind, cfg)) = chosen else { return Ok(2) };
    let store = providers_file();
    if !kind.is_empty() {
        let need = gaps(&kind, &cfg, &chatgpt::store(), &store)?;
        if !need.is_empty() {
            say(&choose::needs(&kind, &cfg, &need)?);
            return Ok(2);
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
                                ..asked.session.clone() };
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
    let ears = match ears {
        Some(loading) => {
            let coming = &loading.coming;
            let label = || if coming.now().is_none() { tr("Loading speech recognition", &[]) }
                           else { tr("Getting the voice models (once)", &[]) };
            match loading.behind.wait(&label, &|| hearing::far(coming.now()), &|| coming.news()) {
                Ok(ears) => {
                    let notice = if session.stt.url.is_empty() { tr("Speech recognition is ready, on this computer", &[]) }
                                 else { session.stt.notice() };
                    done(&notice, Some(loading.behind.seconds()));
                    Some(ears)
                }
                Err(why) => {                       // the session goes on typed, as with no microphone found
                    say(&why);
                    if untyped(&asked.session.text) {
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
    if voice {
        session.mic = agent.url();
        let dock: Vec<String> = agent.health().get("dock").and_then(Value::as_array).into_iter().flatten()
            .map(py::str_of).collect();
        session.hotwords.extend(own::vocabulary(&dock));
    }
    Ok(engine.start(Begun { session, agent: agent.clone(), kind, cfg, voice, ears }))
}

/// What the start says when the ears it wanted did not come (their models not fetched, offline, or not loaded): the
/// session goes on typed, and the next start fetches them again. The review of 12-25: offline, with a recorder that
/// finds no sound card, the start ended before the task it was given.
const NO_EARS_NOW: &str = "Speech recognition is not here this time: type what to do for now.";

/// Whether a start that only reads what is typed has nothing to read: off a terminal, with nothing put after the
/// command (`text`; said so).
pub fn untyped(text: &str) -> bool {
    if cfg!(windows) || !text.is_empty() || screen::input_tty() {
        return false;
    }
    say(&tr("Typing only: put what to do after it: skyvox --no-mic \"open the calculator\"", &[]));
    true
}

/// The model the command line names, over its kept settings; None (and why) when that is not one to use.
fn named(asked: &Asked, key: &str) -> Chosen {
    if !asked.api.is_empty() {                  // an API: its key kept, else its environment's, else asked for
        return choose::api(&asked.api, &asked.model, screen::input_tty(), false);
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

/// The model kalino starts with: the one in use (said, unless `quiet`), else one picked here (else, off a terminal, a
/// server found on this computer). Kind "" when none is and the agent's menu can pick one later; None when it cannot.
fn usual(quiet: bool) -> Chosen {
    let store = providers_file();
    for said in defined(&store)?.1 {
        say(&tr("Left out of {file}: {why}", &[("file", &store.display().to_string()), ("why", &said)]));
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
            done(&tr("Model: {name}, as last time (skyvox login changes it)", &[("name", &name(kind, cfg, &store)?)]), None);
        }
        return Ok(chosen);
    }
    let (terminal, menu) = (screen::input_tty(), own::here().menu);
    let chosen = if terminal { choose::setup()? } else { choose::local_server(None, "") };
    if let Some((kind, cfg)) = &chosen {
        done(&tr("Model: {name}, remembered (skyvox login changes it)", &[("name", &name(kind, cfg, &store)?)]), None);
    } else if !menu.is_empty() {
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
/// is started anew, so that it begins with them all. Why it stopped, when the agent was quit meanwhile.
fn permitted(agent: &own::Agent, voice: bool) -> Result<(), String> {
    if lacks(&agent.health(), voice).is_empty() {
        return Ok(());
    }
    say(&format!("\n{}\n{}\n", tr("SkyVox needs these permissions for the terminal you are using.", &[]),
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
            tr("On, and still no ✓? Quit the terminal app, open it again and run skyvox.", &[])
        } else {
            tr("If asked to quit the terminal, choose Later. This goes on by itself.", &[])
        }, 1.0);
        if quit {
            return Err(tr("SkyVox was quit from its menu; stopped.", &[]));
        }
        agent.again()?;
    }
    screen::print("");
    Ok(())
}

/// The last lines before the session, for the engine to say once speech recognition is ready: what to do now, where
/// what is heard and seen goes, what it may cost, and how to stop it. `hears`: the agent listens from the start.
pub fn ready(kind: &str, cfg: &Cfg, voice: bool, hears: bool, text: &str) -> Result<(), SettingsError> {
    let (store, system) = (providers_file(), own::here());
    let hears = voice && hears;
    screen::print("");
    if kind.is_empty() {
        say(&tr("No model yet: {how}.", &[("how", &tr(system.pick, &[]))]));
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
            let spent = Ledger::new(places::data().join("spend").join(format!("{kind}.json")), cap, prices).spent()
                .unwrap_or(0.0);
            note(&tr("Spending: ${spent} of at most ${cap} (skyvox login {kind} --cap 10 changes it).",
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
        say(&tr("SkyVox was quit from its menu; stopped.", &[]));
        return 0;
    }
    let said: String = log.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
    let said = said.trim();
    let mut line = tr("SkyVox's agent stopped (exit {code}); stopped too.", &[("code", &code.to_string())]);
    if !said.is_empty() {
        line = format!("{line}\n{}\n{said}", tr("Its log:", &[]));
    }
    say(&line);
    2
}

/// A new session's folder under runs, it and they readable by the user alone. What was said, typed and seen in the
/// ones before does not stay for good: their screenshots go but for the latest KEEP_SHOTS - 1 (one is written for
/// every step), and after KEEP_DAYS all of it. Called with this desktop held, so no session under way loses its own.
pub fn new_run(runs: &Path) -> PathBuf {
    let _ = fs::create_dir_all(runs);
    private(runs);
    let mut older: Vec<PathBuf> = fs::read_dir(runs).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.is_dir() && !p.is_symlink()).collect();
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
        std::thread::Builder::new().name(name.into()).spawn(move || {
            let got = work();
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
        Behind { began: Instant::now(), state, release }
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
}
