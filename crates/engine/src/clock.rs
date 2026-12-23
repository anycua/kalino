//! The time a run goes by and the threads it runs on: the machine's own (Real), or, in the tests, a clock on which the
//! run's threads take turns (sim), so that a run comes out the same each time, and the same as Python's runtime on its
//! own such clock.
//!
//! A run waits only through here: a sleep, a wait on a bell (rung by another thread once what is waited for may have
//! come: an event on the queue, a thread's end), a join. On the test clock a thread lets the others run there and
//! nowhere else, so a run's code holds none of its own locks across one of them.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A clock, and the threads that run on it.
pub trait Clock: Send + Sync {
    /// Seconds on a clock that only goes forward.
    fn now(&self) -> f64;
    /// Seconds since the Unix epoch.
    fn wall(&self) -> f64;
    /// Let `seconds` pass on the calling thread (none, at 0 or less).
    fn sleep(&self, seconds: f64);
    /// `f` on a thread of its own named `name`, started now.
    fn spawn(&self, name: &str, f: Box<dyn FnOnce() + Send>) -> io::Result<Box<dyn Thread>>;
    /// A new bell to wait at.
    fn bell(&self) -> Arc<dyn Bell>;
}

/// A thread started on a clock.
pub trait Thread: Send + Sync {
    fn name(&self) -> String;
    /// Whether it has ended, its function returned or panicked.
    fn finished(&self) -> bool;
    /// Wait for it to end, `seconds` at most.
    fn join(&self, seconds: f64);
}

/// Where threads wait for what another thread tells them may have come.
pub trait Bell: Send + Sync {
    /// Wait until `ready()`, or until the clock reads `until` (infinity: no end); whether it is ready. `ready` is
    /// asked at once, and again each time the bell rings.
    fn wait(&self, ready: &mut dyn FnMut() -> bool, until: f64) -> bool;
    /// What those waiting wait for may have come: they look again, in the order they began to wait.
    fn ring(&self);
}

/// A queue on a clock: an item put rings its bell, and a take waits there for one.
pub struct Queue<T> {
    items: Mutex<VecDeque<T>>,
    bell: Arc<dyn Bell>,
    clock: Arc<dyn Clock>,
}

impl<T> Queue<T> {
    pub fn new(clock: Arc<dyn Clock>) -> Queue<T> {
        Queue { items: Mutex::default(), bell: clock.bell(), clock }
    }

    pub fn put(&self, item: T) {
        lock(&self.items).push_back(item);
        self.bell.ring();
    }

    /// The next item, waited for `seconds` at most (not at all, at 0 or less; with no end, at infinity).
    pub fn take(&self, seconds: f64) -> Option<T> {
        if seconds > 0.0 {
            let until = self.clock.now() + seconds;
            self.bell.wait(&mut || !lock(&self.items).is_empty(), until);
        }
        lock(&self.items).pop_front()
    }

    /// The next item if there is one, waiting for none.
    pub fn try_take(&self) -> Option<T> {
        lock(&self.items).pop_front()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.items).is_empty()
    }
}

/// A span of `seconds` (at least 0; the longest a Duration holds past that).
fn span(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX)
}

/// The machine's clock and threads, as std gives them.
pub struct Real;

/// The moment Real's clock counts from: the first time it is read.
fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

impl Clock for Real {
    fn now(&self) -> f64 {
        origin().elapsed().as_secs_f64()
    }

    fn wall(&self) -> f64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
    }

    fn sleep(&self, seconds: f64) {
        if seconds > 0.0 {
            std::thread::sleep(span(seconds));
        }
    }

    fn spawn(&self, name: &str, f: Box<dyn FnOnce() + Send>) -> io::Result<Box<dyn Thread>> {
        let end = Arc::new(End { done: AtomicBool::new(false), bell: RealBell::default() });
        let told = Told(end.clone());
        std::thread::Builder::new().name(name.to_string()).spawn(move || {
            let _told = told;
            f();
        })?;
        Ok(Box::new(RealThread { name: name.to_string(), end }))
    }

    fn bell(&self) -> Arc<dyn Bell> {
        Arc::new(RealBell::default())
    }
}

/// A bell on the machine's clock: a condition variable.
#[derive(Default)]
struct RealBell {
    rung: Mutex<()>,
    each: Condvar,
}

impl Bell for RealBell {
    fn wait(&self, ready: &mut dyn FnMut() -> bool, until: f64) -> bool {
        // `ready` is asked holding the bell's lock, which a ring takes too: a ring between the asking and the waiting
        // waits for the waiting, so none goes unheard.
        let mut rung = lock(&self.rung);
        loop {
            if ready() {
                return true;
            }
            let left = until - Real.now();
            if left <= 0.0 {
                return false;
            }
            rung = if left.is_finite() {
                self.each.wait_timeout(rung, span(left)).unwrap_or_else(|e| e.into_inner()).0
            } else {
                self.each.wait(rung).unwrap_or_else(|e| e.into_inner())
            };
        }
    }

    fn ring(&self) {
        let _rung = lock(&self.rung);
        self.each.notify_all();
    }
}

/// How a thread on the machine's clock ended: whether it has, and the bell its joiners wait at.
struct End {
    done: AtomicBool,
    bell: RealBell,
}

/// Tells a thread's end when it is dropped, at the end of the thread's function or as a panic unwinds it.
struct Told(Arc<End>);

impl Drop for Told {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::SeqCst);
        self.0.bell.ring();
    }
}

struct RealThread {
    name: String,
    end: Arc<End>,
}

impl Thread for RealThread {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn finished(&self) -> bool {
        self.end.done.load(Ordering::SeqCst)
    }

    fn join(&self, seconds: f64) {
        self.end.bell.wait(&mut || self.end.done.load(Ordering::SeqCst), Real.now() + seconds);
    }
}
