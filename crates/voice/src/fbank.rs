//! Online Kaldi-compatible 80-dim log-Mel filterbank features (matching `kaldi-native-fbank` defaults with
//! `samp_freq=16000`, `frame_length_ms=25` (400), `frame_shift_ms=10` (160), `padded_window_size=512`,
//! `dither=0`, `snip_edges=false`, `remove_dc_offset=true`, `preemph_coeff=0.97`, `window_type="povey"`,
//! `num_bins=80`, `low_freq=20.0`, `high_freq=8000.0`, `htk_compat=false`, `use_power=true`,
//! `use_log_fbank=true`).

use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

pub const SR: usize = 16_000;
pub const FRAME_LENGTH: usize = 400;        // 25 ms at 16 kHz
pub const FRAME_SHIFT: usize = 160;         // 10 ms at 16 kHz
pub const PADDED_WINDOW_SIZE: usize = 512;  // next power of two >= 400
pub const NUM_MEL_BINS: usize = 80;
const HALF_FFT: usize = PADDED_WINDOW_SIZE / 2; // 256 (Kaldi iterates 0..num_fft_bins)
const PREEMPH_COEFF: f32 = 0.97;
const LOW_FREQ: f64 = 20.0;
const HIGH_FREQ: f64 = 8_000.0;

#[inline]
fn mel_scale(freq: f64) -> f64 {
    1127.0 * (1.0 + freq / 700.0).ln()
}

/// Sparse triangular filter row on FFT bins `first_bin .. first_bin + weights.len()`.
struct MelBin {
    first_bin: usize,
    weights: Vec<f32>,
}

/// Immutable precomputed Povey window, 512-pt FFT plan, and 80-bin Kaldi mel filterbank.
/// Shared across utterances via `Arc<FbankBank>`.
pub struct FbankBank {
    window: [f32; FRAME_LENGTH],
    bins: Vec<MelBin>,
    fft: Arc<dyn Fft<f32>>,
}

impl FbankBank {
    pub fn new() -> Self {
        let mut window = [0.0f32; FRAME_LENGTH];
        let a = 2.0 * std::f64::consts::PI / (FRAME_LENGTH - 1) as f64;
        for (i, slot) in window.iter_mut().enumerate() {
            let hann = 0.5 - 0.5 * (a * i as f64).cos();
            *slot = hann.max(0.0).powf(0.85) as f32;
        }

        let fft_bin_width = SR as f64 / PADDED_WINDOW_SIZE as f64; // 31.25 Hz
        let mel_low = mel_scale(LOW_FREQ);
        let mel_high = mel_scale(HIGH_FREQ);
        let mel_delta = (mel_high - mel_low) / (NUM_MEL_BINS + 1) as f64;

        let mut bins = Vec::with_capacity(NUM_MEL_BINS);
        for b in 0..NUM_MEL_BINS {
            let left_mel = mel_low + (b as f64) * mel_delta;
            let center_mel = mel_low + ((b + 1) as f64) * mel_delta;
            let right_mel = mel_low + ((b + 2) as f64) * mel_delta;

            let mut first_bin = None;
            let mut last_bin = 0usize;
            let mut raw = [0.0f32; HALF_FFT];
            for (k, slot) in raw.iter_mut().enumerate() {
                let freq = fft_bin_width * (k as f64);
                let mel = mel_scale(freq);
                if mel > left_mel && mel < right_mel {
                    let w = if mel <= center_mel {
                        (mel - left_mel) / (center_mel - left_mel)
                    } else {
                        (right_mel - mel) / (right_mel - center_mel)
                    };
                    if w > 0.0 {
                        *slot = w as f32;
                        if first_bin.is_none() {
                            first_bin = Some(k);
                        }
                        last_bin = k;
                    }
                }
            }
            let (first, weights) = match first_bin {
                Some(first) => (first, raw[first..=last_bin].to_vec()),
                None => (0, Vec::new()),
            };
            bins.push(MelBin { first_bin: first, weights });
        }

        let fft = FftPlanner::<f32>::new().plan_fft_forward(PADDED_WINDOW_SIZE);
        Self { window, bins, fft }
    }

    /// Kaldi `snip_edges = false` reflected sample lookup (`..., 2, 1, 0 | 0, 1, ..., N-1 | N-1, N-2, ...`).
    #[inline]
    fn sample_reflected(samples: &[f32], idx: isize) -> f32 {
        let n = samples.len() as isize;
        let mut s = idx;
        while s < 0 || s >= n {
            if s < 0 {
                s = -s - 1;
            }
            if s >= n {
                s = 2 * n - s - 1;
            }
        }
        samples[s as usize]
    }

