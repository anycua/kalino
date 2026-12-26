use kalino::{cli, live::inference_overrides, menu::Providers, providers, session::{Options, SpeechSource}};
use kalino_models::chatgpt::PLAN_SCOPE;
use kalino_base::protocol::{Action, Observation};
use kalino_desktop::drive::{Desktop, Outcome, Trouble};
use kalino::menu::{Pending, Plan};
use providers::Cfg;
use serde_json::{json, Value};
use std::{fs, path::Path, sync::{Arc, Mutex}};

fn parse(line: &str) -> Options {
    let args = line.split_whitespace().map(String::from).collect::<Vec<_>>();
    match cli::read_for(&args, Path::new(".")) {
        cli::Read::Run(cmd, ns) if cmd == "start" => cli::asked(&ns).session,
        cli::Read::Run(_, ns) => cli::options(&ns),
        _ => panic!("could not parse {line}"),
    }
}

#[test]
fn explicit_gateway_and_switches_are_distinct_from_defaults() {
    let defaults = parse("start");
    assert!(inference_overrides(&defaults).is_empty());
    assert_eq!(defaults.speech_source(true), SpeechSource::Embedded);
    for cmd in ["live", "start"] {
        let o = parse(&format!("{cmd} --qvoice ws://127.0.0.1:8895/ws --fast --think off"));
        assert_eq!(o.speech_source(true), SpeechSource::Gateway("ws://127.0.0.1:8895/ws".into()));
        assert_eq!(o.speech_source(false), SpeechSource::Disabled);
        assert_eq!(o.fast, Some(true));
        assert_eq!(o.reasoning.as_deref(), Some("off"));
    }
}

#[test]
fn tray_overrides_only_its_field_without_rebuilding_and_logout_preserves_keys() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/menu-fixtures")
        .join(std::process::id().to_string());
    fs::create_dir_all(&dir).unwrap();
    let (store, grant) = (dir.join("providers.json"), dir.join("chatgpt.json"));
    let keys = json!({"deepseek":{"key":"one"},"claude":{"key":"two"},"gemini":{"key":"three"}});
    fs::write(providers::keys_of(&store), keys.to_string()).unwrap();
    fs::write(&grant, json!({"access_token":"mock","scopes":[PLAN_SCOPE],"sub":"old"}).to_string()).unwrap();
    fs::write(&store, json!({"use":"chatgpt","chatgpt":{"model":"test","reasoning":"medium","speed":"priority"}}).to_string()).unwrap();
    let first = providers::saved("chatgpt", &store).unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let mut menu = Providers::new(Box::new(|kind, _| { assert!(kind.is_empty()); Ok(()) }),
        Box::new(|_, name| assert!(name.is_empty())), Box::new(|_, _| None),
        ("chatgpt", &first), &store, &grant, Box::new(|_| {})).unwrap()
        .inference(inference_overrides(&parse("start --no-fast --effort xhigh")),
                   move |p| seen.lock().unwrap().push(p), || {});
    assert_eq!(menu.status().unwrap()["reasoning"], "xhigh");
    assert_eq!(menu.status().unwrap()["speed"], "");
    menu.handle(&json!({"kind":"set","provider":"chatgpt","set":{"speed":"priority"}})).unwrap();
    assert_eq!(providers::saved("chatgpt", &store).unwrap()["reasoning"], "medium");
    assert_eq!(updates.lock().unwrap()[0].reasoning, "xhigh");
    menu.handle(&json!({"kind":"set","provider":"chatgpt","set":{"reasoning":"off","speed":""}})).unwrap();
    assert_eq!(updates.lock().unwrap()[1].reasoning, "off");
    assert!(!updates.lock().unwrap()[1].fast);
    assert!(!providers::saved("chatgpt", &store).unwrap().contains_key("speed"));
    menu.email = "old@example.invalid".into();
    menu.choices.insert("chatgpt".into(), json!(["test"]));
    menu.handle(&json!({"kind":"logout_chatgpt"})).unwrap();
    assert!(menu.email.is_empty() && !menu.choices.contains_key("chatgpt"));
    assert_eq!(menu.status().unwrap()["use"], "");
    assert!(!providers::signed_in(&grant));
    assert_eq!(providers::use_of(&store).unwrap(), "");
    assert!(!providers::saved("chatgpt", &store).unwrap().contains_key("model"));
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(providers::keys_of(&store)).unwrap()).unwrap(), keys);
}

struct Browser;
impl Desktop for Browser {
    fn observe(&self, _: &str, _: f64) -> Result<Observation, Trouble> { unreachable!() }
    fn focused_id(&self) -> Result<String, Trouble> { unreachable!() }
    fn execute(&self, _: &Action, _: bool) -> Result<Outcome, Trouble> { unreachable!() }
    fn serves(&self, _: &str) -> bool { false }
    fn sign_in(&self, url: &str, _: u16, _: &str) -> Result<(), Trouble> {
        assert_eq!(url, "mock://fresh");
        Ok(())
    }
}
struct Login;
impl Pending for Login {
    fn url(&self) -> String { "mock://fresh".into() }
    fn port(&self) -> u16 { 1455 }
    fn finish(&self, _: &Cfg) -> Result<Cfg, String> { unreachable!() }
}

#[test]
fn switching_accounts_begins_an_unbound_login_without_displacing_another_provider() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/switch-fixtures")
        .join(std::process::id().to_string());
    fs::create_dir_all(&dir).unwrap();
    let (store, grant) = (dir.join("providers.json"), dir.join("chatgpt.json"));
    fs::write(&grant, json!({"access_token":"mock","scopes":[PLAN_SCOPE],"sub":"old"}).to_string()).unwrap();
    fs::write(&store, json!({"use":"claude","chatgpt":{"model":"old"}}).to_string()).unwrap();
    let mut menu = Providers::<()>::new(Box::new(|_, _| unreachable!()), Box::new(|_, _| unreachable!()),
        Box::new(|_, _| None), ("claude", &Cfg::new()), &store, &grant, Box::new(|_| {})).unwrap()
        .on(Arc::new(Browser)).with_plan(Plan {
            begin: Box::new(|path| {
                assert!(providers::read_secret(path).is_empty());
                Ok(Box::new(Login))
            }),
            models: Box::new(|_| unreachable!()),
        });
    menu.handle(&json!({"kind":"switch_chatgpt"})).unwrap();
    let status = menu.status().unwrap();
    assert_eq!(status["account"]["waiting"], true);
    assert_eq!(status["account"]["signed_in"], false);
    assert_eq!(status["use"], "claude");
    assert_eq!(providers::use_of(&store).unwrap(), "claude");
}
