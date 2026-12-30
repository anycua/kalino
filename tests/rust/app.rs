//! The agent's side of its window on a stand-in desktop, the window itself the commands it is given: how the app stands
//! reaches the page once it loads, the conversation's first line opens the window, the page's host events are done
//! here and its other events go to the core, the tray menu does what it says; and as the app, the core is its child,
//! started with its flags and stopped before Kalino quits.
use super::*;
use crate::fake::FakeDesktop;
use crate::http::{Request, Response};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct Window {
    told: Arc<Mutex<Vec<Json>>>,
    left: Arc<AtomicBool>,
    app: Arc<App>,
    agent: Arc<Agent>,
}

fn window() -> Window {
    let agent = Agent::new(Arc::new(FakeDesktop::new()));
    let told = Arc::new(Mutex::new(Vec::new()));
    let left = Arc::new(AtomicBool::new(false));
    let (t, l) = (told.clone(), left.clone());
    let app = App::new(agent.clone(), move |c: &Json| t.lock().unwrap().push(c.clone()), "",
                       move || l.store(true, Ordering::SeqCst));
    Window { told, left, app, agent }
}

impl Window {
    /// The commands given since the last look, and none kept.
    fn commands(&self) -> Vec<Json> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }

    /// The messages the page was given since the last look.
    fn page(&self) -> Vec<Value> {
        self.commands().iter().filter_map(|c| c.get("eval")?.as_str().map(String::from)).flat_map(|script| {
            let head = format!("window.{}(", bridge::DELIVER);
            serde_json::from_str::<Vec<Value>>(&script[head.len()..script.len() - 2]).unwrap()
        }).collect()
    }

    fn sent(&self, event: &str) {
        self.app.happened(Happened::Page(event.into()));
    }
}

fn sample(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../protocol/samples/{name}.json")))
        .unwrap()
}

fn object(v: Value) -> Json {
    v.as_object().cloned().unwrap()
}

/// The core's settings (protocol/samples/show-config.json) with the user heard all the time or not.
fn config(always: bool) -> Json {
    let mut shown: Value = serde_json::from_str(&sample("show-config")).unwrap();
    for item in shown["config"].as_array_mut().unwrap() {
        if item["name"] == bridge::ALWAYS_LISTEN {
            item["value"] = json!(always);
        }
    }
    object(shown)
}

#[test]
fn how_the_app_stands_reaches_the_page_once_it_loads() {
    let w = window();
    assert!(w.page().is_empty(), "nothing before the page has loaded");
    w.app.happened(Happened::Loaded);
    assert_eq!(w.page(), [json!({"host": {"permissions": {"missing": []}, "listening": true, "always": true}})]);
    w.agent.ear.set_always(false);
    assert_eq!(w.page(), [json!({"host": {"permissions": {"missing": []}, "listening": false, "always": false}})],
               "and on every change, as it is");
}

#[test]
fn the_conversations_first_line_opens_the_window() {
    let w = window();
    w.app.show(&object(json!({"state": "Acting", "status": "Acting"})));
    assert!(!w.commands().iter().any(|c| c.contains_key("show")));
    w.app.show(&object(json!({"chat": {"who": "user", "text": "open the mail"}})));
    assert!(w.commands().contains(&window::show(Layout::Panel)));
    w.app.hide();
    w.app.show(&object(json!({"chat": {"who": "assistant", "text": "Opened it"}})));
    assert!(!w.commands().iter().any(|c| c.contains_key("show")), "once only: hidden stays hidden");
    w.app.happened(Happened::Loaded);
    assert_eq!(w.page().len(), 4, "how the app stands, the state and both lines");
}

#[test]
fn a_background_chat_is_available_when_the_user_opens_the_window() {
    let w = window();
    let line = json!({"chat": {"who": "user", "text": "open the mail"}});
    w.app.update(&object(line.clone()));
    w.app.update(&config(false));
    assert!(!w.app.shown() && !w.agent.ear.always());
    assert!(!w.commands().iter().any(|c| c.contains_key("show")));
    w.app.happened(Happened::Menu(item::SHOW.into()));
    assert!(w.commands().contains(&window::show(Layout::Panel)));
    w.app.happened(Happened::Loaded);
    assert!(w.page().contains(&line));
    w.app.minimize();
    assert!(!w.app.shown());
    w.app.happened(Happened::Focused(true));
    assert!(w.app.shown());
    w.app.happened(Happened::Focused(false));
    assert!(w.app.shown(), "switching focus does not hide a window");
    w.agent.hand.hearing();
    w.app.quit();
    assert_eq!(w.agent.hand.wait_escapes(0, 0.0)["escapes"], json!(0));
}

