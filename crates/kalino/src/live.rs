//! The session itself, run by the engine's runtime (crates/engine's live): kalino start's, once the agent is up and the
//! model picked, and kalino live's, on the desktop its command line names. What Python's session.live does around its
//! runtime: the desktop (an OSWorld guest, or a computer's kalino-agent), a planner on the model, the core set up as the
//! session asks, the view in the terminal, Ctrl-C and an agent that ends first, and the record kept at the end: the
//! run's trace.jsonl, and its result.json, which the benchmarks read.

use crate::menu::{self, Providers};
use crate::prompt::say;
use crate::providers::{chat_form, keyed, provider_of, providers_file, saved, value, Cfg, SettingsError};
use crate::screen;
use crate::session::{Begun, Engine, Options, SpeechSource};
use crate::start::{agent_gone, ready, untyped};
use kalino_base::exceptions::Exception;
use kalino_base::lexicon::Who;
use kalino_base::lang::tr;
use kalino_base::protocol::{Decision, Plan};
use kalino_desktop::agent::{lacks, AgentDesktop, Options as Reach};
use kalino_desktop::drive::{Desktop, Trouble};
use kalino_desktop::link::Fault;
use kalino_desktop::osworld::{OSWorldDesktop, Options as Guest};
use kalino_desktop::own;
use kalino_engine::ears::{agent_mic, clip_mic, hear, hear_at, speak, start_message, Clip};
use kalino_engine::live::{live_core, live_voice_core, r3, Ask, Listen, Live, RunResult, Setup, LIVE_SESSION, UNOPENED};
use kalino_engine::machine::{Core, CoreConfig};
use kalino_engine::terminal::{Conversation, Echo, Terminal, Timeline, View};
use kalino_judge::safety::{kind_name, DEFAULT_ASKS};
use kalino_models::systemone::SystemOne;
use kalino_planner::brief::{Call, Failed, Machine, Planner, Shortcut};
use kalino_planner::vlm::{Settings, VLMPlanner};
use kalino_voice::endpoint::{Endpointer, Judge, HOLD, THETA};
use kalino_voice::gateway::Ears;
use kalino_voice::listen::PAUSE;
use serde_json::{json, Map, Value};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The model a server is taken to have when neither --model nor --key-file names one.
pub const SERVER_MODEL: &str = "qwen3.8-27b";
/// Seconds a watcher (--watch) has to answer.
pub const WATCHER_WITHIN: f64 = 300.0;
/// Threads kalino live's ears recognize with (kalino start's --threads, as it is when not given).
pub const EARS_THREADS: usize = 4;
/// Seconds of silence after the last of the recordings played as a microphone (--mic-clips), as Python's ClipMic has.
pub const CLIPS_TAIL: f64 = 4.0;
/// Seconds the judge of a gateway may take over a window (Python's HearEndpointer).
pub const JUDGED_WITHIN: f64 = 10.0;

/// The planner while no model is picked: each request is answered with how to pick one (the system's whose menu it
/// is); the one the user picks takes over.
pub struct NoModel {
    pub how: String,
}

impl Planner for NoModel {
    fn plan(&self, _req: &Plan) -> Result<Decision, Failed> {
        Ok(Decision { kind: "say".into(), text: tr("No model yet: {how}, and ask again.", &[("how", &tr(&self.how, &[]))]),
                      ..Decision::default() })
    }

    fn calls(&self) -> Vec<Call> {
        Vec::new()
    }
}

/// A planner made for a session, and what its record says of it: what Python calls that planner (its class's name),
/// and for a Qwen on one's own server (VLMPlanner) the kind of server it is (vllm, llama.cpp, ollama or "") and whether
/// every request takes all of its pictures again.
#[derive(Clone)]
pub struct Made {
    pub planner: Arc<dyn Planner>,
    pub name: &'static str,
    pub server: Option<(String, bool)>,
}

/// Whether the session hears what the user says (recordings played as speech, or a microphone), so the model is
/// told the words are spoken.
fn spoken_to(session: &Options) -> bool {
    !session.voice.is_empty() || !session.mic.is_empty() || !session.mic_clips.is_empty()
}

/// How a Qwen on one's own server is asked: as the session says, else by the model's name.
fn qwen_dialect(session: &Options, model: &str) -> String {
    if !session.dialect.is_empty() {
        session.dialect.clone()
    } else if model.to_lowercase().contains("qwen4") {
        "qwen4".into()
    } else {
        "qwen3".into()
    }
}

/// How the model `model` of provider `kind` is asked, as the record names it: Claude's way, ChatGPT's (the plan, an API,
/// or a model on one's own server that is no Qwen), else a Qwen's.
fn dialect_of(kind: &str, model: &str, session: &Options) -> Result<String, SettingsError> {
    Ok(if kind == "claude" {
        "claude".into()
    } else if kind == "chatgpt" || chat_form(kind, model, &providers_file())? {
        "chatgpt".into()
    } else {
        qwen_dialect(session, model)
    })
}

