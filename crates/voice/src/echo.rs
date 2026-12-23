//! What the computer itself plays, taken out of what the microphone hears: a video, music or a call on the speakers
//! is not the user, and the user talking over it is still heard. The canceller is WebRTC's AEC3 in its Rust port
//! sonora-aec3 (BSD-3-Clause): from the microphone and the sound sent to the speakers it finds how late the one
//! follows the other (up to half a second; again when that changes), learns the way through the room as a filter,
//! subtracts the echo the filter predicts, and turns down what is left.
//!
//! The turning down is made for people on a call: where the computer is as loud as the user it takes a good part of
//! the user's voice along. So two things come out. For the recognizer, the microphone less the predicted echo alone:
//! what that leaves of the echo costs it next to nothing, a voice turned down with it a word in ten. For whoever asks
//! whether the user is speaking, the turned-down sound, and while they speak the other one. Both are the microphone
//! sample for sample when nothing has been played for a while, and when what is played does not reach it (headphones,
//! speakers off).

use crate::mel::{samples, SR};
use crate::turns::SIGN;
use sonora_aec3::block::Block;
use sonora_aec3::block_processor::BlockProcessor;
use sonora_aec3::config::EchoCanceller3Config;

/// AEC3's step (4 ms). The sound comes out this many samples after it went in.
pub const STEP: usize = SIGN;
const SECOND: usize = SR / STEP;             // steps
const TAIL: usize = SECOND;                  // steps after the last sound played that an echo may still come
const FILTER: usize = 30;                    // steps of echo the filter covers (120 ms; AEC3's own 13 suit a call)
const SILENT: u16 = 8;                       // a sample played below this is no sound (-72 dB)
const FAINT: f64 = 1.1e4;                    // power of -50 dB: below it nothing played tells how the room answers
const LEARN: usize = 4 * SECOND;             // steps of sound played before the filter is relied on
const LEARNING: f32 = 0.4;                   // the sign until then: half a second of speech makes a turn (turns.rs)

/// Takes what the computer plays out of the microphone, piece by piece as both are recorded.
pub struct Canceller {
    aec: BlockProcessor,
    mic: Vec<i16>,                           // samples waiting for a whole step
    played: Vec<i16>,
    near: Block,                             // the microphone into AEC3, the turned-down sound out of it
    far: Block,
    less: Block,                             // the microphone less the predicted echo
    last: [[f32; STEP]; 2],                  // the microphone and `less` of the step before: AEC3 answers a step late
    silent: usize,                           // steps since a sound was played
    reach: Reach,
    talk: Talk,
    mix: [f32; 3],                           // how much of the microphone, of `less` and of the turned-down was judged
    parted: f32,                             // how much of `less` went to the recognizer, the rest the microphone
    sign: f32,                               // how sure it is that the user speaks in this step; 1 with nothing played
}

/// The microphone without what was played, in whole steps.
#[derive(Debug, Default, PartialEq)]
pub struct Heard {
    pub voice: Vec<i16>,                     // for the recognizer
    pub judged: Vec<i16>,                    // for whoever asks whether the user is speaking
    pub signs: Vec<f32>,                     // how sure it is that they are, 0 to 1, for every step
}

impl Default for Canceller {
    fn default() -> Canceller {
        Canceller::new()
    }
}

impl Canceller {
    pub fn new() -> Canceller {
        let mut config = EchoCanceller3Config::default();
        config.filter.refined.length_blocks = FILTER;
        config.filter.coarse.length_blocks = FILTER;
        config.filter.conservative_initial_phase = true;
        config.filter.export_linear_aec_output = true;
        Canceller {
            aec: BlockProcessor::new(&config, SR, 1, 1), mic: Vec::new(), played: Vec::new(), near: Block::new(1, 1),
            far: Block::new(1, 1), less: Block::new(1, 1), last: [[0.0; STEP]; 2], silent: TAIL,
            reach: Reach::default(), talk: Talk::default(), mix: [1.0, 0.0, 0.0], parted: 0.0, sign: 1.0,
        }
    }