#[test]
fn the_pages_host_events_are_done_here_and_its_other_events_go_to_the_core() {
    let w = window();
    w.sent(&sample("host-layout"));
    assert!(w.commands().contains(&window::show(Layout::Window)));
    w.sent(&sample("host-hide"));
    assert!(w.commands().contains(&window::hide()) && !w.app.shown());
    w.sent(r#"{"kind": "listen", "on": true}"#);
    w.app.show(&config(false));                 // the core's settings: not all the time
    assert!(w.agent.ear.listening() && !w.agent.ear.always());
    w.agent.hand.hearing();
    w.sent(&sample("host-stop"));
    assert_eq!(w.agent.hand.wait_escapes(0, 0.0)["escapes"], json!(1), "a stop is the Esc the core hears");
    w.sent(&sample("event-say"));
    w.sent("not an event");
    let inbox = w.agent.inbox.wait(0, 0.0);
    let said = &inbox["events"].as_array().unwrap()[0];
    assert_eq!((said["kind"].as_str(), inbox["events"].as_array().unwrap().len()), (Some("say"), 1));
    assert!(!w.left.load(Ordering::SeqCst));
    w.sent(&sample("host-quit"));
    assert!(w.commands().contains(&window::quit()) && w.left.load(Ordering::SeqCst));
}

#[test]
fn the_tray_menu_does_what_it_says() {
    let w = window();
    w.app.happened(Happened::Loaded);
    w.commands();
    w.app.happened(Happened::Menu(item::SETTINGS.into()));
    let told = w.commands();
    assert!(told.contains(&window::show(Layout::Panel)));
    assert!(told.iter().any(|c| c.get("eval").and_then(Value::as_str).is_some_and(|s| s.contains(r#""view":"settings""#))));
    let menu = told.iter().rev().find_map(|c| c.get("menu")).unwrap();
    assert!(menu.as_array().unwrap().iter().any(|i| i["label"] == "Hide window"));
    w.app.happened(Happened::Menu(item::SHOW.into()));
    assert!(w.commands().contains(&window::hide()));
    w.app.happened(Happened::Menu(item::LISTEN.into()));
    assert!(!w.agent.ear.hears() && !w.agent.ear.always(), "heard all the time: Stop listening hears nothing at all");
    w.app.happened(Happened::Menu(item::LISTEN.into()));
    assert!(w.agent.ear.listening());
    w.app.happened(Happened::Menu(item::UPDATE.into()));
    assert_eq!(w.agent.inbox.wait(0, 0.0)["events"][0]["kind"], "update");
    w.app.happened(Happened::Hidden);
    assert!(!w.app.shown());
}

#[cfg(unix)]
#[test]
fn as_the_app_it_runs_the_core_and_stops_it_before_it_quits() {
    use std::os::unix::fs::PermissionsExt;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("kalino-app-{}-{now}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (core, said) = (dir.join("kalino"), dir.join("said.txt"));
    std::fs::write(&core, format!("#!/bin/sh\necho \"$@\" > '{}'\necho parent=$KALINO_PARENT >> '{}'\nexec sleep 30\n",
                                  said.display(), said.display())).unwrap();
    std::fs::set_permissions(&core, std::fs::Permissions::from_mode(0o755)).unwrap();
    let w = window();
    w.app.happened(Happened::Loaded);
    w.app.run_core(&core, "http://127.0.0.1:41234", "/tmp/agent.token");
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(&said).unwrap_or_default().lines().count() < 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(&said).unwrap(),
               format!("start --agent http://127.0.0.1:41234 --agent-token-file /tmp/agent.token\nparent={}\n",
                       std::process::id()));
    let running = |page: &[Value]| page.iter().rev().find_map(|m| m["host"]["core"]["running"].as_bool());
    let mut seen = w.page();
    while running(&seen) != Some(true) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
        seen.extend(w.page());
    }
    assert_eq!(running(&seen), Some(true), "the page is told the core runs");
    w.app.quit();
    assert!(w.left.load(Ordering::SeqCst) && w.commands().contains(&window::quit()));
    assert_eq!(w.app.core.lock().unwrap().as_ref().map(Child::running), Some(false), "stopped before Kalino quit");
}

/// What the agent's /mic gives the core: its first `n` bytes.
fn reaching_the_core(agent: &Arc<Agent>, n: usize) -> Vec<u8> {
    let ask = Request { peer: None, method: "GET".into(), path: "/mic".into(), query: HashMap::new(), headers: HashMap::new(),
                        body: Vec::new() };
    let Response::Stream(_, stream) = agent.handle(ask) else { panic!("/mic is no stream") };
    let mut got = Vec::new();
    stream(&mut |piece: &[u8]| {
        got.extend_from_slice(piece);
        got.len() < n
    });
    got.truncate(n);
    got
}

#[test]
fn listening_is_what_reaches_the_core_and_the_microphone_off_stops_all_of_it() {
    let w = window();
    w.app.happened(Happened::Loaded);
    let mut told = w.page();
    // Each state: what the page is told, and whether the stand-in microphone's tone (non-zero) reaches the core
    let mut stands = |event: Option<&str>| {
        if let Some(e) = event {
            match e.strip_prefix("always ") {           // the core's settings, all the time or not
                Some(on) => w.app.show(&config(on == "on")),
                None => w.sent(e),
            }
            told = w.page();
        }
        let host = told.iter().rev().find_map(|m| m.get("host")).unwrap().clone();
        let sound = reaching_the_core(&w.agent, 3200).iter().any(|&b| b != 0);
        assert!(!(host["always"] == json!(true) && host["listening"] == json!(false)), "the schema refuses it");
        assert_eq!(host["listening"], json!(sound), "listening is what reaches the core: {host}");
        (host["listening"].as_bool().unwrap(), host["always"].as_bool().unwrap())
    };
    assert_eq!(stands(None), (true, true), "all the time, as the agent starts");
    assert_eq!(stands(Some(r#"{"kind": "listen", "on": false}"#)), (false, false), "the microphone off: nothing");
    assert_eq!(stands(Some(&sample("host-listen"))), (true, true), "on again: heard now, and all the time as set");
    assert_eq!(stands(Some("always on")), (true, true), "both");
    assert_eq!(stands(Some("always off")), (true, false), "now goes on");
    assert_eq!(stands(Some(r#"{"kind": "listen", "on": false}"#)), (false, false));
    assert_eq!(stands(Some("always on")), (true, true), "until all the time is asked for");
}

/// Listening all the time is a setting the core keeps: the page's switch goes to the core as it is (configure, in the
/// inbox), the tray's turns it at once and has the core keep it, and what the core's settings say is done (config).
#[test]
fn listening_all_the_time_is_the_cores_setting() {
    let w = window();
    w.sent(&sample("event-configure"));
    w.app.happened(Happened::Menu(item::ALWAYS.into()));
    assert!(!w.agent.ear.always(), "the tray turned it off at once");
    let mut events = w.agent.inbox.wait(0, 0.0)["events"].as_array().unwrap().clone();
    for e in &mut events {
        e.as_object_mut().unwrap().remove("seq");               // the inbox numbers them
    }
    assert_eq!(events[0], serde_json::from_str::<Value>(&sample("event-configure")).unwrap());
    assert_eq!(events[1], json!({"kind": "configure", "name": "always_listen", "value": false}));
    w.app.show(&config(true));
    assert!(w.agent.ear.always(), "as the core says");
}

/// The microphone turned off stays off as the core's settings come again (another language picked, any setting
/// changed): the setting "always" is checked against the setting kept, never against what is heard now. A setting
/// that did change is taken.
#[test]
fn the_microphone_turned_off_stays_off_as_the_settings_come_again() {
    let w = window();
    w.app.show(&config(true));
    assert!(w.agent.ear.hears());
    w.agent.ear.listen(false);
    assert!(!w.agent.ear.hears());
    w.app.show(&config(true));
    assert!(!w.agent.ear.hears(), "the same settings again: still off");
    assert_eq!(w.agent.ear.pass(&[7; 3200]), vec![0; 3200], "silence to the core");
    w.app.show(&config(false));
    assert!(!w.agent.ear.hears() && !w.agent.ear.setting(), "the setting turned off is taken");
    w.agent.ear.listen(true);
    assert!(w.agent.ear.hears() && !w.agent.ear.always(), "on again: for now, as the setting has it");
}
