//! An open microphone cut into turns, by the core's rule (kalino/voice/turns.py): an endpointer waits for speech, a
//! fresh one every FORGET seconds of silence; from the first window of speech a turn is under way, and the recognizer
//! hears it from PREROLL seconds before that; it is over when the endpointer says the user has finished, or after
//! LONGEST seconds. A lull in it is told as soon as it is one, well before the turn can be over: the words so far may be
//! all of them, and what they ask for can be thought about meanwhile. The next turn is listened for from the piece of
//! audio after the one that ended it.
//!
//! While the computer plays something, what is left of its sound now and then passes for speech. Each piece then
//! carries signs of how sure it is that the user speaks (echo.rs), and a turn is told once there is enough of that in
//! it; one that ends without is told to nobody.

use crate::endpoint::{Endpointer, Judge, Window, QUIET, WINDOW};
use crate::mel::SR;

pub const PREROLL: f64 = 0.48;       // seconds of audio before the first sound that go to the recognizer with it
pub const LONGEST: f64 = 30.0;       // a turn is over after this much audio whatever the endpointer says
pub const FORGET: f64 = 10.0;        // silence kept while waiting for speech, at most
pub const SIGN: usize = 64;          // samples a sign covers
/// What tells a turn from what the computer plays: this many windows' worth of certain speech, and that share of its
/// windows with speech. Of 80 recordings in simulated rooms with someone else's voice playing, a laptop's 18 false
/// turns all fall short and 1 of 111 of the user's.
const SURE: f64 = 1.0;
const MOSTLY: f64 = 0.4;

/// The next piece of the microphone, 16-bit little-endian samples.
#[derive(Clone, Copy)]
pub struct Piece<'a> {
    pub judged: &'a [u8],    // as the endpointer hears it
    pub voice: &'a [u8],     // the same as the recognizer does
    pub signs: &'a [f32],    // how sure it is that the user speaks, 0 to 1, every SIGN samples; none: whatever speaks is
}

impl<'a> Piece<'a> {
    /// The microphone as it is.
    pub fn plain(audio: &'a [u8]) -> Piece<'a> {
        Piece { judged: audio, voice: audio, signs: &[] }
    }
}

/// The user began to speak. Times are in seconds of the microphone's audio.
#[derive(Debug, PartialEq)]
pub struct Began {
    pub at: f64,             // the end of the first window with speech in it
    pub now: f64,            // the audio so far
    pub audio: Vec<u8>,      // what the recognizer hears first: the PREROLL seconds up to that window, and all since
}

/// The turn is over.
#[derive(Debug)]
pub struct Over {
    pub at: f64,             // the end of the window that ended it (the audio so far when no window did)
    pub now: f64,
    pub speech_end: f64,     // the end of the last window with speech in it
    pub endpointed: bool,    // the endpointer ended it: it was not cut at LONGEST, nor by the microphone's end
    pub windows: Vec<Window>,
}

/// What a piece of audio brought: the turn that began in it, whether the user fell silent (true) or spoke on after that
/// (false), the turn that was over with it.
#[derive(Debug, Default)]
pub struct Brought {
    pub began: Option<Began>,
    pub lull: Option<bool>,
    pub over: Option<Over>,
}

fn bytes(seconds: f64) -> usize {
    (seconds * SR as f64) as usize * 2
}

fn seconds(bytes: usize) -> f64 {
    bytes as f64 / 2.0 / SR as f64
}

/// Feed it the microphone's audio as it comes; `fresh` makes the endpointer that listens for the next turn.
pub struct Turns<J: Judge, F: FnMut() -> Endpointer<J>> {
    fresh: F,
    e: Endpointer<J>,
    signs: Vec<f32>,         // of the endpointer's own audio
    recent: Vec<u8>,         // what the recognizer has yet to hear: the last PREROLL seconds, and a turn not told yet
    start: usize,            // bytes of audio before the endpointer's own
    heard: usize,            // bytes of audio so far
    began: Option<usize>,    // the audio when the turn under way began
    told: bool,              // that one has
    lull: usize,             // the windows with speech in the turn when the lull under way began; 0: they speak
}

impl<J: Judge, F: FnMut() -> Endpointer<J>> Turns<J, F> {
    pub fn new(mut fresh: F) -> Self {
        let e = fresh();
        Turns { fresh, e, signs: Vec::new(), recent: Vec::new(), start: 0, heard: 0, began: None, told: false, lull: 0 }
    }

