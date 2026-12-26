//! The ears served, as kalino-hear serves them and kalino hear in kalino's own process: their models loaded from
//! Hugging Face's cache (kalino hear fetches them first, as the program fetches what the voice needs), and behind the
//! gateway until the process ends, with a line on the standard output that says where.

use crate::asr::{Qwen3Asr, Spoken};
use crate::endpoint::Judge;
use crate::gateway::{self, Ears, Recognizer, Take};
use crate::listen::{Listener, LocalJudge};
use crate::models::{model, Model};
use crate::onnx::ExecutionBackend;
use crate::zipformer::{ZipformerAsr, ZipformerFiles, ZipformerSpoken};
use std::path::PathBuf;
use std::sync::Arc;

pub fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(4, 8))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalAsr {
    pub encoder_backend: ExecutionBackend,
    pub decoder_backend: ExecutionBackend,
    pub model_dir: Option<PathBuf>,
    pub metrics: bool,
}

/// Locally loaded ASR engine: either Qwen3-ASR (default) or streaming Zipformer2.
#[derive(Clone)]
pub enum LocalModel {
    Qwen3(Arc<Qwen3Asr>),
    Zipformer(Arc<ZipformerAsr>),
}

impl LocalModel {
    pub fn engine_name(&self) -> &'static str {
        match self {
            Self::Qwen3(_) => "qwen3-asr",
            Self::Zipformer(_) => "zipformer2",
        }
    }

    pub fn warmup(&self) {
        match self {
            Self::Qwen3(m) => m.warmup_gpu(),
            Self::Zipformer(m) => m.warmup(),
        }
    }

    pub fn start(&self, context: &str, language: &str) -> Result<Arc<dyn Take>, String> {
        match self {
            Self::Qwen3(m) => Ok(Arc::new(Spoken::new(m.clone(), context, language)?) as Arc<dyn Take>),
            Self::Zipformer(m) => Ok(Arc::new(ZipformerSpoken::new(m.clone(), context, language)?) as Arc<dyn Take>),
        }
    }
}

impl LocalAsr {
    pub fn parse(device: &str, decoder: &str, id: &str, dir: &str, metrics: bool) -> Result<Self, String> {
        let id = id.parse().map_err(|_| format!("invalid GPU id {id:?}"))?;
        Ok(Self {
            encoder_backend: ExecutionBackend::parse(device, id)?,
            decoder_backend: ExecutionBackend::parse(decoder, id)?,
            model_dir: (!dir.is_empty()).then(|| PathBuf::from(dir)),
            metrics,
        })
    }

    pub fn load(&self, threads: usize) -> Result<Qwen3Asr, String> {
        let (enc, dec) = (self.encoder_backend, self.decoder_backend);
        let mut model = match &self.model_dir {
            Some(dir) => Qwen3Asr::load_from_dir(dir, threads, enc, dec)?,
            None => Qwen3Asr::load_with(threads, enc, dec)?,
        };
        model.metrics |= self.metrics;
        Ok(model)
    }

    /// Load either a streaming Zipformer2 model (when `model_dir` contains Zipformer files) or Qwen3-ASR.
    pub fn load_model(&self, threads: usize) -> Result<LocalModel, String> {
        if let Some(dir) = &self.model_dir {
            if ZipformerFiles::is_zipformer_dir(dir) {
                let model = ZipformerAsr::load_from_dir(dir, threads, self.metrics)?;
                return Ok(LocalModel::Zipformer(Arc::new(model)));
            }
        }
        Ok(LocalModel::Qwen3(Arc::new(self.load(threads)?)))
    }
}

/// The models a gateway hears with: Silero and Smart Turn, and with `turns_only` not the recognizer.
pub fn models(turns_only: bool) -> Vec<Model> {
    let keys: &[&str] = if turns_only { &["silero", "smart_turn"] } else { &["recognizer", "silero", "smart_turn"] };
    keys.iter().map(|key| model(key)).collect()
}

/// Whether the models a gateway hears with are in the cache, as they should be: the first that is not, named.
pub fn here(turns_only: bool) -> Result<(), String> {
    models(turns_only).iter().try_for_each(|m| m.files.iter().try_for_each(|(name, ..)| m.file(name).map(|_| ())))
}

/// Where a gateway is served: the host and port given, 127.0.0.1 and gateway::PORT where none is (or the port is no
/// number).
pub fn place(host: Option<&str>, port: Option<&str>) -> (String, u16) {
    (host.unwrap_or("127.0.0.1").to_string(), port.and_then(|p| p.parse().ok()).unwrap_or(gateway::PORT))
}

/// The ears loaded with `threads` CPU threads for the recognizer and served at host:port, until the process ends;
/// with `turns_only` the turns of a microphone alone, the recognizer neither checked nor loaded.
pub fn serve(host: &str, port: u16, threads: usize, turns_only: bool) -> Result<(), String> {
    serve_with(host, port, threads, turns_only, &LocalAsr::default())
}

pub fn serve_with(host: &str, port: u16, threads: usize, turns_only: bool, config: &LocalAsr) -> Result<(), String> {
    here(turns_only || config.model_dir.is_some())?;
    let listener = Arc::new(Listener::load()?);
    let recognizer: Option<Recognizer> = if turns_only {
        println!("The turns of a microphone, without speech recognition, on ws://{host}:{port}/ws");
        None
    } else {
        let model = config.load_model(threads)?;
        let warmup = model.clone();
        std::thread::spawn(move || warmup.warmup());
        match &model {
            LocalModel::Zipformer(_) => {
                println!("ASR engine=zipformer2 threads={threads} on ws://{host}:{port}/ws");
            }
            LocalModel::Qwen3(_) => {
                if config == &LocalAsr::default() {
                    println!("{}", serving(host, port, threads));
                } else {
                    println!("Speech recognition (Qwen3-ASR) on ws://{host}:{port}/ws");
                }
            }
        }
        Some(Box::new(move |context, language| model.start(context, language)))
    };
    let judges = Box::new(move || Box::new(LocalJudge::new(listener.clone())) as Box<dyn Judge>);
    served(host, port, Arc::new(Ears { recognizer, judges }))
}

/// The line that says where speech recognition is served.
pub fn serving(host: &str, port: u16, threads: usize) -> String {
    format!("Speech recognition (Qwen3-ASR-0.6B, {threads} CPU threads) on ws://{host}:{port}/ws")
}

/// `ears` behind the gateway at host:port until the process ends; why not, when the port cannot be had.
pub fn served(host: &str, port: u16, ears: Arc<Ears>) -> Result<(), String> {
    gateway::serve(host, port, ears, None).map_err(|e| format!("{host}:{port}: {e}"))
}
