use kalino_base::protocol::*;
use kalino_desktop::drive::{Desktop, Outcome, Trouble};
use kalino_desktop::media::{
    matches_foreground, select_session, verify_media_transition, MediaIntent, PlaybackStatus,
    SessionInfo, SessionSelection,
};
use kalino_engine::fast_cmd::{
    self, FastCmd, FastCmdExecutor, FastCmdOutcome, NativeFastCmdExecutor,
};
use kalino_engine::live::{Live, Setup};
use kalino_engine::machine::{Core, CoreConfig};
use kalino_planner::brief::{Call, Failed, Planner};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// -------------------------------------------------------------------------
// 1. Deterministic short-command parsing tests
// -------------------------------------------------------------------------

#[test]
fn parses_media_scroll_and_volume_commands_with_politeness() {
    let cases = [
        // Media pause
        ("暂停", FastCmd::MediaPause),
        ("暂停一下", FastCmd::MediaPause),
        ("嗯，帮我暂停一下吧！", FastCmd::MediaPause),
        ("麻烦你暂停视频", FastCmd::MediaPause),
        ("停一下视频", FastCmd::MediaPause),
        ("暂停一下视频", FastCmd::MediaPause),
        ("帮我把视频暂停一下", FastCmd::MediaPause),
        ("pause", FastCmd::MediaPause),
        ("Please pause the video.", FastCmd::MediaPause),
        // Media resume
        ("继续播放", FastCmd::MediaResume),
        ("恢复播放", FastCmd::MediaResume),
        ("帮我播放视频吧", FastCmd::MediaResume),
        ("resume", FastCmd::MediaResume),
        ("play music please", FastCmd::MediaResume),
        // Media next / prev
        ("下一首", FastCmd::MediaNext),
        ("切下一首吧", FastCmd::MediaNext),
        ("下一集", FastCmd::MediaNext),
        ("上一首", FastCmd::MediaPrev),
        ("帮我换上一首", FastCmd::MediaPrev),
        ("next song", FastCmd::MediaNext),
        ("previous track", FastCmd::MediaPrev),
        // Scroll
        ("往下滑", FastCmd::Scroll { down: true, amount: 6 }),
        ("向下滚动一下", FastCmd::Scroll { down: true, amount: 6 }),
        ("再往下", FastCmd::Scroll { down: true, amount: 6 }),
        ("往上滑", FastCmd::Scroll { down: false, amount: 6 }),
        ("向上滚动", FastCmd::Scroll { down: false, amount: 6 }),
        ("再往上", FastCmd::Scroll { down: false, amount: 6 }),
        ("滑到底", FastCmd::Scroll { down: true, amount: 30 }),
        ("回到顶部", FastCmd::Scroll { down: false, amount: 30 }),
        ("scroll down please", FastCmd::Scroll { down: true, amount: 6 }),
        ("scroll to top", FastCmd::Scroll { down: false, amount: 30 }),
        // Volume & mute
        ("静音", FastCmd::VolumeMute { mute: Some(true) }),
        ("麻烦静音一下", FastCmd::VolumeMute { mute: Some(true) }),
        ("取消静音", FastCmd::VolumeMute { mute: Some(false) }),
        ("把声音打开", FastCmd::VolumeMute { mute: Some(false) }),
        ("声音大一点", FastCmd::VolumeStep { up: true }),
        ("把音量调大一点吧", FastCmd::VolumeStep { up: true }),
        ("声音小一点", FastCmd::VolumeStep { up: false }),
        ("麻烦把声音调小一点", FastCmd::VolumeStep { up: false }),
        ("mute", FastCmd::VolumeMute { mute: Some(true) }),
        ("unmute", FastCmd::VolumeMute { mute: Some(false) }),
        ("volume up", FastCmd::VolumeStep { up: true }),
        ("turn down the volume", FastCmd::VolumeStep { up: false }),
    ];

    for (input, expected) in cases {
        assert_eq!(
            fast_cmd::parse(input),
            Some(expected),
            "expected `{input}` to parse as {expected:?}"
        );
    }
}

// -------------------------------------------------------------------------
// 2. Anti-false-positive boundary tests
// -------------------------------------------------------------------------

