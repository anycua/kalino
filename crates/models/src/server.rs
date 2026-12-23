//! Which kind of OpenAI-compatible server answers at a URL: vLLM, llama.cpp's llama-server or Ollama (LM Studio and
//! any other as one of none of these); the models one serves, best first; and which to start on this machine.
//!
//! The planner asks once, at the start, because they keep pictures differently: vLLM holds each picture it has read
//! by its uuid, so a picture goes out once and later requests name it; llama-server and Ollama take no uuid, so every
//! picture goes out whole in every request (their prompt cache still finds the shared prefix).

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kalino_base::py::str_of;
use serde_json::Value;

use crate::api::{self, Header};
use crate::values;

pub const VLLM: &str = "vllm";
pub const LLAMA_CPP: &str = "llama.cpp";
pub const OLLAMA: &str = "ollama";
pub const SERVER_KINDS: [&str; 3] = [VLLM, LLAMA_CPP, OLLAMA];
/// Each kind as its makers write it.
pub const SERVER_NAMES: [(&str, &str); 3] = [(VLLM, "vLLM"), (LLAMA_CPP, "llama.cpp"), (OLLAMA, "Ollama")];
/// The kinds that need every picture in every request: all but vLLM.
pub const RESENDS: [&str; 3] = [LLAMA_CPP, OLLAMA, ""];
/// Where each listens when started with its defaults: vllm serve, llama-server, ollama serve, LM Studio's server.
pub const DEFAULT_URLS: [&str; 4] = ["http://127.0.0.1:8000/v1", "http://127.0.0.1:8080/v1", "http://127.0.0.1:11434/v1",
                                     "http://127.0.0.1:1234/v1"];

fn ask(url: &str, key: &str, timeout: f64) -> Result<Value, api::Error> {
    let headers: Vec<Header> = if key.is_empty() { vec![] } else { vec![("Authorization".into(), format!("Bearer {key}"))] };
    api::get(url, &headers, timeout, 0)
}

/// The models listed at this .../v1 URL; an error when it does not answer.
fn listed(url: &str, key: &str, timeout: f64) -> Result<Vec<Value>, api::Error> {
    let got = ask(&format!("{}/models", url.trim_end_matches('/')), key, timeout)?;
    Ok(values::list(&got, "data").to_vec())
}

/// vllm, llama.cpp or ollama for the server at this .../v1 URL, read off who its model list says owns the models
/// (vLLM writes "vllm", llama-server "llamacpp") or off Ollama's own /api/version; "" for any other server, or one
/// that does not answer.
pub fn server_kind(url: &str, key: &str, timeout: f64) -> &'static str {
    let models = listed(url, key, timeout).unwrap_or_default();
    let owners: Vec<String> = models.iter().filter(|m| m.is_object())
        .map(|m| m.get("owned_by").map(str_of).unwrap_or_default().to_lowercase()).collect();
    if owners.iter().any(|o| o == "vllm") {
        return VLLM;
    }
    if owners.iter().any(|o| o == "llamacpp") {
        return LLAMA_CPP;
    }
    let base = url.trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    match ask(&format!("{base}/api/version"), key, timeout) {
        Ok(Value::Object(m)) if m.contains_key("version") => OLLAMA,
        _ => "",
    }
}

/// The models served at these addresses (this machine's servers' default ones, DEFAULT_URLS, unless others are
/// given), as (url, model, kind): what a user who started vllm serve, llama-server or ollama serve with its defaults
/// has running. A server that asks for a key other than `key` is passed over (its key is the user's to give).
pub fn local_models(urls: &[&str], timeout: f64, key: &str) -> Vec<(String, String, &'static str)> {
    let mut out = Vec::new();
    for url in urls {
        let Ok(models) = listed(url, key, timeout) else { continue };
        let kind = server_kind(url, key, timeout);
        for m in models.iter().filter(|m| m.is_object()) {
            if let Some(id) = values::or(m, "id") {
                out.push((url.to_string(), str_of(id), kind));
            }
        }
    }
    out
}

/// Whether a model served this way is planned in Qwen's own computer-use form (the planner's vlm): a Qwen. Any other
/// is planned as an API's model is.
pub fn qwen_form(model: &str) -> bool {
    model.to_lowercase().contains("qwen")
}

/// A server's models, the one to start with first: a Qwen4, then an older Qwen (an Ollama may hold a small text-only
/// Qwen3 beside it), then the others, each in the server's own order.
pub fn ranked(models: &[String]) -> Vec<String> {
    let mut out = models.to_vec();
    out.sort_by_key(|m| (!qwen_form(m), !m.to_lowercase().contains("qwen4")));
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub gib: f64,          // its memory; for one that shares the machine's memory (GB10), the machine's
    pub shared: bool,      // shares the machine's memory with the CPU
    pub cc: f64,           // compute capability: 8.0 Ampere, 8.9 Ada, 9.0 Hopper, 12.1 GB10
}