    /// The microphone and what was played over the same time, both 16 kHz mono. What was played may be cut short, or
    /// missing: then it was silence.
    pub fn hear(&mut self, mic: &[i16], played: &[i16]) -> Heard {
        self.mic.extend_from_slice(mic);
        self.played.extend_from_slice(played);
        self.played.resize(self.mic.len(), 0);
        let (mic, played) = (std::mem::take(&mut self.mic), std::mem::take(&mut self.played));
        let whole = mic.len() - mic.len() % STEP;
        let mut out = Heard::default();
        let whole_number = |v: f32| v.round().clamp(-32768.0, 32767.0) as i16;
        for (m, p) in mic[..whole].chunks_exact(STEP).zip(played.chunks_exact(STEP)) {
            let [voice, judged] = self.step(m, p);
            out.voice.extend(voice.map(whole_number));
            out.judged.extend(judged.map(whole_number));
            out.signs.push(self.sign);
        }
        (self.mic, self.played) = (mic[whole..].to_vec(), played[whole..].to_vec());
        out
    }

    /// The same for a kalino-agent's /mic?played=1: 16-bit little-endian stereo, left the microphone and right what was
    /// played. What comes out is mono: for the recognizer, to be judged, and the signs.
    pub fn apart(&mut self, both: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<f32>) {
        let (mic, played): (Vec<i16>, Vec<i16>) = samples(both).as_chunks::<2>().0.iter().map(|&[m, p]| (m, p)).unzip();
        let out = self.hear(&mic, &played);
        let bytes = |x: Vec<i16>| x.into_iter().flat_map(i16::to_le_bytes).collect();
        (bytes(out.voice), bytes(out.judged), out.signs)
    }

    /// One step of both: what goes to the recognizer, and what is judged.
    fn step(&mut self, mic: &[i16], played: &[i16]) -> [[f32; STEP]; 2] {
        self.silent = if played.iter().any(|v| v.unsigned_abs() > SILENT) { 0 } else { self.silent.saturating_add(1) };
        let [raw, less] = self.last;
        self.last[0] = std::array::from_fn(|i| mic[i] as f32);
        let mut turned = raw;
        let mut mix = [1.0, 0.0, 0.0];
        self.sign = 1.0;
        if self.silent < TAIL {
            self.near.view_mut(0, 0).copy_from_slice(&self.last[0]);
            self.far.view_mut(0, 0).iter_mut().zip(played).for_each(|(f, &p)| *f = p as f32);
            self.aec.buffer_render(&self.far);
            let clipped = mic.iter().any(|v| v.unsigned_abs() >= 32700);
            self.aec.process_capture(false, clipped, Some(&mut self.less), &mut self.near);
            turned.copy_from_slice(self.near.view(0, 0));
            self.last[1].copy_from_slice(self.less.view(0, 0));
            let open = self.talk.hear(&turned, &less, &raw, self.reach.relied());
            self.reach.hear(power(self.far.view(0, 0)), power(&raw), power(&less), self.talk.quiet());
            if self.reach.heard != Some(false) {
                mix = [0.0, open, 1.0 - open];
                self.sign = if self.reach.relied() { open } else { LEARNING };
            }
        } else {
            self.last[1] = self.last[0];
            self.talk.idle(&raw);
        }
        let before = std::mem::replace(&mut self.mix, mix);
        let parted = 1.0 - mix[0];
        let was = std::mem::replace(&mut self.parted, parted);
        let turning = |from: f32, to: f32, i: usize| from + (to - from) * (i + 1) as f32 / STEP as f32;   // no clicks
        let judged = std::array::from_fn(|i| {
            let part = |k: usize| turning(before[k], mix[k], i);
            part(0) * raw[i] + part(1) * less[i] + part(2) * turned[i]
        });
        let voice = std::array::from_fn(|i| {
            let part = turning(was, parted, i);
            (1.0 - part) * raw[i] + part * less[i]
        });
        [voice, judged]
    }
}

fn power(x: &[f32]) -> f64 {
    x.iter().map(|&v| v as f64 * v as f64).sum::<f64>() / x.len() as f64
}

/// `a` over `b` in dB.
fn db(a: f64, b: f64) -> f64 {
    10.0 * (a.max(1.0) / b.max(1.0)).log10()
}

/// From 0 at `low` to 1 at `high`.
fn ramp(x: f64, low: f64, high: f64) -> f64 {
    ((x - low) / (high - low)).clamp(0.0, 1.0)
}