#[test]
fn rejects_compound_negated_conditional_long_and_ambiguous_sentences() {
    let rejected = [
        // Compound multi-action sentences
        "暂停一下然后帮我点点赞",
        "先暂停视频然后把标题发给微信",
        "往下滑顺便帮我截个图",
        "静音并且关闭浏览器",
        "暂停，帮我发个消息",
        "pause and open chrome",
        "scroll down then click submit",
        // Conditionals
        "如果声音太大就调小一点",
        "要是还在播就暂停一下",
        "if it is playing pause it",
        // Negations
        "别暂停",
        "不要暂停视频",
        "取消暂停",
        "不要静音",
        "先别调大声音",
        "don't pause",
        "do not mute",
        // Questions
        "暂停了吗？",
        "能调大声音吗？",
        "is it muted?",
        // Non-media task verbs
        "暂停任务",
        "暂停下载",
        "暂停同步",
        "pause download",
        // Bare core resume/stop phrases must stay with Core state machine
        "继续",
        "continue",
        "停",
        "停下",
        "停止",
        // Overlong sentence
        "请你帮我把当前正在播放的这个非常长的教学视频暂停一下方便我记笔记",
        // Empty / filler
        "",
        "   ",
        "嗯",
    ];

    for input in rejected {
        assert_eq!(
            fast_cmd::parse(input),
            None,
            "must NOT intercept `{input}` as deterministic fast command"
        );
    }
}

// -------------------------------------------------------------------------
// 3. Pure GSMTC session selection & transition verification tests
// -------------------------------------------------------------------------

fn make_session(
    index: usize,
    source_app: &str,
    title: &str,
    status: PlaybackStatus,
    is_current: bool,
) -> SessionInfo {
    SessionInfo {
        index,
        source_app: source_app.into(),
        title: title.into(),
        artist: String::new(),
        status,
        is_current,
        can_pause: true,
        can_play: true,
        can_toggle: true,
        can_next: true,
        can_prev: true,
    }
}

