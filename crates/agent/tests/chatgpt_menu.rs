use kalino_agent_core::model_menu::{entries, Act, Entry};
use serde_json::json;

#[test]
fn chatgpt_controls_post_only_the_selected_setting() {
    let mut status = json!({"groups":[],"account":{"signed_in":true},"use":"chatgpt","speed":"priority","reasoning":"medium"});
    let menu = entries(status.as_object().unwrap());
    let events = |items: &[Entry]| items.iter().filter_map(|e| match e {
        Entry::Item { checked, act: Some(Act::Post(event)), .. } => Some((*checked, event.clone())),
        _ => None,
    }).collect::<Vec<_>>();
    let posted = events(&menu);
    assert!(posted.iter().any(|(checked, e)| *checked && e["set"] == json!({"speed":""})));
    for kind in ["switch_chatgpt", "logout_chatgpt"] {
        assert!(posted.iter().any(|(_, e)| e["kind"] == kind));
    }
    let levels = menu.iter().find_map(|e| match e {
        Entry::Sub { entries, .. } if events(entries).len() == 4 => Some(events(entries)),
        _ => None,
    }).unwrap();
    for ((checked, e), level) in levels.iter().zip(["off", "low", "medium", "xhigh"]) {
        assert_eq!(*checked, level == "medium");
        assert_eq!(e["set"], json!({"reasoning":level}));
    }
    status["use"] = json!("claude");
    assert!(events(&entries(status.as_object().unwrap())).iter().all(|(_, e)| !e.contains_key("set")));
}