/// A planner on provider `kind` with its settings, as the session is set (Python's planner_for): the ChatGPT plan, Claude
/// and the APIs in OpenAI's Chat Completions form (a model on one's own server that is no Qwen too) are the planner
/// crate's hosted planners; a Qwen on one's own server its VLMPlanner. A paid API's spending is counted in its ledger
/// (the session's --spend-ledger, else the provider's) and kept under its cap; an API the user defined without its
/// prices is not counted: it bills them itself. `machine`: the computer to drive, which the model is told of, as it is
/// told the model it runs on (providers' runs_on): of the planner a session starts with, and of each one the user picks
/// during the run. Every planner in the chat dialect gives the screen's actions as act; DeepSeek is told whether it
/// thinks with its own switch (models' SWITCHED), and held to the session's thinking cap for an API by it
/// (api_think_cap: kalino start's, or --think-cap's); a Qwen to think_cap, by its server.
pub fn planner_for(kind: &str, cfg: &Cfg, session: &Options, machine: Machine) -> Result<Made, String> {
    use kalino_models::chatgpt::{ChatGPTClient, Session, Sockets, SOCKET, SOCKETS};
    use kalino_planner::hosted::{HostedPlanner, Settings as Hosted};
    let hosted = |planner: Arc<dyn Planner>, name: &'static str| Ok(Made { planner, name, server: None });
    let store = providers_file();
    let fails = |e: SettingsError| e.0;
    let model = value(cfg, "model");
    if kind.is_empty() {
        return hosted(Arc::new(NoModel { how: own::system_of(&machine.platform).pick.to_string() }), "NoModel");
    }
    let spoken = spoken_to(session);
    let think = if session.no_thinking { "off".to_string() } else { session.think.clone() };
    let alongside = spoken && !session.wait_final && matches!(session.early.as_str(), "probe" | "model");
    let runs_on = crate::providers::runs_on(kind, cfg, &store).map_err(fails)?;
    let settings = Hosted { think: think.clone(), effort: session.effort.clone(), max_calls: session.max_calls as usize,
                            spoken, alongside, machine: machine.clone(), runs_on: runs_on.clone(), ..Hosted::default() };
    let chat = Hosted { act: true, ..settings.clone() };
    let format = || kalino_planner::chatgpt::ChatGPT::new(session.act_most.max(1) as usize);
    if kind == "chatgpt" {
        let account = Arc::new(Session::new(Path::new(&session.chatgpt_store).to_path_buf()));
        let client = ChatGPTClient::new(&model, account, Arc::new(Sockets::new(SOCKET, SOCKETS)));
        let planner = Arc::new(HostedPlanner::new(Box::new(client), format(), chat));
        let mut effective = cfg.clone();
        effective.extend(inference_overrides(session));
        planner.set_preferences(menu::preferences(&effective));
        return hosted(planner, "ChatGPTPlanner");
    }
    let ledger = if crate::providers::capped(kind, &store).map_err(fails)? {
        let cap = kalino_models::spend::cap_of(&value(cfg, "cap")).unwrap_or(0.0);
        let prices = crate::providers::provider(kind, &store).map_err(fails)?.and_then(|b| b.prices);
        let file = if session.spend_ledger.is_empty() {
            kalino_base::places::data().join("spend").join(format!("{kind}.json"))
        } else {
            Path::new(&session.spend_ledger).to_path_buf()
        };
        Some(kalino_models::spend::Ledger::new(file, cap, prices))
    } else {
        None
    };
    let key = value(cfg, "key");
    let url = crate::providers::api_url(kind, cfg, &store).map_err(fails)?;
    if kind == "claude" {
        let ledger = ledger.ok_or("Claude's spending is counted against its cap")?;
        let client = kalino_models::claude::ClaudeClient::new(&model, ledger, &key, &url, 120.0);
        return hosted(Arc::new(HostedPlanner::new(Box::new(client), kalino_planner::claude::Claude, settings)),
                      "ClaudePlanner");
    }
    if chat_form(kind, &model, &store).map_err(fails)? {   // an API, or a server's model that is no Qwen
        // The APIs in APIS come whole but where the actions are to run as they are read (--stream-acts), and for
        // DeepSeek's under a thinking cap, which are counted as they come (chat's think_cap).
        let streams = session.stream_acts || !kalino_models::chat::APIS.iter().any(|(k, _, _)| *k == kind);
        let mut client = kalino_models::chat::ChatClient::new(&model, &key, &url, ledger, 120.0, streams);
        client.switch = kalino_models::chat::SWITCHED.contains(&kind);
        client.think_cap = session.api_think_cap;
        client.sure = Some(Arc::new(kalino_planner::chatgpt::clear_target));   // for Reask::Bare
        return hosted(Arc::new(HostedPlanner::new(Box::new(client), format(), chat)), "ChatGPTPlanner");
    }
    let url = value(cfg, "url");
    let backend = kalino_models::server::server_kind(&url, &key, 5.0);   // some take every picture in every request
    let resend = session.resend_images || kalino_models::server::RESENDS.contains(&backend);
    let s = Settings {
        key, think, effort: session.effort.clone(),
        recheck: session.recheck, think_switch: session.think_switch.clone(), think_cap: session.think_cap,
        batch: session.batch, terse: session.terse, quiet: session.quiet, bare: session.bare,
        server_continues: session.server_continues, dialect: qwen_dialect(session, &model),
        final_think: session.final_think.clone(), spoken, alongside,
        regroup: session.regroup.clone(), warm_up: !session.no_warm, machine, runs_on,
        resend, server: backend.to_string(),
        delta: session.delta, delta_whole: session.delta_whole as usize, image_max: session.keep_pictures as usize,
        fold: session.fold as usize, ..Settings::new(&url, &model)
    };
    Ok(Made { planner: Arc::new(VLMPlanner::new(s)), name: "VLMPlanner", server: Some((backend.to_string(), resend)) })
}

/// The engine of this program.
pub struct Runtime;

impl Engine for Runtime {
    fn live(&self, options: Options) -> i32 {
        live(options)
    }

    fn start(&self, begun: Begun) -> i32 {
        started(begun)
    }
}

/// Ctrl-C, from the moment it is set up: a flag the run looks at.
fn ctrl_c() -> Arc<AtomicBool> {
    let pressed = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, pressed.clone());
    pressed
}

/// The computer an agent drives, as its /health says: its platform ("" where none says), whether it opens apps by
/// name, and the user's own shortcuts there (an agent that says none has none told).
fn machine_of(health: &Map<String, Value>) -> Machine {
    let platform = match health.get("platform") {
        None | Some(Value::Null) => String::new(),
        Some(v) => kalino_base::py::str_of(v),
    };
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let shortcuts = health.get("shortcuts").and_then(Value::as_array).into_iter().flatten()
        .map(|v| Shortcut { keys: text(v, "keys"), does: text(v, "does"), off: v.get("off") == Some(&json!(true)) })
        .filter(|s| !s.keys.is_empty() && !s.does.is_empty()).take(20).collect();
    Machine { platform, apps: health.get("apps") == Some(&json!(true)), shortcuts, ..Machine::default() }
}

/// A file's text, its ends trimmed (a token).
fn token_in(file: &str) -> std::io::Result<String> {
    Ok(std::fs::read_to_string(file)?.trim().to_string())
}

/// A JSON object kept in a file (an endpoint's url, key and model; an API's key).
fn object_in(file: &str) -> Result<Cfg, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    match serde_json::from_str(&text) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(format!("{file} is not a JSON object")),
    }
}

