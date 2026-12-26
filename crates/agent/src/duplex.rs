//! The microphone and what the computer plays meanwhile, side by side (GET /mic?played=1), for whoever hears the
//! user to take the one out of the other (crates/voice's echo). Two sound cards, or one card's two halves, never run
//! at quite the same rate and start at different moments; here both go on the microphone's clock: as many samples of
//! the one as of the other, what was played always a little ahead of its echo. When the platform provides timestamps
//! on a shared monotonic clock (such as Windows WASAPI QPC), `TimedAligner` aligns both streams directly by timestamp
//! and explicitly tracks reference-stream interruptions.

use crate::desktop::Desktop;
use crate::wire::Error;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const RATE: usize = 16000;
/// How long the microphone is held back relative to played reference, in samples (80 ms): what was played has to stand
/// before its echo, however much later its recording comes. Short of that, the echo cannot be taken out at all.
pub const HOLD: usize = 1280;
/// How much of what was played stays waiting (40 ms), for a piece of it that comes late.
pub const CUSHION: usize = 640;
/// Microphone buffer delay for timestamped alignment: HOLD (80 ms lead) + CUSHION (40 ms jitter absorb) = 120 ms.
pub const TIMED_MIC_DELAY: usize = HOLD + CUSHION;
/// How long the queue is watched to learn how much usually waits in it, and over how long that is averaged (10 s).
const WATCH: f64 = 10.0 * RATE as f64;
/// How far from the usual it may stand, on average, with nothing done about it (6 ms): pieces do not come evenly.
const EASE: f64 = 96.0;
/// What was played is read quicker or slower by a part in this many for each sample past EASE: clocks 100 ppm apart
/// are followed at 9 ms from the usual.
const FOLLOW: f64 = 32.0 * RATE as f64;
/// How far past the usual the queue may stand all through a second before the oldest is let go at once (60 ms): one
/// of the recordings has lost a piece.
const LOST: usize = 960;
/// What waits when the microphone does not come (2 s): the oldest goes past it.
const MOST: usize = 2 * RATE;
/// Retry cadence after a clean device switch vs an unexpected error.
const SWITCH_RETRY: Duration = Duration::from_millis(100);
const ERR_AGAIN: Duration = Duration::from_millis(200);
const ERR_LATEST: Duration = Duration::from_secs(5);
const HEALTHY_RUN: Duration = Duration::from_secs(5);

/// A recording made whole. While nothing plays some systems hand over nothing at all, and what then comes would stand
/// where the silence was; each piece carries the time its first sample was recorded at, so the silence between two is
/// put back as long as it was. Times are in seconds, on any clock that only goes forward.
#[derive(Default)]
pub struct Whole {
    next: Option<f64>,          // when the next sample is due
}

impl Whole {
    /// A gap shorter than this is the clock's own unsteadiness.
    const GAP: f64 = 0.01;
    /// Silence is handed over this much behind the clock, for a piece still on its way.
    const BEHIND: f64 = 0.03;
    /// Cap single silence backfill (2 s) to prevent huge allocations after sleep/resume.
    const MAX_FILL: f64 = 2.0;

    /// A piece recorded from the time `at` on, the silence before it first.
    pub fn piece(&mut self, at: f64, piece: &[u8]) -> Vec<u8> {
        self.piece_timed(at, piece).1
    }

    /// Like `piece`, also returning the timestamp (seconds) of sample 0 of the returned buffer.
    pub fn piece_timed(&mut self, at: f64, piece: &[u8]) -> (f64, Vec<u8>) {
        let mut out = Vec::new();
        let start = self.append_timed(at, piece, &mut out);
        (start, out)
    }

    pub fn append_timed(&mut self, at: f64, piece: &[u8], out: &mut Vec<u8>) -> f64 {
        let start = self.append_gap(at, piece.len(), out);
        out.extend_from_slice(piece);
        start
    }

    pub fn append_silent(&mut self, at: f64, bytes: usize, out: &mut Vec<u8>) {
        self.append_gap(at, bytes, out);
        out.resize(out.len() + bytes, 0);
    }

