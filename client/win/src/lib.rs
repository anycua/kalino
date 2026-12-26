//! Library exports for SkyVox (`skyvox-agent`) so pure-logic modules and Windows adapters are shared cleanly
//! between the binary entry point and integration tests in `client/win/tests/`.

pub use kalino_agent_core::*;

pub mod bubble;
pub mod canvas;
pub mod chat;
pub mod hotkey;
pub mod island;
pub mod motion;
pub mod named;
pub mod place;
pub mod seat;
pub mod settings;
pub mod tray;

#[cfg(windows)]
pub mod win;
#[cfg(windows)]
pub use win::takeover;

#[cfg(not(windows))]
#[path = "win/takeover.rs"]
pub mod takeover;
