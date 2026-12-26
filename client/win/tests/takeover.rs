use kalino_agent::takeover::{Takeover, INTERRUPTED, OBSERVE_AGAIN};
use kalino_agent::wire::Error;
use std::sync::Arc;
use std::thread;

#[test]
fn initial_state_allows_input_and_bump_interrupts_inflight() {
    let t = Takeover::new();
    assert_eq!(t.generation(), 0);
    assert!(!t.is_taken_over());
    assert!(t.check().is_ok());
    assert!(t.check_input(0).is_ok());

    // User takes over while an action with generation 0 is in flight.
    let g1 = t.bump();
    assert_eq!(g1, 1);
    assert_eq!(t.generation(), 1);
    assert!(t.is_taken_over());

    // In-flight action sees "input interrupted".
    match t.check_input(0) {
        Err(Error::Unable(msg)) => assert_eq!(msg, INTERRUPTED),
        other => panic!("expected input interrupted, got {other:?}"),
    }

    // A new action starting without a fresh observation sees "user took over; observe again".
    match t.check_input(1) {
        Err(Error::Unable(msg)) => assert_eq!(msg, OBSERVE_AGAIN),
        other => panic!("expected observe again, got {other:?}"),
    }
    match t.check() {
        Err(Error::Unable(msg)) => assert_eq!(msg, OBSERVE_AGAIN),
        other => panic!("expected observe again, got {other:?}"),
    }

    // Once GET /observe records generation 1, input is permitted again.
    t.observed(1);
    assert!(!t.is_taken_over());
    assert!(t.check().is_ok());
    assert!(t.check_input(1).is_ok());
}

#[test]
fn stale_observation_does_not_clear_newer_takeover() {
    let t = Takeover::new();
    let seen_before_grab = t.generation();
    assert_eq!(seen_before_grab, 0);

    // Takeover happens while /observe is still grabbing the frame.
    let g1 = t.bump();
    assert_eq!(g1, 1);

    // /observe finishes and records the generation it started with (0).
    t.observed(seen_before_grab);
    assert!(t.is_taken_over());
    assert!(t.check_input(1).is_err());

    // A fresh /observe after takeover reads generation 1 and clears the block.
    let fresh = t.generation();
    t.observed(fresh);
    assert!(!t.is_taken_over());
    assert!(t.check_input(fresh).is_ok());
}

#[test]
fn concurrent_bumps_are_monotonic_and_visible_across_threads() {
    let t = Arc::new(Takeover::new());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let cloned = t.clone();
        handles.push(thread::spawn(move || {
            for _ in 0..100 {
                cloned.bump();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(t.generation(), 800);
    assert!(t.check_input(0).is_err());
    t.observed(800);
    assert!(t.check_input(800).is_ok());
}
