use super::{input_event, Input};
use serde_json::json;

#[test]
fn answer_survives_a_delayed_queue_delivery() {
    use crate::{clock::{Clock, Queue}, sim::Sim};
    use std::sync::Arc;
    let clock = Sim::new();
    let queue = Arc::new(Queue::new(clock.clone()));
    let (sender, time) = (queue.clone(), clock.clone());
    let worker = clock.spawn("answer", Box::new(move || {
        time.sleep(0.1);
        sender.put(Input::Answer("id".into(), false));
    })).unwrap();
    assert_eq!(queue.take(0.05), None);
    assert_eq!(queue.take(0.1), Some(Input::Answer("id".into(), false)));
    worker.join(1.0);
    assert!(clock.finish().is_empty());
    assert!(clock.errors().is_empty());
}

#[test]
fn approval_requires_an_id_and_explicit_boolean() {
    for bad in [json!({"id":"","yes":true}), json!({"id":"1","yes":"true"}), json!({"id":"1"})] {
        let mut event = bad;
        event["kind"] = json!("answer");
        assert_eq!(input_event(&event), None);
    }
    assert_eq!(input_event(&json!({"kind":"answer","id":"1","yes":false})),
               Some(Input::Answer("1".into(), false)));
}
