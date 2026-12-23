//! A clock on which a run's threads take turns, for the tests: the rules of the clock Python's runtime runs on in its
//! tests (live_sim.py), so that a session goes the same on both, in the same order at the same times.
//!
//! One thread runs at a time, until it waits: a sleep, a wait at a bell (an empty queue's take among them), a join.
//! The clock stands still while a thread runs. Once every thread waits, the clock moves on to the time the first of
//! them is due, and that one runs. Threads due at the same time run in the order they came due: a thread started is
//! due at once, after those due already, and so is one that a bell's ring wakes, those one ring wakes in the order they
//! began to wait. When the run is over, the threads still going are let go on for LIMIT seconds of the clock at most
//! (finish); those still waiting then are left where they wait.

use std::any::Any;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

use crate::clock::{Bell, Clock, Thread};

/// The wall clock when the clock starts (the trace's start line), as Python's has it.
pub const WALL: f64 = 1_800_000_000.0;
/// Seconds of the clock the threads still going after a run are given to end.
pub const LIMIT: f64 = 60.0;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A thread's entry in the clock's queue: due at `at`, the `n`th entry made, for its wait numbered `token` (an entry
/// made for an earlier wait is stale).
struct Due {
    at: f64,
    n: u64,
    turn: usize,
    token: u64,
}

impl PartialEq for Due {
    fn eq(&self, other: &Due) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Due {}

impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Due) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Due {
    fn cmp(&self, other: &Due) -> Ordering {
        self.at.total_cmp(&other.at).then(self.n.cmp(&other.n))
    }
}

/// A thread as the clock sees it.
struct Turn {
    name: String,
    token: u64,
    blocked: bool,                     // waiting for its time or to be woken
    woke: bool,                        // its last wait ended by a wake, not by its time
    done: bool,
}

struct State {
    t: f64,
    n: u64,
    due: BinaryHeap<Reverse<Due>>,
    turns: Vec<Turn>,
    running: usize,
}

/// What a thread waits at for its turn.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    each: Condvar,
}

impl Gate {
    fn open(&self) {
        *lock(&self.open) = true;
        self.each.notify_all();
    }

    fn pass(&self) {
        let mut open = lock(&self.open);
        while !*open {
            open = self.each.wait(open).unwrap_or_else(|e| e.into_inner());
        }
        *open = false;
    }
}

/// The clock. The thread that makes it is its first, named main, and runs.
pub struct Sim {
    me: Weak<Sim>,
    state: Mutex<State>,
    gates: Mutex<Vec<Arc<Gate>>>,
    ended: Mutex<Vec<Arc<SimBell>>>,    // each thread's: rung at its end, for those that join it
    errors: Mutex<Vec<String>>,         // what a thread panicked with, as it ended
}

impl Sim {
    pub fn new() -> Arc<Sim> {
        Arc::new_cyclic(|me: &Weak<Sim>| Sim {
            me: me.clone(),
            state: Mutex::new(State { t: 0.0, n: 0, due: BinaryHeap::new(),
                                      turns: vec![Turn { name: "main".into(), token: 0, blocked: false, woke: false,
                                                         done: false }],
                                      running: 0 }),
            gates: Mutex::new(vec![Arc::default()]),
            ended: Mutex::new(vec![Arc::new(SimBell { sim: me.clone(), waiting: Mutex::default() })]),
            errors: Mutex::default(),
        })
    }

    /// What the threads panicked with.
    pub fn errors(&self) -> Vec<String> {
        lock(&self.errors).clone()
    }

    fn at(s: &mut State, at: f64, turn: usize) {
        let (n, token) = (s.n, s.turns[turn].token);
        s.n += 1;
        s.due.push(Reverse(Due { at, n, turn, token }));
    }

    fn running(&self) -> usize {
        lock(&self.state).running
    }

    fn gate(&self, turn: usize) -> Arc<Gate> {
        lock(&self.gates)[turn].clone()
    }

    /// The thread due first runs, the clock moved on to its time; `me` waits for its own turn, unless it is ending.
    fn pass(&self, me: usize, ending: bool) {
        let next = {
            let mut s = lock(&self.state);
            let mut next = None;
            while let Some(Reverse(d)) = s.due.pop() {
                let turn = &mut s.turns[d.turn];
                if turn.done || d.token != turn.token {
                    continue;
                }
                turn.token += 1;
                if turn.blocked {                 // its time came, nothing woke it
                    turn.blocked = false;
                    turn.woke = false;
                }
                s.t = s.t.max(d.at);
                s.running = d.turn;
                next = Some(d.turn);
                break;
            }
            next
        };
        match next {
            None if ending => {}
            None => panic!("every thread of the run waits for good, {} too", lock(&self.state).turns[me].name),
            Some(n) if n == me => {}
            Some(n) => {
                self.gate(n).open();
                if !ending {
                    self.gate(me).pass();
                }
            }
        }
    }