    /// Compute a single 80-dim Kaldi log-fbank frame at `frame_idx` into `out` (appends 80 floats).
    fn compute_frame(
        &self,
        samples: &[f32],
        frame_idx: usize,
        buf: &mut [Complex<f32>; PADDED_WINDOW_SIZE],
        scratch: &mut [Complex<f32>],
        power: &mut [f32; HALF_FFT],
        out: &mut Vec<f32>,
    ) {
        let center = (frame_idx * FRAME_SHIFT + FRAME_SHIFT / 2) as isize;
        let start = center - (FRAME_LENGTH / 2) as isize;

        let mut frame = [0.0f32; FRAME_LENGTH];
        let mut sum = 0.0f64;
        if start >= 0 && (start as usize + FRAME_LENGTH) <= samples.len() {
            let s = start as usize;
            frame.copy_from_slice(&samples[s..s + FRAME_LENGTH]);
            for &v in &frame {
                sum += v as f64;
            }
        } else {
            for (i, slot) in frame.iter_mut().enumerate() {
                let v = Self::sample_reflected(samples, start + i as isize);
                *slot = v;
                sum += v as f64;
            }
        }

        // Remove DC offset.
        let mean = (sum / FRAME_LENGTH as f64) as f32;
        for v in &mut frame {
            *v -= mean;
        }

        // Pre-emphasis (in-place from back to front; sample 0 uses Kaldi's `x[0] -= coeff * x[0]`).
        for i in (1..FRAME_LENGTH).rev() {
            frame[i] -= PREEMPH_COEFF * frame[i - 1];
        }
        frame[0] -= PREEMPH_COEFF * frame[0];

        // Apply Povey window and zero-pad to 512.
        for i in 0..FRAME_LENGTH {
            buf[i] = Complex::new(frame[i] * self.window[i], 0.0);
        }
        for slot in &mut buf[FRAME_LENGTH..PADDED_WINDOW_SIZE] {
            *slot = Complex::new(0.0, 0.0);
        }

        self.fft.process_with_scratch(buf, scratch);

        // Power spectrum for bins 0..256 (bin 256 is 8000 Hz where filter weight is 0).
        for (k, slot) in power.iter_mut().enumerate() {
            let c = buf[k];
            *slot = c.re * c.re + c.im * c.im;
        }

        // Apply mel filterbank and take natural log floored at f32::EPSILON.
        for bin in &self.bins {
            let mut energy = 0.0f32;
            let slice = &power[bin.first_bin..bin.first_bin + bin.weights.len()];
            for (&w, &p) in bin.weights.iter().zip(slice) {
                energy += w * p;
            }
            out.push(energy.max(f32::EPSILON).ln());
        }
    }

    /// Number of online frames whose right window boundary fits inside `num_samples` without right-edge reflection.
    #[inline]
    pub fn num_frames_online(num_samples: usize) -> usize {
        // Frame f reads up to `f * FRAME_SHIFT + FRAME_SHIFT/2 + FRAME_LENGTH/2 - 1`
        // i.e. exclusive end `f * 160 + 280`.
        let right_reach = FRAME_SHIFT / 2 + FRAME_LENGTH / 2; // 280
        if num_samples < right_reach {
            0
        } else {
            (num_samples - right_reach) / FRAME_SHIFT + 1
        }
    }

    /// Total frames under Kaldi `snip_edges = false` once input is finished (`flush = true`).
    #[inline]
    pub fn num_frames_flushed(num_samples: usize) -> usize {
        if num_samples == 0 {
            0
        } else {
            (num_samples + FRAME_SHIFT / 2) / FRAME_SHIFT
        }
    }

    /// Compute all frames for a complete waveform (`snip_edges = false`, `flush = true`).
    pub fn compute_all(&self, samples: &[f32]) -> Vec<f32> {
        let total = Self::num_frames_flushed(samples.len());
        let mut out = Vec::with_capacity(total * NUM_MEL_BINS);
        let mut scratch = vec![Complex::default(); self.fft.get_inplace_scratch_len()];
        let mut buf = [Complex::new(0.0f32, 0.0); PADDED_WINDOW_SIZE];
        let mut power = [0.0f32; HALF_FFT];
        for f in 0..total {
            self.compute_frame(samples, f, &mut buf, &mut scratch, &mut power, &mut out);
        }
        out
    }
}

impl Default for FbankBank {
    fn default() -> Self {
        Self::new()
    }
}

