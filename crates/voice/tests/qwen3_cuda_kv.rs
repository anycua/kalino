use kalino_voice::asr::{Qwen3Asr, Spoken, KEPT};
use kalino_voice::onnx::ExecutionBackend as Ep;
use serde_json::Value;
#[cfg(feature = "cuda")]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(feature = "cuda")]
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

const BENCH_DIR: &str = r"C:\Users\Zjc17\.t3\userdata\providers\antigravity\ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32\antigravity-acp\brain\a99fd233-1308-4da1-862f-c2b9a50c5b56\scratch\asr-bench";

fn read_wav_pcm(path: &Path) -> Vec<u8> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(bytes.len() > 44 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE", "invalid wav: {}", path.display());
    let mut off = 12usize;
    while off + 8 <= bytes.len() {
        let id = &bytes[off..off + 4];
        let sz = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()) as usize;
        off += 8;
        if id == b"data" {
            let end = (off + sz).min(bytes.len());
            return bytes[off..end].to_vec();
        }
        off = off.saturating_add(sz + (sz & 1));
    }
    panic!("wav missing data chunk: {}", path.display());
}

#[cfg(feature = "cuda")]
fn nvidia_vram_used_mib() -> Option<i64> {
    let out = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    s.lines().next()?.trim().parse::<i64>().ok()
}

