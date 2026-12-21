//! What the agent needs from a desktop: Windows' (win::WinDesktop) or a stand-in (fake::FakeDesktop).

use crate::action::Action;
use crate::frame::Frame;
use crate::picture::Format;
use crate::rest::Redraws;
use crate::wire::{Error, Json};
use serde_json::Value;
use std::sync::Arc;

pub trait Desktop: Send + Sync {
    /// The screen's redraws; None when the desktop cannot report them (then settling looks every rest::POLL).
    fn redraws(&self) -> Option<Arc<Redraws>>;
    /// The screen now, without the pointer.
    fn grab(&self) -> Result<Frame, Error>;
    /// Run one action. Never a seq or a wait: the agent runs those itself.
    fn perform(&self, action: &Action) -> Result<(), Error>;
    /// A frame as the host sees it: one pixel a logical unit, the pointer drawn in where it is, shrunk to `width`
    /// pixels wide when that is narrower.
    fn composed(&self, frame: &Frame, width: usize) -> Result<Frame, Error>;
    /// A picture written as JPEG or PNG.
    fn encode(&self, picture: &Frame, format: Format) -> Result<Vec<u8>, Error>;
    /// The windows front to back: [{"id", "app", "title", "x", "y", "w", "h", "pid"}], in logical units.
    fn windows(&self) -> Vec<Value>;
    /// The focused window's id ("" when no window has the focus) and its app's name.
    fn focus(&self) -> (String, String);
    /// The focused window's controls: [{"ref", "role", "label", "value", "frame", "actions", "selected"}].
    fn elements(&self) -> Vec<Value>;
    /// The screen's size in logical units (the space actions are in) and how many pixels make one.
    fn screen(&self) -> (f64, f64, f64);
    /// What the desktop can and may do, for /health.
    fn health(&self) -> Json;
    /// The overlay: {"status", "label", "ring": [x, y], "box": [x, y, w, h]}, or {} to clear it; {"caption"} the
    /// subtitle; {"chat": {...}} a line of the conversation.
    fn show(&self, what: &Json);
    /// Whether there is a microphone to stream.
    fn has_microphone(&self) -> bool;
    /// The microphone as 16 kHz mono 16-bit little-endian samples, handed over in about 0.1 s pieces until `take`
    /// answers false.
    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error>;
}
