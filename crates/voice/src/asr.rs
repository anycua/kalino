//! The recognizer: Qwen3-ASR with dynamic or fixed-size decoder caches.
//!
//! An utterance is decoded again whenever STEP seconds of new audio have come and the last decode is done; the one
//! after the speaker has finished is the final. The front end works on BLOCK-frame blocks of log-mel features, each
//! computed once while the floor (the loudest frame less 80 dB) leaves its values alone; the prompt before the audio
//! is prefilled once per context; the last decode's tokens go in as a draft that one decoder pass checks. Past
//! UNFIXED seconds a partial keeps the last one's tokens but its last ROLLBACK. The final is rescored with the
//! context's hotwords, and a recitation of the context is cut.

use crate::bpe::Bpe;
use crate::mel::{Mel, HOP, N_FFT, SR};
use crate::models::{model, Model};
use crate::onnx::{bind_input_raw, floats, library, ExecutionBackend, Inputs, Net};
use std::ffi::{c_void, CString};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;
use crate::words::{hotwords, letters, recited, sounds, unrecited};
use ort::memory::{AllocationDevice, Allocator, AllocatorType, MemoryInfo, MemoryType};
use ort::session::{IoBinding, RunOptions};
use ort::value::{Shape, Tensor, TensorRefMut};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const BINS: usize = 128;       // mel bins
pub const BLOCK: usize = 100;      // log-mel frames per block of the convolutional front end (1 s)
pub const STEP: f64 = 0.4;         // seconds of new audio before the next partial decode

/// Start-to-start spacing. Reserve half a decode for endpoint work on slow hosts.
pub fn partial_interval(seconds: f64) -> f64 {
    STEP.max(seconds * 1.5)
}
pub const FIRST: f64 = 0.5;        // no decode before this much audio
pub const UNFIXED: f64 = 4.0;      // past this much audio a partial keeps the last one's tokens but its last ROLLBACK
pub const ROLLBACK: usize = 5;
pub const CLOSE: f32 = 2.0;        // a token that leads the next best by less than this many logits is a close call (settled)
pub const HOT_MARGIN: f32 = 5.0;   // a hotword is tried where its first token is within this many logits of the token
pub const HOT_BONUS: f64 = 3.0;    // the log-probability a transcript with a hotword put in is given
/// Skip expensive full-tail hotword rescoring on very long monologues while keeping full accuracy on
/// normal short/medium voice commands (still polished by `words::polished`).
pub const HOT_MAX_TOKENS: usize = 96;
/// Maximum candidate token positions rescored per utterance (chosen by smallest first-token logit gap).
pub const HOT_MAX_POSITIONS: usize = 8;
/// Maximum candidate hotword spellings evaluated at a single token position.
pub const HOT_MAX_WORDS_PER_POS: usize = 3;
/// Hard ceiling on total decoder `score()` re-evaluations per utterance during hotword rescoring.
pub const HOT_MAX_SCORES: usize = 24;
/// Upper bound on generated tokens per utterance (does not truncate normal <= 15-30 s dictation,
/// while preventing runaway decoder loops on noise or long background audio).
pub const MAX_DECODE_TOKENS: usize = 256;
const PROMPTS: usize = 8;          // contexts whose prompt is kept prefilled

/// Select and cap hotword rescoring positions for an utterance of `out` tokens with per-position logits `rows`.
/// Returns `(position, hotword_indices)` ordered from right to left so rewriting later spans never invalidates
/// earlier logits, bounded by `HOT_MAX_TOKENS`, `HOT_MAX_POSITIONS`, and `HOT_MAX_WORDS_PER_POS`.
pub fn select_hotword_candidates(
    out: &[u32],
    rows: &[Vec<f32>],
    hot: &[(String, Vec<u32>)],
) -> Vec<(usize, Vec<usize>)> {
    if out.is_empty() || out.len() > HOT_MAX_TOKENS || rows.len() < out.len() || hot.is_empty() {
        return Vec::new();
    }
    let mut per_pos: BTreeMap<usize, Vec<(f32, usize)>> = BTreeMap::new();
    for k in 0..out.len() {
        let chosen = out[k] as usize;
        let Some(&best_logit) = rows[k].get(chosen) else { continue };
        for (idx, (_, h)) in hot.iter().enumerate() {
            if h.is_empty() || out.get(k..k + h.len()) == Some(h.as_slice()) {
                continue;
            }
            let Some(&first_logit) = rows[k].get(h[0] as usize) else { continue };
            let gap = best_logit - first_logit;
            if gap <= HOT_MARGIN {
                per_pos.entry(k).or_default().push((gap, idx));
            }
        }
    }
    let mut ranked: Vec<(f32, usize, Vec<usize>)> = per_pos
        .into_iter()
        .map(|(k, mut hits)| {
            hits.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            hits.truncate(HOT_MAX_WORDS_PER_POS);
            let min_gap = hits[0].0;
            let indices = hits.into_iter().map(|(_, idx)| idx).collect();
            (min_gap, k, indices)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    ranked.truncate(HOT_MAX_POSITIONS);
    // Process from right to left so replacing tokens at `k` leaves `rows[..k]` valid.
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    ranked.into_iter().map(|(_, k, indices)| (k, indices)).collect()
}

/// Why a decode gave no text.
#[derive(Debug, PartialEq)]
pub enum Failed {
    Cancelled,          // nobody waits for it any more (Spoken::cancel)
    Error(String),
}

impl From<String> for Failed {
    fn from(e: String) -> Failed {
        Failed::Error(e)
    }
}

/// The special tokens of the model's prompt.
#[derive(Clone, Copy)]
pub struct Tokens {
    pub im_start: u32,
    pub im_end: u32,
    pub eot: u32,
    pub audio_start: u32,
    pub audio_end: u32,
    pub audio_pad: u32,
    pub asr_text: u32,
}

impl Tokens {
    fn of(m: &Model) -> Tokens {
        let t = |k: &str| m.entry["tokens"][k].as_u64().expect("models.json tokens") as u32;
        Tokens { im_start: t("im_start"), im_end: t("im_end"), eot: t("eot"), audio_start: t("audio_start"),
                 audio_end: t("audio_end"), audio_pad: t("audio_pad"), asr_text: t("asr_text") }
    }
}

/// Audio tokens the front end makes of this many frames: 13 per whole block, fewer for the rest.
pub fn conv_tokens(frames: usize) -> usize {
    let after = |mut n: usize| {
        for _ in 0..3 {
            n = n.div_ceil(2);
        }
        n
    };
    let (whole, rest) = (frames / BLOCK, frames % BLOCK);
    whole * after(BLOCK) + if rest > 0 { after(rest) } else { 0 }
}

/// How many whole blocks of frames no later audio changes: a block's last frame reads N_FFT / 2 samples past its
/// centre.
pub fn final_blocks(samples: usize) -> usize {
    let last = (BLOCK - 1) * HOP + N_FFT / 2;
    if samples < last { 0 } else { (samples - last) / (BLOCK * HOP) + 1 }
}

fn argmax(row: &[f32]) -> u32 {
    let mut best = 0;
    for (i, &v) in row.iter().enumerate() {
        if v > row[best] {
            best = i;
        }
    }
    best as u32
}

/// How far the best score leads the next best.
fn lead(row: &[f32]) -> f32 {
    let (mut best, mut next) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &v in row {
        if v > best {
            (best, next) = (v, best);
        } else if v > next {
            next = v;
        }
    }
    best - next
}

/// A token's row, asked for anew by itself.
type Again<'a> = &'a mut dyn FnMut(usize) -> Result<Vec<f32>, String>;

/// How many of the draft's tokens the model writes again; the first `kept` are taken as read, and rows[k] scores token
/// k. The 8-bit model puts each batch's activations on one scale, so a token checked in a batch is scored more coarsely
/// than one written alone, and a wrong one can pass by a hair. With `again` (the final), a row that says no, or says
/// yes in a close call, is asked for anew by itself, and that decides.
pub fn settled(draft: &[u32], rows: &mut [Vec<f32>], mut kept: usize, mut again: Option<Again>) -> Result<usize, String> {
    loop {
        let agrees = |row: &[f32]| kept < draft.len() && argmax(row) == draft[kept];
        if let Some(ask) = again.as_mut().filter(|_| kept > 0) {
            if lead(&rows[kept]) < CLOSE || (kept < draft.len() && !agrees(&rows[kept])) {
                rows[kept] = ask(kept)?;
            }
        }
        if !agrees(&rows[kept]) {
            return Ok(kept);
        }
        kept += 1;
    }
}

fn total(row: &[f32]) -> f64 {
    let top = row.iter().fold(f32::NEG_INFINITY, |a, &b| a.max(b)) as f64;
    top + row.iter().map(|&v| (v as f64 - top).exp()).sum::<f64>().ln()
}

/// The log-probability of `token` under a row of logits.
fn logp(row: &[f32], token: u32) -> f64 {
    row[token as usize] as f64 - total(row)
}

/// Minimal dynamic loader for `cudart64_12.dll` (zero compile-time CUDA SDK dependency).
#[derive(Clone, Copy)]
struct CudaRt {
    memcpy: unsafe extern "C" fn(*mut c_void, *const c_void, usize, i32) -> i32,
    memset: unsafe extern "C" fn(*mut c_void, i32, usize) -> i32,
    device_sync: unsafe extern "C" fn() -> i32,
    set_device: unsafe extern "C" fn(i32) -> i32,
}

unsafe impl Send for CudaRt {}
unsafe impl Sync for CudaRt {}

const CUDA_MEMCPY_H2D: i32 = 1;
const CUDA_MEMCPY_D2H: i32 = 2;
const CUDA_MEMCPY_D2D: i32 = 3;

impl CudaRt {
    #[cfg(windows)]
    fn load() -> Option<Self> {
        use std::ffi::c_char;
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        extern "system" {
            fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
            fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
            fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
        }

        static LOADED: OnceLock<Option<CudaRt>> = OnceLock::new();
        *LOADED.get_or_init(|| {
            let wide = |s: &std::ffi::OsStr| -> Vec<u16> {
                s.encode_wide().chain(std::iter::once(0)).collect()
            };
            let dll_name = wide(std::ffi::OsStr::new("cudart64_12.dll"));
            let mut module = unsafe { GetModuleHandleW(dll_name.as_ptr()) };
            if module.is_null() {
                if let Some(dir) = library().parent() {
                    let beside = dir.join("cudart64_12.dll");
                    if beside.is_file() {
                        let p = wide(beside.as_os_str());
                        module = unsafe { LoadLibraryW(p.as_ptr()) };
                    }
                }
            }
            if module.is_null() {
                module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
            }
            if module.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| -> Option<*mut c_void> {
                let p = unsafe { GetProcAddress(module, name.as_ptr()) };
                (!p.is_null()).then_some(p)
            };
            unsafe {
                Some(CudaRt {
                    memcpy: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *const c_void, usize, i32) -> i32>(
                        sym(c"cudaMemcpy")?,
                    ),
                    memset: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, i32, usize) -> i32>(
                        sym(c"cudaMemset")?,
                    ),
                    device_sync: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(
                        sym(c"cudaDeviceSynchronize")?,
                    ),
                    set_device: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(i32) -> i32>(
                        sym(c"cudaSetDevice")?,
                    ),
                })
            }
        })
    }

    #[cfg(not(windows))]
    fn load() -> Option<Self> {
        None
    }

    fn check(code: i32, op: &str) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("CUDA {op} failed with cudaError_t={code}"))
        }
    }
}

