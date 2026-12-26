//! Kalino's ears on this machine's CPU, the same on every platform: speech recognition with Qwen3-ASR-0.6B
//! (Apache-2.0) as sherpa-onnx exports it, and the turns of an open microphone, heard with Silero VAD and Smart Turn,
//! all run through ONNX Runtime, behind a gateway that speaks QVoice's protocol.
//!
//! The modules, each using only those above it: the log-mel features (mel), the model files and their checks
//! (models), the Unicode classes the tokenizer cuts text by (classes), Qwen's tokenizer (bpe), the hotwords of a context (words), the open microphone's rule for the end of a
//! turn (endpoint), the microphone cut into turns by it (turns), where an install keeps what goes with the program
//! (install), ONNX Runtime's library and its sessions (onnx), the listener that
//! answers the rule with Silero VAD and Smart Turn (listen), what the computer itself plays taken out of the
//! microphone (echo), the recognizer (asr), the gateway (gateway), and the ears served behind it (hear).

/// The release's version, the core's workspace's (crates/Cargo.toml), which build.rs reads: this crate, built on its
/// own too, has none of its own.
pub const VERSION: &str = env!("KALINO_VERSION");

pub mod mel;
pub mod fbank;
pub mod models;
pub mod classes;
pub mod bpe;
pub mod words;
pub mod endpoint;
pub mod turns;
pub mod install;
pub mod onnx;
pub mod listen;
pub mod echo;
pub mod asr;
pub mod zipformer;
pub mod gateway;
pub mod hear;