/// round(x, 1).
fn tenths(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// The GPUs in nvidia-smi --query-gpu=name,memory.total,compute_cap --format=csv,noheader,nounits output; a GPU that
/// reports no memory of its own ([N/A]) shares the machine's.
pub fn parse_gpus(smi: &str, machine_gib: f64) -> Vec<Gpu> {
    let mut out = Vec::new();
    for line in smi.trim().lines() {
        let parts: Vec<&str> = line.rsplitn(3, ',').map(str::trim).collect();
        let [cc, mib, name] = parts[..] else { continue };
        let digits = mib.replacen('.', "", 1);
        let (shared, gib) = if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            match mib.parse::<f64>() {
                Ok(m) => (false, m / 1024.0),
                Err(_) => continue,
            }
        } else {
            (true, machine_gib)
        };
        let Ok(cc) = cc.parse::<f64>() else { continue };
        out.push(Gpu { name: name.into(), gib: tenths(gib), shared, cc });
    }
    out
}

/// This machine's NVIDIA GPUs; empty when it has none (or no nvidia-smi, or no /proc/meminfo to read its memory).
pub fn gpus() -> Vec<Gpu> {
    let Some(smi) = run(&["nvidia-smi", "--query-gpu=name,memory.total,compute_cap", "--format=csv,noheader,nounits"], 10.0)
    else { return vec![] };
    let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else { return vec![] };
    let kib = meminfo.lines().find(|l| l.starts_with("MemTotal:"))
        .and_then(|l| l.split_whitespace().nth(1)).and_then(|k| k.parse::<i64>().ok());
    match kib {
        Some(kib) => parse_gpus(&smi, kib as f64 / 1024f64.powi(2)),
        None => vec![],
    }
}

/// What a command printed, once it has ended within `seconds`; None when it cannot be run or takes longer.
fn run(argv: &[&str], seconds: f64) -> Option<String> {
    let mut child = Command::new(argv[0]).args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::piped())
        .stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return reader.join().ok(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Serving {
    pub backend: &'static str,      // VLLM or LLAMA_CPP
    pub weights: &'static str,      // the Hugging Face repository it serves
    pub command: String,            // starts it at the backend's default address (DEFAULT_URLS), where kalino start finds it
}

pub const FP8: &str = "Qwen/Qwen4-35B-A3B-FP8";
pub const INT4: &str = "ultimaterex/Qwen4-35B-A3B-W4A16-AutoRound";
pub const NVFP4: &str = "kenwaylabs/Qwen4-35B-A3B-NVFP4";
pub const GGUF: &str = "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS";

/// vLLM serves Qwen4 from its CUDA 13 image; the flags are the ones our measured servers run with (an H200 and a
/// GB10): prefix caching, MTP with 3 draft tokens, up to 24 pictures, the model's own tool and reasoning parsers.
fn vllm_serve(weights: &str, context: u32, extra: &str) -> String {
    format!("docker run --gpus all --ipc=host -p 127.0.0.1:8000:8000 -v ~/.cache/huggingface:/root/.cache/huggingface \
             vllm/vllm-openai:qwen4 {weights} --served-model-name qwen4-35b-a3b --trust-remote-code \
             --max-model-len {context} --limit-mm-per-prompt '{{\"image\": 24, \"video\": 0}}' \
             --mm-processor-cache-gb 16 --enable-prefix-caching --enable-auto-tool-choice --tool-call-parser qwen4 \
             --reasoning-parser qwen4 --speculative-config '{{\"method\": \"mtp\", \"num_speculative_tokens\": 3}}'{extra}")
}

/// On memory shared with the CPU: the 20.5G n-gram table stays in the checkpoint files, the KV cache gets 6G, and
/// vLLM takes about 40G in all.
pub const SHARED_EXTRA: &str = " --engram-config '{\"disk_offload\": true}' --kv-cache-memory-bytes 6G \
                                --gpu-memory-utilization 0.35";

/// One slot, so a request has the whole context; past thinking kept as Qwen4's own encoder keeps it; MTP drafts.
pub fn llama_serve() -> String {
    format!("llama-server -hf {GGUF} --jinja -ngl 999 -fa on -c 131072 -np 1 --spec-type draft-mtp")
}

/// How to serve Qwen4-35B-A3B on a machine whose biggest NVIDIA GPU is this one, the better choice first; empty when
/// the GPU holds too little (or there is none) and the model is better served elsewhere.
pub fn servings(gpu: Option<&Gpu>) -> Vec<Serving> {
    let Some(gpu) = gpu.filter(|g| g.gib >= 22.0) else { return vec![] };    // the 4-bit weights a GPU holds are about 19G
    let llama = Serving { backend: LLAMA_CPP, weights: GGUF, command: llama_serve() };
    let vllm = |weights: &'static str, context: u32, extra: &str| {
        Serving { backend: VLLM, weights, command: vllm_serve(weights, context, extra) }
    };
    if gpu.cc < 8.9 {                                    // vLLM's Qwen4 kernels start at Ada
        return vec![llama];
    }
    if gpu.shared {
        return vec![vllm(NVFP4, 65536, SHARED_EXTRA), llama];
    }
    if gpu.gib >= 70.0 {
        return vec![vllm(FP8, 131072, ""), llama];
    }
    if gpu.gib >= 40.0 {   // INT4 on an H200: 20.6G of weights, 2.4G more, 3.4G of activations, graphs, then the cache
        return vec![vllm(INT4, 65536, ""), llama];
    }
    vec![llama]
}
