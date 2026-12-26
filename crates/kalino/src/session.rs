//! One session: what the user says or types, planned by a model from the screen and done on a desktop, until it is
//! over. Options is everything a session can be told, with the value each thing has when it is not; kalino live
//! fills one from its command line, and kalino start (start) makes one. The session itself is the engine's: it is
//! handed an Options here (Engine), and runs it.

use kalino_planner::compact::MAX_STEPS;
use kalino_models::chatgpt;
use kalino_base::places;

#[derive(Clone, Debug, PartialEq)]
pub enum SpeechSource {
    Disabled,
    Embedded,
    Gateway(String),
}

impl Options {
    pub fn speech_source(&self, enabled: bool) -> SpeechSource {
        if !enabled { SpeechSource::Disabled }
        else if self.qvoice.is_empty() { SpeechSource::Embedded }
        else { SpeechSource::Gateway(self.qvoice.clone()) }
    }
}

/// All that a session can be told, and what it is when it is not: the one place these values are, as Python's
/// session.Options. What each does is told in kalino live --help (cli), which has a switch for all but `here`,
/// `follow` and `conversation`.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    // what is asked
    pub text: String,
    pub voice: Vec<String>,
    pub then: Vec<String>,
    pub gap: f64,
    // how it is heard
    pub qvoice: String,
    pub local_asr: kalino_voice::hear::LocalAsr,
    pub voice_preset: String,
    pub no_cua: bool,
    pub no_mcp: bool,
    pub mcp_config: String,
    pub voice_threads: usize,
    pub stt: crate::stt::Config,
    pub fast: Option<bool>,
    pub reasoning: Option<String>,
    pub context: String,
    pub hotwords: Vec<String>,
    pub open_mic: bool,
    pub mic: String,
    pub mic_clips: Vec<String>,
    pub turns: String,
    pub jev: String,
    pub jev_key_file: String,
    pub wait_final: bool,
    // spoken: what may come of words not yet final (the core's early): "lull" thinks when the user falls silent and
    // acts once they are done, "model" lets the model act on them, "probe" (the default, as the Python kalino's is
    // lull) lets every step under the bar run: one cheap to undo goes ahead
    pub early: String,
    pub ahead: i64,                      // early model: new words cancel the plan out and ask again at once
    pub hold: f64,                       // seconds the words being spoken hold still before they are asked from
    // the hold is for a microphone that hears the user all the time; while it hears them because they asked (a tap
    // of the talk key) there is none: true unless --hold is given, which holds either way. Not one of Python's.
    pub hold_by_ear: bool,
    // the desktop
    pub desktop: String,
    pub agent: String,
    pub agent_token_file: String,
    pub computer: String,
    pub computer_token_file: String,
    pub here: bool,                      // that one is on this computer, at no tunnel's other end
    pub after: f64,
    pub settle: bool,
    pub look: bool,
    pub jpeg: bool,
    pub picture_width: i64,
    // the model
    pub model: String,
    pub model_url: String,
    pub key: String,
    pub key_file: String,
    pub api_key_file: String,
    pub chatgpt_store: String,
    pub pick_model: bool,
    pub follow: bool,                    // goes over to the model that kalino login puts in use meanwhile
    pub spend_cap: f64,
    pub spend_ledger: String,
    pub max_calls: i64,
    // how it thinks and is asked
    pub no_thinking: bool,
    pub think: String,
    pub effort: String,
    pub think_switch: String,
    pub think_cap: i64,
    // the thinking cap of an API that switches thinking off (DeepSeek's): a reply whose thinking reaches this many
    // tokens before its words or calls begin is cut off there and asked for again without thinking (models' chat,
    // think_cap), a request more where a Qwen's server ends the thinking itself (think_cap); --think-cap sets both, 0
    // is none. Not one of Python's.
    pub api_think_cap: i64,
    pub recheck: bool,
    pub final_think: String,
    pub dialect: String,
    pub batch: bool,
    pub terse: bool,
    pub quiet: bool,
    pub bare: bool,
    pub server_continues: bool,
    pub regroup: String,
    pub no_warm: bool,
    pub resend_images: bool,
    pub keep_pictures: i64,
    pub fold: i64,
    pub delta: f64,
    pub delta_whole: i64,
    // how its steps go: this kalino's own, which Python's never had (not among its fields)
    pub stream_acts: bool,
    pub blind: bool,
    pub act_most: i64,
    // when it asks, checks and ends
    pub dangerously_skip_approvals: Vec<String>,
    pub check_done: i64,
    pub watch: String,
    pub conversation: bool,              // the terminal shows what the user needs, not every line of the trace
    pub timeout: f64,
    pub out: String,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            text: String::new(), voice: Vec::new(), then: Vec::new(), gap: 1.5,
            voice_preset: String::new(), no_cua: false, voice_threads: kalino_voice::hear::default_threads(),
            no_mcp: false, mcp_config: String::new(),
            qvoice: String::new(), local_asr: Default::default(), stt: Default::default(), fast: None, reasoning: None,
            context: String::new(), hotwords: Vec::new(), open_mic: false,
            mic: String::new(), mic_clips: Vec::new(), turns: "local".into(), jev: "http://127.0.0.1:18773".into(),
            // the developer's own, in the checkout kalino live is run from
            jev_key_file: ["runs", "planner", "jev.json"].iter().collect::<std::path::PathBuf>().display().to_string(),
            wait_final: false, early: "probe".into(), ahead: 0, hold: 0.5, hold_by_ear: true,
            desktop: "http://127.0.0.1:5000".into(), agent: String::new(), agent_token_file: String::new(),
            computer: String::new(), computer_token_file: places::agent_token().display().to_string(), here: false,
            after: 0.5, settle: false, look: false, jpeg: false, picture_width: 0,
            model: String::new(), model_url: "http://127.0.0.1:18038/v1".into(), key: String::new(),
            key_file: String::new(), api_key_file: String::new(), chatgpt_store: chatgpt::store().display().to_string(),
            pick_model: false, follow: false, spend_cap: 0.0, spend_ledger: String::new(), max_calls: MAX_STEPS as i64,
            no_thinking: false, think: "on".into(), effort: "low".into(), think_switch: "template".into(), think_cap: 0,
            api_think_cap: 0, recheck: false, final_think: "always".into(), dialect: String::new(), batch: false,
            terse: false, quiet: false, bare: false, server_continues: false, regroup: "end".into(), no_warm: false,
            resend_images: false, keep_pictures: 20, fold: 10, delta: 0.0, delta_whole: 0, stream_acts: false,
            blind: false, act_most: kalino_planner::chatgpt::ACT_MOST as i64,
            dangerously_skip_approvals: Vec::new(), check_done: 0, watch: String::new(), conversation: false,
            timeout: 600.0, out: String::new(),
        }
    }
}