#[test]
fn gsmtc_select_session_prefers_foreground_playing_and_never_blindly_pauses() {
    assert!(matches_foreground("MSEdge", "msedge.exe"));
    assert!(matches_foreground("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "Spotify.exe"));
    assert!(!matches_foreground("msedge.exe", ""));

    let sessions = vec![
        make_session(0, "cloudmusic.exe", "背景歌", PlaybackStatus::Playing, true),
        make_session(1, "MSEdge", "Rust 教程 - Bilibili", PlaybackStatus::Playing, false),
        make_session(2, "Spotify.exe", "Paused Track", PlaybackStatus::Paused, false),
    ];

    // Foreground is Edge: must pick Edge (index 1), NOT system-default index 0.
    assert_eq!(
        select_session(MediaIntent::Pause, &sessions, Some("msedge.exe")),
        SessionSelection::Selected(1)
    );

    // Foreground is VS Code (no media session): pick current Playing session (index 0).
    assert_eq!(
        select_session(MediaIntent::Pause, &sessions, Some("Code.exe")),
        SessionSelection::Selected(0)
    );

    // Resume when Spotify is paused: must pick Paused session (index 2), never toggle Playing!
    assert_eq!(
        select_session(MediaIntent::Resume, &sessions, Some("Code.exe")),
        SessionSelection::Selected(2)
    );

    // Pause when NO session is Playing: must return NoMatch (never blindly pause).
    let all_paused = vec![
        make_session(0, "MSEdge", "Video", PlaybackStatus::Paused, true),
        make_session(1, "Spotify.exe", "Song", PlaybackStatus::Stopped, false),
    ];
    assert_eq!(
        select_session(MediaIntent::Pause, &all_paused, Some("msedge.exe")),
        SessionSelection::NoMatch("no_playing_session")
    );

    // Resume when multiple sessions are Paused: prefer foreground match.
    let multi_paused = vec![
        make_session(0, "Spotify.exe", "Song", PlaybackStatus::Paused, true),
        make_session(1, "chrome.exe", "YouTube Video", PlaybackStatus::Paused, false),
    ];
    assert_eq!(
        select_session(MediaIntent::Resume, &multi_paused, Some("chrome.exe")),
        SessionSelection::Selected(1)
    );

    // Empty session list.
    assert_eq!(
        select_session(MediaIntent::Pause, &[], Some("msedge.exe")),
        SessionSelection::NoMatch("no_sessions")
    );
}

#[test]
fn gsmtc_verify_media_transition_detects_real_change_and_unchanged_fallback() {
    // Pause succeeds only when status transitions to Paused/Stopped.
    assert!(verify_media_transition(
        MediaIntent::Pause,
        PlaybackStatus::Playing,
        PlaybackStatus::Paused,
        "A",
        "A",
    ));
    assert!(!verify_media_transition(
        MediaIntent::Pause,
        PlaybackStatus::Playing,
        PlaybackStatus::Playing,
        "A",
        "A",
    ));

    // Resume succeeds only when status reaches Playing.
    assert!(verify_media_transition(
        MediaIntent::Resume,
        PlaybackStatus::Paused,
        PlaybackStatus::Playing,
        "A",
        "A",
    ));
    assert!(!verify_media_transition(
        MediaIntent::Resume,
        PlaybackStatus::Paused,
        PlaybackStatus::Paused,
        "A",
        "A",
    ));

    // Skip track detects title change or Changing state.
    assert!(verify_media_transition(
        MediaIntent::Next,
        PlaybackStatus::Playing,
        PlaybackStatus::Playing,
        "Song A",
        "Song B",
    ));
    assert!(verify_media_transition(
        MediaIntent::Prev,
        PlaybackStatus::Playing,
        PlaybackStatus::Changing,
        "Song A",
        "Song A",
    ));
}

// -------------------------------------------------------------------------
// 4. End-to-end Mock Executor + Live Runtime tests
// -------------------------------------------------------------------------

#[derive(Default)]
struct MockDesktop {
    observes: AtomicUsize,
    executed: Mutex<Vec<Action>>,
    chats: Mutex<Vec<(String, String)>>,
    replies: Mutex<Vec<(String, String)>>,
}

impl Desktop for MockDesktop {
    fn observe(&self, obs_id: &str, t: f64) -> Result<Observation, Trouble> {
        self.observes.fetch_add(1, Ordering::SeqCst);
        Ok(Observation {
            obs_id: obs_id.into(),
            t: t.into(),
            clock: String::new(),
            tz: String::new(),
            frontmost: "msedge.exe".into(),
            focused: "win-1".into(),
            windows: vec![],
            elements: vec![],
            screen: Screen {
                width: 1280.into(),
                height: 720.into(),
                scale: 1.into(),
                origin: "top-left".into(),
            },
            image: String::new(),
        })
    }

    fn focused_id(&self) -> Result<String, Trouble> {
        Ok("win-1".into())
    }

    fn focused(&self) -> Result<(String, String), Trouble> {
        Ok(("win-1".into(), "msedge.exe".into()))
    }

    fn execute(&self, a: &Action, _rest: bool) -> Result<Outcome, Trouble> {
        self.executed.lock().unwrap().push(a.clone());
        Ok(("done".into(), String::new()))
    }

    fn serves(&self, name: &str) -> bool {
        matches!(name, "chat" | "show")
    }

    fn chat(&self, who: &str, text: &str, _key: &str, _detail: &str, _tone: &str) {
        self.chats.lock().unwrap().push((who.into(), text.into()));
    }

    fn reply(&self, who: &str, text: &str) {
        self.replies.lock().unwrap().push((who.into(), text.into()));
    }
}

struct CountingPlanner {
    calls: AtomicUsize,
    reply_text: String,
}

impl CountingPlanner {
    fn new(reply_text: &str) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            reply_text: reply_text.into(),
        }
    }
}

impl Planner for CountingPlanner {
    fn plan(&self, _req: &Plan) -> Result<Decision, Failed> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Decision {
            kind: "say".into(),
            text: self.reply_text.clone(),
            ..Decision::default()
        })
    }

    fn calls(&self) -> Vec<Call> {
        Vec::new()
    }
}

struct MockFastExecutor {
    calls: Mutex<Vec<FastCmd>>,
    succeed: bool,
}

impl MockFastExecutor {
    fn ok() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            succeed: true,
        }
    }

    fn fallback() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            succeed: false,
        }
    }
}

impl FastCmdExecutor for MockFastExecutor {
    fn execute(&self, cmd: FastCmd, _desktop: &dyn Desktop) -> FastCmdOutcome {
        self.calls.lock().unwrap().push(cmd);
        if self.succeed {
            FastCmdOutcome::Done {
                kind: cmd.kind_name().into(),
                args: cmd.args_json(),
                label: cmd.action_label().into(),
                detail: "mock gsmtc Playing->Paused (18ms)".into(),
                reply: "已暂停 Rust 教程".into(),
                elapsed_ms: 18,
            }
        } else {
            FastCmdOutcome::Fallback {
                reason: "no_playing_session".into(),
            }
        }
    }
}

