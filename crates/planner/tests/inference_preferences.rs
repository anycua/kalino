use kalino_base::{frames::bytes_of, protocol::Plan};
use kalino_models::{api::Stop, reply::{Asked, Client, Error, Grew, Reply, LEAST}, spend::Ledger};
use kalino_planner::{brief::Planner, chatgpt::ChatGPT, hosted::{HostedPlanner, InferencePreferences, Settings}};
use serde_json::{json, Value};
use std::{path::Path, sync::{Arc, Mutex}};

struct Capture(Arc<Mutex<Vec<Asked>>>);
impl Client for Capture {
    fn model(&self) -> &str { "test" }
    fn url(&self) -> &str { "" }
    fn ledger(&self) -> Option<&Ledger> { None }
    fn connect(&self) {}
    fn compact(&self, _: &Asked) -> Result<(Reply, Vec<Value>), Error> { unreachable!() }
    fn send(&self, asked: &Asked, _: Option<&Stop>, _: Option<Grew>) -> Result<Reply, Error> {
        self.0.lock().unwrap().push(asked.clone());
        Ok(Reply { stop: "completed".into(), content: vec![json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"remember this reply"}]})], ..Reply::default() })
    }
}

#[test]
fn changing_reasoning_and_speed_preserves_accepted_turns() {
    let image = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/test-screen.png");
    std::fs::write(&image, bytes_of("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let planner = HostedPlanner::new(Box::new(Capture(requests.clone())), ChatGPT::new(1), Settings::default());
    for (i, reasoning) in ["off", "low", "medium", "xhigh"].into_iter().enumerate() {
        let req: Plan = serde_json::from_value(json!({"request":i.to_string(),"version":1,"first":i,
            "transcript":["hello"],
            "observation":{"obs_id":"o","t":0,"clock":"2026-01-01","tz":"UTC","frontmost":"","focused":"",
                "windows":[],"elements":[],"screen":{"width":1,"height":1,"scale":1},"image":image}})).unwrap();
        planner.set_preferences(InferencePreferences { reasoning: reasoning.into(), fast: i % 2 == 0 });
        planner.plan(&req).unwrap();
        planner.accept(&req.request);
        let calls = requests.lock().unwrap();
        let call = &calls[i];
        assert_eq!(call["effort"], if i == 0 { LEAST } else { reasoning });
        assert_eq!(call.get("service_tier").is_some(), i % 2 == 0);
        assert_eq!(call["items"].to_string().matches("remember this reply").count(), i);
    }
}