/// Runtime telemetry proving CUDA device-resident KV cache & audio feature paths stayed on GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CudaKvStats {
    pub decode_steps: u64,
    pub kv_d2d_copies: u64,
    pub kv_h2d_fallbacks: u64,
    pub kv_d2d_bytes: u64,
    pub audio_gpu_hits: u64,
    pub logits_d2h_bytes: u64,
}

/// Shared CUDA runtime context for device-resident Qwen3-ASR decoding.
struct CudaState {
    rt: CudaRt,
    device: i32,
    allocator: Mutex<Allocator>,
    cuda_mem: MemoryInfo<'static>,
    empty_audio: Tensor<f32>,
    zero_kv: Mutex<(usize, Tensor<f32>)>,
    binding: Mutex<IoBinding>,
    enc_binding: Option<Mutex<IoBinding>>,
    cache_in_names: Vec<CString>,
    delta_out_names: Vec<String>,
    decode_steps: AtomicU64,
    kv_d2d_copies: AtomicU64,
    kv_h2d_fallbacks: AtomicU64,
    kv_d2d_bytes: AtomicU64,
    audio_gpu_hits: AtomicU64,
    logits_d2h_bytes: AtomicU64,
}

impl CudaState {
    fn new(encoder: &Net, decoder: &Net, layers: usize, heads: usize, dim: usize, audio_width: usize, initial_zero_rows: usize)
           -> Result<Option<Arc<Self>>, String> {
        let Some(device) = decoder.cuda_device() else {
            return Ok(None);
        };
        let Some(rt) = CudaRt::load() else {
            eprintln!("ASR CUDA decoder: cudart64_12.dll not found; falling back to CPU-staged KV cache");
            return Ok(None);
        };
        CudaRt::check(unsafe { (rt.set_device)(device) }, "cudaSetDevice")?;
        let cuda_mem = MemoryInfo::new(AllocationDevice::CUDA, device, AllocatorType::Device, MemoryType::Default)
            .map_err(|e| e.to_string())?;
        let allocator = decoder.create_cuda_allocator()?;

        let mut empty_audio = Tensor::<f32>::new(&allocator, [1usize, 1, audio_width]).map_err(|e| e.to_string())?;
        CudaRt::check(
            unsafe { (rt.memset)(empty_audio.data_ptr_mut(), 0, audio_width * size_of::<f32>()) },
            "cudaMemset(empty_audio)",
        )?;

        let zero_rows = initial_zero_rows.max(1);
        let mut zero_buf = Tensor::<f32>::new(&allocator, [1usize, zero_rows, heads, dim]).map_err(|e| e.to_string())?;
        CudaRt::check(
            unsafe { (rt.memset)(zero_buf.data_ptr_mut(), 0, zero_rows * heads * dim * size_of::<f32>()) },
            "cudaMemset(zero_kv)",
        )?;
        CudaRt::check(unsafe { (rt.device_sync)() }, "cudaDeviceSynchronize(init)")?;

        let binding = decoder.create_binding()?;
        let mut cache_in_names = Vec::with_capacity(2 * layers);
        let mut delta_out_names = Vec::with_capacity(2 * layers);
        for slot in 0..2 * layers {
            let (kind, i) = (["key", "value"][slot % 2], slot / 2);
            let in_name = CString::new(format!("cache_{kind}_{i}")).map_err(|e| e.to_string())?;
            let out_name = format!("{kind}_delta_{i}");
            cache_in_names.push(in_name);
            delta_out_names.push(out_name);
        }

        let enc_binding = if encoder.cuda_device() == Some(device) {
            Some(Mutex::new(encoder.create_binding()?))
        } else {
            None
        };

        Ok(Some(Arc::new(CudaState {
            rt,
            device,
            allocator: Mutex::new(allocator),
            cuda_mem,
            empty_audio,
            zero_kv: Mutex::new((zero_rows, zero_buf)),
            binding: Mutex::new(binding),
            enc_binding,
            cache_in_names,
            delta_out_names,
            decode_steps: AtomicU64::new(0),
            kv_d2d_copies: AtomicU64::new(0),
            kv_h2d_fallbacks: AtomicU64::new(0),
            kv_d2d_bytes: AtomicU64::new(0),
            audio_gpu_hits: AtomicU64::new(0),
            logits_d2h_bytes: AtomicU64::new(0),
        })))
    }