#[cfg(feature = "cuda")]
fn nvidia_process_vram_mib() -> Option<i64> {
    let pid = std::process::id().to_string();
    let out = Command::new("nvidia-smi")
        .args(["--query-compute-apps=pid,used_gpu_memory", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let mut sum = 0i64;
    let mut found = false;
    for line in s.lines() {
        let mut parts = line.split(',').map(str::trim);
        let Some(p) = parts.next() else { continue };
        let Some(mem) = parts.next() else { continue };
        if p == pid {
            if let Ok(v) = mem.parse::<i64>() {
                sum += v;
                found = true;
            }
        }
    }
    found.then_some(sum)
}

#[cfg(all(feature = "cuda", windows))]
fn process_ram_mb() -> Option<(f64, f64)> {
    use std::ffi::c_void;
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
    }
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    if ok == 0 {
        return None;
    }
    let mib = 1024.0 * 1024.0;
    Some((counters.working_set_size as f64 / mib, counters.peak_working_set_size as f64 / mib))
}

#[cfg(all(feature = "cuda", not(windows)))]
fn process_ram_mb() -> Option<(f64, f64)> {
    None
}

fn configure_cuda_env() -> Option<PathBuf> {
    let dlls = PathBuf::from(BENCH_DIR).join("cuda-runtime").join("dlls");
    let ort_dll = dlls.join("onnxruntime.dll");
    if !ort_dll.is_file() {
        return None;
    }
    if std::env::var_os("ORT_DYLIB_PATH").is_none() {
        std::env::set_var("ORT_DYLIB_PATH", &ort_dll);
    }
    let cur_path = std::env::var_os("PATH").unwrap_or_default();
    let mut new_path = std::ffi::OsString::from(dlls.as_os_str());
    new_path.push(";");
    new_path.push(&cur_path);
    std::env::set_var("PATH", new_path);
    Some(dlls)
}

fn load_manifest() -> Option<Vec<(String, String, f64, PathBuf)>> {
    let dataset = PathBuf::from(BENCH_DIR).join("dataset");
    let manifest_path = dataset.join("manifest.json");
    if !manifest_path.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(&manifest_path).ok()?;
    let arr: Vec<Value> = serde_json::from_str(&raw).ok()?;
    let mut items = Vec::with_capacity(arr.len());
    for it in arr {
        let id = it["id"].as_str()?.to_string();
        let group = it["group"].as_str().unwrap_or("other").to_string();
        let dur = it["duration_s"].as_f64().unwrap_or(0.0);
        let wav_name = Path::new(it["wav"].as_str()?).file_name()?.to_owned();
        items.push((id, group, dur, dataset.join(wav_name)));
    }
    Some(items)
}

fn decode_batch(model: &Arc<Qwen3Asr>, pcm: &[u8], context: &str, language: &str) -> Result<(f64, String), String> {
    let sp = Spoken::new(model.clone(), context, language)?;
    let t0 = Instant::now();
    sp.add(pcm);
    let text = sp.decode(KEPT, true).map_err(|e| format!("{e:?}"))?;
    Ok((t0.elapsed().as_secs_f64() * 1000.0, text))
}

#[cfg(feature = "cuda")]
fn decode_realtime_sim(model: &Arc<Qwen3Asr>, pcm: &[u8], context: &str, language: &str) -> Result<(f64, String, usize), String> {
    let sp = Spoken::new(model.clone(), context, language)?;
    let chunk = 16000 * 2 / 10; // 100 ms chunks
    let mut off = 0usize;
    let mut seq = 1u64;
    let mut partials = 0usize;
    while off < pcm.len() {
        let end = (off + chunk).min(pcm.len());
        sp.add(&pcm[off..end]);
        off = end;
        if sp.due() {
            let _ = sp.decode(seq, false).map_err(|e| format!("{e:?}"))?;
            seq += 1;
            partials += 1;
        }
    }
    let t0 = Instant::now();
    let text = sp.decode(KEPT, true).map_err(|e| format!("{e:?}"))?;
    Ok((t0.elapsed().as_secs_f64() * 1000.0, text, partials))
}

#[cfg(feature = "cuda")]
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[cfg(feature = "cuda")]
fn strip_spaces(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

#[cfg(feature = "cuda")]
fn summarize_ort_profile(label: &str, prof_file: &Path) {
    let Ok(raw) = std::fs::read_to_string(prof_file) else {
        eprintln!("[PROF] failed to read {}", prof_file.display());
        return;
    };
    let _ = std::fs::remove_file(prof_file);
    let Ok(events) = serde_json::from_str::<Vec<Value>>(&raw) else {
        eprintln!("[PROF] failed to parse JSON from {}", prof_file.display());
        return;
    };

    let mut run_spans: Vec<(u64, u64)> = Vec::new();
    for ev in &events {
        if ev["name"].as_str() == Some("model_run") {
            let ts = ev["ts"].as_u64().unwrap_or(0);
            let dur = ev["dur"].as_u64().unwrap_or(0);
            run_spans.push((ts, ts + dur));
        }
    }
    let Some(&(win_start, win_end)) = run_spans.last() else {
        eprintln!("[PROF] no model_run event found for {label}");
        return;
    };

    let mut by_provider: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut by_op: BTreeMap<(String, String), (usize, u64)> = BTreeMap::new();
    for ev in &events {
        if ev["cat"].as_str() != Some("Node") {
            continue;
        }
        let ts = ev["ts"].as_u64().unwrap_or(0);
        if ts < win_start || ts > win_end {
            continue;
        }
        let dur = ev["dur"].as_u64().unwrap_or(0);
        let provider = ev["args"]["provider"].as_str().unwrap_or("unknown").to_string();
        let op = ev["args"]["op_name"].as_str().unwrap_or("unknown").to_string();
        let p = by_provider.entry(provider.clone()).or_default();
        p.0 += 1;
        p.1 += dur;
        let o = by_op.entry((provider, op)).or_default();
        o.0 += 1;
        o.1 += dur;
    }

    let total_node_us: u64 = by_provider.values().map(|x| x.1).sum();
    eprintln!("\n=== ORT CUDA EP PROFILE ({label}) ===");
    eprintln!(
        "model_run_ms={:.2} sum_nodes_ms={:.2}",
        (win_end - win_start) as f64 / 1000.0,
        total_node_us as f64 / 1000.0
    );
    for (prov, (cnt, us)) in &by_provider {
        let pct = if total_node_us > 0 { *us as f64 * 100.0 / total_node_us as f64 } else { 0.0 };
        eprintln!("  provider={prov:24} nodes={cnt:5} time={:7.2}ms ({pct:5.1}%)", *us as f64 / 1000.0);
    }
    let mut ranked: Vec<((String, String), (usize, u64))> = by_op.into_iter().collect();
    ranked.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    eprintln!("  Top 15 (provider, op_name) by time:");
    for ((prov, op), (cnt, us)) in ranked.into_iter().take(15) {
        let pct = if total_node_us > 0 { us as f64 * 100.0 / total_node_us as f64 } else { 0.0 };
        eprintln!("    {prov:24} {op:24} count={cnt:4} time={:7.2}ms ({pct:5.1}%)", us as f64 / 1000.0);
    }
}

/// Profile one single-token decode step of `decoder.int8.onnx` on CUDA EP under both:
///   (A) legacy host-staged `Session::run` (no IoBinding), and
///   (B) CUDA device-resident `IoBinding` (GPU KV inputs + GPU delta/logits outputs),
/// plus `encoder.int8.onnx` on CUDA EP, to report exact operator placement and Memcpy overhead.
#[cfg(feature = "cuda")]
fn profile_cuda_decoder_single_step() {
    use ort::ep::CUDA;
    use ort::memory::{AllocationDevice, Allocator, AllocatorType, MemoryInfo, MemoryType};
    use ort::session::builder::GraphOptimizationLevel;
    use ort::session::Session;
    use ort::value::Tensor;

    let m = kalino_voice::asr::recognizer();
    let dec_path = match m.file("decoder.int8.onnx") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[PROF] decoder.int8.onnx missing: {e}");
            return;
        }
    };
    let env = match kalino_voice::onnx::environment() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("[PROF] failed to get ORT Environment: {e}");
            return;
        }
    };

    let open_prof = |path: &Path, tag: &str| -> Result<Session, String> {
        let prof_prefix = std::env::temp_dir().join(format!("kalino_cuda_{tag}_{}", std::process::id()));
        let build = || -> ort::Result<Session> {
            Session::builder(env)?
                .with_parallel_execution(false)?
                .with_memory_pattern(false)?
                .with_execution_providers([CUDA::default().with_device_id(0).build().error_on_failure()])?
                .with_intra_threads(8)?
                .with_inter_threads(1)?
                .with_optimization_level(GraphOptimizationLevel::All)?
                .with_profiling(&prof_prefix)?
                .commit_from_file(path)
        };
        build().map_err(|e| e.to_string())
    };

    // (A) Decoder without IoBinding (host-staged KV cache)
    match open_prof(&dec_path, "dec_host") {
        Ok(mut sess) => {
            let layers = sess.inputs().iter().filter(|i| i.name().starts_with("cache_key_")).count();
            let make_inputs = || -> Vec<(std::borrow::Cow<'static, str>, ort::session::SessionInputValue<'static>)> {
                let mut ins: Vec<(std::borrow::Cow<'static, str>, ort::session::SessionInputValue<'static>)> = vec![
                    ("input_ids".into(), Tensor::from_array((vec![1usize, 1], vec![100i64])).unwrap().into()),
                    ("audio_features".into(), Tensor::from_array((vec![1usize, 1, 1024], vec![0f32; 1024])).unwrap().into()),
                    ("attention_mask".into(), Tensor::from_array((vec![1usize, 1], vec![1i64])).unwrap().into()),
                    ("cache_position".into(), Tensor::from_array((vec![1usize], vec![128i64])).unwrap().into()),
                ];
                for i in 0..layers {
                    ins.push((format!("cache_key_{i}").into(), Tensor::from_array((vec![1usize, 128, 8, 128], vec![0f32; 128 * 8 * 128])).unwrap().into()));
                    ins.push((format!("cache_value_{i}").into(), Tensor::from_array((vec![1usize, 128, 8, 128], vec![0f32; 128 * 8 * 128])).unwrap().into()));
                }
                ins
            };
            let _ = sess.run(make_inputs());
            let _ = sess.run(make_inputs());
            if let Ok(prof_file) = sess.end_profiling() {
                summarize_ort_profile("decoder.int8.onnx NON-IoBinding, pos=128", Path::new(&prof_file));
            }
        }
        Err(e) => eprintln!("[PROF] open dec_host failed: {e}"),
    }

    // (B) Decoder WITH IoBinding (CUDA-resident KV inputs & GPU delta/logits outputs)
    match open_prof(&dec_path, "dec_iobind") {
        Ok(mut sess) => {
            let layers = sess.inputs().iter().filter(|i| i.name().starts_with("cache_key_")).count();
            let cuda_mem = MemoryInfo::new(AllocationDevice::CUDA, 0, AllocatorType::Device, MemoryType::Default).unwrap();
            let alloc = Allocator::new(&sess, cuda_mem.clone()).unwrap();
            let input_ids = Tensor::from_array((vec![1usize, 1], vec![100i64])).unwrap();
            let audio = Tensor::<f32>::new(&alloc, [1usize, 1, 1024]).unwrap();
            let mask = Tensor::from_array((vec![1usize, 1], vec![1i64])).unwrap();
            let pos = Tensor::from_array((vec![1usize], vec![128i64])).unwrap();
            let mut kvs = Vec::with_capacity(2 * layers);
            for _ in 0..2 * layers {
                kvs.push(Tensor::<f32>::new(&alloc, [1usize, 128, 8, 128]).unwrap());
            }
            let mut binding = sess.create_binding().unwrap();
            binding.bind_input("input_ids", &input_ids).unwrap();
            binding.bind_input("audio_features", &audio).unwrap();
            binding.bind_input("attention_mask", &mask).unwrap();
            binding.bind_input("cache_position", &pos).unwrap();
            for i in 0..layers {
                binding.bind_input(format!("cache_key_{i}"), &kvs[2 * i]).unwrap();
                binding.bind_input(format!("cache_value_{i}"), &kvs[2 * i + 1]).unwrap();
                binding.bind_output_to_device(format!("key_delta_{i}"), &cuda_mem).unwrap();
                binding.bind_output_to_device(format!("value_delta_{i}"), &cuda_mem).unwrap();
            }
            binding.bind_output_to_device("logits", &cuda_mem).unwrap();
            let _ = sess.run_binding(&binding);
            let _ = sess.run_binding(&binding);
            binding.clear();
            if let Ok(prof_file) = sess.end_profiling() {
                summarize_ort_profile("decoder.int8.onnx WITH IoBinding GPU-KV, pos=128", Path::new(&prof_file));
            }
        }
        Err(e) => eprintln!("[PROF] open dec_iobind failed: {e}"),
    }

    // (C) Encoder on CUDA EP (18.2s audio ~ 238 tokens)
    if let Ok(enc_path) = m.file("encoder.int8.onnx") {
        match open_prof(&enc_path, "enc_cuda") {
            Ok(mut sess) => {
                let n = 238usize;
                let wide = sess.inputs()[0].dtype().tensor_shape().and_then(|s| s.get(2).copied()).unwrap_or(1024) as usize;
                let make_enc = || -> Vec<(std::borrow::Cow<'static, str>, ort::session::SessionInputValue<'static>)> {
                    vec![
                        ("input_features".into(), Tensor::from_array((vec![1usize, n, wide], vec![0f32; n * wide])).unwrap().into()),
                        ("feature_attention_mask".into(), Tensor::from_array((vec![1usize, n], vec![true; n])).unwrap().into()),
                    ]
                };
                let _ = sess.run(make_enc());
                let _ = sess.run(make_enc());
                if let Ok(prof_file) = sess.end_profiling() {
                    summarize_ort_profile("encoder.int8.onnx CUDA EP, 238 tokens (~18s)", Path::new(&prof_file));
                }
            }
            Err(e) => eprintln!("[PROF] open enc_cuda failed: {e}"),
        }
    }
}