/// Incremental online 80-dim Kaldi Fbank extractor.
///
/// Online frames emitted by `accept_pcm` / `accept_samples` only depend on already-received samples
/// (bit-exact with whole-utterance `compute_all` on the prefix). `frames_with_tail_pad` computes
/// any remaining right-edge reflected frames plus zero-padding on demand without mutating state,
/// so lull previews leave the stream intact if the speaker continues.
#[derive(Clone)]
pub struct OnlineFbank {
    bank: Arc<FbankBank>,
    scratch: Vec<Complex<f32>>,
    samples: Vec<f32>,
    frames: Vec<f32>, // flattened [num_frames_ready, NUM_MEL_BINS]
    ready: usize,
}

impl OnlineFbank {
    pub fn new(bank: Arc<FbankBank>) -> Self {
        Self {
            scratch: vec![Complex::default(); bank.fft.get_inplace_scratch_len()],
            bank,
            samples: Vec::new(),
            frames: Vec::new(),
            ready: 0,
        }
    }

    /// Append 16 kHz mono signed 16-bit PCM samples and compute any newly available online frames.
    pub fn accept_pcm(&mut self, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        self.samples.reserve(pcm.len());
        for &s in pcm {
            self.samples.push(s as f32 / 32_768.0);
        }
        self.advance();
    }

    /// Append 16 kHz mono PCM16 little-endian bytes and compute any newly available online frames.
    pub fn accept_pcm_bytes(&mut self, bytes: &[u8]) {
        let pairs = bytes.len() / 2;
        if pairs == 0 {
            return;
        }
        self.samples.reserve(pairs);
        for chunk in bytes[..pairs * 2].chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]);
            self.samples.push(s as f32 / 32_768.0);
        }
        self.advance();
    }

    /// Append normalized `[-1.0, 1.0]` float samples and compute any newly available online frames.
    pub fn accept_samples(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        self.samples.extend_from_slice(samples);
        self.advance();
    }

    fn advance(&mut self) {
        let target = FbankBank::num_frames_online(self.samples.len());
        if target <= self.ready {
            return;
        }
        self.frames.reserve((target - self.ready) * NUM_MEL_BINS);
        let mut buf = [Complex::new(0.0f32, 0.0); PADDED_WINDOW_SIZE];
        let mut power = [0.0f32; HALF_FFT];
        for f in self.ready..target {
            self.bank.compute_frame(&self.samples, f, &mut buf, &mut self.scratch, &mut power, &mut self.frames);
        }
        self.ready = target;
    }

    #[inline]
    pub fn num_samples(&self) -> usize {
        self.samples.len()
    }

    /// Number of completely finalized online frames currently available.
    #[inline]
    pub fn num_frames_ready(&self) -> usize {
        self.ready
    }

    /// Total frames that would exist if input finished now (including right-reflected tail frames).
    #[inline]
    pub fn num_frames_flushed(&self) -> usize {
        FbankBank::num_frames_flushed(self.samples.len())
    }

    /// Slice of already-ready frames `start_frame .. start_frame + count` (`count * 80` floats).
    pub fn frames_slice(&self, start_frame: usize, count: usize) -> Option<&[f32]> {
        let end = start_frame.checked_add(count)?;
        if end > self.ready {
            return None;
        }
        Some(&self.frames[start_frame * NUM_MEL_BINS..end * NUM_MEL_BINS])
    }

    /// Return a contiguous feature buffer starting from `start_frame` through all flushed frames
    /// (computing any remaining right-edge reflected frames on the fly without modifying state),
    /// followed by `pad_frames` zero frames (each 80 zeros).
    pub fn frames_with_tail_pad(&self, start_frame: usize, pad_frames: usize) -> Vec<f32> {
        let flushed = self.num_frames_flushed();
        let kept_real = flushed.saturating_sub(start_frame);
        let total_frames = kept_real + pad_frames;
        let mut out = Vec::with_capacity(total_frames * NUM_MEL_BINS);

        if start_frame < self.ready {
            let existing_end = self.ready.min(flushed);
            out.extend_from_slice(&self.frames[start_frame * NUM_MEL_BINS..existing_end * NUM_MEL_BINS]);
        }

        let tail_start = start_frame.max(self.ready);
        if tail_start < flushed && !self.samples.is_empty() {
            let mut scratch = vec![Complex::default(); self.scratch.len()];
            let mut buf = [Complex::new(0.0f32, 0.0); PADDED_WINDOW_SIZE];
            let mut power = [0.0f32; HALF_FFT];
            for f in tail_start..flushed {
                self.bank.compute_frame(&self.samples, f, &mut buf, &mut scratch, &mut power, &mut out);
            }
        }

        if pad_frames > 0 {
            out.resize(out.len() + pad_frames * NUM_MEL_BINS, 0.0);
        }
        out
    }
}
