use kalino_voice::asr::Failed;
use kalino_voice::fbank::{FbankBank, OnlineFbank, NUM_MEL_BINS, SR};
use kalino_voice::gateway::Take;
use kalino_voice::hear::{LocalAsr, LocalModel};
use kalino_voice::onnx;
use kalino_voice::words;
use kalino_voice::zipformer::{
    polish_with_hotwords, HotwordTrie, Vocab, ZipformerAsr, ZipformerFiles, ZipformerSpoken,
    DEFAULT_HOTWORD_SCORE,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const MODEL_DIR: &str = r"D:\APP\Kalino-Dev\models\zipformer-480ms";
const DATASET_DIR: &str = r"C:\Users\Zjc17\.t3\userdata\providers\antigravity\ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32\antigravity-acp\brain\a99fd233-1308-4da1-862f-c2b9a50c5b56\scratch\asr-bench\dataset";
const DEV_ORT_FULL_DLL: &str = r"D:\APP\Kalino-Dev\gpu\onnxruntime.dll";
const DEV_ORT_FALLBACK_DLL: &str = r"D:\APP\Kalino-Dev\onnxruntime.dll";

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
        let size = u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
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

#[test]
fn fbank_online_matches_offline_and_tail_pad() {
    let bank = Arc::new(FbankBank::new());

    // Synthetic multi-tone waveform (1.35 seconds).
    let n = 21_600usize;
    let pcm: Vec<i16> = (0..n)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let s = 0.4 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()
                + 0.25 * (2.0 * std::f64::consts::PI * 1320.0 * t).sin()
                + 0.1 * (2.0 * std::f64::consts::PI * 3100.0 * t).cos();
            (s * 30_000.0) as i16
        })
        .collect();
    let samples: Vec<f32> = pcm.iter().map(|&s| s as f32 / 32_768.0).collect();

    let offline = bank.compute_all(&samples);
    let total_frames = FbankBank::num_frames_flushed(n);
    assert_eq!(offline.len(), total_frames * NUM_MEL_BINS);
    assert!(offline.iter().all(|v| v.is_finite()), "offline fbank contains NaN/Inf");

    // Feed incrementally in irregular chunk sizes (173, 1600, 512, ...).
    let mut online = OnlineFbank::new(bank.clone());
    let mut pos = 0usize;
    let step_pattern = [173usize, 1600, 512, 333, 2000, 80, 999];
    let mut pat_idx = 0usize;
    let mut mid_preview_checked = false;
    while pos < pcm.len() {
        let step = step_pattern[pat_idx % step_pattern.len()];
        pat_idx += 1;
        let end = (pos + step).min(pcm.len());
        online.accept_pcm(&pcm[pos..end]);
        pos = end;

        // Calling frames_with_tail_pad mid-stream must NOT mutate online state.
        if !mid_preview_checked && pos > 8000 {
            let ready_before = online.num_frames_ready();
            let preview = online.frames_with_tail_pad(0, 66);
            assert_eq!(online.num_frames_ready(), ready_before);
            assert_eq!(
                preview.len(),
                (online.num_frames_flushed() + 66) * NUM_MEL_BINS
            );
            assert!(preview.iter().all(|v| v.is_finite()));
            mid_preview_checked = true;
        }
    }

    let ready = online.num_frames_ready();
    assert!(ready > 0 && ready <= total_frames);
    let online_prefix = online.frames_slice(0, ready).unwrap();
    for (i, (&a, &b)) in online_prefix.iter().zip(offline.iter()).enumerate() {
        assert!(
            (a - b).abs() < 1e-5,
            "online vs offline mismatch at idx {i}: {a} vs {b}"
        );
    }

    let flushed = online.frames_with_tail_pad(0, 0);
    assert_eq!(flushed.len(), offline.len());
    for (i, (&a, &b)) in flushed.iter().zip(offline.iter()).enumerate() {
        assert!(
            (a - b).abs() < 1e-5,
            "flushed vs offline mismatch at idx {i}: {a} vs {b}"
        );
    }

    let padded = online.frames_with_tail_pad(10, 40);
    assert_eq!(padded.len(), (total_frames - 10 + 40) * NUM_MEL_BINS);
    assert!(padded[(total_frames - 10) * NUM_MEL_BINS..].iter().all(|&v| v == 0.0));

    // Pure silence must produce finite floored log values (no NaN / -inf).
    let mut silent = OnlineFbank::new(bank);
    silent.accept_pcm(&vec![0i16; 3200]);
    let s_feats = silent.frames_with_tail_pad(0, 10);
    assert!(s_feats.iter().all(|v| v.is_finite()));
}

