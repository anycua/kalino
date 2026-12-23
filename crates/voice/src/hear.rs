//! The ears served, as kalino-hear serves them and kalino hear in kalino's own process: their models loaded from
//! Hugging Face's cache (kalino hear fetches them first, as the program fetches what the voice needs), and behind the
//! gateway until the process ends, with a line on the standard output that says where.

use crate::asr::{Qwen3Asr, Spoken};
use crate::endpoint::Judge;
use crate::gateway::{self, Ears, Recognizer, Take};
use crate::listen::{Listener, LocalJudge};
use crate::models::{model, Model};
use std::sync::Arc;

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
    here(turns_only)?;
    let listener = Arc::new(Listener::load()?);
    let recognizer: Option<Recognizer> = if turns_only {
        println!("The turns of a microphone, without speech recognition, on ws://{host}:{port}/ws");
        None
    } else {
        let model = Arc::new(Qwen3Asr::load(threads)?);
        println!("{}", serving(host, port, threads));
        Some(Box::new(move |context, language| {
            Ok(Arc::new(Spoken::new(model.clone(), context, language)?) as Arc<dyn Take>)
        }))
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
