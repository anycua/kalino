//! Open microphone: has the user finished? The core's rule (kalino/voice/endpoint.py). A judge hears the audio as it
//! is recorded, WINDOW samples (160 ms) at a time, and is asked of every window whether someone is speaking. Once a
//! pause has lasted `need` windows it is also asked, of all the audio so far, whether the speaker has finished their
//! turn; the turn ends when it says so (THETA), or after HOLD quiet windows whatever it says.

use crate::mel::SR;
use std::time::Instant;

pub const WINDOW: usize = 2560;      // samples: 160 ms
pub const QUIET: f64 = 0.35;         // a window whose speech probability is below this is silence
pub const LULL: usize = 2;           // quiet windows that make a lull (0.32 s): the user may have finished (turns)
pub const NEED: usize = 3;           // quiet windows before asking whether the turn is over (0.48 s)
pub const THETA: f64 = 0.5;
pub const HOLD: usize = 9;           // quiet windows that end the turn whatever the judge says (1.44 s)

/// Answers the endpointer's two questions.
pub trait Judge {
    /// The probability that someone is speaking in this window (16-bit little-endian samples).
    fn speech(&mut self, window: &[u8]) -> Result<f64, String>;
    /// The probability that the speaker has finished their turn, from all the audio so far.
    fn done(&mut self, audio: &[u8]) -> Result<f64, String>;
}

impl<J: Judge + ?Sized> Judge for Box<J> {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
        (**self).speech(window)
    }
    fn done(&mut self, audio: &[u8]) -> Result<f64, String> {
        (**self).done(audio)
    }
}

/// One window as the endpointer judged it: its end (s), its speech, whether the turn was over (when asked), and how
/// long the judge took (ms).
#[derive(Clone, Debug)]
pub struct Window {
    pub t: f64,
    pub speech: f64,
    pub done: Option<f64>,
    pub ms: f64,
}

impl Window {
    /// As a record keeps it, rounded as Python's endpointer rounds it: its end to the millisecond, the probabilities to
    /// four places, the judge's time to a tenth of a millisecond.
    pub fn as_json(&self) -> serde_json::Value {
        let round = |x: f64, places: i32| {
            let k = 10f64.powi(places);
            (x * k).round() / k
        };
        serde_json::json!({"t": round(self.t, 3), "speech": round(self.speech, 4), "done": self.done.map(|d| round(d, 4)),
                           "ms": round(self.ms, 1)})
    }
}

/// Feed it the audio as it is recorded; it says when the turn is over, and keeps a log of every window.
pub struct Endpointer<J: Judge> {
    pub judge: J,
    need: usize,
    theta: f64,
    hold: usize,
    audio: Vec<u8>,
    done_to: usize,                  // bytes already judged, a whole number of windows
    run: usize,
    armed: bool,
    pub log: Vec<Window>,
}

impl<J: Judge> Endpointer<J> {
    pub fn new(judge: J, need: usize, theta: f64, hold: usize) -> Self {
        Endpointer { judge, need, theta, hold, audio: Vec::new(), done_to: 0, run: 0, armed: false, log: Vec::new() }
    }

    /// Whether speech has been heard.
    pub fn armed(&self) -> bool {
        self.armed
    }

    /// Whether the last windows were quiet, LULL of them or more, after speech.
    pub fn lull(&self) -> bool {
        self.run >= LULL
    }

    /// All the audio it was fed.
    pub fn audio(&self) -> &[u8] {
        &self.audio
    }

    /// Little-endian 16-bit samples recorded since the last call; true once the turn is over.
    pub fn feed(&mut self, pcm: &[u8]) -> Result<bool, String> {
        self.audio.extend_from_slice(pcm);
        while self.audio.len() - self.done_to >= 2 * WINDOW {
            self.done_to += 2 * WINDOW;
            if self.window()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn window(&mut self) -> Result<bool, String> {
        let t0 = Instant::now();
        let speech = self.judge.speech(&self.audio[self.done_to - 2 * WINDOW..self.done_to])?;
        if speech >= QUIET {
            self.armed = true;
        }
        self.run = if self.armed && speech < QUIET { self.run + 1 } else { 0 };
        let mut done = None;
        let mut over = false;
        if self.armed && self.run >= self.need {
            if self.run >= self.hold {
                over = true;
            } else {
                let d = self.judge.done(&self.audio[..self.done_to])?;
                done = Some(d);
                over = d >= self.theta;
            }
        }
        self.log.push(Window { t: self.done_to as f64 / 2.0 / SR as f64, speech, done,
                               ms: t0.elapsed().as_secs_f64() * 1000.0 });
        Ok(over)
    }
}