    fn stats(&self) -> CudaKvStats {
        CudaKvStats {
            decode_steps: self.decode_steps.load(Ordering::Relaxed),
            kv_d2d_copies: self.kv_d2d_copies.load(Ordering::Relaxed),
            kv_h2d_fallbacks: self.kv_h2d_fallbacks.load(Ordering::Relaxed),
            kv_d2d_bytes: self.kv_d2d_bytes.load(Ordering::Relaxed),
            audio_gpu_hits: self.audio_gpu_hits.load(Ordering::Relaxed),
            logits_d2h_bytes: self.logits_d2h_bytes.load(Ordering::Relaxed),
        }
    }

    fn select_device(&self) -> Result<(), String> {
        if self.device != 0 {
            CudaRt::check(unsafe { (self.rt.set_device)(self.device) }, "cudaSetDevice")?;
        }
        Ok(())
    }

    fn memset_zero(&self, dst: *mut c_void, bytes: usize) -> Result<(), String> {
        if bytes == 0 { return Ok(()); }
        self.select_device()?;
        CudaRt::check(unsafe { (self.rt.memset)(dst, 0, bytes) }, "cudaMemset")
    }

    fn memcpy(&self, dst: *mut c_void, src: *const c_void, bytes: usize, kind: i32, op: &str) -> Result<(), String> {
        if bytes == 0 { return Ok(()); }
        self.select_device()?;
        CudaRt::check(unsafe { (self.rt.memcpy)(dst, src, bytes, kind) }, op)
    }

    fn sync(&self) -> Result<(), String> {
        self.select_device()?;
        CudaRt::check(unsafe { (self.rt.device_sync)() }, "cudaDeviceSynchronize")
    }

    fn alloc_zero_kv(&self, rows: usize, heads: usize, dim: usize) -> Result<Tensor<f32>, String> {
        let alloc = self.allocator.lock().unwrap_or_else(|p| p.into_inner());
        let mut t = Tensor::<f32>::new(&alloc, [1usize, rows, heads, dim]).map_err(|e| e.to_string())?;
        drop(alloc);
        self.memset_zero(t.data_ptr_mut(), rows * heads * dim * size_of::<f32>())?;
        Ok(t)
    }
}

struct ClearBinding<'a>(&'a mut IoBinding);
impl Drop for ClearBinding<'_> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

/// Device-resident KV cache on CUDA GPU: 2*layers tensors of shape `[1, cap, heads, dim]`.
struct GpuKv {
    cuda: Arc<CudaState>,
    cap: usize,
    heads: usize,
    dim: usize,
    width: usize,
    bufs: Vec<Tensor<f32>>,
}

impl GpuKv {
    fn new(cuda: Arc<CudaState>, rows: usize, layers: usize, heads: usize, dim: usize) -> Result<Self, String> {
        let cap = rows.max(1);
        let width = heads * dim;
        let bytes = cap * width * size_of::<f32>();
        let alloc = cuda.allocator.lock().unwrap_or_else(|p| p.into_inner());
        let mut bufs = Vec::with_capacity(2 * layers);
        for _ in 0..2 * layers {
            let mut t = Tensor::<f32>::new(&alloc, [1usize, cap, heads, dim]).map_err(|e| e.to_string())?;
            cuda.memset_zero(t.data_ptr_mut(), bytes)?;
            bufs.push(t);
        }
        drop(alloc);
        cuda.sync()?;
        Ok(GpuKv { cuda, cap, heads, dim, width, bufs })
    }

    fn room(&mut self, rows: usize, keep: usize) -> Result<(), String> {
        if rows <= self.cap {
            return Ok(());
        }
        let grown = rows + 256;
        let keep_bytes = keep.min(self.cap) * self.width * size_of::<f32>();
        let total_bytes = grown * self.width * size_of::<f32>();
        let alloc = self.cuda.allocator.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = Vec::with_capacity(self.bufs.len());
        for old in &self.bufs {
            let mut t = Tensor::<f32>::new(&alloc, [1usize, grown, self.heads, self.dim]).map_err(|e| e.to_string())?;
            if keep_bytes > 0 {
                self.cuda.memcpy(t.data_ptr_mut(), old.data_ptr(), keep_bytes, CUDA_MEMCPY_D2D, "cudaMemcpy(D2D grow)")?;
            }
            if total_bytes > keep_bytes {
                let tail = unsafe { (t.data_ptr_mut() as *mut u8).add(keep_bytes) as *mut c_void };
                self.cuda.memset_zero(tail, total_bytes - keep_bytes)?;
            }
            next.push(t);
        }
        drop(alloc);
        // Ensure all D2D copies finish reading `self.bufs` before releasing the old device buffers.
        self.cuda.sync()?;
        self.bufs = next;
        self.cap = grown;
        Ok(())
    }

    fn copy_prefix_from(&mut self, src: &GpuKv, rows: usize) -> Result<(), String> {
        if rows > src.cap || self.width != src.width || self.bufs.len() != src.bufs.len() {
            return Err("incompatible CUDA KV prefix".into());
        }
        self.room(rows, 0)?;
        let bytes = rows * self.width * size_of::<f32>();
        for (dst, s) in self.bufs.iter_mut().zip(&src.bufs) {
            self.cuda.memcpy(dst.data_ptr_mut(), s.data_ptr(), bytes, CUDA_MEMCPY_D2D, "cudaMemcpy(D2D prefix)")?;
        }
        self.cuda.sync()
    }
}

impl Clone for GpuKv {
    fn clone(&self) -> Self {
        let mut cloned = GpuKv::new(self.cuda.clone(), self.cap, self.bufs.len() / 2, self.heads, self.dim)
            .expect("CUDA GpuKv::clone allocation failed");
        cloned.copy_prefix_from(self, self.cap).expect("CUDA GpuKv::clone D2D copy failed");
        cloned
    }
}

/// The keys and values of the decoder's layers: for each layer its keys then its values, `rows` positions each.
#[derive(Clone)]
pub struct Kv {
    pub rows: usize,
    width: usize,           // floats a position takes in one buffer (kv heads by head dim)
    pub bufs: Vec<Vec<f32>>,
    gpu: Option<GpuKv>,
}

impl Kv {
    /// Make room for `rows` positions, keeping the first `keep`.
    fn room(&mut self, rows: usize, keep: usize) -> Result<(), String> {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.room(rows, keep)?;
            self.rows = gpu.cap;
            return Ok(());
        }
        if rows > self.rows {
            let grown = rows + 256;
            for b in &mut self.bufs {
                b.truncate(keep * self.width);
                b.resize(grown * self.width, 0.0);
            }
            self.rows = grown;
        }
        Ok(())
    }

    fn copy_prefix_from(&mut self, src: &Kv, rows: usize) -> Result<(), String> {
        if rows > src.rows || self.width != src.width || self.bufs.len() != src.bufs.len()
            || self.gpu.is_some() != src.gpu.is_some() {
            return Err("incompatible decoder KV prefix".into());
        }
        if let (Some(dst_gpu), Some(src_gpu)) = (self.gpu.as_mut(), src.gpu.as_ref()) {
            dst_gpu.copy_prefix_from(src_gpu, rows)?;
            self.rows = dst_gpu.cap;
            return Ok(());
        }
        self.room(rows, 0)?;
        for (mine, theirs) in self.bufs.iter_mut().zip(&src.bufs) {
            mine[..rows * self.width].copy_from_slice(&theirs[..rows * self.width]);
        }
        Ok(())
    }
}