    fn append_gap(&mut self, at: f64, bytes: usize, out: &mut Vec<u8>) -> f64 {
        let gap = self.next.map_or(0.0, |next| at - next);
        let silent = if gap > Whole::GAP {
            (gap.min(Whole::MAX_FILL) * RATE as f64).round() as usize
        } else {
            0
        };
        let start = at - silent as f64 / RATE as f64;
        self.next = Some(at + (bytes / 2) as f64 / RATE as f64);
        out.resize(out.len() + 2 * silent, 0);
        start
    }

    /// The silence up to `now` (a little less), when no piece has come.
    pub fn silence(&mut self, now: f64) -> Vec<u8> {
        self.silence_timed(now).map_or_else(Vec::new, |(_, b)| b)
    }

    /// Like `silence`, also returning the timestamp (seconds) of sample 0 when non-empty.
    pub fn silence_timed(&mut self, now: f64) -> Option<(f64, Vec<u8>)> {
        let mut out = Vec::new();
        self.append_silence_until(now, &mut out).map(|start| (start, out))
    }

    pub fn append_silence_until(&mut self, now: f64, out: &mut Vec<u8>) -> Option<f64> {
        let next = *self.next.get_or_insert(now);
        let span = (now - Whole::BEHIND - next).clamp(0.0, Whole::MAX_FILL);
        let n = (span * RATE as f64).round() as usize;
        if n == 0 {
            return None;
        }
        self.next = Some(next + n as f64 / RATE as f64);
        out.resize(out.len() + 2 * n, 0);
        Some(next)
    }

    /// Reset internal cursor (e.g. after a discontinuity or stream restart).
    pub fn reset(&mut self) {
        self.next = None;
    }
}

/// Lifecycle state of the playback reference stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefState {
    Starting,
    Active,
    Interrupted,
}

/// Lightweight diagnostics for timestamped duplex alignment.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AlignStats {
    pub state: Option<RefState>,
    pub interruptions: usize,
    pub recoveries: usize,
    pub played_gaps_filled: usize,
    pub mic_gaps_filled: usize,
    pub underrun_samples: usize,
}

/// Strict timestamp-based aligner keeping the played reference ahead of the microphone by `HOLD` samples (80 ms).
/// Both timestamps must be in seconds on the same monotonic clock (e.g. Windows QPC).
pub struct TimedAligner {
    far: Vec<i16>,
    mic_buf: VecDeque<i16>,
    mic_head_t: Option<f64>,
    played_buf: VecDeque<i16>,
    played_head_t: Option<f64>,
    ref_state: RefState,
    stats: AlignStats,
    logged_underrun: bool,
}

impl Default for TimedAligner {
    fn default() -> Self {
        Self::new()
    }
}

impl TimedAligner {
    const GAP_TOL: f64 = 0.006;         // 6 ms jitter tolerance before filling/trimming
    const BIG_JUMP: f64 = 2.0;          // > 2 s jump resets the stream anchor
    const KEEP_HISTORY: f64 = 0.05;     // retain 50 ms behind current read head for interpolation/jitter
    const DRIFT_ALPHA: f64 = 0.25;      // smooth QPC clock drift tracking factor

    pub fn new() -> Self {
        Self {
            far: Vec::with_capacity(RATE / 10),
            mic_buf: VecDeque::with_capacity(TIMED_MIC_DELAY + RATE),
            mic_head_t: None,
            played_buf: VecDeque::with_capacity(MOST),
            played_head_t: None,
            ref_state: RefState::Starting,
            stats: AlignStats { state: Some(RefState::Starting), ..AlignStats::default() },
            logged_underrun: false,
        }
    }

    pub fn ref_state(&self) -> RefState {
        self.ref_state
    }

    pub fn stats(&self) -> AlignStats {
        self.stats
    }

    /// Notify that the playback reference stream stopped, errored, or is switching output devices.
    /// Clears stale reference audio so misaligned samples are never fed into AEC3.
    pub fn mark_played_interrupted(&mut self, reason: &str) {
        let was_active = self.ref_state == RefState::Active;
        self.played_buf.clear();
        self.played_head_t = None;
        self.ref_state = RefState::Interrupted;
        self.stats.state = Some(RefState::Interrupted);
        self.stats.interruptions += 1;
        self.logged_underrun = false;
        if was_active {
            eprintln!("[skyvox-duplex] playback reference interrupted ({reason}); muting reference until re-synced");
        }
    }