/// What a session runs with, kalino start's or kalino live's.
struct Run {
    session: Options,
    mcp: Option<Arc<kalino_desktop::mcp::Client>>,
    out: PathBuf,
    desk: Arc<dyn Desktop>,
    made: Made,
    kind: String,
    /// as the record names it: the --model kalino live was given, or the one the session was started with
    model: String,
    /// the computer the model is told of
    machine: Machine,
    /// the provider the session began with and its settings (kind "": none yet, the menu picks one)
    first: (String, Cfg),
    /// kalino start's agent: the session ends when it does
    agent: Option<Arc<own::Agent>>,
    /// what the user says, and where it is heard
    heard: Option<Heard>,
    /// why kalino start found the microphone would not open, the session going on typed: for its record
    unopened: Option<String>,
}

/// Where what the user says is heard: by the ears in this process (crates/voice's, loaded; their gateway started for the
/// run when recordings are played into it), or by the gateway --qvoice names (a kalino-hear's: it hears turns, and
/// judges them).
#[derive(Clone)]
enum Hearer {
    Here(Arc<Ears>),
    At(String),
}

/// What the user says: a microphone listened to all the run (the agent's at --mic, or recordings played as one:
/// --mic-clips), or recordings each a request of its own, one after the other (--voice).
enum Said {
    /// the agent's microphone: whether it gives what the computer plays beside (for the ears to take out), its token
    Agent { played: bool, token: String },
    Clips(Vec<PathBuf>),
    Requests(Vec<Clip>),
}

struct Heard {
    hearer: Hearer,
    said: Said,
    /// the agent's microphone, opened already: kalino start opens it before it tells the user they may speak
    opened: Mutex<Option<Mic>>,
}

impl Heard {
    /// Listened to all the run, as a microphone is.
    fn listened(&self) -> bool {
        matches!(self.said, Said::Agent { .. } | Said::Clips(_))
    }
}

/// A recording of a spoken line: where its speech sits is in voices.json, two folders up
/// (Python's session._clip).
fn clip_of(path: &str) -> Result<Clip, String> {
    let path = PathBuf::from(path);
    let at = || -> Option<(f64, f64)> {
        let info = object_in(&path.parent()?.parent()?.join("voices.json").display().to_string()).ok()?;
        let line = &info[path.parent()?.file_name()?.to_str()?]["lines"][path.file_stem()?.to_str()?];
        Some((line["speech_start"].as_f64()?, line["speech_end"].as_f64()?))
    };
    let (speech_start, speech_end) = at().ok_or_else(|| format!("{}: not a line of a voices.json two folders up",
                                                                 path.display()))?;
    Ok(Clip { path, speech_start, speech_end })
}

type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>;
/// What an open microphone's endpointer is fed (each piece of the recording); true once the turn is over.
type Endpointing = Box<dyn FnMut(&[u8]) -> bool + Send>;
/// Each recording's turn, the windows its judge judged it by.
type Windows = Arc<Mutex<Vec<Arc<Mutex<Vec<Value>>>>>>;
/// A microphone's pieces as they come; the last item says why it stopped.
type Mic = Box<dyn Iterator<Item = Result<Vec<u8>, String>> + Send>;
/// What said() gives the run: the microphone listened to, the requests the recordings are (the first and the rest),
/// and the gateway started here for them.
type Listening = (Option<Listen>, Option<(Ask, Vec<Ask>)>, Option<kalino_voice::gateway::Served>);

/// The judge of a gateway that hears turns, over one connection kept for the run (Python's judge_at): each turn of an
/// open microphone asks it anew (Python's HearEndpointer).
#[derive(Clone)]
struct Judging(Arc<Mutex<Socket>>);

impl Judging {
    fn at(url: &str) -> Result<Judging, String> {
        let (ws, _) = tungstenite::connect(url).map_err(|e| format!("{}: {e}", Exception::OsError))?;
        if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
            let _ = s.set_read_timeout(Some(Duration::from_secs_f64(JUDGED_WITHIN)));
        }
        Ok(Judging(Arc::new(Mutex::new(ws))))
    }

    /// Its answer to this; an error it says is a RuntimeError.
    fn ask(&self, what: tungstenite::Message) -> Result<Value, String> {
        let mut ws = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ws.send(what).map_err(|e| format!("{}: {e}", Exception::OsError))?;
        loop {
            match ws.read().map_err(|e| format!("{}: {e}", Exception::OsError))? {
                tungstenite::Message::Text(t) => {
                    let m: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                    if m["type"] == "error" {
                        return Err(format!("{}: {}", Exception::RuntimeError, kalino_base::py::str_of(&m["message"])));
                    }
                    return Ok(m);
                }
                tungstenite::Message::Close(_) => {
                    return Err(format!("{}: the gateway closed the connection", Exception::OsError))
                }
                _ => {}
            }
        }
    }

    /// The judge for a new turn.
    fn turn(&self) -> Result<Judging, String> {
        self.ask(tungstenite::Message::text(json!({"type": "judge"}).to_string()))?;
        Ok(self.clone())
    }
}

impl Judge for Judging {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
        Ok(self.ask(tungstenite::Message::binary(window.to_vec()))?["p"].as_f64().unwrap_or(0.0))
    }

    fn done(&mut self, _audio: &[u8]) -> Result<f64, String> {       // of the windows it has heard: all the audio so far
        Ok(self.ask(tungstenite::Message::text(json!({"type": "done"}).to_string()))?["p"].as_f64().unwrap_or(0.0))
    }
}

/// An open microphone's endpointer for a recording played as a request: the gateway's judge asked of each window, the
/// windows as it judged them kept in `log` (the record's "endpoint"). A judge that fails leaves the turn to close
/// when the recording ends.
fn endpointer(judging: &Judging, log: Arc<Mutex<Vec<Value>>>) -> Result<Endpointing, String> {
    let mut e = Endpointer::new(judging.turn()?, PAUSE, THETA, HOLD);
    Ok(Box::new(move |pcm: &[u8]| {
        let over = e.feed(pcm).unwrap_or(false);
        let mut kept = log.lock().unwrap_or_else(|e| e.into_inner());
        let had = kept.len();
        kept.extend(e.log[had.min(e.log.len())..].iter().map(|w| w.as_json()));
        over
    }))
}