/// The model, loaded once and shared by every utterance.
pub struct Qwen3Asr {
    empty_audio: Tensor<f32>,
    cache_rows: Option<usize>,
    pub metrics: bool,
    conv: Net,
    encoder: Net,
    decoder: Net,
    cuda: Option<Arc<CudaState>>,
    layers: usize,
    heads: usize,           // the cache's kv heads
    width: usize,           // floats a position takes in one layer's keys (kv heads by head dim)
    vocab: usize,
    wide: usize,            // floats an audio token takes in the front end's output
    pub tok: Bpe,
    pub tokens: Tokens,
    mel: Mel,
    prompts: Mutex<Vec<(String, usize, Arc<Kv>)>>,
}

/// The recognizer's files in the Hugging Face cache, checked.
pub fn recognizer() -> Model {
    model("recognizer")
}

#[derive(Debug)]
pub struct ModelFiles {
    pub conv: PathBuf,
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub vocab: PathBuf,
    pub merges: PathBuf,
}

impl ModelFiles {
    pub fn discover(dir: &Path) -> Result<Self, String> {
        let find = |names: &[&str]| names.iter().map(|name| dir.join(name)).find(|p| p.is_file())
            .ok_or_else(|| format!("{}: missing {}", dir.display(), names.join(" or ")));
        Ok(Self {
            conv: find(&["conv_frontend.onnx"])?,
            encoder: find(&["encoder.int8.onnx", "encoder.onnx"])?,
            decoder: find(&["decoder.int8.onnx", "decoder.onnx"])?,
            vocab: find(&["tokenizer/vocab.json"])?,
            merges: find(&["tokenizer/merges.txt"])?,
        })
    }
}

impl Qwen3Asr {
    pub fn load(threads: usize) -> Result<Qwen3Asr, String> {
        Self::load_with(threads, ExecutionBackend::Cpu, ExecutionBackend::Cpu)
    }

    pub fn load_from_dir(dir: &Path, threads: usize, enc_ep: ExecutionBackend, dec_ep: ExecutionBackend) -> Result<Self, String> {
        Self::open(ModelFiles::discover(dir)?, threads, enc_ep, dec_ep)
    }

    pub fn load_with(threads: usize, enc_ep: ExecutionBackend, dec_ep: ExecutionBackend) -> Result<Self, String> {
        let m = recognizer();
        Self::open(ModelFiles {
            conv: m.file("conv_frontend.onnx")?, encoder: m.file("encoder.int8.onnx")?,
            decoder: m.file("decoder.int8.onnx")?, vocab: m.file("tokenizer/vocab.json")?,
            merges: m.file("tokenizer/merges.txt")?,
        }, threads, enc_ep, dec_ep)
    }

    fn open(files: ModelFiles, threads: usize, enc_ep: ExecutionBackend, dec_ep: ExecutionBackend) -> Result<Self, String> {
        let m = recognizer();
        let conv = Net::open_with(&files.conv, threads, enc_ep)?;
        let encoder = Net::open_with(&files.encoder, threads, enc_ep)?;
        let decoder = Net::open_with(&files.decoder, threads, dec_ep)?;
        if enc_ep != ExecutionBackend::Cpu || dec_ep != ExecutionBackend::Cpu {
            eprintln!("ASR conv={} encoder={} decoder={}", conv.actual_backend(), encoder.actual_backend(), decoder.actual_backend());
        }
        let layers = decoder.inputs.iter().filter(|(n, _)| n.starts_with("cache_key_")).count();
        let tok = Bpe::open(&files.vocab, &files.merges,
                            m.entry["split"].as_str().unwrap_or(""))?;
        let size = |net: &Net, name: &str, dim: usize| {
            net.size(name, dim).ok_or_else(|| format!("the recognizer's graph does not size {name}"))
        };
        let (heads, dim) = (size(&decoder, "cache_key_0", 2)?, size(&decoder, "cache_key_0", 3)?);
        let cache_rows = decoder.size("cache_key_0", 1);
        let vocab = size(&decoder, "logits", 2)?;
        let wide = size(&conv, "conv_output", 2).or_else(|_| size(&encoder, "input_features", 2))?;
        let enc_width = encoder.size("audio_features", 2);
        let dec_width = decoder.size("audio_features", 2);
        if enc_width.zip(dec_width).is_some_and(|(a, b)| a != b) {
            return Err("encoder and decoder audio_features widths do not match".into());
        }
        let audio_width = dec_width.or(enc_width).unwrap_or(1024);
        let empty_audio = Tensor::from_array(([1usize, 1, audio_width], vec![0f32; audio_width]))
            .map_err(|e| e.to_string())?;
        let cuda = CudaState::new(&encoder, &decoder, layers, heads, dim, audio_width, cache_rows.unwrap_or(1))?;
        let metrics = std::env::var("SKYVOX_VOICE_METRICS").as_deref() == Ok("1")
            || std::env::var("KALINO_VOICE_METRICS").as_deref() == Ok("1");
        Ok(Qwen3Asr { empty_audio, cache_rows, metrics, conv, encoder, decoder, cuda, layers, heads, width: heads * dim, vocab, wide, tok,
                      tokens: Tokens::of(&m), mel: Mel::new(BINS), prompts: Mutex::new(Vec::new()) })
    }

    /// Whether the decoder is actively using the CUDA device-resident KV cache + `IoBinding` path.
    pub fn decoder_uses_cuda_kv(&self) -> bool {
        self.cuda.is_some()
    }

    /// Snapshot runtime statistics of the CUDA device-resident KV cache path (if enabled).
    pub fn cuda_kv_stats(&self) -> Option<CudaKvStats> {
        self.cuda.as_ref().map(|c| c.stats())
    }

    pub fn ids(&self, text: &str) -> Vec<u32> {
        self.tok.ids(text)
    }

    /// Pre-compiles GPU (DirectML/CUDA) kernels on a tiny silent chunk so the user's first utterance avoids a ~1.8s
    /// cold shader JIT spike. No-op when both conv and encoder run on CPU.
    pub fn warmup_gpu(&self) {
        if self.conv.actual_backend() == "cpu" && self.encoder.actual_backend() == "cpu" {
            return;
        }
        let began = Instant::now();
        let Ok(t) = Tensor::from_array((vec![1usize, BLOCK, BINS], vec![0f32; BLOCK * BINS])) else {
            return;
        };
        let Ok(parts) = self.conv.run(vec![("input_features".into(), t.into())], None, |out| {
            let (shape, data) = floats(out, "conv_output")?;
            Ok(data[..conv_tokens(BLOCK) * shape[2]].to_vec())
        }) else {
            return;
        };
        let n = parts.len() / self.wide;
        if n == 0 {
            return;
        }
        let Ok(tokens) = Tensor::from_array((vec![1usize, n, self.wide], parts)) else {
            return;
        };
        let Ok(mask) = Tensor::from_array((vec![1usize, n], vec![true; n])) else {
            return;
        };
        let inputs: Inputs = vec![
            ("input_features".into(), tokens.into()),
            ("feature_attention_mask".into(), mask.into()),
        ];
        let _ = self.encoder.run(inputs, None, |_| Ok(()));
        if self.metrics {
            eprintln!("ASR warmup_ms={:.2}", began.elapsed().as_secs_f64() * 1000.0);
        }
    }

    pub fn text(&self, ids: &[u32]) -> String {
        self.tok.text(ids)
    }

    /// Each word with its tokens as the model may write it: as it is, and after a space when it starts with a Latin
    /// letter or a digit.
    pub fn spellings(&self, words: &[String]) -> Vec<(String, Vec<u32>)> {
        let mut out: Vec<(String, Vec<u32>)> = Vec::new();
        for w in words {
            let first = w.chars().next().unwrap_or(' ');
            let mut forms = vec![w.clone()];
            if first.is_ascii_alphanumeric() {
                forms.push(format!(" {w}"));
            }
            for v in forms {
                let ids = self.ids(&v);
                if !ids.is_empty() && out.iter().all(|(_, x)| *x != ids) {
                    out.push((w.clone(), ids));
                }
            }
        }
        out
    }