    /// Push a chunk of playback reference samples whose sample 0 was captured at `at` (seconds).
    pub fn push_played(&mut self, at: f64, played: &[i16]) {
        self.push_iter(at, played.iter().copied());
    }

    fn push_iter(&mut self, at: f64, played: impl ExactSizeIterator<Item = i16>) {
        if played.len() == 0 || !at.is_finite() {
            return;
        }
        let prev_state = self.ref_state;
        if prev_state != RefState::Active {
            self.ref_state = RefState::Active;
            self.stats.state = Some(RefState::Active);
            self.logged_underrun = false;
            if prev_state == RefState::Interrupted {
                self.stats.recoveries += 1;
                eprintln!("[skyvox-duplex] playback reference recovered at qpc={at:.3}s");
            }
        }
        match self.played_head_t {
            None => {
                self.played_buf.clear();
                self.played_buf.extend(played);
                self.played_head_t = Some(at);
            }
            Some(head_t) => {
                let expected_tail = head_t + self.played_buf.len() as f64 / RATE as f64;
                let gap = at - expected_tail;
                if gap.abs() > Self::BIG_JUMP {
                    self.played_buf.clear();
                    self.played_buf.extend(played);
                    self.played_head_t = Some(at);
                } else if gap > Self::GAP_TOL {
                    let silent = (gap * RATE as f64).round() as usize;
                    self.played_buf.extend(std::iter::repeat(0i16).take(silent));
                    self.played_buf.extend(played);
                    self.stats.played_gaps_filled += 1;
                } else if gap < -Self::GAP_TOL {
                    let skip = ((-gap) * RATE as f64).round() as usize;
                    if skip < played.len() {
                        self.played_buf.extend(played.skip(skip));
                    }
                } else {
                    // Track gentle clock drift between playback hardware clock and shared QPC without clicks.
                    self.played_head_t = Some(head_t + Self::DRIFT_ALPHA * gap);
                    self.played_buf.extend(played);
                }
            }
        }
        let over = self.played_buf.len().saturating_sub(MOST);
        if over > 0 {
            self.played_buf.drain(..over);
            if let Some(head_t) = self.played_head_t.as_mut() {
                *head_t += over as f64 / RATE as f64;
            }
        }
    }

    /// Push a chunk of microphone samples whose sample 0 was captured at `mic_at` (seconds), and return stereo
    /// interleaved `(near, far)` samples of length `mic.len()` with `far` leading `near` by `HOLD` samples (80 ms).
    pub fn join_samples(&mut self, mic_at: f64, mic: &[i16]) -> Vec<(i16, i16)> {
        let mut out = Vec::with_capacity(mic.len());
        self.join_iter(mic_at, mic.iter().copied(), |m, p| out.push((m, p)));
        out
    }

    fn join_iter(&mut self, mic_at: f64, mic: impl ExactSizeIterator<Item = i16>, mut emit_pair: impl FnMut(i16, i16)) {
        let n = mic.len();
        if n == 0 {
            return;
        }
        if !mic_at.is_finite() {
            for m in mic { emit_pair(m, 0); }
            return;
        }
        match self.mic_head_t {
            None => {
                self.mic_buf.clear();
                self.mic_buf.extend(std::iter::repeat(0i16).take(TIMED_MIC_DELAY));
                self.mic_buf.extend(mic);
                self.mic_head_t = Some(mic_at - TIMED_MIC_DELAY as f64 / RATE as f64);
            }
            Some(head_t) => {
                let expected_tail = head_t + self.mic_buf.len() as f64 / RATE as f64;
                let gap = mic_at - expected_tail;
                if gap.abs() > Self::BIG_JUMP {
                    self.mic_buf.clear();
                    self.mic_buf.extend(std::iter::repeat(0i16).take(TIMED_MIC_DELAY));
                    self.mic_buf.extend(mic);
                    self.mic_head_t = Some(mic_at - TIMED_MIC_DELAY as f64 / RATE as f64);
                } else if gap > Self::GAP_TOL {
                    let silent = (gap * RATE as f64).round() as usize;
                    self.mic_buf.extend(std::iter::repeat(0i16).take(silent));
                    self.mic_buf.extend(mic);
                    self.stats.mic_gaps_filled += 1;
                } else if gap < -Self::GAP_TOL {
                    let skip = ((-gap) * RATE as f64).round() as usize;
                    if skip < mic.len() {
                        self.mic_buf.extend(mic.skip(skip));
                    }
                } else {
                    self.mic_head_t = Some(head_t + Self::DRIFT_ALPHA * gap);
                    self.mic_buf.extend(mic);
                }
            }
        }

        // Keep mic_buf bounded around TIMED_MIC_DELAY while emitting exactly `n` samples aligned to `near_t`.
        let extra = self.mic_buf.len().saturating_sub(TIMED_MIC_DELAY + n);
        if extra > 0 {
            self.mic_buf.drain(..extra);
            if let Some(head_t) = self.mic_head_t.as_mut() {
                *head_t += extra as f64 / RATE as f64;
            }
        }
        let emit = n.min(self.mic_buf.len());
        let near_t = self.mic_head_t.unwrap_or(mic_at);
        let far_t = near_t + HOLD as f64 / RATE as f64;
        self.sample_played(far_t, emit);
        for (near, &far) in self.mic_buf.drain(..emit).zip(&self.far) {
            emit_pair(near, far);
        }
        if let Some(head_t) = self.mic_head_t.as_mut() {
            *head_t += emit as f64 / RATE as f64;
        }
    }

