//! The Kalino core's engine, the Rust port of Python's kalino/engine, each module using only those above it: what
//! Python's unicodedata says of a character (chars), the run in the terminal (terminal), the state machine (machine),
//! the sessions Python's core was recorded in, replayed through this one (recorded), the time a run goes by and the
//! threads it runs on (clock; in the tests, a clock on which they take turns: sim), the runtime that drives the core on
//! a real clock, screen and model (live), the user's voice heard in this process (ears), and the sessions Python's
//! runtime was recorded in, played through this one (live_sessions).

pub mod chars;
pub mod terminal;
pub mod machine;
pub mod recorded;
pub mod clock;
#[cfg(test)]
mod sim;
pub mod live;
pub mod ears;
#[cfg(test)]
mod live_sessions;

