//! Some bridges leave ACTIVE set after losing focus. Use window events to break a tie only if the
//! sender and path agree with a complete, current reading. No key events or signal bodies are needed.
use super::{Node, OBJECTS, REGISTRY};
use futures_lite::{future, StreamExt};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zbus::{blocking::Connection, message::Type, MatchRule, MessageStream, Task};

pub(super) const AMBIGUOUS: &str = "multiple active windows; switch away and back while Kalino is running";
pub(super) const CHANGED: &str = "window_changed: window activation changed";
const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";

#[derive(Default)]
struct Events {
    revision: u64,
    last: Option<Node>,
    fresh: Option<Instant>,
    // Other windows which stayed ACTIVE across the last confirmed activation.
    background: Vec<Node>,
}

impl Events {
    fn event(&mut self, member: &str, window: Node) {
        match member {
            "Activate" => {
                self.background.retain(|w| w != &window);
                self.last = Some(window);
                self.fresh = Some(Instant::now());
            }
            "Deactivate" | "Destroy" | "Minimize" => {
                if self.last.as_ref().is_some_and(|w| w != &window) {
                    return; // The old window may deactivate after the new one's activation.
                }
                if self.background.len() < OBJECTS && !self.background.contains(&window) {
                    self.background.push(window);
                }
                self.last = None;
                self.fresh = None;
            }
            _ => return,
        }
        self.revision += 1;
    }

    fn choose(&mut self, revision: u64, mut windows: Vec<(Node, Node)>) -> Result<(Node, Node), &'static str> {
        if self.revision != revision {
            return Err(CHANGED);
        }
        self.background.retain(|w| windows.iter().any(|(_, top)| w == top));
        if windows.is_empty() {
            return Err("no active window");
        }
        // Only the first reading after an activation can establish a tie. Keep the result during
        // model inference, but never use an old activation to dismiss a newly appearing contender.
        let fresh = self.fresh.is_some_and(|at| at.elapsed() < Duration::from_secs(5));
        let index = match windows.iter().position(|(_, w)| self.last.as_ref() == Some(w)) {
            Some(index) => index,
            None if windows.len() > 1 => return Err(AMBIGUOUS),
            None if fresh || !self.background.is_empty() => return Err(CHANGED),
            None => 0,
        };
        let chosen = windows.swap_remove(index);
        if !fresh && windows.iter().any(|(_, top)| !self.background.contains(top)) {
            return Err(AMBIGUOUS);
        }
        self.last = Some(chosen.1.clone());
        self.fresh = None;
        self.background = windows.into_iter().map(|(_, top)| top).collect();
        Ok(chosen)
    }
}

pub(super) struct Session {
    pub conn: Connection,
    events: Arc<Mutex<Events>>,
    _watch: Option<Task<()>>,
}

impl Session {
    pub fn new(conn: Connection) -> Self {
        let events = Arc::new(Mutex::new(Events::default()));
        let watch = watch(&conn, events.clone()).ok();
        Self { conn, events, _watch: watch }
    }

    pub fn revision(&self) -> u64 {
        self.events.lock().unwrap().revision
    }

    pub fn choose(self: &Arc<Self>, revision: u64, windows: Vec<(Node, Node)>) -> Result<(Node, Window), &'static str> {
        let (app, top) = self.events.lock().unwrap().choose(revision, windows)?;
        Ok((app, Window { session: self.clone(), top, revision }))
    }
}

#[derive(Clone)]
pub(super) struct Window {
    pub session: Arc<Session>,
    pub top: Node,
    revision: u64,
}

impl Window {
    pub fn check(&self) -> Result<(), &'static str> {
        if self.session.revision() != self.revision || self.session.conn.is_closed() {
            return Err(CHANGED);
        }
        Ok(())
    }
}

fn watch(conn: &Connection, events: Arc<Mutex<Events>>) -> zbus::Result<Task<()>> {
    let rule = MatchRule::builder().msg_type(Type::Signal).interface("org.a11y.atspi.Event.Window")?.build();
    let mut stream = future::block_on(MessageStream::for_match_rule(rule, conn.inner(), Some(64)))?;
    // Some ATK bridges maintain ACTIVE only while a listener is registered. A desktop without
    // event support can still identify a single active window.
    for event in ["window:activate", "window:deactivate"] {
        conn.call_method(
            Some(REGISTRY),
            REGISTRY_PATH,
            Some(REGISTRY),
            "RegisterEvent",
            &(event, Vec::<&str>::new(), ""),
        )?;
    }
    Ok(conn.inner().executor().spawn(
        async move {
            while let Some(Ok(message)) = stream.next().await {
                let header = message.header();
                if let (Some(member), Some(sender), Some(path)) = (header.member(), header.sender(), header.path()) {
                    let window = (sender.to_string(), path.to_owned().into());
                    events.lock().unwrap().event(member.as_str(), window);
                }
            }
            let mut state = events.lock().unwrap();
            state.revision += 1;
            state.last = None;
            state.fresh = None;
        },
        "watch AT-SPI window activation",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, path: &str) -> (Node, Node) {
        let node = |p: &str| (app.to_string(), p.to_string().try_into().unwrap());
        (node("/root"), node(path))
    }

    #[test]
    fn a_signal_must_match_both_sender_and_path_in_the_live_snapshot() {
        let mut events = Events::default();
        let a = window(":1.2", "/frame");
        let b = window(":1.3", "/frame");
        let both = vec![a.clone(), b.clone()];
        assert_eq!(events.choose(0, both.clone()), Err(AMBIGUOUS));
        for wrong in [window(":1.2", "/other"), window(":1.4", "/frame")] {
            events.event("Activate", wrong.1);
            assert_eq!(events.choose(events.revision, both.clone()), Err(AMBIGUOUS));
        }
        events.event("Activate", b.1.clone());
        events.event("Deactivate", a.1.clone());
        assert_eq!(events.choose(events.revision, both.clone()), Ok(b.clone()));
        // A later reading can present the same windows in any order.
        assert_eq!(events.choose(events.revision, both.into_iter().rev().collect()), Ok(b.clone()));
        events.event("Deactivate", b.1);
        assert_eq!(events.choose(events.revision, vec![a]), Err(CHANGED));
    }

    #[test]
    fn an_old_activation_cannot_explain_a_new_conflict() {
        let a = window(":1.2", "/first");
        let b = window(":1.2", "/second");
        let both = vec![a.clone(), b];
        let mut events = Events::default();
        events.event("Activate", a.1.clone());
        events.fresh = Some(Instant::now() - Duration::from_secs(6));
        assert_eq!(events.choose(events.revision, both.clone()), Err(AMBIGUOUS));
        events.event("Activate", a.1.clone());
        assert_eq!(events.choose(events.revision, vec![a.clone()]), Ok(a));
        assert_eq!(events.choose(events.revision, both), Err(AMBIGUOUS));
    }

    #[test]
    fn a_transition_invalidates_a_reading_even_if_focus_returns() {
        let mut events = Events::default();
        let a = window(":1.2", "/frame");
        let b = window(":1.3", "/frame");
        assert_eq!(events.choose(0, vec![a.clone()]), Ok(a.clone()));
        let before = events.revision;
        events.event("Activate", b.1);
        events.event("Activate", a.1.clone());
        assert_eq!(events.choose(before, vec![a.clone()]), Err(CHANGED));
        events.event("Deactivate", a.1.clone());
        assert_eq!(events.choose(events.revision, vec![a]), Err(CHANGED));
        assert!(events.choose(events.revision, vec![]).is_err());
    }
}