/// kalino live: one task on a desktop (an OSWorld guest's server, or with --computer a computer's kalino-agent), or all
/// that is typed or said until it is stopped, planned by the model --model names (Python's session.live). What is said
/// comes from the agent's microphone (--mic), recordings played as one (--mic-clips), or recordings each a request
/// (--voice), heard by the ears in this process as kalino start hears them, or by the gateway --qvoice names; with
/// --open-mic each recording's turn ends when the gateway's judge says so. With --computer, another model is picked in
/// the agent's menu meanwhile (with --pick-model, the first one too). Turns told by a Jev server (--turns jev) are not
/// in this kalino: that is said, and nothing runs.
pub fn live(mut o: Options) -> i32 {
    if o.pick_model && o.computer.is_empty() {
        screen::print(&tr("--pick-model needs --computer: the model is picked in its menu", &[]));
        return 2;
    }
    let local = o.turns == "local" || !(o.open_mic || !o.mic.is_empty() || !o.mic_clips.is_empty());
    let not_yet: Vec<&str> = [(!local, "--turns jev")]
        .into_iter().filter(|(asked, _)| *asked).map(|(_, switch)| switch).collect();
    if !not_yet.is_empty() {
        eprintln!("skyvox live: {} is not in this skyvox; --turns local hears the turns here", not_yet.join(", "));
        return 2;
    }
    let fail = |why: String| {
        eprintln!("skyvox live: {why}");
        2
    };
    let store = providers_file();
    let (kind, own_model) = match provider_of(&o.model, &store) {
        Ok(k) => k,
        Err(e) => return fail(e.0),
    };
    let paid = kind == "claude" || keyed(&kind, &store).unwrap_or(false);
    let (mut key, mut model, mut gateway) = (o.key.clone(), o.model.clone(), String::new());
    if paid {                            // the user's key for that API (and a gateway's url) as kept in the settings
        let given = if o.api_key_file.is_empty() { saved(&kind, &store).map_err(|e| e.0) } else { object_in(&o.api_key_file) };
        let given = match given {
            Ok(g) => g,
            Err(why) => return fail(why),
        };
        if key.is_empty() {
            key = value(&given, "key");
        }
        gateway = value(&given, "url");
    } else if kind == "server" && !o.key_file.is_empty() {
        let endpoint = match object_in(&o.key_file) {
            Ok(e) => e,
            Err(why) => return fail(why),
        };
        key = value(&endpoint, "key");
        if model.is_empty() {
            model = value(&endpoint, "model");
        }
    }
    if model.is_empty() {
        model = SERVER_MODEL.into();
    }
    // the developer's own runs, in the checkout kalino live is run from
    let out = if o.out.is_empty() {
        ["runs", "live"].iter().collect::<PathBuf>().join(chrono::Local::now().format("%Y%m%d-%H%M%S").to_string())
    } else {
        PathBuf::from(&o.out)
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        return fail(format!("{}: {e}", out.display()));
    }
    // the desktop, the computer the model is told of (none for an OSWorld guest: its prompt is the one OSWorld's runs
    // were measured with), whether the agent gives what the computer plays, and the token its microphone takes
    let (desk, machine, played, mic_token): (Arc<dyn Desktop>, Machine, bool, String) = if !o.computer.is_empty() {
        let token = token_in(&o.computer_token_file).unwrap_or_default();
        let desk = match AgentDesktop::new(&o.computer, &out.join("shots"), Reach {
            token: token.clone(), jpeg: o.jpeg, width: o.picture_width as u32, here: o.here, ..Reach::default()
        }) {
            Ok(d) => d,
            Err(e) => return fail(e.to_string()),
        };
        let health = match desk.health() {
            Ok(h) => h,
            Err(Trouble::Link(Fault::Token)) => {
                screen::print(&tr("skyvox-agent at {url} does not take the token in {file}: copy the one from that computer",
                                  &[("url", &o.computer), ("file", &o.computer_token_file)]));
                return 2;
            }
            Err(_) => {
                screen::print(&tr("Cannot reach {url}: start skyvox-agent on that computer first", &[("url", &o.computer)]));
                return 2;
            }
        };
        let machine = machine_of(&health);
        let missing = lacks(&health, !o.mic.is_empty());
        if !missing.is_empty() {
            let allow = own::system_of(&machine.platform).allow;
            screen::print(&tr("That computer still needs these permissions: {missing} (in {where} there)",
                              &[("missing", &missing.join(", ")), ("where", &tr(allow, &[]))]));
            return 2;
        }
        (Arc::new(desk), machine, health.get("played") == Some(&json!(true)), token)
    } else {
        let token = if o.agent_token_file.is_empty() {
            String::new()
        } else {
            match token_in(&o.agent_token_file) {
                Ok(t) => t,
                Err(e) => return fail(format!("{}: {e}", o.agent_token_file)),
            }
        };
        match OSWorldDesktop::new(&o.desktop, &out.join("shots"), Guest {
            after: Duration::from_secs_f64(o.after.max(0.0)), agent: o.agent.clone(), agent_token: token.clone(),
            settle: o.settle, jpeg: o.jpeg, width: o.picture_width as u32, ..Guest::default()
        }) {
            Ok(d) => (Arc::new(d), Machine::default(), false, token),
            Err(e) => return fail(e.to_string()),
        }
    };
    let first: Cfg = if kind == "chatgpt" {
        let mut cfg = match saved("chatgpt", &store) {
            Ok(cfg) => cfg,
            Err(e) => return fail(e.0),
        };
        cfg.insert("model".into(), json!(own_model));
        cfg
    } else if paid {
        Map::from_iter([("model".to_string(), json!(own_model)), ("key".to_string(), json!(key)),
                        ("cap".to_string(), json!(o.spend_cap)), ("url".to_string(), json!(gateway))])
    } else {
        Map::from_iter([("url".to_string(), json!(o.model_url)), ("key".to_string(), json!(key)),
                        ("model".to_string(), json!(model))])
    };
    let first = if o.pick_model { (String::new(), Cfg::new()) } else { (kind.clone(), first) };   // the menu picks
    let made = match planner_for(&first.0, &first.1, &o, machine.clone()) {
        Ok(m) => m,
        Err(why) => return fail(why),
    };
    // what is said: at the agent's microphone, recordings played as one, or recordings each a request
    let said = if !o.mic.is_empty() {
        Some(Said::Agent { played, token: mic_token })
    } else if !o.mic_clips.is_empty() {
        Some(Said::Clips(o.mic_clips.iter().map(PathBuf::from).collect()))
    } else if !o.voice.is_empty() {
        match o.voice.iter().map(|v| clip_of(v)).collect::<Result<Vec<Clip>, String>>() {
            Ok(clips) => Some(Said::Requests(clips)),
            Err(why) => return fail(why),
        }
    } else {
        None
    };
    // heard by the ears in this process (kalino start's way), unless --qvoice names a gateway
    if o.speech_source(said.is_some()) == SpeechSource::Embedded {
        if let Err(e) = crate::providers::speech(&store, &mut o) { return fail(e.0); }
        if !o.stt.url.is_empty() { eprintln!("{}", o.stt.notice()); }
    }
    let heard = match (o.speech_source(said.is_some()), said) {
        (SpeechSource::Disabled, _) | (_, None) => None,
        (SpeechSource::Gateway(url), Some(said)) => {
            Some(Heard { hearer: Hearer::At(url), said, opened: Mutex::default() })
        }
        (SpeechSource::Embedded, Some(said)) => match crate::hearing::load_with(o.voice_threads, &crate::hearing::Coming::default(),
                                                 &crate::hearing::Wanted::yes(), &o.local_asr, &o.stt) {
            Ok(ears) => Some(Heard { hearer: Hearer::Here(ears), said, opened: Mutex::default() }),
            Err(why) => return fail(why),
        },
    };
    run(Run { session: o, mcp: None, out, desk, made, kind, model, machine, first, agent: None, heard, unopened: None })
}

