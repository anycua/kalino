//! kalino-hear: local speech recognition and the turns of an open microphone behind QVoice's
//! protocol (gateway.rs).
//!
//!     kalino-hear [--host 127.0.0.1] [--port 8895] [--threads 4] [--turns-only]
//!     kalino-hear fetch [--turns-only]
//!     kalino-hear bench TAKES.json [--threads 4] [--finals] [--optimization all|extended|basic]
//!     kalino-hear --version
//!
//! The models are loaded from Hugging Face's cache, where the kalino program fetches them: this program never reaches
//! the network (the proxy and the certificates a download goes by are the program's). `fetch` is what Python's start
//! asks first: here it says nothing when every file is there and as it should be, and names the first that is not.
//! With --turns-only the recognizer is neither checked nor loaded, for a client whose words come from another
//! gateway. `bench` decodes recorded takes as push to
//! talk would, each on a clock of its own: TAKES.json gives the context and each take's audio file (16 kHz mono
//! 16-bit) and release time, and a JSON line a take is printed; with --finals each take is decoded once, whole, with
//! no partials before; with --optimization the sessions begin at those graph optimizations, where a session that
//! cannot open with all of them would end up (onnx::LEVELS), so that what it decodes there can be compared.
//! `--version` loads the ONNX Runtime library too, and says which it is.
//!
//! Started by the core it ends with it, however that ends: KALINO_PARENT in its environment names the process.

use kalino_voice::asr::{Qwen3Asr, Spoken, KEPT};
use kalino_voice::hear;
use kalino_voice::mel::SR;
use kalino_voice::onnx;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;

const CHUNK: f64 = 0.1;      // seconds a microphone buffer holds
const USAGE: &str = "skyvox-hear [--host 127.0.0.1] [--port 8895] [--threads 4] [--turns-only]
            [--device cpu|directml|cuda] [--decoder-device cpu|directml|cuda]
            [--gpu-id N] [--model-dir PATH] [--metrics]
skyvox-hear fetch [--turns-only]
skyvox-hear bench TAKES.json [--threads 4] [--finals] [--optimization all|extended|basic]
skyvox-hear --version";

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// One take as the bench's `ours` decodes it: a partial starts on a buffer once enough new audio has come and the
/// last decode is done; one still running at release is abandoned; the final starts at release.
fn take(model: &Arc<Qwen3Asr>, context: &str, pcm: &[u8], release: f64, partials_too: bool) -> Result<Value, String> {
    let utt = Spoken::new(model.clone(), context, "Chinese")?;
    if !partials_too {
        utt.add(pcm);
        let t0 = Instant::now();
        let text = utt.decode(KEPT, true).map_err(|e| format!("{e:?}"))?;
        return Ok(json!({"partials": [], "final": [round3(release + t0.elapsed().as_secs_f64()), text],
                         "worst_cost": 0.0}));
    }
    let step = (CHUNK * SR as f64) as usize * 2;
    let (mut free, mut shown, mut partials, mut worst, mut over) = (0.0, String::new(), Vec::new(), 0.0f64, false);
    for (k, piece) in pcm.chunks(step).enumerate() {
        utt.add(piece);
        let at = (k * step + piece.len()) as f64 / 2.0 / SR as f64;
        if over || free > at || !utt.due() {
            continue;
        }
        let (draft, decoded) = utt.draft();
        let t0 = Instant::now();
        let text = utt.decode(KEPT, false).map_err(|e| format!("{e:?}"))?;
        let cost = t0.elapsed().as_secs_f64();
        if at + cost > release {
            utt.restore(draft, decoded);
            over = true;
            continue;
        }
        worst = worst.max(cost);
        free = at + cost;
        if !text.is_empty() && text != shown {
            partials.push(json!([round3(free), text]));
            shown = text;
        }
    }
    let t0 = Instant::now();
    let text = utt.decode(KEPT, true).map_err(|e| format!("{e:?}"))?;
    Ok(json!({"partials": partials, "final": [round3(release + t0.elapsed().as_secs_f64()), text],
              "worst_cost": (worst * 1e4).round() / 1e4}))
}