    pub fn kv(&self, rows: usize) -> Kv {
        if let Some(cuda) = &self.cuda {
            if let Ok(gpu) = GpuKv::new(cuda.clone(), rows, self.layers, self.heads, self.width / self.heads) {
                return Kv { rows: gpu.cap, width: self.width, bufs: Vec::new(), gpu: Some(gpu) };
            }
        }
        Kv { rows, width: self.width, bufs: vec![vec![0f32; rows * self.width]; 2 * self.layers], gpu: None }
    }

    fn try_kv(&self, rows: usize) -> Result<Kv, String> {
        if let Some(cuda) = &self.cuda {
            let gpu = GpuKv::new(cuda.clone(), rows, self.layers, self.heads, self.width / self.heads)?;
            return Ok(Kv { rows: gpu.cap, width: self.width, bufs: Vec::new(), gpu: Some(gpu) });
        }
        Ok(Kv { rows, width: self.width, bufs: vec![vec![0f32; rows * self.width]; 2 * self.layers], gpu: None })
    }

    /// One decoder pass over `ids` at positions pos..; writes their keys and values into `kv` (which must have room)
    /// and returns the logits of the rows from `from` on, one row of `vocab` per id.
    pub fn run(&self, ids: &[u32], audio: Option<&Tensor<f32>>, kv: &mut Kv, pos: usize, from: usize,
               stop: Option<&Arc<RunOptions>>) -> Result<Vec<f32>, String> {
        let n = ids.len();
        let keep = self.cache_rows.unwrap_or(pos.max(1));
        let end = pos.checked_add(n).ok_or("decoder position overflow")?;
        if from > n || pos > kv.rows || kv.width != self.width {
            return Err("invalid decoder cache range or width".into());
        }
        if self.cache_rows.is_some_and(|limit| end > limit) {
            return Err(format!("decoder cache limited to {keep} tokens; shorten the recording or context"));
        }
        if let (Some(cuda), Some(gpu_kv)) = (self.cuda.as_ref(), kv.gpu.as_mut()) {
            if !Arc::ptr_eq(cuda, &gpu_kv.cuda) || gpu_kv.bufs.len() != 2 * self.layers {
                return Err("CUDA KV belongs to another decoder".into());
            }
            let logits = self.run_cuda(cuda, ids, audio, gpu_kv, pos, keep, from, stop)?;
            kv.rows = gpu_kv.cap;
            return Ok(logits);
        }
        if kv.gpu.is_some() || kv.bufs.len() != 2 * self.layers {
            return Err("incompatible decoder cache".into());
        }
        kv.room(if pos == 0 { n } else { keep.max(end) }, pos)?;
        let e = |e: ort::Error| e.to_string();
        let audio = audio.unwrap_or(&self.empty_audio);
        let ints = |shape: Vec<usize>, v: Vec<i64>| Tensor::from_array((shape, v)).map_err(e);
        let mut inputs: Inputs = vec![
            ("input_ids".into(), ints(vec![1, n], ids.iter().map(|&i| i as i64).collect())?.into()),
            ("audio_features".into(), audio.into()),
            ("attention_mask".into(), ints(vec![1, n], vec![1; n])?.into()),
            ("cache_position".into(), ints(vec![n], (pos..pos + n).map(|p| p as i64).collect())?.into()),
        ];
        // Some exports have a fixed 1024-row cache. For prompt prefill all
        // layers can read the same zeros, keeping the saved prompt compact.
        let empty = if pos == 0 { vec![0f32; keep * self.width] } else { vec![] };
        let (heads, dim) = (self.heads, self.width / self.heads);
        inputs.reserve(2 * self.layers);
        let mut names = Vec::with_capacity(2 * self.layers);
        for (slot, buf) in kv.bufs.iter().enumerate() {
            let prefix: &[f32] = if pos == 0 { &empty } else { &buf[..keep * self.width] };
            let t = ort::value::TensorRef::from_array_view(([1usize, keep, heads, dim], prefix)).map_err(e)?;
            let (kind, i) = (["key", "value"][slot % 2], slot / 2);
            inputs.push((format!("cache_{kind}_{i}").into(), t.into()));
            names.push(format!("{kind}_delta_{i}"));
        }
        let vocab = self.vocab;
        // Retain the ORT outputs until the input views are released. Copy
        // each delta directly to its destination, without per-layer staging.
        let (logits, deltas) = self.decoder.run(inputs, stop, |out| {
            let mut deltas: Vec<Tensor<f32>> = Vec::with_capacity(names.len());
            for name in names {
                deltas.push(out.remove(&name).ok_or_else(|| format!("missing {name}"))?.downcast().map_err(e)?);
            }
            let (_, all) = floats(out, "logits")?;
            Ok((all.get(from * vocab..n * vocab).ok_or("short decoder logits")?.to_vec(), deltas))
        })?;
        for (buf, delta) in kv.bufs.iter_mut().zip(deltas) {
            let (_, data) = delta.try_extract_tensor::<f32>().map_err(e)?;
            let dest = &mut buf[pos * self.width..(pos + n) * self.width];
            dest.copy_from_slice(data.get(..dest.len()).ok_or("short decoder cache delta")?);
        }
        Ok(logits)
    }