/// kalino start's session, once the agent is up and the model picked: what the agent's desktop is, and how things
/// stand before the user is asked anything (start's ready). The microphone is opened before the user is told they may
/// speak: one that gives no sound at all is said, and the session goes on typed, with what it was asked (none to type
/// in off a terminal, it stops as kalino --no-mic does); the ears are let go then.
fn started(begun: Begun) -> i32 {
    let Begun { mut session, agent, kind, cfg, voice, ears } = begun;
    let out = PathBuf::from(&session.out);
    let token = token_in(&session.computer_token_file).unwrap_or_default();
    let desk = match AgentDesktop::new(&session.computer, &out.join("shots"), Reach {
        token: token.clone(), jpeg: session.jpeg, width: session.picture_width as u32, here: session.here,
        ..Reach::default()
    }) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            say(&e.to_string());
            return 2;
        }
    };
    let health = desk.health().unwrap_or_default();
    let mut machine = machine_of(&health);
    machine.local = cfg!(windows);
    machine.cua = kalino_desktop::cua::available(machine.local && !session.no_cua);
    let mcp = if machine.local && !session.no_mcp {
        let path = if session.mcp_config.is_empty() { kalino_base::places::config().join("mcp.json") }
            else { PathBuf::from(&session.mcp_config) };
        let client = kalino_desktop::mcp::Client::load(&path);
        machine.mcp_servers = client.names();
        (!machine.mcp_servers.is_empty()).then(|| Arc::new(client))
    } else { None };
    let played = health.get("played") == Some(&json!(true));
    let mut unopened = None;
    let hearer = match session.speech_source(voice) {
        SpeechSource::Disabled => None,
        SpeechSource::Embedded => ears.map(Hearer::Here),
        SpeechSource::Gateway(url) => Some(Hearer::At(url)),
    };
    let heard = match hearer {
        None => None,
        Some(hearer) => match agent_mic(&session.mic, &token, played) {
            Ok(mic) => Some(Heard { hearer, said: Said::Agent { played, token: token.clone() },
                                    opened: Mutex::new(Some(mic)) }),
            Err(why) => {
                say(&tr(UNOPENED, &[]));
                if untyped(&session.text) {
                    return 2;
                }
                (session.mic, session.hotwords) = (String::new(), Vec::new());
                unopened = Some(why);
                None
            }
        },
    };
    let voice = heard.is_some();
    let made = match planner_for(&kind, &cfg, &session, machine.clone()) {
        Ok(p) => p,
        Err(why) => {                         // as Python says a settings file that cannot be read, and stops
            say(&why);
            return 2;
        }
    };
    if ready(&kind, &cfg, voice, agent.hears(), &session.text).is_err() {
        return 2;
    }
    let model = session.model.clone();
    run(Run { session, mcp, out, desk, made, kind: kind.clone(), model, machine, first: (kind, cfg), agent: Some(agent), heard,
              unopened })
}