#[test]
fn vocab_sentencepiece_reconstruction_and_hotword_trie() {
    let table = "\
<blk> 0
<sos/eos> 1
▁， 2
▁。 3
▁切 4
▁到 5
▁打 6
▁开 7
▁ 8
▁E 9
d 10
ge 11
▁T 12
▁三 13
V 14
▁S 15
▁C 16
o 17
de 18
▁P 19
R 20
▁看 21
▁一 22
▁下 23
";
    let vocab = Vocab::parse(table).unwrap();
    assert_eq!(vocab.blank_id, 0);

    // Chinese characters stay tightly joined; CJK/Latin boundary gets a space; CJK punct has no space around it.
    let decoded = vocab.decode_tokens(&[4, 5, 9, 10, 11, 2, 21, 22, 23, 3]);
    assert_eq!(decoded, "切到 Edge，看一下。");

    // Standalone ▁ token triggers space before next piece.
    let decoded_vs = vocab.decode_tokens(&[6, 7, 8, 14, 15, 16, 17, 18]);
    assert_eq!(decoded_vs, "打开 V S Code");

    // Polish restores spaced acronym and CJK-digit reading only when active in hotwords.
    let hw = vec!["VS Code".to_string(), "T3".to_string(), "PR".to_string()];
    assert_eq!(polish_with_hotwords("打开 V S Code", &hw), "打开 VS Code");
    assert_eq!(polish_with_hotwords("打开 T 三", &hw), "打开 T3");
    assert_eq!(polish_with_hotwords("看一下 pr 的 diff", &hw), "看一下 PR 的 diff");
    // Without hotwords, text is untouched.
    assert_eq!(polish_with_hotwords("打开 T 三", &[]), "打开 T 三");

    // Hotword encoding and Aho-Corasick potential scoring.
    let edge_seqs = vocab.encode_hotword("Edge");
    assert!(edge_seqs.contains(&vec![9, 10, 11]), "got {:?}", edge_seqs);
    let t3_seqs = vocab.encode_hotword("T3");
    assert!(t3_seqs.contains(&vec![12, 13]), "got {:?}", t3_seqs);

    let trie = HotwordTrie::build(&[vec![9, 10, 11]], 0, 2.0).unwrap();
    // 3-token sequence with max_word_bonus = 2.0 * 2.5 = 5.0 -> step = 5.0 / 3.0.
    let step = 5.0f32 / 3.0f32;
    // Matching prefix accumulates potential; mismatch deducts it cleanly back to 0.
    let (d1, s1) = trie.forward_one_step(0, 9);
    assert!((d1 - step).abs() < 1e-5 && s1 != 0);
    let (d2, s2) = trie.forward_one_step(s1, 10);
    assert!((d2 - step).abs() < 1e-5 && s2 != 0);
    // Mismatch on 3rd token: deducts the accumulated +2*step completely.
    let (dm, sm) = trie.forward_one_step(s2, 4);
    assert!((dm + 2.0 * step).abs() < 1e-5 && sm == 0);
    // Full match awards full 3*step total and returns to root.
    let (d3, s3) = trie.forward_one_step(s2, 11);
    assert!((d1 + d2 + d3 - 3.0 * step).abs() < 1e-5 && s3 == 0);
    // Finalize penalty cancels unfinished prefix potential.
    assert!((trie.finalize_penalty(s2) - 2.0 * step).abs() < 1e-5);
}

