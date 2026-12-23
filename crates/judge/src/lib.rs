//! Judgements on what is about to run, the Rust port of Python's kalino/judge: the executor gate (gate), the checks
//! on a proposed step (safety), where a click that names what it clicks goes (aim), and a watcher beside the planner
//! (watch).
//!
//! The modules, each using only those above it.

pub mod gate;
pub mod safety;
pub mod aim;
pub mod watch;