impl Options {
    /// Every field by its name, as Python's vars(Options) has them.
    pub fn fields(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        m.insert("text".into(), serde_json::json!(self.text));
        m.insert("voice".into(), serde_json::json!(self.voice));
        m.insert("then".into(), serde_json::json!(self.then));
        m.insert("gap".into(), serde_json::json!(self.gap));
        m.insert("qvoice".into(), serde_json::json!(self.qvoice));
        m.insert("context".into(), serde_json::json!(self.context));
        m.insert("hotwords".into(), serde_json::json!(self.hotwords));
        m.insert("open_mic".into(), serde_json::json!(self.open_mic));
        m.insert("mic".into(), serde_json::json!(self.mic));
        m.insert("mic_clips".into(), serde_json::json!(self.mic_clips));
        m.insert("turns".into(), serde_json::json!(self.turns));
        m.insert("jev".into(), serde_json::json!(self.jev));
        m.insert("jev_key_file".into(), serde_json::json!(self.jev_key_file));
        m.insert("wait_final".into(), serde_json::json!(self.wait_final));
        m.insert("early".into(), serde_json::json!(self.early));
        m.insert("ahead".into(), serde_json::json!(self.ahead));
        m.insert("hold".into(), serde_json::json!(self.hold));
        m.insert("desktop".into(), serde_json::json!(self.desktop));
        m.insert("agent".into(), serde_json::json!(self.agent));
        m.insert("agent_token_file".into(), serde_json::json!(self.agent_token_file));
        m.insert("computer".into(), serde_json::json!(self.computer));
        m.insert("computer_token_file".into(), serde_json::json!(self.computer_token_file));
        m.insert("here".into(), serde_json::json!(self.here));
        m.insert("after".into(), serde_json::json!(self.after));
        m.insert("settle".into(), serde_json::json!(self.settle));
        m.insert("look".into(), serde_json::json!(self.look));
        m.insert("jpeg".into(), serde_json::json!(self.jpeg));
        m.insert("picture_width".into(), serde_json::json!(self.picture_width));
        m.insert("model".into(), serde_json::json!(self.model));
        m.insert("model_url".into(), serde_json::json!(self.model_url));
        m.insert("key".into(), serde_json::json!(self.key));
        m.insert("key_file".into(), serde_json::json!(self.key_file));
        m.insert("api_key_file".into(), serde_json::json!(self.api_key_file));
        m.insert("chatgpt_store".into(), serde_json::json!(self.chatgpt_store));
        m.insert("pick_model".into(), serde_json::json!(self.pick_model));
        m.insert("follow".into(), serde_json::json!(self.follow));
        m.insert("spend_cap".into(), serde_json::json!(self.spend_cap));
        m.insert("spend_ledger".into(), serde_json::json!(self.spend_ledger));
        m.insert("max_calls".into(), serde_json::json!(self.max_calls));
        m.insert("no_thinking".into(), serde_json::json!(self.no_thinking));
        m.insert("think".into(), serde_json::json!(self.think));
        m.insert("effort".into(), serde_json::json!(self.effort));
        m.insert("think_switch".into(), serde_json::json!(self.think_switch));
        m.insert("think_cap".into(), serde_json::json!(self.think_cap));
        m.insert("recheck".into(), serde_json::json!(self.recheck));
        m.insert("final_think".into(), serde_json::json!(self.final_think));
        m.insert("dialect".into(), serde_json::json!(self.dialect));
        m.insert("batch".into(), serde_json::json!(self.batch));
        m.insert("terse".into(), serde_json::json!(self.terse));
        m.insert("quiet".into(), serde_json::json!(self.quiet));
        m.insert("bare".into(), serde_json::json!(self.bare));
        m.insert("server_continues".into(), serde_json::json!(self.server_continues));
        m.insert("regroup".into(), serde_json::json!(self.regroup));
        m.insert("no_warm".into(), serde_json::json!(self.no_warm));
        m.insert("resend_images".into(), serde_json::json!(self.resend_images));
        m.insert("keep_pictures".into(), serde_json::json!(self.keep_pictures));
        m.insert("fold".into(), serde_json::json!(self.fold));
        m.insert("delta".into(), serde_json::json!(self.delta));
        m.insert("delta_whole".into(), serde_json::json!(self.delta_whole));
        m.insert("dangerously_skip_approvals".into(), serde_json::json!(self.dangerously_skip_approvals));
        m.insert("check_done".into(), serde_json::json!(self.check_done));
        m.insert("watch".into(), serde_json::json!(self.watch));
        m.insert("conversation".into(), serde_json::json!(self.conversation));
        m.insert("timeout".into(), serde_json::json!(self.timeout));
        m.insert("out".into(), serde_json::json!(self.out));
        m
    }
}

