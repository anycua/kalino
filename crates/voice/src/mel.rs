//! Whisper's log-mel features, as the recognizer and Smart Turn read them (kalino/voice/listen.py's mel_filters and
//! mel_frames): a frame is a 25 ms periodic Hann window every 10 ms, centred, the audio reflected at both ends; its
//! power spectrum through triangular filters on Slaney's mel scale with Slaney's area normalization, 0 to 8 kHz; the
//! log10 of that, floored at 1e-10, before any floor or scaling of Whisper's own.

use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

pub const SR: usize = 16000;
pub const N_FFT: usize = 400;
pub const HOP: usize = 160;
const SPECTRUM: usize = N_FFT / 2 + 1;

/// 16-bit little-endian samples, as the microphone and the protocol carry them.
pub fn samples(pcm: &[u8]) -> Vec<i16> {
    pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect()
}

fn hz_to_mel(f: f64) -> f64 {
    if f >= 1000.0 { 15.0 + (f.max(1e-10) / 1000.0).ln() * (27.0 / 6.4f64.ln()) } else { 3.0 * f / 200.0 }
}

fn mel_to_hz(m: f64) -> f64 {
    if m >= 15.0 { 1000.0 * (6.4f64.ln() / 27.0 * (m - 15.0)).exp() } else { 200.0 * m / 3.0 }
}

fn linspace(a: f64, b: f64, n: usize) -> Vec<f64> {
    (0..n).map(|i| if n == 1 { a } else if i == n - 1 { b } else { a + (b - a) * i as f64 / (n - 1) as f64 }).collect()
}

pub struct Mel {
    pub bins: usize,
    filters: Vec<f64>,           // bins rows of SPECTRUM weights
    window: Vec<f64>,
    fft: Arc<dyn Fft<f64>>,
}

impl Mel {
    pub fn new(bins: usize) -> Mel {
        let fft_freqs = linspace(0.0, (SR / 2) as f64, SPECTRUM);
        let freqs: Vec<f64> = linspace(hz_to_mel(0.0), hz_to_mel(SR as f64 / 2.0), bins + 2).into_iter()
            .map(mel_to_hz).collect();
        let mut filters = vec![0.0; bins * SPECTRUM];
        for m in 0..bins {
            let (lo, mid, hi) = (freqs[m], freqs[m + 1], freqs[m + 2]);
            let norm = 2.0 / (hi - lo);
            for (k, f) in fft_freqs.iter().enumerate() {
                let down = -(lo - f) / (mid - lo);
                let up = (hi - f) / (hi - mid);
                filters[m * SPECTRUM + k] = 0f64.max(down.min(up)) * norm;
            }
        }
        let window = (0..N_FFT).map(|n| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / N_FFT as f64).cos())
            .collect();
        Mel { bins, filters, window, fft: FftPlanner::new().plan_fft_forward(N_FFT) }
    }

    /// How many frames the audio of `samples` samples has, the last (which Whisper drops) not counted.
    pub fn count(samples: usize) -> usize {
        samples / HOP
    }

    /// Frames a..b of the audio, frame after frame, `bins` values each (frame f's bin m at f * bins + m). The audio
    /// must be longer than N_FFT / 2 samples.
    pub fn frames(&self, x: &[f32], a: usize, b: usize) -> Vec<f64> {
        let n = x.len() as isize;
        let at = |p: isize| -> f64 {
            let mut j = p - (N_FFT / 2) as isize;
            if j < 0 {
                j = -j;
            }
            if j >= n {
                j = 2 * (n - 1) - j;
            }
            x[j as usize] as f64
        };
        let mut out = Vec::with_capacity(b.saturating_sub(a) * self.bins);
        let mut buf = vec![Complex::new(0.0, 0.0); N_FFT];
        let mut power = vec![0.0; SPECTRUM];
        for f in a..b {
            let start = (f * HOP) as isize;
            for (i, c) in buf.iter_mut().enumerate() {
                *c = Complex::new(at(start + i as isize) * self.window[i], 0.0);
            }
            self.fft.process(&mut buf);
            for (k, p) in power.iter_mut().enumerate() {
                let (re, im) = (buf[k].re as f32 as f64, buf[k].im as f32 as f64);   // as numpy's complex64
                *p = re * re + im * im;
            }
            for m in 0..self.bins {
                let row = &self.filters[m * SPECTRUM..(m + 1) * SPECTRUM];
                let e: f64 = row.iter().zip(&power).map(|(w, p)| w * p).sum();
                out.push(e.max(1e-10).log10());
            }
        }
        out
    }
}