fn temp_trace(name: &str) -> std::path::PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    p.push(format!("kalino_fast_cmd_{name}_{nanos}.jsonl"));
    p
}

#[test]
fn e2e_fast_cmd_hits_with_zero_planner_calls_and_replies_immediately() {
    let desktop = Arc::new(MockDesktop::default());
    let planner = Arc::new(CountingPlanner::new("from planner"));
    let exec = Arc::new(MockFastExecutor::ok());
    let trace = temp_trace("hit");

    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("test", CoreConfig::default(), None)),
        &trace,
        Setup {
            fast_cmd: Some(exec.clone()),
            ..Setup::default()
        },
    )
    .unwrap();

    let res = live.run("帮我暂停视频一下", 5.0, &[], 0.0, None);

    assert_eq!(planner.calls.load(Ordering::SeqCst), 0, "planner must NOT be called");
    assert_eq!(desktop.observes.load(Ordering::SeqCst), 0, "no screenshot/observe needed");
    assert_eq!(*exec.calls.lock().unwrap(), vec![FastCmd::MediaPause]);
    assert_eq!(res.status, "replied");
    assert_eq!(res.says, vec!["已暂停 Rust 教程".to_string()]);
    assert_eq!(
        *desktop.replies.lock().unwrap(),
        vec![("assistant".into(), "已暂停 Rust 教程".into())]
    );

    let trace_text = std::fs::read_to_string(&trace).unwrap_or_default();
    let has_fast_cmd_trace = trace_text.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .is_some_and(|v| v["fast_cmd"] == json!(true) && v["elapsed_ms"] == json!(18))
    });
    assert!(has_fast_cmd_trace, "trace should record fast_cmd=true and elapsed_ms=18, got:\n{trace_text}");
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn e2e_fast_cmd_never_fires_on_partial_speech_only_on_final() {
    let desktop = Arc::new(MockDesktop::default());
    let planner = Arc::new(CountingPlanner::new("from planner"));
    let exec = Arc::new(MockFastExecutor::ok());
    let trace = temp_trace("partial_vs_final");

    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("test", CoreConfig { session: true, ..CoreConfig::default() }, None)),
        &trace,
        Setup {
            fast_cmd: Some(exec.clone()),
            ..Setup::default()
        },
    )
    .unwrap();

    live.deliver(Event::Start(Start { t: 0.0.into() }));
    // Partial utterance MUST NOT execute the short command.
    live.deliver(Event::Speech(Speech {
        t: 0.2.into(),
        text: "暂停视频".into(),
        r#final: false,
        lull: false,
    }));
    assert!(
        exec.calls.lock().unwrap().is_empty(),
        "fast command must never trigger on partial speech"
    );
    assert_eq!(planner.calls.load(Ordering::SeqCst), 0);

    // Confirmed final utterance executes immediately with 0 planner calls.
    live.deliver(Event::Speech(Speech {
        t: 0.5.into(),
        text: "暂停视频".into(),
        r#final: true,
        lull: false,
    }));
    assert_eq!(*exec.calls.lock().unwrap(), vec![FastCmd::MediaPause]);
    assert_eq!(planner.calls.load(Ordering::SeqCst), 0);
    assert_eq!(live.says, vec!["已暂停 Rust 教程".to_string()]);
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn e2e_fast_cmd_fallback_seamlessly_delegates_to_planner() {
    let desktop = Arc::new(MockDesktop::default());
    let planner = Arc::new(CountingPlanner::new("大模型接管完成"));
    let exec = Arc::new(MockFastExecutor::fallback());
    let trace = temp_trace("fallback");

    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("test", CoreConfig::default(), None)),
        &trace,
        Setup {
            fast_cmd: Some(exec.clone()),
            ..Setup::default()
        },
    )
    .unwrap();

    let res = live.run("暂停视频", 5.0, &[], 0.0, None);

    assert_eq!(*exec.calls.lock().unwrap(), vec![FastCmd::MediaPause]);
    assert_eq!(planner.calls.load(Ordering::SeqCst), 1, "must fall back to planner on miss");
    assert_eq!(desktop.observes.load(Ordering::SeqCst), 1);
    assert_eq!(res.status, "replied");
    assert_eq!(res.says, vec!["大模型接管完成".to_string()]);
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn e2e_compound_sentence_bypasses_fast_cmd_and_goes_to_planner() {
    let desktop = Arc::new(MockDesktop::default());
    let planner = Arc::new(CountingPlanner::new("已按多步计划处理"));
    let exec = Arc::new(MockFastExecutor::ok());
    let trace = temp_trace("compound");

    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("test", CoreConfig::default(), None)),
        &trace,
        Setup {
            fast_cmd: Some(exec.clone()),
            ..Setup::default()
        },
    )
    .unwrap();

    let res = live.run("先暂停视频然后把标题发给微信", 5.0, &[], 0.0, None);

    assert!(exec.calls.lock().unwrap().is_empty(), "compound sentence must not hit fast_cmd");
    assert_eq!(planner.calls.load(Ordering::SeqCst), 1);
    assert_eq!(res.says, vec!["已按多步计划处理".to_string()]);
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn e2e_native_scroll_executes_directly_with_zero_planner_calls() {
    let desktop = Arc::new(MockDesktop::default());
    let planner = Arc::new(CountingPlanner::new("should not run"));
    let trace = temp_trace("scroll");

    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("test", CoreConfig { session: true, ..CoreConfig::default() }, None)),
        &trace,
        Setup {
            fast_cmd: Some(Arc::new(NativeFastCmdExecutor)),
            ..Setup::default()
        },
    )
    .unwrap();

    live.deliver(Event::Start(Start { t: 0.0.into() }));
    live.deliver(Event::Typed(Typed { t: 0.1.into(), text: "往下滑".into() }));
    live.deliver(Event::Typed(Typed { t: 0.2.into(), text: "回到顶部".into() }));

    assert_eq!(planner.calls.load(Ordering::SeqCst), 0);
    let actions = desktop.executed.lock().unwrap();
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].kind, "scroll");
    assert_eq!(actions[0].args["amount"], json!(-6));
    assert_eq!(actions[1].kind, "scroll");
    assert_eq!(actions[1].args["amount"], json!(30));
    assert_eq!(live.says, vec!["已向下滚动".to_string(), "已回到顶部".to_string()]);
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn e2e_fast_cmd_does_not_fire_while_awaiting_approval() {
    let desktop = Arc::new(MockDesktop::default());
    let planner = Arc::new(CountingPlanner::new("should not run"));
    let exec = Arc::new(MockFastExecutor::ok());
    let trace = temp_trace("asked_guard");

    // Put Core into awaiting-approval ("asked") state before handing it to Live.
    let mut core = Core::new("test", CoreConfig::default(), None);
    let out = core.handle(&Event::Typed(Typed { t: 0.1.into(), text: "run shell".into() }));
    let obs_req = out.iter().find_map(|e| match e {
        Effect::Observe(o) => Some(o.request.clone()),
        _ => None,
    }).unwrap();
    let obs = serde_json::from_value(json!({
        "obs_id": "o1", "t": 0.2, "clock": "", "tz": "",
        "frontmost": "app", "focused": "win-1", "windows": [], "elements": [],
        "screen": {"width": 800, "height": 600, "scale": 1}
    })).unwrap();
    let out = core.handle(&Event::Observed(Observed {
        t: 0.2.into(), request: obs_req, observation: Some(obs), error: String::new(),
    }));
    let plan_req = out.iter().find_map(|e| match e {
        Effect::Plan(p) => Some(p.request.clone()),
        _ => None,
    }).unwrap();
    let risky = Step {
        kind: "run_command".into(),
        args: json!({"command": "Remove-Item important.txt"}).as_object().unwrap().clone(),
        ..Step::default()
    };
    let _ = core.handle(&Event::Planned(Planned {
        t: 0.3.into(),
        request: plan_req,
        decision: Some(Decision { kind: "act".into(), step: Some(risky), ..Decision::default() }),
        ..Planned::default()
    }));
    assert!(kalino_engine::live::Machine::state(&core).asked);

    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(core),
        &trace,
        Setup {
            fast_cmd: Some(exec.clone()),
            ..Setup::default()
        },
    )
    .unwrap();

    live.deliver(Event::Typed(Typed { t: 0.4.into(), text: "暂停".into() }));
    assert!(
        exec.calls.lock().unwrap().is_empty(),
        "must not fire fast_cmd while Core is awaiting approval"
    );
    let _ = std::fs::remove_file(&trace);
}

#[cfg(windows)]
#[test]
fn windows_foreground_process_probe_is_safe() {
    // Must never panic or fail memory safety when probing foreground process on Windows.
    let _ = kalino_desktop::media::foreground_process_name();
}