#[test]
fn zipformer_files_discovery() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join(format!(
        "zf-discover-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    assert!(!ZipformerFiles::is_zipformer_dir(&dir));
    for name in ["encoder.onnx", "decoder.onnx", "joiner.onnx", "tokens.txt"] {
        assert!(ZipformerFiles::discover(&dir).is_err());
        fs::write(dir.join(name), []).unwrap();
    }
    let found = ZipformerFiles::discover(&dir).unwrap();
    assert_eq!(found.encoder, dir.join("encoder.onnx"));
    assert_eq!(found.joiner, dir.join("joiner.onnx"));
    // Prefer int8 variants when present.
    fs::write(dir.join("encoder.int8.onnx"), []).unwrap();
    fs::write(dir.join("joiner.int8.onnx"), []).unwrap();
    let found = ZipformerFiles::discover(&dir).unwrap();
    assert_eq!(found.encoder, dir.join("encoder.int8.onnx"));
    assert_eq!(found.joiner, dir.join("joiner.int8.onnx"));
    let _ = fs::remove_dir_all(&dir);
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

/// Stream a PCM16 byte buffer in 100ms chunks like a real microphone, triggering partials whenever
/// `due()` is true, then time the final `decode(..., true)` tail latency.
fn stream_utterance(
    model: &Arc<ZipformerAsr>,
    context: &str,
    pcm: &[u8],
) -> (String, Vec<String>, f64) {
    let utt = ZipformerSpoken::new(model.clone(), context, "Chinese").unwrap();
    let step = (SR / 10) * 2; // 100 ms of 16kHz PCM16
    let mut n = 0u64;
    let mut partials = Vec::new();
    let mut last_shown = String::new();

    for chunk in pcm.chunks(step) {
        utt.add(chunk);
        if utt.due() {
            n += 1;
            let text = utt.decode(n, false).unwrap();
            if !text.is_empty() && text != last_shown {
                last_shown = text.clone();
                partials.push(text);
            }
        }
    }

    n += 1;
    let t0 = Instant::now();
    let final_text = utt.decode(n, true).unwrap();
    let tail_ms = t0.elapsed().as_secs_f64() * 1000.0;
    (final_text, partials, tail_ms)
}

#[test]
fn real_model_streaming_and_12_wav_benchmark() {
    let model_dir = Path::new(MODEL_DIR);
    let dataset_dir = Path::new(DATASET_DIR);
    if !ZipformerFiles::is_zipformer_dir(model_dir) || !dataset_dir.join("manifest.json").is_file() {
        eprintln!("Skipping real Zipformer2 benchmark (model or dataset not present on this host).");
        return;
    }
    if !ensure_ort_available() {
        eprintln!("Skipping real Zipformer2 benchmark (ONNX Runtime DLL not found).");
        return;
    }

    // 1. Verify LocalAsr::load_model auto-detects Zipformer2.
    let threads = kalino_voice::hear::default_threads();
    let cfg = LocalAsr {
        model_dir: Some(model_dir.to_path_buf()),
        metrics: false,
        ..LocalAsr::default()
    };
    let loaded = cfg.load_model(threads).unwrap();
    assert_eq!(loaded.engine_name(), "zipformer2");
    loaded.warmup();
    let model = match loaded {
        LocalModel::Zipformer(m) => m,
        LocalModel::Qwen3(_) => panic!("expected Zipformer2 engine"),
    };
    eprintln!(
        "\n=== Zipformer2 Loaded (threads={threads}): decode_chunk_len={}, T={}, context_size={}, vocab_size={}, hotword_score={} ===",
        model.decode_chunk_len, model.chunk_frames, model.context_size, model.vocab_size, DEFAULT_HOTWORD_SCORE
    );

    // 2. Verify cancellation returns Failed::Cancelled without breaking subsequent decodes.
    {
        let utt = ZipformerSpoken::new(model.clone(), "", "Chinese").unwrap();
        let pcm = read_wav_pcm16(&dataset_dir.join("cmd_01.wav")).unwrap();
        utt.add(&pcm);
        utt.cancel(1);
        assert_eq!(utt.decode(1, true), Err(Failed::Cancelled));
        let ok = utt.decode(2, true).unwrap();
        assert!(!ok.is_empty());
    }

    // 3. Verify lull snapshot preview does NOT corrupt main state when user continues speaking.
    {
        let pcm = read_wav_pcm16(&dataset_dir.join("long_01.wav")).unwrap();
        let (whole_text, whole_partials, _) = stream_utterance(&model, "", &pcm);
        assert!(
            whole_partials.len() >= 5,
            "expected continuous progressive partials on 14.7s utterance, got {}",
            whole_partials.len()
        );
        eprintln!("long_01 progressive partials ({}):", whole_partials.len());
        for p in whole_partials.iter().take(6) {
            eprintln!("  -> {p}");
        }

        let utt = ZipformerSpoken::new(model.clone(), "", "Chinese").unwrap();
        let split = (pcm.len() / 2) & !1;
        let step = (SR / 10) * 2;
        let mut n = 0u64;
        for chunk in pcm[..split].chunks(step) {
            utt.add(chunk);
            if utt.due() {
                n += 1;
                let _ = utt.decode(n, false).unwrap();
            }
        }
        // Speculative lull decode at midpoint.
        n += 1;
        let lull_text = utt.decode(n, true).unwrap();
        assert!(!lull_text.is_empty(), "midpoint lull should be non-empty");
        eprintln!("long_01 midpoint lull: {lull_text}");

        // User continues speaking second half.
        for chunk in pcm[split..].chunks(step) {
            utt.add(chunk);
            if utt.due() {
                n += 1;
                let _ = utt.decode(n, false).unwrap();
            }
        }
        n += 1;
        let continued_final = utt.decode(n, true).unwrap();
        assert_eq!(
            continued_final, whole_text,
            "lull preview corrupted main streaming state!\nlull-continued: {continued_final}\nwhole:          {whole_text}"
        );
    }

    // 4. Full 12-WAV benchmark: no-hotwords vs active window hotwords.
    let manifest_str = fs::read_to_string(dataset_dir.join("manifest.json")).unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_str(&manifest_str).unwrap();
    let hw_context = words::context([
        "Edge",
        "T3",
        "PR",
        "VS Code",
        "Cursor",
        "GitHub",
        "Chrome",
        "PowerShell",
    ]);
    eprintln!("\nHotword context: {hw_context}");
    eprintln!(
        "{:<8} {:>5} {:>4} {:>8} {:>8} | {:<40} | {}",
        "ID", "Dur", "Part", "Tail0ms", "TailHms", "No-Hotwords", "With-Hotwords"
    );
    eprintln!("{}", "-".repeat(120));

    let mut short_tails_plain = Vec::new();
    let mut short_tails_hw = Vec::new();

    for it in &items {
        let id = it["id"].as_str().unwrap();
        let group = it["group"].as_str().unwrap();
        let dur = it["duration_s"].as_f64().unwrap();
        let pcm = read_wav_pcm16(&dataset_dir.join(format!("{id}.wav"))).unwrap();

        let (plain_text, plain_partials, plain_ms) = stream_utterance(&model, "", &pcm);
        let (hw_text, hw_partials, hw_ms) = stream_utterance(&model, &hw_context, &pcm);

        assert!(!plain_text.is_empty(), "{id} plain recognition is empty");
        assert!(!hw_text.is_empty(), "{id} hotword recognition is empty");
        assert!(!plain_partials.is_empty(), "{id} produced no streaming partials");
        assert!(!hw_partials.is_empty(), "{id} produced no streaming partials (hotwords)");

        if group == "short_cmd" {
            short_tails_plain.push(plain_ms);
            short_tails_hw.push(hw_ms);
        }

        eprintln!(
            "{:<8} {:>4.1}s {:>4} {:>7.1}ms {:>7.1}ms | {} | {}",
            id,
            dur,
            plain_partials.len(),
            plain_ms,
            hw_ms,
            plain_text,
            hw_text
        );
    }

    let pct = |vals: &mut Vec<f64>, p: f64| -> f64 {
        vals.sort_by(|a, b| a.total_cmp(b));
        let idx = (((vals.len() - 1) as f64) * p).round() as usize;
        vals[idx.min(vals.len() - 1)]
    };
    let p50_0 = pct(&mut short_tails_plain, 0.50);
    let p95_0 = pct(&mut short_tails_plain, 0.95);
    let p50_h = pct(&mut short_tails_hw, 0.50);
    let p95_h = pct(&mut short_tails_hw, 0.95);
    eprintln!(
        "\nShort-cmd tail latency: plain P50={p50_0:.1}ms P95={p95_0:.1}ms | hotwords P50={p50_h:.1}ms P95={p95_h:.1}ms"
    );
}