/// Whether what is played reaches the microphone. It does once subtracting its echo has left a quarter of the power
/// or less for HITS steps. It does not when the microphone hears the quiet of the room while something plays, for
/// a second more than not; nor when LEARN steps of sound have gone by without the filter finding an echo.
#[derive(Default)]
struct Reach {
    heard: Option<bool>,
    played: f64,                             // powers over some 80 ms: played,
    mic: f64,                                // the microphone,
    less: f64,                               // and the microphone less the echo
    steps: usize,                            // steps of sound played
    hits: usize,
    still: usize,
}

impl Reach {
    const HITS: usize = 100;

    /// The powers of a step, and the room's quiet.
    fn hear(&mut self, played: f64, mic: f64, less: f64, quiet: f64) {
        for (kept, now) in [(&mut self.played, played), (&mut self.mic, mic), (&mut self.less, less)] {
            *kept += 0.05 * (now - *kept);
        }
        if self.played < FAINT {
            return;
        }
        self.steps += 1;
        self.still = if self.mic < 4.0 * quiet { self.still + 1 } else { self.still.saturating_sub(1) };
        if self.less < 0.25 * self.mic {
            self.hits += 1;
        }
        if self.still >= SECOND {
            (self.heard, self.hits, self.still) = (Some(false), 0, SECOND);
        } else if self.hits >= Reach::HITS {
            self.heard = Some(true);
        } else if self.steps >= LEARN {
            self.heard = Some(false);
        }
    }

    /// Whether the filter has learned enough for the sound it leaves to go out.
    fn relied(&self) -> bool {
        self.heard == Some(true) && self.steps >= LEARN
    }
}

/// Whether the user is speaking, from three signs together: the turned-down sound stands well above the quiet of the
/// room, it is no small part of what the filter left, and the filter left more than it usually does of an echo.
struct Talk {
    turned: f64,                             // powers over some 20 ms: the turned-down sound,
    less: f64,                               // the microphone less the echo,
    echo: f64,                               // and the echo
    least: [f64; 2],                         // the least of `turned` in the last two seconds and the two before
    steps: usize,
    leak: f64,                               // what the filter usually leaves of an echo, in dB
    open: f64,
    hold: usize,
}

impl Default for Talk {
    fn default() -> Talk {
        Talk { turned: 0.0, less: 0.0, echo: 0.0, least: [FAINT; 2], steps: 0, leak: -10.0, open: 0.0, hold: 0 }
    }
}

impl Talk {
    const RATE: f64 = 0.2;
    const HOLD: usize = SECOND / 10;         // steps it stays open after the last sign

    /// The turned-down sound's level against the room's quiet, in dB.
    fn above(&mut self, turned: f64) -> f64 {
        self.turned = if self.turned < 1.0 { turned } else { self.turned + Talk::RATE * (turned - self.turned) };
        if self.turned >= 1.0 {              // not before the first sound: a microphone may begin with zeros
            self.least[0] = self.least[0].min(self.turned);
        }
        self.steps += 1;
        if self.steps >= 2 * SECOND {
            (self.least, self.steps) = ([f64::MAX, self.least[0]], 0);
        }
        db(self.turned, self.quiet())
    }

    /// The power of the room's quiet.
    fn quiet(&self) -> f64 {
        self.least[0].min(self.least[1])
    }

    /// Nothing played: the room's quiet is still learned.
    fn idle(&mut self, mic: &[f32]) {
        self.above(power(mic));
        self.open = 0.0;
    }

    /// How far to let the sound the filter leaves go out, 0 to 1.
    fn hear(&mut self, turned: &[f32], less: &[f32], mic: &[f32], relied: bool) -> f32 {
        let echo: [f32; STEP] = std::array::from_fn(|i| mic[i] - less[i]);
        let above = self.above(power(turned));
        self.less += Talk::RATE * (power(less) - self.less);
        self.echo += Talk::RATE * (power(&echo) - self.echo);
        let left = db(self.less, self.echo);
        if !relied {
            self.open = 0.0;
            return 0.0;
        }
        if self.echo > 10.0 * self.quiet() {
            self.leak += if left > self.leak { 0.02 } else { -0.03 };
        }
        let signs = ramp(above, 10.0, 16.0) * ramp(db(self.turned, self.less), -20.0, -12.0)
            * ramp(left - self.leak, 2.0, 6.0);
        if signs >= self.open {
            (self.open, self.hold) = ((self.open + 0.1).min(signs), Talk::HOLD);
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            self.open = (self.open - 0.05).max(signs);
        }
        self.open as f32
    }
}