    /// The running thread waits until `until` (none: until woken); whether something woke it.
    fn block(&self, until: Option<f64>) -> bool {
        let me = {
            let mut s = lock(&self.state);
            let me = s.running;
            s.turns[me].blocked = true;
            s.turns[me].woke = false;
            if let Some(until) = until {
                Sim::at(&mut s, until, me);
            }
            me
        };
        self.pass(me, false);
        lock(&self.state).turns[me].woke
    }

    fn wake(s: &mut State, turn: usize) {
        if s.turns[turn].blocked {
            s.turns[turn].blocked = false;
            s.turns[turn].woke = true;
            let t = s.t;
            Sim::at(s, t, turn);
        }
    }

    fn done(&self, turn: usize) -> bool {
        lock(&self.state).turns[turn].done
    }

    /// The run is over: the threads still going go on, LIMIT seconds of the clock at most, the oldest waited for
    /// first; those still waiting then are left where they wait. Their names.
    pub fn finish(&self) -> Vec<String> {
        let me = self.running();
        let end = self.now() + LIMIT;
        loop {
            let first = {
                let s = lock(&self.state);
                if s.t >= end {
                    break;
                }
                (0..s.turns.len()).find(|&i| i != me && !s.turns[i].done)
            };
            let Some(first) = first else { break };
            let ended = lock(&self.ended)[first].clone();
            ended.wait(&mut || self.done(first), end);
        }
        let s = lock(&self.state);
        (0..s.turns.len()).filter(|&i| i != me && !s.turns[i].done).map(|i| s.turns[i].name.clone()).collect()
    }
}

fn said(panic: &(dyn Any + Send)) -> String {
    panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".into())
}

impl Clock for Sim {
    fn now(&self) -> f64 {
        lock(&self.state).t
    }

    fn wall(&self) -> f64 {
        WALL + self.now()
    }

    /// Even 0 seconds let the threads due now run first, as Python's sleep does on its clock.
    fn sleep(&self, seconds: f64) {
        let until = self.now() + seconds.max(0.0);
        self.block(Some(until));
    }

    fn spawn(&self, name: &str, f: Box<dyn FnOnce() + Send>) -> io::Result<Box<dyn Thread>> {
        let sim = self.me.upgrade().expect("the clock lives while its threads run");
        let ended = Arc::new(SimBell { sim: self.me.clone(), waiting: Mutex::default() });
        let id = {
            let mut s = lock(&self.state);
            s.turns.push(Turn { name: name.to_string(), token: 0, blocked: false, woke: false, done: false });
            lock(&self.gates).push(Arc::default());
            lock(&self.ended).push(ended.clone());
            s.turns.len() - 1
        };
        let (me, at_end) = (sim.clone(), ended.clone());
        let started = std::thread::Builder::new().name(name.to_string()).spawn(move || {
            me.gate(id).pass();
            if let Err(panic) = catch_unwind(AssertUnwindSafe(f)) {
                let name = lock(&me.state).turns[id].name.clone();
                lock(&me.errors).push(format!("{name}: {}", said(panic.as_ref())));
            }
            lock(&me.state).turns[id].done = true;
            at_end.ring();
            me.pass(id, true);
        });
        let mut s = lock(&self.state);
        if let Err(e) = started {
            s.turns[id].done = true;
            return Err(e);
        }
        let t = s.t;
        Sim::at(&mut s, t, id);
        Ok(Box::new(SimThread { sim, id, ended }))
    }

    fn bell(&self) -> Arc<dyn Bell> {
        Arc::new(SimBell { sim: self.me.clone(), waiting: Mutex::default() })
    }
}

/// A bell on the clock: the threads waiting at it, in the order they began to wait.
pub struct SimBell {
    sim: Weak<Sim>,
    waiting: Mutex<Vec<usize>>,
}

impl Bell for SimBell {
    fn wait(&self, ready: &mut dyn FnMut() -> bool, until: f64) -> bool {
        let Some(sim) = self.sim.upgrade() else { return ready() };
        let me = sim.running();
        while !ready() {
            if until.is_finite() && sim.now() >= until {
                return false;
            }
            lock(&self.waiting).push(me);
            sim.block(until.is_finite().then_some(until));
            let mut waiting = lock(&self.waiting);
            if let Some(i) = waiting.iter().position(|&w| w == me) {
                waiting.remove(i);
            }
        }
        true
    }

    fn ring(&self) {
        let Some(sim) = self.sim.upgrade() else { return };
        let waiting = std::mem::take(&mut *lock(&self.waiting));
        let mut s = lock(&sim.state);
        for turn in waiting {
            Sim::wake(&mut s, turn);
        }
    }
}

/// A thread on the clock.
struct SimThread {
    sim: Arc<Sim>,
    id: usize,
    ended: Arc<SimBell>,
}

impl Thread for SimThread {
    fn name(&self) -> String {
        lock(&self.sim.state).turns[self.id].name.clone()
    }

    fn finished(&self) -> bool {
        self.sim.done(self.id)
    }

    fn join(&self, seconds: f64) {
        let until = self.sim.now() + seconds;
        self.ended.wait(&mut || self.sim.done(self.id), until);
    }
}