#[test]
fn qwen3_cpu_and_cuda_iobinding_kv_parity_and_bench() {
    let has_cuda_dlls = configure_cuda_env().is_some();
    if !kalino_voice::models::model("recognizer").downloaded() {
        eprintln!("SKIP: Qwen3-ASR-0.6B model not downloaded in HF cache");
        return;
    }
    if !kalino_voice::onnx::installed() {
        eprintln!("SKIP: ONNX Runtime library not found");
        return;
    }
    let Some(items) = load_manifest() else {
        eprintln!("SKIP: benchmark manifest not found under {BENCH_DIR}");
        return;
    };
    let pcms: Vec<Vec<u8>> = items.iter().map(|(_, _, _, p)| read_wav_pcm(p)).collect();

    // 1) Verify CPU path remains completely intact and collect CPU reference outputs.
    let cpu_model = Arc::new(Qwen3Asr::load_with(8, Ep::Cpu, Ep::Cpu).expect("CPU Qwen3Asr load"));
    assert!(!cpu_model.decoder_uses_cuda_kv(), "CPU model must not enable CUDA KV path");

    // Warmup CPU
    let _ = decode_batch(&cpu_model, &pcms[0], "", "Chinese").expect("CPU warmup");
    let mut cpu_texts = Vec::with_capacity(items.len());
    for (idx, (id, _, _, _)) in items.iter().enumerate() {
        let (ms, txt) = decode_batch(&cpu_model, &pcms[idx], "", "Chinese").expect("CPU decode");
        eprintln!("[CPU  ] {id:8} {ms:7.1}ms | {txt}");
        cpu_texts.push(txt);
    }
    // Hotword rescoring on mix_01 ("打开 VS Code 看一下 GitHub")
    let hw_ctx = "VS Code GitHub Cursor PowerShell";
    let (_, cpu_hw_text) = decode_batch(&cpu_model, &pcms[6], hw_ctx, "Chinese").expect("CPU hotword decode");
    eprintln!("[CPU  ] hotword mix_01 | {cpu_hw_text}");
    drop(cpu_model);

    if !has_cuda_dlls {
        eprintln!("SKIP CUDA part: cuda-runtime/dlls not found");
        return;
    }

    #[cfg(not(feature = "cuda"))]
    {
        eprintln!("SKIP CUDA part: compiled without --features cuda");
        return;
    }

    #[cfg(feature = "cuda")]
    {
        // 2) Exact decoder parity check under identical CPU frontend features:
        //    CPU(conv+enc) + CUDA(dec IoBinding) vs CPU(conv+enc) + CPU(dec).
        {
            let hybrid_dec = Arc::new(
                Qwen3Asr::load_with(8, Ep::Cpu, Ep::Cuda { device: 0 }).expect("CPU enc + CUDA dec load"),
            );
            assert!(hybrid_dec.decoder_uses_cuda_kv(), "CUDA decoder must activate GpuKv + IoBinding");
            for idx in [0usize, 4, 6, 10] {
                let (id, _, _, _) = &items[idx];
                let (_, txt) = decode_batch(&hybrid_dec, &pcms[idx], "", "Chinese").expect("hybrid CUDA dec");
                eprintln!("[HYB  ] CPU-enc+CUDA-dec {id:8} exact_match={} | {txt}", txt == cpu_texts[idx]);
                assert_eq!(
                    strip_spaces(&txt),
                    strip_spaces(&cpu_texts[idx]),
                    "CUDA decoder diverged semantically from CPU decoder on {id}"
                );
            }
            drop(hybrid_dec);
        }

        // 3) Full CUDA (conv + encoder + decoder with IoBinding GpuKv) benchmark & parity on all 12 WAVs.
        let vram_before = nvidia_vram_used_mib().unwrap_or(-1);
        let t_load = Instant::now();
        let cuda_model = Arc::new(
            Qwen3Asr::load_with(8, Ep::Cuda { device: 0 }, Ep::Cuda { device: 0 }).expect("CUDA Qwen3Asr load"),
        );
        let load_s = t_load.elapsed().as_secs_f64();
        assert!(cuda_model.decoder_uses_cuda_kv(), "CUDA decoder must activate device-resident GpuKv + IoBinding path");
        let vram_after_load = nvidia_vram_used_mib().unwrap_or(-1);
        let mut proc_vram_peak = nvidia_process_vram_mib().unwrap_or(-1);

        // Warmup GPU
        let (warm_ms, warm_txt) = decode_batch(&cuda_model, &pcms[0], "", "Chinese").expect("CUDA warmup");
        if let Some(pv) = nvidia_process_vram_mib() {
            proc_vram_peak = proc_vram_peak.max(pv);
        }
        eprintln!("[CUDA ] load={load_s:.2}s warmup={warm_ms:.1}ms -> {warm_txt} | GPU VRAM before={vram_before} after_load={vram_after_load} MiB proc_vram={proc_vram_peak} MiB");

        let mut vram_peak = vram_after_load;
        let mut cmd_batch = Vec::new();
        let mut mix_batch = Vec::new();
        let mut long_batch = Vec::new();
        let mut ws_only_diffs = Vec::new();
        let mut hard_mismatches = Vec::new();

        for (idx, (id, group, dur, _)) in items.iter().enumerate() {
            let (ms, txt) = decode_batch(&cuda_model, &pcms[idx], "", "Chinese").expect("CUDA batch decode");
            if let Some(v) = nvidia_vram_used_mib() {
                vram_peak = vram_peak.max(v);
            }
            if let Some(pv) = nvidia_process_vram_mib() {
                proc_vram_peak = proc_vram_peak.max(pv);
            }
            let exact = txt == cpu_texts[idx];
            let norm = strip_spaces(&txt) == strip_spaces(&cpu_texts[idx]);
            if !norm {
                hard_mismatches.push((id.clone(), cpu_texts[idx].clone(), txt.clone()));
            } else if !exact {
                ws_only_diffs.push((id.clone(), cpu_texts[idx].clone(), txt.clone()));
            }
            eprintln!("[CUDA ] BATCH {id:8} ({dur:5.2}s) {ms:7.1}ms exact={exact} norm={norm} | {txt}");
            match group.as_str() {
                "short_cmd" => cmd_batch.push(ms),
                "mixed_cmd" => mix_batch.push(ms),
                _ => long_batch.push((id.clone(), dur, ms)),
            }
        }

        // Verify hotword rescoring (exercises score() rollback & GpuKv overwrite)
        let (hw_ms, cuda_hw_text) = decode_batch(&cuda_model, &pcms[6], hw_ctx, "Chinese").expect("CUDA hotword decode");
        eprintln!("[CUDA ] HOTWORD mix_01 {hw_ms:7.1}ms match={} | {cuda_hw_text}", cuda_hw_text == cpu_hw_text);
        assert_eq!(cuda_hw_text, cpu_hw_text, "CUDA hotword rescoring output diverged from CPU");

        // Verify cancel path works cleanly with CUDA IoBinding
        let sp_cancel = Spoken::new(cuda_model.clone(), "", "Chinese").expect("Spoken cancel");
        sp_cancel.add(&pcms[0]);
        sp_cancel.cancel(1);
        assert!(matches!(sp_cancel.decode(1, false), Err(kalino_voice::asr::Failed::Cancelled)));

        // Realtime simulation on all 12 WAVs
        let mut cmd_rt = Vec::new();
        let mut mix_rt = Vec::new();
        let mut long_rt = Vec::new();
        for (idx, (id, group, dur, _)) in items.iter().enumerate() {
            let (tail_ms, txt, n_part) = decode_realtime_sim(&cuda_model, &pcms[idx], "", "Chinese").expect("CUDA realtime sim");
            if let Some(v) = nvidia_vram_used_mib() {
                vram_peak = vram_peak.max(v);
            }
            if let Some(pv) = nvidia_process_vram_mib() {
                proc_vram_peak = proc_vram_peak.max(pv);
            }
            eprintln!("[CUDA ] RT    {id:8} ({dur:5.2}s) tail={tail_ms:7.1}ms partials={n_part:2} | {txt}");
            match group.as_str() {
                "short_cmd" => cmd_rt.push(tail_ms),
                "mixed_cmd" => mix_rt.push(tail_ms),
                _ => long_rt.push((id.clone(), dur, tail_ms)),
            }
        }

        cmd_batch.sort_by(|a, b| a.total_cmp(b));
        cmd_rt.sort_by(|a, b| a.total_cmp(b));
        let vram_delta = if vram_before >= 0 && vram_peak >= 0 { (vram_peak - vram_before).max(0) } else { -1 };

        eprintln!("\n=== SUMMARY (Qwen3-ASR-0.6B ALL CUDA + IoBinding GpuKv on RTX 5060) ===");
        eprintln!(
            "Batch    short_cmd P50={:.1}ms P95={:.1}ms | mixed P50={:.1}ms",
            median(cmd_batch.clone()),
            cmd_batch.last().copied().unwrap_or(0.0),
            median(mix_batch)
        );
        for (id, dur, ms) in &long_batch {
            eprintln!("Batch    {id} ({dur:.2}s) = {ms:.1}ms");
        }
        eprintln!(
            "Realtime short_cmd tail P50={:.1}ms P95={:.1}ms | mixed tail P50={:.1}ms",
            median(cmd_rt.clone()),
            cmd_rt.last().copied().unwrap_or(0.0),
            median(mix_rt)
        );
        for (id, dur, ms) in &long_rt {
            eprintln!("Realtime {id} ({dur:.2}s) tail = {ms:.1}ms");
        }
        let (ram_cur, ram_peak) = process_ram_mb().unwrap_or((-1.0, -1.0));
        let proc_vram_str = if proc_vram_peak >= 0 {
            format!("{proc_vram_peak} MiB")
        } else {
            "N/A (WDDM)".to_string()
        };
        let stats = cuda_model.cuda_kv_stats().expect("CUDA KV stats must be present");
        assert!(stats.decode_steps > 0, "expected CUDA decoder steps > 0");
        assert!(stats.kv_d2d_copies > 0, "expected device-to-device KV delta copies > 0");
        assert_eq!(stats.kv_h2d_fallbacks, 0, "KV delta unexpectedly fell back to host memory");
        assert!(stats.audio_gpu_hits > 0, "expected CUDA encoder audio_features to stay on GPU");
        eprintln!(
            "VRAM gpu_before={vram_before} MiB gpu_peak={vram_peak} MiB gpu_delta=+{vram_delta} MiB | proc_vram_peak={proc_vram_str}"
        );
        eprintln!("RAM  proc_working_set={ram_cur:.1} MiB proc_peak_working_set={ram_peak:.1} MiB");
        eprintln!(
            "CUDA IoBinding proof: steps={} kv_d2d_copies={} kv_h2d_fallbacks={} kv_d2d_mb={:.1} audio_gpu_hits={} logits_d2h_mb={:.1}",
            stats.decode_steps,
            stats.kv_d2d_copies,
            stats.kv_h2d_fallbacks,
            stats.kv_d2d_bytes as f64 / (1024.0 * 1024.0),
            stats.audio_gpu_hits,
            stats.logits_d2h_bytes as f64 / (1024.0 * 1024.0),
        );
        eprintln!("Whitespace-only CJK/ASCII spacing diffs vs CPU ({}): {:?}", ws_only_diffs.len(), ws_only_diffs);

        drop(cuda_model);

        // 4) Run ORT CUDA EP single-step profiler to verify real operator placement & bottleneck.
        profile_cuda_decoder_single_step();

        assert!(
            hard_mismatches.is_empty(),
            "CPU vs CUDA IoBinding text mismatches ({}): {:?}",
            hard_mismatches.len(),
            hard_mismatches
        );
    }
}