    /// Byte-oriented wrapper for `join_samples`, outputting 16-bit LE stereo `(left=mic, right=played)`.
    pub fn join_bytes(&mut self, mic_at: f64, mic: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(mic.len() * 2);
        self.join_iter(mic_at, samples(mic), |near, far| {
            out.extend_from_slice(&near.to_le_bytes());
            out.extend_from_slice(&far.to_le_bytes());
        });
        out
    }

    fn sample_played(&mut self, far_t: f64, n: usize) {
        let out = &mut self.far;
        out.clear();
        let Some(p_head) = self.played_head_t.filter(|_| self.ref_state == RefState::Active) else {
            out.resize(n, 0);
            return;
        };
        let p_len = self.played_buf.len();
        if p_len == 0 {
            self.stats.underrun_samples += n;
            out.resize(n, 0);
            return;
        }
        let buf = self.played_buf.make_contiguous();
        let mut late_missing = 0usize;
        for i in 0..n {
            let pos = (far_t - p_head) * RATE as f64 + i as f64;
            if pos < 0.0 {
                // Target time precedes available reference history (e.g. just started or recovered).
                out.push(0);
            } else {
                let idx = pos.floor() as usize;
                if idx >= p_len {
                    out.push(0);
                    late_missing += 1;
                } else if idx + 2 < p_len {
                    out.push(between(buf, pos));
                } else if idx + 1 < p_len {
                    let frac = pos - idx as f64;
                    let v = buf[idx] as f64 * (1.0 - frac) + buf[idx + 1] as f64 * frac;
                    out.push(v.round().clamp(-32768.0, 32767.0) as i16);
                } else {
                    out.push(buf[idx]);
                }
            }
        }
        if late_missing > 0 {
            self.stats.underrun_samples += late_missing;
            if late_missing >= n / 2 && !self.logged_underrun {
                self.logged_underrun = true;
                let p_tail = p_head + p_len as f64 / RATE as f64;
                eprintln!(
                    "[skyvox-duplex] playback reference lagging behind target by {:.1} ms (far_end={:.3}s, ref_tail={:.3}s)",
                    (far_t + n as f64 / RATE as f64 - p_tail) * 1000.0,
                    far_t + n as f64 / RATE as f64,
                    p_tail
                );
            }
        } else {
            self.logged_underrun = false;
        }

        // Discard played samples safely behind the read cursor.
        let keep_from = far_t + n as f64 / RATE as f64 - Self::KEEP_HISTORY;
        if keep_from > p_head {
            let drop_n = (((keep_from - p_head) * RATE as f64).floor() as usize).min(self.played_buf.len());
            if drop_n > 0 {
                self.played_buf.drain(..drop_n);
                self.played_head_t = Some(p_head + drop_n as f64 / RATE as f64);
            }
        }
    }
}

/// What the computer plays, from the thread that records it to the one that sends the microphone (fallback path).
#[derive(Default)]
struct Lane {
    state: Mutex<(VecDeque<i16>, bool)>,            // the samples waiting, and whether nobody wants more
}