fn bench(file: &str, threads: usize, partials_too: bool, warmup: bool, config: &hear::LocalAsr) -> Result<(), String> {
    let t0 = Instant::now();
    let model = Arc::new(config.load(threads)?);
    if warmup {
        model.warmup_gpu();
    }
    println!("{}", json!({"load_s": t0.elapsed().as_secs_f64()}));
    let takes: Value = serde_json::from_str(&std::fs::read_to_string(file).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let context = takes["context"].as_str().unwrap_or("");
    for t in takes["takes"].as_array().into_iter().flatten() {
        let pcm = std::fs::read(t["pcm"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
        let t0 = Instant::now();
        let mut row = take(&model, context, &pcm, t["release"].as_f64().unwrap_or(0.0), partials_too)?;
        row["compute_s"] = json!(t0.elapsed().as_secs_f64());
        println!("{row}");
    }
    Ok(())
}

/// Wait until process `pid`, which started this one, has ended.
#[cfg(unix)]
fn outlive(pid: u32) {
    while std::os::unix::process::parent_id() == pid {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(windows)]
fn outlive(pid: u32) {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    unsafe {
        let parent = OpenProcess(SYNCHRONIZE, 0, pid);
        if !parent.is_null() {               // null: gone already
            WaitForSingleObject(parent, u32::MAX);
        }
    }
}

/// Started by the core (it names itself in SKYVOX_PARENT, or legacy KALINO_PARENT): gone with it, however it ends.
fn follow_parent() {
    let given = std::env::var("SKYVOX_PARENT")
        .or_else(|_| std::env::var("KALINO_PARENT"))
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok());
    if let Some(pid) = given.filter(|&p| p > 1) {
        std::thread::spawn(move || {
            outlive(pid);
            std::process::exit(0);
        });
    }
}

fn main() {
    std::env::set_var(onnx::SILENT.0, onnx::SILENT.1);      // before any thread (onnx::SILENT)
    follow_parent();
    if let Err(e) = run() {
        eprintln!("skyvox-hear: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let given = |flag: &str| args.iter().any(|a| a == flag);
    let threads = arg(&args, "--threads").and_then(|t| t.parse().ok()).unwrap_or_else(hear::default_threads).max(1);
    let level = arg(&args, "--optimization").map_or(Ok(()), |level| onnx::optimize_from(&level));
    let option = |flag: &str, default: &str| match arg(&args, flag) {
        Some(v) if !v.starts_with("--") => Ok(v),
        _ if given(flag) => Err(format!("missing value for {flag}")),
        _ => Ok(default.to_owned()),
    };
    let config = hear::LocalAsr::parse(&option("--device", "cpu")?, &option("--decoder-device", "cpu")?,
        &option("--gpu-id", "0")?, &option("--model-dir", "")?, given("--metrics"))?;
    match args.first().map(String::as_str) {
        _ if level.is_err() => level,
        Some("bench") => bench(args.get(1).map_or("", String::as_str), threads, !given("--finals"), given("--warmup"), &config),
        Some("fetch") => {
            if let Some(dir) = config.model_dir.as_ref().filter(|_| !given("--turns-only")) {
                kalino_voice::asr::ModelFiles::discover(dir)?;
            }
            hear::here(given("--turns-only") || config.model_dir.is_some())
        }
        Some("--version") => onnx::loaded().map(|lib| println!("skyvox-hear {}, {lib}", kalino_voice::VERSION)),
        Some("--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(a) if !["--host", "--port", "--threads", "--turns-only", "--device", "--decoder-device",
                     "--gpu-id", "--model-dir", "--metrics"].contains(&a) => Err(format!("{a}?\n{USAGE}")),
        _ => {
            let (host, port) = hear::place(arg(&args, "--host").as_deref(), arg(&args, "--port").as_deref());
            hear::serve_with(&host, port, threads, given("--turns-only"), &config)
        }
    }
}