    fn run_cuda(&self, cuda: &CudaState, ids: &[u32], audio: Option<&Tensor<f32>>, gpu_kv: &mut GpuKv,
                pos: usize, keep: usize, from: usize, stop: Option<&Arc<RunOptions>>) -> Result<Vec<f32>, String> {
        let n = ids.len();
        if pos == 0 {
            gpu_kv.room(n, 0)?;
        } else {
            gpu_kv.room(keep.max(pos + n), pos)?;
        }
        let e = |e: ort::Error| e.to_string();
        let ints = |shape: Vec<usize>, v: Vec<i64>| Tensor::from_array((shape, v)).map_err(e);
        let input_ids = ints(vec![1, n], ids.iter().map(|&i| i as i64).collect())?;
        let attention_mask = ints(vec![1, n], vec![1; n])?;
        let cache_position = ints(vec![n], (pos..pos + n).map(|p| p as i64).collect())?;
        if let Some(a) = audio {
            if a.memory_info().allocation_device() == AllocationDevice::CUDA {
                cuda.audio_gpu_hits.fetch_add(1, Ordering::Relaxed);
            }
        }
        let audio = audio.unwrap_or(&cuda.empty_audio);

        let (heads, dim) = (self.heads, self.width / self.heads);
        let kv_shape = Shape::new([1i64, keep as i64, heads as i64, dim as i64]);

        let mut binding = cuda.binding.lock().unwrap_or_else(|p| p.into_inner());
        let mut zero_guard = if pos == 0 {
            let mut zg = cuda.zero_kv.lock().unwrap_or_else(|p| p.into_inner());
            if zg.0 < keep {
                let grown = cuda.alloc_zero_kv(keep, heads, dim)?;
                cuda.sync()?;
                *zg = (keep, grown);
            }
            Some(zg)
        } else {
            None
        };

        // Keep raw CUDA tensor views alive strictly longer than `clear` (drop order is LIFO).
        let mut views: Vec<TensorRefMut<'_, f32>> = Vec::with_capacity(if pos == 0 { 1 } else { 2 * self.layers });
        if let Some(zg) = zero_guard.as_mut() {
            let ptr = zg.1.data_ptr_mut();
            let view = unsafe { TensorRefMut::<f32>::from_raw(cuda.cuda_mem.clone(), ptr, kv_shape) }.map_err(e)?;
            views.push(view);
        } else {
            for buf in &mut gpu_kv.bufs {
                let ptr = buf.data_ptr_mut();
                let view = unsafe { TensorRefMut::<f32>::from_raw(cuda.cuda_mem.clone(), ptr, kv_shape.clone()) }.map_err(e)?;
                views.push(view);
            }
        }

        let clear = ClearBinding(&mut binding);
        clear.0.bind_input("input_ids", &input_ids).map_err(e)?;
        clear.0.bind_input("audio_features", audio).map_err(e)?;
        clear.0.bind_input("attention_mask", &attention_mask).map_err(e)?;
        clear.0.bind_input("cache_position", &cache_position).map_err(e)?;
        for (slot, name) in cuda.cache_in_names.iter().enumerate() {
            let view = if pos == 0 { &views[0] } else { &views[slot] };
            unsafe { bind_input_raw(clear.0, name, view) }?;
        }
        clear.0.bind_output_to_device("logits", &cuda.cuda_mem).map_err(e)?;
        for name in &cuda.delta_out_names {
            clear.0.bind_output_to_device(name, &cuda.cuda_mem).map_err(e)?;
        }

        let vocab = self.vocab;
        let width = self.width;
        let elem_bytes = size_of::<f32>();
        let delta_bytes = n * width * elem_bytes;
        let dst_offset = pos * width * elem_bytes;

        self.decoder.run_binding(clear.0, stop, |out| {
            clear.0.synchronize_outputs().map_err(e)?;
            cuda.decode_steps.fetch_add(1, Ordering::Relaxed);
            let mut held_deltas: Vec<Tensor<f32>> = Vec::with_capacity(cuda.delta_out_names.len());
            for (slot, name) in cuda.delta_out_names.iter().enumerate() {
                let delta: Tensor<f32> = out.remove(name).ok_or_else(|| format!("missing {name}"))?
                    .downcast().map_err(e)?;
                let got_elems: usize = delta.shape().iter().map(|&d| d as usize).product();
                if got_elems < n * width {
                    return Err("short decoder cache delta".into());
                }
                let dst = unsafe { (gpu_kv.bufs[slot].data_ptr_mut() as *mut u8).add(dst_offset) as *mut c_void };
                let src = delta.data_ptr();
                if delta.memory_info().allocation_device() == AllocationDevice::CUDA {
                    cuda.memcpy(dst, src, delta_bytes, CUDA_MEMCPY_D2D, "cudaMemcpy(D2D delta)")?;
                    cuda.kv_d2d_copies.fetch_add(1, Ordering::Relaxed);
                    cuda.kv_d2d_bytes.fetch_add(delta_bytes as u64, Ordering::Relaxed);
                } else {
                    cuda.memcpy(dst, src, delta_bytes, CUDA_MEMCPY_H2D, "cudaMemcpy(H2D delta)")?;
                    cuda.kv_h2d_fallbacks.fetch_add(1, Ordering::Relaxed);
                }
                held_deltas.push(delta);
            }
            let want_elems = n.saturating_sub(from) * vocab;
            let mut synced_by_d2h = false;
            let logits = if want_elems == 0 {
                Vec::new()
            } else {
                let tensor: Tensor<f32> = out.remove("logits").ok_or("no output logits")?
                    .downcast().map_err(e)?;
                let got_elems: usize = tensor.shape().iter().map(|&d| d as usize).product();
                if got_elems < n * vocab {
                    return Err("short decoder logits".into());
                }
                if tensor.memory_info().allocation_device() == AllocationDevice::CUDA {
                    let mut host = vec![0f32; want_elems];
                    let bytes = want_elems * elem_bytes;
                    let src = unsafe { (tensor.data_ptr() as *const u8).add(from * vocab * elem_bytes) as *const c_void };
                    cuda.memcpy(host.as_mut_ptr() as *mut c_void, src, bytes, CUDA_MEMCPY_D2H, "cudaMemcpy(D2H logits)")?;
                    cuda.logits_d2h_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                    synced_by_d2h = true;
                    host
                } else {
                    let (_, all) = tensor.try_extract_tensor::<f32>().map_err(e)?;
                    all.get(from * vocab..n * vocab).ok_or("short decoder logits")?.to_vec()
                }
            };
            // Ensure async D2D delta writes complete before releasing ORT's bound output buffers.
            // A blocking D2H cudaMemcpy on the default stream already synchronizes prior D2D copies.
            if !synced_by_d2h {
                cuda.sync()?;
            }
            drop(held_deltas);
            Ok(logits)
        })
    }

    /// The prompt up to the first audio token for this context, prefilled: its length and its keys and values.
    pub fn prompt(&self, context: &str) -> Result<(usize, Arc<Kv>), String> {
        if let Some((_, n, kv)) = self.prompts.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|(c, _, _)| c == context) {
            return Ok((*n, kv.clone()));
        }
        let t = self.tokens;
        let ids: Vec<u32> = [vec![t.im_start], self.ids(&format!("system\n{context}")), vec![t.im_end],
                             self.ids("\n"), vec![t.im_start], self.ids("user\n"), vec![t.audio_start]].concat();
        if self.cache_rows.is_some_and(|limit| ids.len() >= limit) {
            return Err("context too long for the decoder cache".into());
        }
        let mut kv = self.try_kv(ids.len())?;
        self.run(&ids, None, &mut kv, 0, ids.len(), None)?;
        let kv = Arc::new(kv);
        let mut kept = self.prompts.lock().unwrap_or_else(|p| p.into_inner());
        if kept.len() >= PROMPTS {
            kept.remove(0);
        }
        kept.push((context.to_string(), ids.len(), kv.clone()));
        Ok((ids.len(), kv))
    }
}

/// What a decode carries over to the next one.
struct State {
    kv: Kv,
    raw: Vec<Vec<f64>>,                 // each final block's log-mel before the floor, frame by frame
    convs: Vec<(f64, Vec<f32>)>,        // each final block's front-end output and its floor
    draft: Vec<u32>,
}

/// One turn's audio and what has been decoded of it. `add` may be called while a decode runs on another thread; a
/// decode reads the audio as it stood when it began.
pub struct Spoken {
    model: Arc<Qwen3Asr>,
    pcm: Mutex<Vec<u8>>,
    decoded: AtomicUsize,                // samples the last decode began with
    interval: AtomicUsize,
    prompt_len: usize,
    answer: Vec<u32>,
    words: Vec<String>,
    hot: Vec<(String, Vec<u32>)>,
    voided: AtomicU64,                   // decodes up to this number are not wanted any more (cancel)
    running: Mutex<Option<(u64, Arc<RunOptions>)>>,
    state: Mutex<State>,
}

/// The number of a decode nobody cancels.
pub const KEPT: u64 = u64::MAX;

impl Spoken {
    pub fn new(model: Arc<Qwen3Asr>, context: &str, language: &str) -> Result<Spoken, String> {
        let (prompt_len, prefix) = model.prompt(context)?;
        let mut kv = model.try_kv(model.cache_rows.unwrap_or(prompt_len + 256))?;
        kv.copy_prefix_from(&prefix, prompt_len)?;
        let t = model.tokens;
        let mut answer = [vec![t.audio_end, t.im_end], model.ids("\n"), vec![t.im_start], model.ids("assistant\n")]
            .concat();
        if !language.is_empty() {
            answer.extend(model.ids(&format!("language {language}")));
            answer.push(t.asr_text);
        }
        let words = hotwords(context);
        let hot = model.spellings(&words);
        Ok(Spoken {
            prompt_len, answer, words, hot,
            pcm: Mutex::new(Vec::new()),
            decoded: AtomicUsize::new(0),
            interval: AtomicUsize::new((STEP * SR as f64) as usize),
            voided: AtomicU64::new(0),
            running: Mutex::new(None),
            state: Mutex::new(State { kv, raw: Vec::new(), convs: Vec::new(), draft: Vec::new() }),
            model,
        })
    }

