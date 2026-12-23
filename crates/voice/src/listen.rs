//! The open microphone's listener on this machine, open models only (kalino/voice/listen.py): Silero VAD 6.3 (MIT)
//! hears whether someone is speaking, Smart Turn v3.2 (BSD-2-Clause) whether they have finished their turn. Silero
//! takes 512 samples at a time (32 ms) and keeps its state between them, so each utterance gets a fresh stream; a 160
//! ms window counts as speech by its loudest chunk. Smart Turn hears the last 8 s up to now (zeros in front when
//! shorter), as Whisper's log-mel features. The endpointer waits PAUSE quiet windows (0.96 s) before it asks Smart
//! Turn.

use crate::endpoint::Judge;
use crate::mel::{samples, Mel, SR};
use crate::models::model;
use crate::onnx::{floats, Inputs, Net};
use ort::value::Tensor;
use std::sync::Arc;

pub const PAUSE: usize = 6;          // quiet windows before Smart Turn is asked (0.96 s)
pub const VAD_STEP: usize = 512;     // Silero's step at 16 kHz
pub const CONTEXT: usize = 64;       // samples of the previous step it sees again
pub const SECONDS: usize = 8;        // Smart Turn hears the last 8 s
pub const MELS: usize = 80;
const STATE: usize = 2 * 128;        // Silero's state, (2, 1, 128)

/// numpy's sum of float32 values (pairwise, eight at a time), so these features are the core's to the bit.
fn sum(x: &[f32]) -> f32 {
    let n = x.len();
    if n < 8 {
        x.iter().fold(0.0f32, |a, &b| a + b)
    } else if n <= 128 {
        let mut r = [0f32; 8];
        r.copy_from_slice(&x[..8]);
        let mut i = 8;
        while i < n - n % 8 {
            for (k, v) in r.iter_mut().enumerate() {
                *v += x[i + k];
            }
            i += 8;
        }
        let mut s = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for &v in &x[i..] {
            s += v;
        }
        s
    } else {
        let mut half = n / 2;
        half -= half % 8;
        sum(&x[..half]) + sum(&x[half..])
    }
}

/// Smart Turn's input from 16 kHz audio up to now: the normalized log-mel of the last 8 s, (80, 800) bin by bin.
pub fn features(mel: &Mel, pcm: &[i16]) -> Vec<f32> {
    let n = SECONDS * SR;
    let last = &pcm[pcm.len().saturating_sub(n)..];
    let mut x = vec![0f32; n - last.len()];
    x.extend(last.iter().map(|&s| s as f32 / 32768.0));
    let mean = sum(&x) / n as f32;
    let dev: Vec<f32> = x.iter().map(|&v| (v - mean) * (v - mean)).collect();
    let var = sum(&dev) / n as f32;
    let scale = (var + 1e-7).sqrt();
    let x: Vec<f32> = x.iter().map(|&v| (v - mean) / scale).collect();
    let frames = Mel::count(n);
    let raw: Vec<f32> = mel.frames(&x, 0, frames).iter().map(|&v| v as f32).collect();
    let floor = raw.iter().fold(f32::NEG_INFINITY, |a, &b| a.max(b)) - 8.0;
    let mut out = vec![0f32; MELS * frames];
    for f in 0..frames {
        for m in 0..MELS {
            out[m * frames + f] = (raw[f * MELS + m].max(floor) + 4.0) / 4.0;
        }
    }
    out
}

/// The two models, loaded once and shared by every utterance.
pub struct Listener {
    vad: Net,
    turn: Net,
    mel: Mel,
}

impl Listener {
    pub fn load() -> Result<Listener, String> {
        let vad = model("silero");
        let turn = model("smart_turn");
        Ok(Listener {
            vad: Net::open(&vad.file(&vad.files[0].0)?, 1)?,
            turn: Net::open(&turn.file(&turn.files[0].0)?, 1)?,
            mel: Mel::new(MELS),
        })
    }

    /// Whether both models are on this machine.
    pub fn downloaded() -> bool {
        model("silero").downloaded() && model("smart_turn").downloaded()
    }

    /// Smart Turn's probability that the speaker has finished, from 16 kHz audio up to now.
    pub fn finished(&self, pcm: &[i16]) -> Result<f64, String> {
        let feats = features(&self.mel, pcm);
        let t = Tensor::from_array((vec![1usize, MELS, feats.len() / MELS], feats)).map_err(|e| e.to_string())?;
        let name = self.turn.outputs[0].0.clone();
        self.turn.run(vec![("input_features".into(), t.into())], None, |out| Ok(floats(out, &name)?.1[0] as f64))
    }
}

/// Silero over one utterance: 512-sample steps, its state carried from one to the next.
pub struct VadStream {
    listener: Arc<Listener>,
    state: Vec<f32>,
    context: Vec<f32>,
    rest: Vec<f32>,
}

impl VadStream {
    pub fn new(listener: Arc<Listener>) -> VadStream {
        VadStream { listener, state: vec![0.0; STATE], context: vec![0.0; CONTEXT], rest: Vec::new() }
    }

    /// Float samples recorded since the last call; the speech probability of each whole step.
    pub fn hear(&mut self, samples: &[f32]) -> Result<Vec<f64>, String> {
        let mut x = std::mem::take(&mut self.rest);
        x.extend_from_slice(samples);
        let mut out = Vec::new();
        let net = &self.listener.vad;
        let mut i = 0;
        while i + VAD_STEP <= x.len() {
            let step: Vec<f32> = self.context.iter().chain(&x[i..i + VAD_STEP]).copied().collect();
            let e = |e: ort::Error| e.to_string();
            let input = Tensor::from_array((vec![1usize, CONTEXT + VAD_STEP], step.clone())).map_err(e)?;
            let inputs: Inputs = vec![
                ("input".into(), input.into()),
                ("state".into(), Tensor::from_array((vec![2usize, 1, 128], self.state.clone())).map_err(e)?.into()),
                ("sr".into(), Tensor::from_array((Vec::<usize>::new(), vec![SR as i64])).map_err(e)?.into()),
            ];
            let (prob, state) = net.run(inputs, None, |o| {
                Ok((floats(o, &net.outputs[0].0)?.1[0], floats(o, &net.outputs[1].0)?.1.to_vec()))
            })?;
            self.state = state;
            self.context = step[step.len() - CONTEXT..].to_vec();
            out.push(prob as f64);
            i += VAD_STEP;
        }
        self.rest = x[i..].to_vec();
        Ok(out)
    }
}

/// The endpointer's judge with the open models on this machine, for one turn.
pub struct LocalJudge {
    listener: Arc<Listener>,
    vad: VadStream,
}

impl LocalJudge {
    pub fn new(listener: Arc<Listener>) -> LocalJudge {
        LocalJudge { vad: VadStream::new(listener.clone()), listener }
    }
}

impl Judge for LocalJudge {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
        let x: Vec<f32> = samples(window).iter().map(|&s| s as f32 / 32768.0).collect();
        Ok(self.vad.hear(&x)?.into_iter().fold(0.0, f64::max))
    }

    fn done(&mut self, audio: &[u8]) -> Result<f64, String> {
        self.listener.finished(&samples(audio))
    }
}