/// The session runs to its end, and its record is kept: the code kalino ends with.
fn run(r: Run) -> i32 {
    let o = &r.session;
    let dialect = match dialect_of(&r.kind, &r.model, o) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skyvox: {}", e.0);
            return 2;
        }
    };
    let watcher = if o.watch.is_empty() {
        None
    } else {
        match SystemOne::new(&o.watch, None, WATCHER_WITHIN) {
            Ok(w) => {
                screen::print(&format!("watching: {} ({})", w.model, o.watch));
                Some(w)
            }
            Err(e) => {
                eprintln!("skyvox: the watcher at {}: {e}", o.watch);
                return 2;
            }
        }
    };
    if !o.dangerously_skip_approvals.is_empty() {
        let kinds: Vec<String> = o.dangerously_skip_approvals.iter().map(|k| kind_name(k)).collect();
        screen::print(&tr("{kinds}: done without asking you first.", &[("kinds", &kinds.join(&tr(", ", &[])))]));
    }
    let listened = r.heard.as_ref().is_some_and(Heard::listened);    // a microphone, listened to all the run
    let recordings = match r.heard.as_ref().map(|h| &h.said) {
        Some(Said::Requests(clips)) => clips.len(),
        _ => 0,
    };
    let typed = std::io::stdin().is_terminal() && (!o.mic.is_empty() || o.conversation);   // the user types to it too
    let then = if recordings > 0 { recordings - 1 } else { o.then.len() };   // recordings: the rest of them are then's
    let one_after_another = then > 0 || listened || (typed || r.machine.local) && o.text.is_empty();
    let asks: Vec<String> = DEFAULT_ASKS.iter().filter(|k| !o.dangerously_skip_approvals.iter().any(|s| s == *k))
        .map(|k| k.to_string()).collect();
    let (hold, hold_by_ear) = holds(o, r.heard.as_ref().map(|h| &h.said));
    let voice_core = if o.wait_final || o.early == "prefill" {   // act once said: plan only after the final transcript
        CoreConfig { commit: "final".into(), ..live_voice_core() }
    } else {                                                     // ahead and hold: early model's
        CoreConfig { early: o.early.clone(), ahead: o.ahead != 0 && o.early == "model", hold: hold.into(),
                     ..live_voice_core() }
    };
    let spoken = if listened || recordings > 0 && !o.wait_final { voice_core } else { live_core() };
    let config = CoreConfig { session: one_after_another, asks, check_done: o.check_done,
                              reads_controls: r.desk.serves("elements_at"), ..spoken };
    // at each lull, the request the words would make is read into the model's cache (--early prefill)
    let prefill = spoken_to(o) && !o.wait_final && o.early == "prefill";
    let terminal = Arc::new(Terminal::stdio());
    let _put_back = PutBack(terminal.clone());     // the run's threads may hold it after a panic: put back here
    let _quietly = screen::quietly(&r.out);        // a panic while the view is up goes to the record, not over it
    let view: Arc<dyn View> = if o.conversation {
        Arc::new(Conversation::new(Some(terminal.clone())))
    } else {
        Arc::new(Timeline::new(Some(Echo::Terminal(terminal.clone()))))
    };
    let mut effective = r.first.1.clone();
    effective.extend(inference_overrides(o));
    let mut live = match Live::new(r.desk.clone(), r.made.planner.clone(), Box::new(Core::new(LIVE_SESSION, config, None)),
                                   &r.out.join("trace.jsonl"), Setup { look: o.look, enter: typed, view, watcher, prefill,
                                                                       hold_by_ear, stream_acts: o.stream_acts,
                                                                       local: r.machine.local, cua: r.machine.cua,
                                                                       mcp: r.mcp.is_some(), mcp_client: r.mcp.clone(),
                                                                       preferences: menu::preferences(&effective),
                                                                       blind: o.blind, ..Setup::default() }) {
        Ok(l) => l,
        Err(e) => {
            say(&e.to_string());
            return 2;
        }
    };
    if let Some(why) = &r.unopened {
        live.s.log(Who::RUNTIME, &format!("microphone failed: {why}"), false, &[]);
    }
    // what is said: a microphone listened to all the run, or recordings each a request, with the windows an open
    // microphone's judge judged them by, for the record
    let windows: Windows = Arc::default();
    let (listen, asks, served) = match r.heard.as_ref().map(|h| said(h, o, &live, &windows)) {
        None => (None, None, None),
        Some(Ok(said)) => said,
        Some(Err(why)) => {
            say(&why);
            return 2;
        }
    };
    // Ctrl-C ends the run as Esc ends a request; an agent that ends first (quit from its menu, or it failed) does too,
    // and is said after
    let (pressed, gone, over) = (ctrl_c(), Arc::new(AtomicI32::new(i32::MIN)), Arc::new(AtomicBool::new(false)));
    let (s, a, g, done) = (live.s.clone(), r.agent.clone(), gone.clone(), over.clone());
    let watching = std::thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            if pressed.swap(false, Ordering::SeqCst) {
                s.interrupt();
            }
            if let Some(code) = a.as_ref().and_then(|a| a.ended()) {
                g.store(code, Ordering::SeqCst);
                s.interrupt();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let made = Arc::new(Mutex::new(vec![r.made.clone()]));   // each planner of the run, for its record
    if !o.computer.is_empty() || o.follow {
        beside(&r, &live, &terminal, &made, over.clone());
    }
    let (first, then) = match asks {
        Some((first, then)) => (Some(first), then),
        None => ((!o.text.is_empty()).then(|| Ask::Typed(o.text.clone())), o.then.iter().map(|t| Ask::Typed(t.clone())).collect()),
    };
    let result = live.run_asks(first, o.timeout, then, o.gap, listen);
    over.store(true, Ordering::SeqCst);
    if let Some(served) = served {
        served.stop();
    }
    let _ = watching.join();
    terminal.restore();
    live.close();
    r.desk.close();
    // the windows each turn was judged by: a microphone's, as its gateway judged them (the runtime keeps them); each
    // recording's played as a request into an open microphone, as its endpointer here judged them
    let windows: Vec<Value> = if r.heard.as_ref().is_some_and(Heard::listened) {
        live.s.windows()
    } else {
        windows.lock().unwrap_or_else(|e| e.into_inner()).iter()
            .map(|w| Value::Array(w.lock().unwrap_or_else(|e| e.into_inner()).clone())).collect()
    };
    let summary = record(&r, &dialect, &live, &result, &made.lock().unwrap_or_else(|e| e.into_inner()), windows);
    let kept = std::fs::write(r.out.join("result.json"),
                              kalino_base::json::dumps(&summary, kalino_base::json::Style { indent: Some(1), ascii: false }));
    // what of the record could not be written (a full disk, a folder that may not be written) is said, not where it is
    let lost: Vec<String> = live.s.trace_lost().map(|e| format!("trace.jsonl: {e}")).into_iter()
        .chain(kept.err().map(|e| format!("result.json: {e}"))).collect();
    let folder = r.out.display().to_string();
    say(&if lost.is_empty() {
        tr("This session's record is in {folder}", &[("folder", &folder)])
    } else {
        tr("This session's record in {folder} is incomplete: {lost}", &[("folder", &folder), ("lost", &lost.join("; "))])
    });
    let code = gone.load(Ordering::SeqCst);
    if let (true, Some(agent)) = (code != i32::MIN, &r.agent) {
        return agent_gone(code, &agent.log_tail());
    }
    if live.planners.last().is_some_and(|p| p.capped()) {
        return 3;                 // the approved sum is spent, or the plan said no: a set of runs stops here
    }
    if result.status == "done" || result.status == "replied" { 0 } else { 1 }
}

