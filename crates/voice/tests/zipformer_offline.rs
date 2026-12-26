use kalino_voice::asr::Failed;
use kalino_voice::fbank::SR;
use kalino_voice::gateway::Take;
use kalino_voice::hear::{LocalAsr, LocalModel};
use kalino_voice::onnx;
use kalino_voice::words;
use kalino_voice::zipformer::{
    align_offline_frames, polish_with_hotwords, HotwordTrie, OfflineZipformerSpoken, Vocab,
    ZipformerAsr, ZipformerFiles, ZipformerMode, ZipformerSpoken, DEFAULT_HOTWORD_SCORE,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const STREAMING_MODEL_DIR: &str = r"D:\APP\Kalino-Dev\models\zipformer-480ms";
const OFFLINE_MODEL_DIR: &str = r"D:\APP\Kalino-Dev\models\zipformer-offline";
const DATASET_DIR: &str = r"C:\Users\Zjc17\.t3\userdata\providers\antigravity\ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32\antigravity-acp\brain\a99fd233-1308-4da1-862f-c2b9a50c5b56\scratch\asr-bench\dataset";
const DEV_ORT_FULL_DLL: &str = r"D:\APP\Kalino-Dev\gpu\onnxruntime.dll";
const DEV_ORT_FALLBACK_DLL: &str = r"D:\APP\Kalino-Dev\onnxruntime.dll";

const WINDOW_HOTWORDS: &[&str] = &[
    "Edge",
    "T3",
    "PR",
    "VS Code",
    "Cursor",
    "GitHub",
    "Chrome",
    "PowerShell",
];

/// Minimal PCM16 mono 16 kHz WAV reader (no external crate required).
fn read_wav_pcm16(path: &Path) -> Result<Vec<u8>, String> {
    let raw = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if raw.len() < 44 || &raw[0..4] != b"RIFF" || &raw[8..12] != b"WAVE" {
        return Err(format!("{}: not a valid RIFF/WAVE file", path.display()));
    }
    let mut pos = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut bits = 0u16;
    while pos + 8 <= raw.len() {
        let id = &raw[pos..pos + 4];
        let size =
            u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        let data_start = pos + 8;
        let data_end = (data_start + size).min(raw.len());
        if id == b"fmt " && size >= 16 {
            channels = u16::from_le_bytes([raw[data_start + 2], raw[data_start + 3]]);
            sample_rate = u32::from_le_bytes([
                raw[data_start + 4],
                raw[data_start + 5],
                raw[data_start + 6],
                raw[data_start + 7],
            ]);
            bits = u16::from_le_bytes([raw[data_start + 14], raw[data_start + 15]]);
        } else if id == b"data" {
            if sample_rate != 16_000 || channels != 1 || bits != 16 {
                return Err(format!(
                    "{}: expected 16kHz mono 16-bit PCM, got {sample_rate}Hz {channels}ch {bits}bit",
                    path.display()
                ));
            }
            return Ok(raw[data_start..data_end].to_vec());
        }
        pos = data_start + size + (size & 1);
    }
    Err(format!("{}: missing data chunk", path.display()))
}

fn ensure_ort_available() -> bool {
    if onnx::installed() {
        return true;
    }
    for cand in [DEV_ORT_FULL_DLL, DEV_ORT_FALLBACK_DLL] {
        if Path::new(cand).is_file() {
            std::env::set_var("ORT_DYLIB_PATH", cand);
            return true;
        }
    }
    false
}

#[test]
fn offline_frame_alignment_and_epoch_discovery() {
    // Verify (T - 7) / 2 is always positive and divisible by 8, and T >= input frames.
    for raw in [0usize, 1, 7, 15, 22, 23, 24, 25, 38, 39, 40, 100, 237, 247, 1824] {
        let aligned = align_offline_frames(raw);
        assert!(aligned >= 23, "aligned({raw})={aligned} < 23");
        assert!(aligned >= raw, "aligned({raw})={aligned} < {raw}");
        let after_embed = (aligned - 7) / 2;
        assert!(
            after_embed >= 8 && after_embed % 8 == 0,
            "aligned({raw})={aligned} -> after_embed={after_embed} not divisible by 8"
        );
    }
    assert_eq!(align_offline_frames(237), 247);
    assert_eq!(align_offline_frames(247), 247);

    // Verify ZipformerFiles::discover handles official `-epoch-99-avg-1` filenames.
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join(format!(
        "zf-offline-discover-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    for name in [
        "encoder-epoch-99-avg-1.int8.onnx",
        "decoder-epoch-99-avg-1.onnx",
        "joiner-epoch-99-avg-1.int8.onnx",
        "tokens.txt",
    ] {
        fs::write(dir.join(name), []).unwrap();
    }
    let found = ZipformerFiles::discover(&dir).unwrap();
    assert_eq!(found.encoder, dir.join("encoder-epoch-99-avg-1.int8.onnx"));
    assert_eq!(found.decoder, dir.join("decoder-epoch-99-avg-1.onnx"));
    assert_eq!(found.joiner, dir.join("joiner-epoch-99-avg-1.int8.onnx"));
    assert_eq!(found.tokens, dir.join("tokens.txt"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hotword_trie_anti_false_positive_safety() {
    let hw: Vec<String> = WINDOW_HOTWORDS.iter().map(|s| s.to_string()).collect();

    // 1. Pure Chinese sentences with similar-sounding or near-boundary phrasing must remain untouched.
    let pure_zh_cases = [
        "把这几个字去掉",
        "我不要暂停",
        "切到下一页",
        "买点东西",
        "去吃点饭",
        "第三页看一下",
        "把这三个文件保存一下",
    ];
    for s in pure_zh_cases {
        assert_eq!(
            polish_with_hotwords(s, &hw),
            s,
            "polish_with_hotwords unexpectedly altered pure Chinese sentence: {s}"
        );
    }

    // 2. If real tokens.txt is available, verify HotwordTrie grants ZERO net bonus on pure Chinese
    //    sentences and never leaves dangling potential after finalize_penalty.
    let tokens_path = Path::new(OFFLINE_MODEL_DIR).join("tokens.txt");
    let vocab = if tokens_path.is_file() {
        Vocab::load(&tokens_path).unwrap()
    } else {
        Vocab::parse(
            "<blk> 0\n▁E 1\nd 2\nge 3\n▁T 4\n▁三 5\n▁P 6\nR 7\n▁把 8\n▁这 9\n▁几 10\n▁个 11\n\
             ▁字 12\n▁去 13\n▁掉 14\n▁我 15\n▁不 16\n▁要 17\n▁暂 18\n▁停 19\n▁切 20\n▁到 21\n\
             ▁下 22\n▁一 23\n▁页 24\n▁买 25\n▁点 26\n▁东 27\n▁西 28\n▁吃 29\n▁饭 30\n▁第 31\n",
        )
        .unwrap()
    };
    let trie: HotwordTrie = vocab
        .build_hotword_trie(&hw, DEFAULT_HOTWORD_SCORE)
        .expect("hotword trie should be non-empty");

    for phrase in [
        "把这几个字去掉",
        "我不要暂停",
        "切到下一页",
        "买点东西",
        "去吃点饭",
    ] {
        let seqs = vocab.encode_hotword(phrase);
        assert!(!seqs.is_empty(), "failed to tokenize test phrase {phrase}");
        let seq = &seqs[0];
        let mut state = 0usize;
        let mut total_delta = 0.0f32;
        for &tok in seq {
            let (delta, next) = trie.forward_one_step(state, tok);
            total_delta += delta;
            state = next;
        }
        let net = total_delta - trie.finalize_penalty(state);
        assert!(
            net.abs() < 1e-5 && state == 0,
            "pure Chinese phrase {phrase:?} received non-zero hotword bonus net={net}, state={state}"
        );
    }

    // 3. Partial prefix followed by normal Chinese token must fully refund accumulated potential.
    let t_tok = *vocab.token2id.get("▁T").unwrap();
    let qu_tok = *vocab.token2id.get("▁去").unwrap();
    let (d1, s1) = trie.forward_one_step(0, t_tok);
    assert!(d1 > 0.0 && s1 != 0);
    let (d2, s2) = trie.forward_one_step(s1, qu_tok);
    assert!(
        (d1 + d2).abs() < 1e-5 && s2 == 0,
        "partial prefix potential was not refunded on Chinese mismatch: d1={d1}, d2={d2}, s2={s2}"
    );
}

/// Stream PCM16 in 100ms chunks on a streaming model, returning `(final_text, partials, tail_ms, total_ms)`.
fn run_streaming(
    model: &Arc<ZipformerAsr>,
    context: &str,
    pcm: &[u8],
) -> (String, usize, f64, f64) {
    let utt = ZipformerSpoken::new(model.clone(), context, "Chinese").unwrap();
    let step = (SR / 10) * 2; // 100 ms
    let mut n = 0u64;
    let mut partials = 0usize;
    let mut last_shown = String::new();
    let t_all = Instant::now();

    for chunk in pcm.chunks(step) {
        utt.add(chunk);
        if utt.due() {
            n += 1;
            let text = utt.decode(n, false).unwrap();
            if !text.is_empty() && text != last_shown {
                last_shown = text;
                partials += 1;
            }
        }
    }
    n += 1;
    let t_tail = Instant::now();
    let final_text = utt.decode(n, true).unwrap();
    let tail_ms = t_tail.elapsed().as_secs_f64() * 1000.0;
    let total_ms = t_all.elapsed().as_secs_f64() * 1000.0;
    (final_text, partials, tail_ms, total_ms)
}

/// Feed PCM16 incrementally in 100ms chunks to `OfflineZipformerSpoken`, then measure `decode(n, true)` latency.
fn run_offline(model: &Arc<ZipformerAsr>, context: &str, pcm: &[u8]) -> (String, f64) {
    let utt = OfflineZipformerSpoken::new(model.clone(), context, "Chinese").unwrap();
    assert!(!utt.on_lull());
    let step = (SR / 10) * 2; // 100 ms
    for chunk in pcm.chunks(step) {
        utt.add(chunk);
        assert!(!utt.due(), "offline recognizer must never trigger partial due()");
    }
    let t0 = Instant::now();
    let final_text = utt.decode(1, true).unwrap();
    let decode_ms = t0.elapsed().as_secs_f64() * 1000.0;
    (final_text, decode_ms)
}

fn percentile(vals: &mut [f64], p: f64) -> f64 {
    vals.sort_by(|a, b| a.total_cmp(b));
    let idx = (((vals.len() - 1) as f64) * p).round() as usize;
    vals[idx.min(vals.len() - 1)]
}

#[test]
fn real_model_offline_and_streaming_comparison() {
    let stream_dir = Path::new(STREAMING_MODEL_DIR);
    let offline_dir = Path::new(OFFLINE_MODEL_DIR);
    let dataset_dir = Path::new(DATASET_DIR);
    if !ZipformerFiles::is_zipformer_dir(offline_dir)
        || !ZipformerFiles::is_zipformer_dir(stream_dir)
        || !dataset_dir.join("manifest.json").is_file()
    {
        eprintln!("Skipping dual-mode X-ASR benchmark (models or dataset not present on this host).");
        return;
    }
    if !ensure_ort_available() {
        eprintln!("Skipping dual-mode X-ASR benchmark (ONNX Runtime DLL not found).");
        return;
    }

    let threads = kalino_voice::hear::default_threads();

    // 1. Load streaming model and verify mode detection.
    let stream_model = Arc::new(ZipformerAsr::load_from_dir(stream_dir, threads, false).unwrap());
    assert_eq!(stream_model.mode(), ZipformerMode::Streaming);
    assert!(stream_model.is_streaming());
    assert!(!stream_model.is_offline());
    stream_model.warmup();

    // 2. Load offline model via LocalAsr::load_model (verifies gateway integration without touching hear.rs).
    let offline_cfg = LocalAsr {
        model_dir: Some(offline_dir.to_path_buf()),
        metrics: true,
        ..LocalAsr::default()
    };
    let loaded_offline = offline_cfg.load_model(threads).unwrap();
    assert_eq!(loaded_offline.engine_name(), "zipformer2");
    loaded_offline.warmup();

    // Verify LocalModel::start dispatches offline mode cleanly via ZipformerSpoken.
    let started_take = loaded_offline.start("", "Chinese").unwrap();
    assert!(!started_take.on_lull());
    assert!(!started_take.due());

    let offline_model = match loaded_offline {
        LocalModel::Zipformer(m) => m,
        LocalModel::Qwen3(_) => panic!("expected offline Zipformer2 model"),
    };
    assert_eq!(offline_model.mode(), ZipformerMode::Offline);
    assert!(offline_model.is_offline());
    assert!(!offline_model.is_streaming());
    assert_eq!(offline_model.context_size, 2);
    assert_eq!(offline_model.vocab_size, 5000);

    // 3. Verify OfflineZipformerSpoken contract: partial noop, cancel recovery, ultra-short silence safety.
    {
        let pcm = read_wav_pcm16(&dataset_dir.join("cmd_01.wav")).unwrap();
        let utt = OfflineZipformerSpoken::new(offline_model.clone(), "", "Chinese").unwrap();
        assert!(!utt.on_lull());
        assert!(!utt.due());
        utt.add(&pcm);
        assert!(!utt.due());
        assert_eq!(utt.decode(1, false).unwrap(), "");
        utt.cancel(2);
        assert_eq!(utt.decode(2, true), Err(Failed::Cancelled));
        let ok = utt.decode(3, true).unwrap();
        assert!(!ok.is_empty(), "decode after cancelled run should succeed");

        // Ultra-short 100ms silence must not panic or fail Conv2d shape checks.
        let tiny = OfflineZipformerSpoken::new(offline_model.clone(), "", "Chinese").unwrap();
        tiny.add(&vec![0u8; (SR / 10) * 2]);
        let _ = tiny.decode(1, true).unwrap();
    }

    // Create a quiet (metrics=false) offline handle for clean benchmark table printing.
    let offline_bench = Arc::new(ZipformerAsr::load_from_dir(offline_dir, threads, false).unwrap());
    offline_bench.warmup();

    // 4. Full 12-WAV benchmark: Streaming 480ms + HW vs Offline Plain vs Offline + HW.
    let manifest_str = fs::read_to_string(dataset_dir.join("manifest.json")).unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_str(&manifest_str).unwrap();
    let hw_context = words::context(WINDOW_HOTWORDS.iter().copied());

    eprintln!(
        "\n=== Dual-Mode X-ASR 12-WAV Benchmark (threads={threads}, hotword_score={DEFAULT_HOTWORD_SCORE}) ==="
    );
    eprintln!("Hotwords: {hw_context}");
    eprintln!(
        "{:<8} {:<9} {:>5} | {:>8} {:>8} {:>8} | Stream+HW vs OffPlain vs Off+HW",
        "ID", "Group", "Dur", "StrTail", "Off0ms", "OffHms"
    );
    eprintln!("{}", "-".repeat(120));

    let mut short_stream_tail = Vec::new();
    let mut short_off_plain = Vec::new();
    let mut short_off_hw = Vec::new();

    let mut mix_stream_tail = Vec::new();
    let mut mix_off_plain = Vec::new();
    let mut mix_off_hw = Vec::new();

    let mut long_results: Vec<(String, f64, f64, f64, f64)> = Vec::new();

    let pure_zh_ids = ["cmd_01", "cmd_02", "cmd_03", "cmd_04", "long_01"];

    for it in &items {
        let id = it["id"].as_str().unwrap();
        let group = it["group"].as_str().unwrap();
        let dur = it["duration_s"].as_f64().unwrap();
        let ref_text = it["text"].as_str().unwrap();
        let pcm = read_wav_pcm16(&dataset_dir.join(format!("{id}.wav"))).unwrap();

        let (str_hw_text, _str_partials, str_tail_ms, _str_total_ms) =
            run_streaming(&stream_model, &hw_context, &pcm);
        let (off_plain_text, off_plain_ms) = run_offline(&offline_bench, "", &pcm);
        let (off_hw_text, off_hw_ms) = run_offline(&offline_bench, &hw_context, &pcm);

        assert!(!str_hw_text.is_empty(), "{id} streaming+hw empty");
        assert!(!off_plain_text.is_empty(), "{id} offline plain empty");
        assert!(!off_hw_text.is_empty(), "{id} offline+hw empty");

        // Anti-false-positive check on real pure-Chinese audio: no window hotword may be hallucinated.
        if pure_zh_ids.contains(&id) {
            let lower_off = off_hw_text.to_ascii_lowercase();
            let lower_str = str_hw_text.to_ascii_lowercase();
            for hw in WINDOW_HOTWORDS {
                let needle = hw.to_ascii_lowercase();
                assert!(
                    !lower_off.contains(&needle),
                    "offline hallucinated hotword {hw:?} on pure Chinese {id}: {off_hw_text:?}"
                );
                assert!(
                    !lower_str.contains(&needle),
                    "streaming hallucinated hotword {hw:?} on pure Chinese {id}: {str_hw_text:?}"
                );
            }
        }

        match group {
            "short_cmd" => {
                short_stream_tail.push(str_tail_ms);
                short_off_plain.push(off_plain_ms);
                short_off_hw.push(off_hw_ms);
            }
            "mixed_cmd" => {
                mix_stream_tail.push(str_tail_ms);
                mix_off_plain.push(off_plain_ms);
                mix_off_hw.push(off_hw_ms);
            }
            "long_tail" => {
                long_results.push((id.to_string(), dur, str_tail_ms, off_plain_ms, off_hw_ms));
            }
            _ => {}
        }

        eprintln!(
            "{:<8} {:<9} {:>4.1}s | {:>7.1}ms {:>7.1}ms {:>7.1}ms",
            id, group, dur, str_tail_ms, off_plain_ms, off_hw_ms
        );
        eprintln!("  REF : {ref_text}");
        eprintln!("  STR+: {str_hw_text}");
        eprintln!("  OFF0: {off_plain_text}");
        eprintln!("  OFF+: {off_hw_text}");
    }

    let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    eprintln!("\n=== Latency Summary ===");
    eprintln!(
        "short_cmd (n={}): Stream+HW tail P50={:.1}ms P95={:.1}ms | OffPlain P50={:.1}ms P95={:.1}ms | Off+HW P50={:.1}ms P95={:.1}ms",
        short_stream_tail.len(),
        percentile(&mut short_stream_tail.clone(), 0.50),
        percentile(&mut short_stream_tail.clone(), 0.95),
        percentile(&mut short_off_plain.clone(), 0.50),
        percentile(&mut short_off_plain.clone(), 0.95),
        percentile(&mut short_off_hw.clone(), 0.50),
        percentile(&mut short_off_hw.clone(), 0.95),
    );
    eprintln!(
        "mixed_cmd (n={}): Stream+HW tail avg={:.1}ms P50={:.1}ms P95={:.1}ms | OffPlain avg={:.1}ms P50={:.1}ms P95={:.1}ms | Off+HW avg={:.1}ms P50={:.1}ms P95={:.1}ms",
        mix_stream_tail.len(),
        avg(&mix_stream_tail),
        percentile(&mut mix_stream_tail.clone(), 0.50),
        percentile(&mut mix_stream_tail.clone(), 0.95),
        avg(&mix_off_plain),
        percentile(&mut mix_off_plain.clone(), 0.50),
        percentile(&mut mix_off_plain.clone(), 0.95),
        avg(&mix_off_hw),
        percentile(&mut mix_off_hw.clone(), 0.50),
        percentile(&mut mix_off_hw.clone(), 0.95),
    );
    for (id, dur, st, op, oh) in long_results {
        eprintln!(
            "long_tail {id} ({dur:.1}s): Stream+HW tail={st:.1}ms | OffPlain={op:.1}ms | Off+HW={oh:.1}ms"
        );
    }
}