/// What kalino start has set up when the session can begin: the agent on this desktop, up (its address and token are
/// in the session already), the model picked (kind "" when there is none yet: the agent's menu picks one meanwhile,
/// the session's pick_model), whether the user is to be heard, and the session itself, its record's folder in `out`.
pub struct Begun {
    pub session: Options,
    pub agent: std::sync::Arc<kalino_desktop::own::Agent>,
    pub kind: String,
    pub cfg: serde_json::Map<String, serde_json::Value>,
    pub voice: bool,
    /// What the user is heard with (crates/voice's ears, loaded): the agent's microphone goes to them, when `voice`.
    pub ears: Option<std::sync::Arc<kalino_voice::gateway::Ears>>,
}

/// Where a session goes once kalino has it set up: the engine runs it, on the wall clock, until it is over, and says
/// how it ended (0 done or answered, 1 not, 2 could not begin, 3 the approved sum is spent).
pub trait Engine {
    /// kalino live: what its command line says.
    fn live(&self, options: Options) -> i32;
    /// kalino start, once the agent is up and the model picked: the engine loads speech recognition when the user is
    /// to be heard (its lines as Python's start says them: under_way, then done), says the last lines before the
    /// session (start::ready), and runs it until Ctrl-C, stopping as Ctrl-C stops it when the agent ends first
    /// (start::agent_gone says so). kalino start stops the agent after, and the thread that started it ends then.
    fn start(&self, begun: Begun) -> i32;
}