/// What is said, for the run: the microphone (the agent's, through the runtime's watch for a silent one; or recordings
/// played as one) heard by the ears here or at the gateway named; or the recordings, each a request played into the
/// gateway (the ears' own, started here for the run, or the one named), with an open microphone's judge when
/// --open-mic, the windows it judged kept in `windows`.
fn said(h: &Heard, o: &Options, live: &Live, windows: &Windows) -> Result<Listening, String> {
    let start = start_message(&o.context, &o.hotwords);
    let s = live.s.clone();
    let over = move || s.is_over();
    let listen = |mic: Mic, channels: usize| match &h.hearer {
        Hearer::Here(ears) => hear(mic, ears.clone(), start.clone(), channels, over.clone()),
        Hearer::At(url) => hear_at(url.clone(), mic, start.clone(), channels, over.clone()),
    };
    match &h.said {
        Said::Agent { played, token } => {
            let channels = if *played { 2 } else { 1 };
            let opened = h.opened.lock().unwrap_or_else(|e| e.into_inner()).take();
            let mic = match opened {
                Some(mic) => mic,
                None => agent_mic(&o.mic, token, *played)?,
            };
            Ok((Some(listen(Box::new(live.s.microphone(mic, channels)), channels)), None, None))
        }
        Said::Clips(paths) => Ok((Some(listen(clip_mic(paths, o.gap, CLIPS_TAIL), 1)), None, None)),
        Said::Requests(clips) => {
            let (url, served) = match &h.hearer {
                Hearer::At(url) => (url.clone(), None),
                Hearer::Here(ears) => {
                    let served = kalino_voice::gateway::start(0, ears.clone())
                        .map_err(|e| format!("{}: the ears did not start: {e}", Exception::OsError))?;
                    (format!("ws://127.0.0.1:{}/ws", served.port), Some(served))
                }
            };
            let judging = if o.open_mic { Some(Judging::at(&url)?) } else { None };
            let mut asks = Vec::new();
            for clip in clips {
                let (url, clip, start, judging, windows) = (url.clone(), clip.clone(), start.clone(), judging.clone(), windows.clone());
                asks.push(Ask::Spoken(Box::new(move |heard: &mut dyn FnMut(&str, bool, bool)| {
                    let endpointer = match &judging {
                        Some(j) => {
                            let log: Arc<Mutex<Vec<Value>>> = Arc::default();
                            windows.lock().unwrap_or_else(|e| e.into_inner()).push(log.clone());
                            Some(endpointer(j, log)?)
                        }
                        None => None,
                    };
                    speak(&url, &clip, heard, start, endpointer)
                })));
            }
            let first = asks.remove(0);
            Ok((None, Some((first, asks)), served))
        }
    }
}

/// The terminal put back as it was (the keys it takes) when this goes: at the end of the run, or as a panic unwinds
/// through it while workers of the run still hold the terminal.
struct PutBack(Arc<Terminal>);

pub fn inference_overrides(session: &Options) -> Cfg {
    let mut cfg = Cfg::new();
    if let Some(fast) = session.fast {
        cfg.insert("speed".into(), json!(if fast { "priority" } else { "" }));
    }
    if let Some(reasoning) = &session.reasoning {
        cfg.insert("reasoning".into(), json!(reasoning));
    }
    cfg
}

impl Drop for PutBack {
    fn drop(&mut self) {
        self.0.restore();
    }
}

/// The agent's menu beside the run (Python's Providers, started with it): the model the user picks there, or with
/// kalino login in another terminal when the session follows (kalino start's), made as the session makes its first
/// and handed to the run, which plans with it from the next request on; `over` ends it. Each planner made is kept in
/// `made`, for the record.
fn beside(r: &Run, live: &Live, terminal: &Arc<Terminal>, made: &Arc<Mutex<Vec<Made>>>, over: Arc<AtomicBool>) {
    let store = providers_file();
    let (s, mut session, machine, kept) = (live.s.clone(), r.session.clone(), r.machine.clone(), made.clone());
    // The menu merges explicit switches itself, dropping only those superseded by a tray choice.
    session.fast = None;
    session.reasoning = None;
    let make: menu::Make<Arc<dyn Planner>> = Box::new(move |kind: &str, cfg: &Cfg| {
        let m = planner_for(kind, cfg, &session, machine.clone())?;
        kept.lock().unwrap_or_else(|e| e.into_inner()).push(m.clone());
        Ok(m.planner)
    });
    let (hand, said) = told(terminal.clone(), r.session.conversation, move |planner, name| s.use_planner(planner, name));
    let o = &r.session;
    let m = match Providers::new(make, hand, menu::served(&store, said()), (&r.first.0, &r.first.1), &store,
                                 Path::new(&o.chatgpt_store), said()) {
        Ok(m) => {
            let (runtime, history) = (live.s.clone(), made.clone());
            let input = live.s.clone();
            m.on(r.desk.clone()).input(move |e| input.inbox(e)).inference(inference_overrides(o), move |p| runtime.use_preferences(p), move || {
                for m in history.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                    if m.name == "ChatGPTPlanner" { m.planner.disconnect(); }
                }
            })
        }
        Err(e) => {
            terminal.line(&e.0);
            return;
        }
    };
    let m = if o.follow {                        // after kalino logout there, no model: how to pick one is said
        let how = own::system_of(&r.machine.platform).pick;
        let none = Made { planner: Arc::new(NoModel { how: how.to_string() }), name: "NoModel", server: None };
        made.lock().unwrap_or_else(|e| e.into_inner()).push(none.clone());
        m.following(none.planner, how)
    } else {
        m
    };
    menu::beside(Arc::new(Mutex::new(m)), over);
}

