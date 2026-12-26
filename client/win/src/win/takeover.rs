//! Input generation tracking for user takeover detection on Windows, matching Linux's `Desktop::generation()`,
//! `observed()`, and `check_input()` contract. Pure Rust so it can be unit-tested without a GUI.

use crate::wire::{unable, Error};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

pub const INTERRUPTED: &str = "input interrupted";
pub const OBSERVE_AGAIN: &str = "user took over; observe again";

#[derive(Debug)]
pub struct Takeover {
    generation: AtomicU64,
    observed: AtomicU64,
}

impl Default for Takeover {
    fn default() -> Self {
        Self::new()
    }
}

impl Takeover {
    pub fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            observed: AtomicU64::new(0),
        }
    }

    /// Current input generation counter.
    pub fn generation(&self) -> u64 {
        self.generation.load(SeqCst)
    }

    /// Records the generation witnessed by the latest observation (`GET /observe`).
    pub fn observed(&self, generation: u64) {
        self.observed.store(generation, SeqCst);
    }

    /// Increments the generation on user click, scroll, explicit stop, or key takeover.
    pub fn bump(&self) -> u64 {
        self.generation.fetch_add(1, SeqCst) + 1
    }

    /// True when the user took over since the last observation.
    pub fn is_taken_over(&self) -> bool {
        self.generation.load(SeqCst) != self.observed.load(SeqCst)
    }

    /// Rejects actions until the core observes again after a user takeover.
    pub fn check(&self) -> Result<(), Error> {
        if self.is_taken_over() {
            return unable(OBSERVE_AGAIN);
        }
        Ok(())
    }

    /// Verifies that the action's starting `generation` has not been interrupted and no un-observed takeover occurred.
    pub fn check_input(&self, generation: u64) -> Result<(), Error> {
        if self.generation.load(SeqCst) != generation {
            return unable(INTERRUPTED);
        }
        self.check()
    }
}