    pub fn feed(&mut self, piece: Piece) -> Result<Brought, String> {
        self.heard += piece.judged.len();
        self.signs.extend_from_slice(piece.signs);
        if !self.told {
            self.recent.extend_from_slice(piece.voice);
        }
        if self.began.is_none() {
            self.recent.drain(..self.recent.len().saturating_sub(bytes(PREROLL)));
        }
        let ended = self.e.feed(piece.judged)?;
        let mut step = Brought::default();
        let since = match self.began {
            Some(at) => at,
            None if self.e.armed() => {
                self.began = Some(self.heard);
                self.heard
            }
            None => {
                if self.e.audio().len() > bytes(FORGET) {
                    self.next();
                }
                return Ok(step);
            }
        };
        if !self.told && self.sure() {
            self.told = true;
            let at = self.spoken().next().unwrap_or(0.0);
            step.began = Some(Began { at, now: seconds(self.heard), audio: std::mem::take(&mut self.recent) });
        }
        if ended || self.heard - since >= bytes(LONGEST) {
            step.over = self.over(ended);
        } else if self.told {
            step.lull = self.lulled();
        }
        Ok(step)
    }

    /// Whether the user is in the turn under way: the signs of its windows with speech say so.
    fn sure(&self) -> bool {
        if self.signs.is_empty() {
            return true;
        }
        let of = |k: usize| {
            let signs = self.signs.chunks(WINDOW / SIGN).nth(k).unwrap_or(&[]);
            signs.iter().map(|&s| s as f64).sum::<f64>() / signs.len().max(1) as f64
        };
        let spoken: Vec<f64> = self.e.log.iter().enumerate().filter(|(_, w)| w.speech >= QUIET).map(|(k, _)| of(k)).collect();
        let certain: f64 = spoken.iter().sum();
        certain >= SURE - 1e-6 && certain >= MOSTLY * spoken.len() as f64
    }

    /// Whether the user has just fallen silent or spoken on, as Brought tells it.
    fn lulled(&mut self) -> Option<bool> {
        let spoken = self.spoken().count();
        let (was, now) = (self.lull, if self.e.lull() { spoken } else { 0 });
        self.lull = now;
        (was != now).then_some(now > 0)
    }

    /// The microphone has ended: the turn under way, if there is one, is over.
    pub fn end(&mut self) -> Option<Over> {
        self.began.and_then(|_| self.over(false))
    }

    /// The ends of the windows with speech in them, in the microphone's time.
    fn spoken(&self) -> impl DoubleEndedIterator<Item = f64> + '_ {
        self.e.log.iter().filter(|w| w.speech >= QUIET).map(|w| seconds(self.start) + w.t)
    }

    /// The turn under way is over: it, if it was told.
    fn over(&mut self, endpointed: bool) -> Option<Over> {
        let told = self.told;
        let now = seconds(self.heard);
        let last = self.e.log.last().map_or(now, |w| seconds(self.start) + w.t);
        let speech_end = self.spoken().next_back().unwrap_or(now);
        let e = self.next();
        self.recent.clear();
        told.then(|| Over { at: if endpointed { last } else { now }, now, speech_end, endpointed, windows: e.log })
    }

    /// Listen afresh for the next turn; the endpointer until now.
    fn next(&mut self) -> Endpointer<J> {
        self.start = self.heard;
        self.signs.clear();
        (self.began, self.told, self.lull) = (None, false, 0);
        std::mem::replace(&mut self.e, (self.fresh)())
    }
}