impl Lane {
    /// A piece as recorded; whether more is wanted.
    fn put(&self, piece: &[u8]) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.0.extend(samples(piece));
        let over = s.0.len().saturating_sub(MOST);
        s.0.drain(..over);
        !s.1
    }

    fn close(&self) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).1 = true;
    }

    fn closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).1
    }
}

/// Shared state for timestamped duplex streaming.
struct TimedLane {
    state: Mutex<(TimedAligner, bool)>,
}

impl TimedLane {
    fn new() -> Self {
        Self { state: Mutex::new((TimedAligner::new(), false)) }
    }

    fn put_played(&self, at: Option<f64>, piece: &[u8]) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if s.1 {
            return false;
        }
        if let Some(t) = at {
            s.0.push_iter(t, samples(piece));
        }
        !s.1
    }

    fn mark_interrupted(&self, reason: &str) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !s.1 {
            s.0.mark_played_interrupted(reason);
        }
    }

    fn join_mic(&self, at: f64, mic: &[u8]) -> Vec<u8> {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.0.join_bytes(at, mic)
    }

    fn close(&self) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).1 = true;
    }

    fn closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).1
    }
}

/// Whole 16-bit little-endian samples.
fn samples(piece: &[u8]) -> impl ExactSizeIterator<Item = i16> + '_ {
    piece.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]))
}

/// Puts the two side by side, a piece of the microphone at a time (queue-level fallback for platforms without shared timestamps).
struct Pair {
    heard: VecDeque<i16>,       // the microphone held back
    dry: bool,                  // what was played ran out (or has not begun): it waits until CUSHION is there again
    at: f64,                    // where between two samples it is read
    pace: f64,                  // how much quicker than the microphone, a part of 1
    level: f64,                 // how much of it stays waiting, averaged
    usual: f64,                 // the same as learned at first
    watched: f64,               // samples since it began
    least: (usize, usize),      // the least that waited in this second, and its samples so far
}

impl Pair {
    fn new() -> Pair {
        Pair { heard: VecDeque::from(vec![0; HOLD]), dry: true, at: 0.0, pace: 0.0, level: 0.0, usual: 0.0,
               watched: 0.0, least: (MOST, 0) }
    }

    /// As many samples as `mic` has, left the microphone and right what was played, silence where there is none.
    fn join(&mut self, mic: &[u8], played: &mut VecDeque<i16>) -> Vec<u8> {
        self.heard.extend(samples(mic));
        let n = mic.len() / 2;
        let far = self.take(n, played);
        let mut out = Vec::with_capacity(4 * n);
        for (near, far) in self.heard.drain(..n).zip(far) {
            out.extend(near.to_le_bytes());
            out.extend(far.to_le_bytes());
        }
        out
    }

    /// The next `n` samples of what was played, on the microphone's clock.
    fn take(&mut self, n: usize, played: &mut VecDeque<i16>) -> Vec<i16> {
        if self.dry {
            if played.len() < n + CUSHION {
                return vec![0; n];
            }
            played.drain(..played.len() - n - CUSHION);
            *self = Pair { heard: std::mem::take(&mut self.heard), dry: false, ..Pair::new() };
        }
        let step = 1.0 + self.pace;
        let next = self.at + n as f64 * step;
        if played.len() < next as usize + 3 {
            self.dry = true;
            let mut rest: Vec<i16> = played.drain(..).take(n).collect();
            rest.resize(n, 0);
            return rest;
        }
        let x = &played.make_contiguous()[..next as usize + 3];
        let out = if next == n as f64 { x[..n].to_vec() } else {
            (0..n).map(|i| between(x, self.at + i as f64 * step)).collect()
        };
        played.drain(..next as usize);
        self.at = next.fract();
        self.watch(n, played);
        out
    }