/// How the menu beside a run hands it a model (`use_it`, the runtime's), and what it says there: each a line on the
/// run's terminal, written under its lock as the run's own lines are (written past it, a line broke into the bottom
/// line as that was drawn, and came while the screen was to keep still). Where the run's view shows the runtime's notes
/// (`notes_shown`: Conversation), its word that the model is now another is there already, and the menu's same word
/// is not said again; Timeline shows the trace alone, and the menu's words are the only ones.
pub fn told(terminal: Arc<Terminal>, notes_shown: bool, use_it: impl Fn(Arc<dyn Planner>, &str) + Send + 'static)
            -> (menu::Hand<Arc<dyn Planner>>, impl Fn() -> menu::Say) {
    let switched: Arc<Mutex<Option<String>>> = Arc::default();       // the runtime's word for the last switch
    let noted = switched.clone();
    let hand: menu::Hand<Arc<dyn Planner>> = Box::new(move |planner, name: &str| {
        use_it(planner, name);
        if notes_shown && !name.is_empty() {
            *noted.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(tr("The model is now {name}, from the next request on", &[("name", name)]));
        }
    });
    let say = move || -> menu::Say {
        let (terminal, switched) = (terminal.clone(), switched.clone());
        Box::new(move |line: &str| {
            let mut last = switched.lock().unwrap_or_else(|e| e.into_inner());
            if last.as_deref() == Some(line) {
                *last = None;
            } else {
                terminal.line(line);
            }
        })
    };
    (hand, say)
}

/// How long the words being spoken hold still before the model is asked from them (--early model and probe), and
/// whether that goes by how the agent's microphone hears the user from moment to moment: --hold as given, however
/// they are heard; left out, the session's hold while the microphone hears them all the time and none while it hears
/// them because they asked (they speak to be heard then). Recordings played as requests are spoken as one presses to
/// talk, unless into an open microphone; recordings played as a microphone are heard all the time; the agent's
/// microphone hears as its ear says, which a tap of the talk key on a Mac or Windows switches (Setup.hold_by_ear).
fn holds(o: &Options, said: Option<&Said>) -> (f64, Option<f64>) {
    if o.early == "lull" {
        return (0.0, None);
    }
    if !o.hold_by_ear {
        return (o.hold, None);
    }
    match said {
        Some(Said::Requests(_)) if !o.open_mic => (0.0, None),
        Some(Said::Agent { .. }) => (o.hold, Some(o.hold)),
        _ => (o.hold, None),
    }
}

/// A request to the model as the record keeps it.
fn call_of(c: &Call) -> Value {
    let mut m = Map::new();
    m.insert("request".into(), json!(c.request));
    m.insert("seconds".into(), json!(r3(c.seconds)));
    m.insert("prompt_tokens".into(), json!(c.prompt_tokens));
    m.insert("cached_tokens".into(), json!(c.cached_tokens));
    m.insert("completion_tokens".into(), json!(c.completion_tokens));
    m.insert("finish".into(), json!(c.finish));
    m.insert("think".into(), json!(c.think));
    m.insert("first".into(), json!(c.first));
    m.insert("parts".into(), json!(c.parts));
    m.insert("written".into(), json!(c.written));
    m.insert("cost".into(), json!(c.cost));
    m.insert("reply".into(), json!(c.reply));
    if !c.model.is_empty() {
        m.insert("model".into(), json!(c.model));
    }
    Value::Object(m)
}

/// The run's record (result.json), as Python's session.live writes it: how the session was set, the run in numbers,
/// what was said, every request to the model, each pass of observe, plan and act, and how the desktop waited.
fn record(r: &Run, dialect: &str, live: &Live, result: &RunResult, made: &[Made], windows: Vec<Value>) -> Value {
    let o = &r.session;
    let heard = r.heard.as_ref().is_some_and(Heard::listened);     // a microphone (Python's mic is not None)
    let voices = &o.voice;
    let planner = live.planners.last().unwrap_or(&r.made.planner);    // the model at the end
    let about = |p: &Arc<dyn Planner>| made.iter().rev().find(|m| std::ptr::addr_eq(Arc::as_ptr(&m.planner), Arc::as_ptr(p)));
    let mut m = Map::new();
    let mut put = |k: &str, v: Value| {
        m.insert(k.to_string(), v);
    };
    put("text", json!(o.text));
    put("voice", json!(voices.first()));
    if voices.len() > 1 || !o.then.is_empty() {
        put("then", json!(if voices.len() > 1 { &voices[1..] } else { &o.then[..] }));
    }
    put("open_mic", json!(o.open_mic || heard));
    if o.open_mic || heard {
        put("turns", json!(o.turns));
    }
    if heard {
        put("mic", if o.mic.is_empty() { json!(o.mic_clips) } else { json!(o.mic) });
    }
    put("wait_final", json!(o.wait_final));
    put("early", json!(o.early));
    put("ahead", json!(o.ahead));
    put("hold", json!(o.hold));
    put("model", json!(r.model));
    put("dialect", json!(dialect));
    put("thinking", json!(if o.no_thinking { "off" } else { &o.think }));
    put("recheck", json!(o.recheck));
    if let Some((server, resend)) = about(planner).and_then(|m| m.server.as_ref()) {
        put("server", json!(server));
        put("resend", json!(resend));
    }
    put("batch", json!(o.batch));
    put("terse", json!(o.terse));
    put("quiet", json!(o.quiet));
    put("bare", json!(o.bare));
    put("server_continues", json!(o.server_continues));
    put("final_think", json!(o.final_think));
    put("regroup", json!(o.regroup));
    put("warm", json!(!o.no_warm));
    put("look", json!(o.look));
    for (on, k, v) in [(o.stream_acts, "stream_acts", json!(true)), (o.blind, "blind", json!(true)),
                       (o.act_most != Options::default().act_most, "act_most", json!(o.act_most))] {
        if on {                                   // said where set: a record of a session without them is as before
            put(k, v);
        }
    }
    put("jpeg", json!(o.jpeg));
    put("picture_width", json!(o.picture_width));
    put("delta", json!(o.delta));
    put("delta_whole", json!(o.delta_whole));
    put("effort", json!(o.effort));
    put("think_switch", json!(o.think_switch));
    put("think_cap", json!(o.think_cap));
    if o.api_think_cap != 0 {                     // said where set, as the switches of this kalino's own above
        put("api_think_cap", json!(o.api_think_cap));
    }
    put("check_done", json!(o.check_done));
    if let Value::Object(numbers) = result.summary() {
        for (k, v) in numbers {
            put(&k, v);
        }
    }
    put("speech", result.speech());
    // the windows each turn was judged by (an open microphone's recordings, or a microphone listened to): one turn's
    // alone, or every one's
    put("endpoint", match windows.len() {
        0 => Value::Null,
        1 => windows.into_iter().next().unwrap_or(Value::Null),
        _ => Value::Array(windows),
    });
    put("says", json!(result.says));
    put("calls", Value::Array(live.planners.iter().flat_map(|p| p.calls()).map(|c| call_of(&c)).collect()));
    put("warmups", Value::Array(planner.warmups().into_iter().map(|(s, p, c)| json!([s, p, c])).collect()));
    put("done_checks", Value::Array(live.s.done_checks()));
    put("resalted", json!(planner.resalted()));
    let spent = planner.spend();
    if !spent.is_empty() {
        put("spend", Value::Object(spent));
    }
    if live.planners.len() > 1 {                // the user picked another model meanwhile: each one's kind
        put("planners", json!(live.planners.iter().map(|p| about(p).map_or("", |m| m.name)).collect::<Vec<_>>()));
    }
    put("steps", Value::Array(result.steps.iter().map(|s| json!({"observe": s.observe, "plan": s.plan, "act": s.act,
        "kind": s.kind, "label": s.label, "status": s.status})).collect()));
    let waited = o.settle || !o.computer.is_empty();
    put("settle", if waited { json!(r.desk.waits()) } else { Value::Null });
    put("rests", if waited && o.look { json!(r.desk.rests()) } else { Value::Null });
    put("lookups", json!(r.desk.lookups()));      // ms per click reading the controls under it
    Value::Object(m)
}