    /// Add 16 kHz mono 16-bit little-endian audio (bounded to MAX_PCM to prevent unbounded growth).
    pub fn add(&self, pcm: &[u8]) {
        let mut all = self.pcm.lock().unwrap_or_else(|p| p.into_inner());
        let left = crate::gateway::MAX_PCM.saturating_sub(all.len());
        if left > 0 {
            let take = pcm.len().min(left) & !1;
            all.extend_from_slice(&pcm[..take]);
        }
    }

    pub fn samples(&self) -> usize {
        self.pcm.lock().unwrap_or_else(|p| p.into_inner()).len() / 2
    }

    /// Whether a partial decode would see enough new audio.
    pub fn due(&self) -> bool {
        let n = self.samples();
        n as f64 >= FIRST * SR as f64 && n.saturating_sub(self.decoded.load(Ordering::SeqCst)) >= self.interval.load(Ordering::SeqCst)
    }

    /// End decode number `n`, running or yet to begin: it fails with Cancelled. The ones after it go on.
    pub fn cancel(&self, n: u64) {
        self.voided.fetch_max(n, Ordering::SeqCst);
        if let Some((_, stop)) = self.running.lock().unwrap_or_else(|p| p.into_inner()).as_ref().filter(|(k, _)| *k <= n) {
            let _ = stop.terminate();
        }
    }

    fn voided(&self, n: u64) -> bool {
        self.voided.load(Ordering::SeqCst) >= n
    }

    fn check_cancelled(&self, n: u64) -> Result<(), String> {
        if self.voided(n) { Err("cancelled".into()) } else { Ok(()) }
    }

    /// The last decode's tokens and the samples it began with (a caller that abandons a decode puts them back).
    pub fn draft(&self) -> (Vec<u32>, usize) {
        (self.state.lock().unwrap_or_else(|p| p.into_inner()).draft.clone(), self.decoded.load(Ordering::SeqCst))
    }