    /// Whether the two keep together: slowly apart, one is read at another pace; far apart at once, a piece was lost.
    fn watch(&mut self, n: usize, played: &mut VecDeque<i16>) {
        let waiting = played.len();
        self.watched += n as f64;
        self.level += (waiting as f64 - self.level) * n as f64 / self.watched.min(WATCH);
        if self.watched <= WATCH {
            self.usual = self.level;
        }
        let off = self.level - self.usual;
        self.pace = if off.abs() > EASE { ((off - off.signum() * EASE) / FOLLOW).clamp(-0.001, 0.001) } else { 0.0 };
        self.least = (self.least.0.min(waiting), self.least.1 + n);
        if self.least.1 >= RATE {
            let known = self.watched > WATCH;
            let over = self.least.0 as f64 - if known { self.usual } else { CUSHION as f64 };
            if over > LOST as f64 {
                played.drain(..over as usize);
                (self.level, self.watched) = (self.usual, if known { self.watched } else { 0.0 });
            }
            self.least = (MOST, 0);
        }
    }
}

/// `x` between its samples: the cubic through the two on either side.
fn between(x: &[i16], at: f64) -> i16 {
    let (k, t) = (at as usize, at.fract());
    let [a, b, c, d] = [k.saturating_sub(1), k, k + 1, k + 2].map(|k| x[k] as f64);
    let v = b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)));
    v.round().clamp(-32768.0, 32767.0) as i16
}

/// Both as 16 kHz stereo 16-bit little-endian samples, left the microphone and right what the computer plays, in the
/// microphone's pieces, until `take` answers false. A recording of what plays that ends (another output became the
/// default, say) is started again; until it is there, the right is silence.
pub fn stream(desktop: &Arc<dyn Desktop>, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
    if desktop.has_timed_audio() {
        return stream_timed(desktop, take);
    }
    let lane = Arc::new(Lane::default());
    let (d, l) = (desktop.clone(), lane.clone());
    std::thread::spawn(move || {
        let mut err_wait = ERR_AGAIN;
        while !l.closed() {
            let began = Instant::now();
            match d.playing(&mut |piece| l.put(piece)) {
                Ok(()) => {
                    err_wait = ERR_AGAIN;
                    if !l.closed() {
                        std::thread::sleep(SWITCH_RETRY);
                    }
                }
                Err(e) => {
                    eprintln!("[skyvox-duplex] playing stream failed: {e:?}; retrying in {}ms", err_wait.as_millis());
                    if began.elapsed() > HEALTHY_RUN {
                        err_wait = ERR_AGAIN;
                    }
                    if !l.closed() {
                        std::thread::sleep(err_wait);
                    }
                    err_wait = (2 * err_wait).min(ERR_LATEST);
                }
            }
        }
    });
    let mut pair = Pair::new();
    let done = desktop.microphone(&mut |mic| {
        let both = pair.join(mic, &mut lane.state.lock().unwrap_or_else(|p| p.into_inner()).0);
        take(&both)
    });
    lane.close();
    done
}

fn stream_timed(desktop: &Arc<dyn Desktop>, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
    let lane = Arc::new(TimedLane::new());
    let (d, l) = (desktop.clone(), lane.clone());
    std::thread::spawn(move || {
        let mut err_wait = ERR_AGAIN;
        let mut last_err: Option<String> = None;
        while !l.closed() {
            let began = Instant::now();
            match d.playing_timed(&mut |at, piece| l.put_played(at, piece)) {
                Ok(()) => {
                    last_err = None;
                    err_wait = ERR_AGAIN;
                    if !l.closed() {
                        l.mark_interrupted("default output changed or stopped");
                        std::thread::sleep(SWITCH_RETRY);
                    }
                }
                Err(e) => {
                    let msg = format!("{e:?}");
                    if last_err.as_deref() != Some(msg.as_str()) {
                        eprintln!(
                            "[skyvox-duplex] playing_timed failed: {msg}; retrying in {}ms",
                            err_wait.as_millis()
                        );
                        last_err = Some(msg.clone());
                    }
                    l.mark_interrupted(&msg);
                    if began.elapsed() > HEALTHY_RUN {
                        err_wait = ERR_AGAIN;
                    }
                    if !l.closed() {
                        std::thread::sleep(err_wait);
                    }
                    err_wait = (2 * err_wait).min(ERR_LATEST);
                }
            }
        }
    });
    let mut fallback = Pair::new();
    let mut fallback_played = VecDeque::new();
    let done = desktop.microphone_timed(&mut |at, mic| {
        let both = match at {
            Some(t) => lane.join_mic(t, mic),
            None => fallback.join(mic, &mut fallback_played),
        };
        take(&both)
    });
    lane.close();
    done
}
