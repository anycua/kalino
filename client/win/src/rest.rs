//! How long the agent watches the screen after an action, and the watching: until the screen has changed and then
//! held still, or has not changed at all for a while. The same numbers and rules as the Mac agent's Rest.swift.

use crate::frame::{changed, Frame};
use crate::wire::{monotonic, rounded, Error};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const POLL: f64 = 0.02;                  // settle without redraws: how often the screen is looked at
pub const REST: f64 = 0.15;                  // settle: unchanged this long after a change counts as at rest
pub const NO_CHANGE: f64 = 0.4;              // settle: give up waiting for a change after this long
pub const LONGEST: f64 = 1.5;                // settle: answer by then whatever the screen does
pub const LOOK_REST: f64 = 0.05;             // look: unchanged this long after a change, shown before it rests
pub const LOOK_NO_CHANGE: f64 = 0.1;         // look: no change this long, the screen is shown as it is
pub const AFTER_LOOK_NO_CHANGE: f64 = 0.8;   // after a look: no change this long counts as at rest
pub const SMALL: usize = 32 * 32;            // a change inside a smaller box is not a change
pub const PUSH_EVERY: f64 = 0.25;            // /watch: a screen still being redrawn is pushed this often at most

/// The screen's redraws as the capture reports them: how many so far and when the latest came. Waiting on them
/// costs nothing, where looking at the screen costs a grab and a comparison.
pub struct Redraws {
    state: Mutex<(usize, f64)>,
    cond: Condvar,
}

impl Redraws {
    pub fn new() -> Redraws {
        Redraws { state: Mutex::new((0, monotonic())), cond: Condvar::new() }
    }

    /// How many redraws so far and when the latest came. Read before a grab: the grab shows at least these.
    pub fn now(&self) -> (usize, f64) {
        *self.state.lock().unwrap()
    }

    pub fn note(&self, n: usize) {
        let mut s = self.state.lock().unwrap();
        s.0 += n;
        s.1 = monotonic();
        self.cond.notify_all();
    }

    /// Until a redraw beyond the first `count`, or `timeout` seconds.
    pub fn wait(&self, count: usize, timeout: f64) {
        let s = self.state.lock().unwrap();
        let _ = self.cond.wait_timeout_while(s, Duration::from_secs_f64(timeout.max(0.0)), |s| s.0 == count);
    }
}

pub type Grab = Arc<dyn Fn() -> Result<Frame, Error> + Send + Sync>;

/// The screen after an action, watched from `before` (a frame showing `seen` redraws) until it comes to rest.
/// until() can be asked twice: first with short bounds (a look before the screen has come to rest), then with the
/// usual ones, going on from there.
pub struct Rest {
    grab: Grab,
    redraws: Option<Arc<Redraws>>,
    small: usize,
    pub t0: f64,
    pub last: Arc<Frame>,       // the last frame that changed from the one before it
    pub latest: Arc<Frame>,     // the last frame grabbed: what a look shows, small changes and all
    since: f64,
    pub changed: bool,
    pub seen: usize,
    pub grabs: usize,
}

impl Rest {
    pub fn new(before: Arc<Frame>, seen: usize, redraws: Option<Arc<Redraws>>, grab: Grab) -> Rest {
        let t0 = monotonic();
        Rest { grab, redraws, small: SMALL, t0, last: before.clone(), latest: before, since: t0, changed: false,
               seen, grabs: 0 }
    }

    fn look(&mut self, count: usize, at: f64) -> Result<(), Error> {
        let now = Arc::new((self.grab)()?);
        self.seen = count;
        self.grabs += 1;
        self.latest = now.clone();
        if changed(&now, &self.last, self.small) {
            self.last = now;
            self.since = at;
            self.changed = true;
        }
        Ok(())
    }

    /// Seconds waited, once the screen has changed and held still for `rest`, or not changed for `no_change`, or
    /// `longest` is up.
    pub fn until(&mut self, rest: f64, no_change: f64, longest: f64) -> Result<f64, Error> {
        let Some(redraws) = self.redraws.clone() else {
            return self.polled(rest, no_change, longest);
        };
        loop {
            let t = monotonic();
            let waited = t - self.t0;
            let (count, at) = redraws.now();
            if waited >= longest {
                if count != self.seen {
                    self.look(count, at)?;
                }
                return Ok(rounded(waited));
            }
            if count != self.seen {                     // redrawn since the last look at it
                if t - at >= rest {
                    self.look(count, at)?;
                } else {
                    redraws.wait(count, (at + rest).min(self.t0 + longest) - t);
                }
                continue;
            }
            if (self.changed && t - self.since >= rest) || (!self.changed && waited >= no_change) {
                return Ok(rounded(waited));
            }
            let until = if self.changed { self.since + rest } else { self.t0 + no_change };
            redraws.wait(count, until.min(self.t0 + longest) - t);
        }
    }

    fn polled(&mut self, rest: f64, no_change: f64, longest: f64) -> Result<f64, Error> {
        loop {
            std::thread::sleep(Duration::from_secs_f64(POLL));
            let now = Arc::new((self.grab)()?);
            let t = monotonic();
            self.grabs += 1;
            self.latest = now.clone();
            if changed(&now, &self.last, self.small) {
                self.last = now;
                self.since = t;
                self.changed = true;
            }
            let waited = t - self.t0;
            if (self.changed && t - self.since >= rest) || (!self.changed && waited >= no_change) || waited >= longest {
                return Ok(rounded(waited));
            }
        }
    }
}