    pub fn restore(&self, draft: Vec<u32>, decoded: usize) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).draft = draft;
        self.decoded.store(decoded, Ordering::SeqCst);
    }

    /// Decode the audio so far, as the final reads it when `last`; the text. `n`, its number among this utterance's
    /// decodes, counted up from 1 (cancel), or KEPT. One runs at a time: the next waits for the one before to end.
    pub fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        if self.voided(n) {
            return Err(Failed::Cancelled);
        }
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let stop = Arc::new(RunOptions::new().map_err(|e| e.to_string())?);
        *self.running.lock().unwrap_or_else(|p| p.into_inner()) = Some((n, stop.clone()));
        if self.voided(n) {                      // asked after `running` is set: a cancel meanwhile found one or the other
            return Err(Failed::Cancelled);
        }
        let x: Vec<f32> = self.pcm.lock().unwrap_or_else(|p| p.into_inner()).as_chunks::<2>().0.iter()
            .map(|&b| i16::from_le_bytes(b) as f32 / 32768.0).collect();
        self.decoded.store(x.len(), Ordering::SeqCst);
        if x.len() < N_FFT {
            return Ok(if last { self.model.text(&st.draft) } else { String::new() });
        }
        self.decoding(n, &mut st, &x, last, &stop)
            .map_err(|e| if self.voided(n) { Failed::Cancelled } else { Failed::Error(e) })
    }

    fn decoding(&self, n: u64, st: &mut State, x: &[f32], last: bool, stop: &Arc<RunOptions>) -> Result<String, String> {
        let m = &*self.model;
        let began = Instant::now();
        self.check_cancelled(n)?;
        let (audio, encoded) = self.audio(n, st, x, stop)?;
        self.check_cancelled(n)?;
        let decoded = Instant::now();
        let tokens = audio.shape()[1] as usize;
        let most = (16 + (12.0 * x.len() as f64 / SR as f64) as usize).min(MAX_DECODE_TOKENS);
        let ids: Vec<u32> = std::iter::repeat_n(m.tokens.audio_pad, tokens).chain(self.answer.iter().copied())
            .collect();
        let start = self.prompt_len;
        let at = start + ids.len();              // the position of the transcript's first token
        if m.cache_rows.is_none() {
            st.kv.room(at + st.draft.len().max(most) + 8, start)?;
        }
        // A previous partial can occupy more cache than is left after new audio.
        let draft_limit = m.cache_rows.map_or(most, |rows| rows.saturating_sub(at).min(most));
        let draft = &st.draft[..st.draft.len().min(draft_limit)];
        let fixed = if last || (x.len() as f64) < UNFIXED * SR as f64 {
            0
        } else {
            m.tok.whole(draft, draft.len().saturating_sub(ROLLBACK))
        };
        // rows[k] scores token k; the draft goes in a batch of its own: beside the audio's its scores are coarser still
        // (settled)
        let mut rows = vec![m.run(&ids, Some(&audio), &mut st.kv, start, ids.len() - 1, Some(stop))?];
        self.check_cancelled(n)?;
        if !draft.is_empty() {
            rows.extend(m.run(draft, None, &mut st.kv, at, 0, Some(stop))?.chunks(m.vocab).map(<[f32]>::to_vec));
            self.check_cancelled(n)?;
        }
        let mut alone = |k: usize| {
            self.check_cancelled(n)?;
            m.run(&[draft[k - 1]], None, &mut st.kv, at + k - 1, 0, Some(stop))
        };
        let kept = settled(draft, &mut rows, fixed, if last { Some(&mut alone) } else { None })?;
        let mut out: Vec<u32> = draft[..kept].to_vec();
        rows.truncate(kept + 1);
        let mut next = argmax(rows.last().ok_or("decoder returned no scores")?);
        let t = m.tokens;
        let rescore = last && !self.hot.is_empty();
        if !rescore { rows.clear(); }
        while next != t.im_end && next != t.eot && out.len() < most &&
            (self.words.len() < crate::words::ECHO || recited(&m.text(&out), &self.words).is_empty()) {
            self.check_cancelled(n)?;
            out.push(next);
            let row = m.run(&[next], None, &mut st.kv, at + out.len() - 1, 0, Some(stop))?;
            next = argmax(&row);
            if rescore { rows.push(row); }
        }
        self.check_cancelled(n)?;
        let text = m.text(&out);
        let cut = recited(&text, &self.words);
        let mut tail = String::new();
        if let (Some(first), Some(end)) = (cut.first(), cut.last()) {
            // the context recited: the tokens before it stay, the rest goes
            let mut kept = out.len();
            while kept > 0 && m.text(&out[..kept]).len() > first.0 {
                kept -= 1;
            }
            if last {
                tail = text[end.1..].to_string();
            }
            out.truncate(kept);
            rows.truncate(kept + 1);
        }
        if rescore {
            out = self.hotwords(n, st, out, &rows, at, stop)?;
        }
        let text = if !cut.is_empty() { unrecited(&(m.text(&out) + &tail), &self.words) }
                   else if rescore { m.text(&out) } else { text };
        st.draft = out;
        if m.metrics {
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
            let end = Instant::now();
            eprintln!("ASR last={last} conv_ms={:.2} enc_ms={:.2} dec_ms={:.2} total_ms={:.2}",
                      ms(encoded - began), ms(decoded - encoded), ms(end - decoded), ms(end - began));
        }
        if !last {
            let elapsed = began.elapsed().as_secs_f64();
            self.interval.store((partial_interval(elapsed) * SR as f64) as usize, Ordering::SeqCst);
        }
        Ok(if last { crate::words::polished(&text, &self.words) } else { text })
    }

    /// Encoded audio and the instant the frontend (including mel extraction) finished.
    fn audio(&self, n: u64, st: &mut State, x: &[f32], stop: &Arc<RunOptions>) -> Result<(Tensor<f32>, Instant), String> {
        let m = &*self.model;
        for c in st.raw.len()..final_blocks(x.len()) {
            self.check_cancelled(n)?;
            st.raw.push(m.mel.frames(x, c * BLOCK, (c + 1) * BLOCK));
        }
        self.check_cancelled(n)?;
        let whole = st.raw.len() * BLOCK;
        let frames = Mel::count(x.len());
        let tail = if frames > whole { m.mel.frames(x, whole, frames) } else { Vec::new() };
        let top = st.raw.iter().chain(std::iter::once(&tail)).flatten().fold(f64::NEG_INFINITY, |a, &b| a.max(b));
        let floor = top - 8.0;
        let front = |raw: &[f64]| -> Result<Vec<f32>, String> {
            self.check_cancelled(n)?;
            let count = raw.len() / BINS;
            let feats: Vec<f32> = raw.iter().map(|&v| ((v.max(floor) + 4.0) / 4.0) as f32).collect();
            let t = Tensor::from_array((vec![1usize, count, BINS], feats)).map_err(|e| e.to_string())?;
            m.conv.run(vec![("input_features".into(), t.into())], Some(stop), |out| {
                let (shape, data) = floats(out, "conv_output")?;
                Ok(data[..conv_tokens(count) * shape[2]].to_vec())
            })
        };
        let mut parts = Vec::with_capacity(conv_tokens(frames) * m.wide);
        for c in 0..st.raw.len() {
            self.check_cancelled(n)?;
            let raw = &st.raw[c];
            if c < st.convs.len() {
                let (was, _) = st.convs[c];
                let low = raw.iter().fold(f64::INFINITY, |a, &b| a.min(b));
                if was != floor && low < was.max(floor) {
                    st.convs[c].1 = front(raw)?;
                }
                st.convs[c].0 = floor;
            } else {
                let out = front(raw)?;
                st.convs.push((floor, out));
            }
            parts.extend_from_slice(&st.convs[c].1);
        }
        if !tail.is_empty() {
            parts.extend(front(&tail)?);
        }
        self.check_cancelled(n)?;
        let count = parts.len() / m.wide;
        let tokens = Tensor::from_array((vec![1usize, count, m.wide], parts)).map_err(|e| e.to_string())?;
        let mask = Tensor::from_array((vec![1usize, count], vec![true; count])).map_err(|e| e.to_string())?;
        let encoded = Instant::now();
        if let Some(cuda) = m.cuda.as_ref() {
            if let Some(enc_binding_mtx) = cuda.enc_binding.as_ref() {
                let e = |e: ort::Error| e.to_string();
                let mut binding = enc_binding_mtx.lock().unwrap_or_else(|p| p.into_inner());
                let clear = ClearBinding(&mut binding);
                clear.0.bind_input("input_features", &tokens).map_err(e)?;
                clear.0.bind_input("feature_attention_mask", &mask).map_err(e)?;
                clear.0.bind_output_to_device("audio_features", &cuda.cuda_mem).map_err(e)?;
                return m.encoder.run_binding(clear.0, Some(stop), |out| {
                    clear.0.synchronize_outputs().map_err(e)?;
                    let audio: Tensor<f32> = out.remove("audio_features").ok_or("no output audio_features")?
                        .downcast().map_err(e)?;
                    if audio.shape().len() != 3 || audio.shape()[2] != m.empty_audio.shape()[2] {
                        return Err("unexpected encoder audio_features shape".into());
                    }
                    Ok((audio, encoded))
                });
            }
        }
        let inputs: Inputs = vec![("input_features".into(), tokens.into()),
                                  ("feature_attention_mask".into(), mask.into())];
        m.encoder.run(inputs, Some(stop), |out| {
            let audio: Tensor<f32> = out.remove("audio_features").ok_or("no output audio_features")?
                .downcast().map_err(|e| e.to_string())?;
            if audio.shape().len() != 3 || audio.shape()[2] != m.empty_audio.shape()[2] {
                return Err("unexpected encoder audio_features shape".into());
            }
            Ok((audio, encoded))
        })
    }

    /// The transcript with hotwords put in where the model nearly wrote them, bounded by budget and cancellation.
    fn hotwords(&self, n: u64, st: &mut State, mut out: Vec<u32>, rows: &[Vec<f32>], at: usize, stop: &Arc<RunOptions>)
                -> Result<Vec<u32>, String> {
        let m = &*self.model;
        let selected = select_hotword_candidates(&out, rows, &self.hot);
        if selected.is_empty() {
            return Ok(out);
        }
        let known: Vec<String> = self.words.iter().map(|w| letters(w)).filter(|s| !s.is_empty()).collect();
        let mut scores_used = 0usize;
        for (k, word_indices) in selected {
            self.check_cancelled(n)?;
            if scores_used + 2 > HOT_MAX_SCORES {
                break;
            }
            let written = letters(&m.text(&out));
            let mut alts: Vec<(Vec<u32>, f64)> = Vec::new();
            for idx in word_indices {
                self.check_cancelled(n)?;
                let (word, h) = (&self.hot[idx].0, self.hot[idx].1.as_slice());
                let sounds_n = sounds(word);
                let end = (k + 1..=out.len()).find(|&j| sounds(&m.text(&out[k..j])) >= sounds_n).unwrap_or(out.len());
                let mut ends = vec![end - 1, end, end + 1];
                ends.dedup();
                for j in ends {
                    if !(k < j && j <= out.len()) {
                        continue;
                    }
                    let alt: Vec<u32> = out[..k].iter().chain(h).chain(&out[j..]).copied().collect();
                    if m.cache_rows.is_some_and(|limit| at + alt.len() > limit) { continue; }
                    if alts.iter().any(|(a, _)| *a == alt) || letters(&m.text(&alt)) == written {
                        continue;
                    }
                    let replaced = letters(&m.text(&out[k..j]));
                    // A short app name embedded in a longer Latin word is not a hit.
                    // Preserve complete hotwords and don't replace punctuation with speech.
                    if replaced.is_empty() { continue; }
                    let bonus = if known.iter().any(|w| replaced == *w ||
                        (!w.is_ascii() && replaced.contains(w.as_str()))) { 0.0 } else { HOT_BONUS };
                    alts.push((alt, bonus));
                }
            }
            if alts.is_empty() {
                continue;
            }
            let mut best = self.score(n, st, &rows[k], &out[k..], at + k, stop)?;
            scores_used += 1;
            let mut chosen = None;
            for (alt, bonus) in alts {
                self.check_cancelled(n)?;
                if scores_used >= HOT_MAX_SCORES {
                    break;
                }
                let score = self.score(n, st, &rows[k], &alt[k..], at + k, stop)? + bonus;
                scores_used += 1;
                if score > best {
                    best = score;
                    chosen = Some(alt);
                }
            }
            if let Some(alt) = chosen {
                out = alt;
            }
        }
        Ok(out)
    }

    /// The log-probability of `seq` written from position `pos` on and then ended; `first` is the row of logits that
    /// scores its first token.
    fn score(&self, n: u64, st: &mut State, first: &[f32], seq: &[u32], pos: usize, stop: &Arc<RunOptions>)
             -> Result<f64, String> {
        self.check_cancelled(n)?;
        let m = &*self.model;
        st.kv.room(pos + seq.len(), pos)?;
        let r = m.run(seq, None, &mut st.kv, pos, 0, Some(stop))?;
        let rows: Vec<&[f32]> = r.chunks(m.vocab).collect();
        let mut s = logp(first, seq[0]);
        for i in 0..seq.len() - 1 {
            s += logp(rows[i], seq[i + 1]);
        }
        let last = rows[seq.len() - 1];
        let t = m.tokens;
        let (a, b) = (last[t.im_end as usize] as f64, last[t.eot as usize] as f64);
        let top = a.max(b);
        Ok(top + ((a - top).exp() + (b - top).exp()).ln() - total(last))
            .map(|ended| s + ended)
    }
}
