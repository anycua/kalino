//! ONNX Runtime, loaded from its library at run time (ORT_DYLIB_PATH's, or the one the install has: library(); kalino's
//! wheel has it packed, unpacked into the cache at its first use: unpack()), and its sessions set up as the core sets
//! up the recognizer's: intra-op threads as asked, one inter-op thread, every graph optimization (fewer where the
//! library lacks a kernel for one: LEVELS), and no memory arena (it keeps what decoding once took: 1.81 G after 12
//! utterances where 1.39 G is left without it, for about 13 ms more an utterance).

use ort::environment::Environment;
use ort::ep::CPU;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{RunOptions, Session, SessionInputValue, SessionOutputs};
use ort::value::TensorElementType;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{install, models};

pub type Inputs<'v> = Vec<(Cow<'static, str>, SessionInputValue<'v>)>;

/// The library's own builds report to Microsoft unless this is set before they load. Each program sets it first
/// thing, before it starts a thread: setting a variable while another thread reads the environment is undefined
/// behaviour on Linux and macOS, and the library is loaded on a thread of its own.
pub const SILENT: (&str, &str) = ("ORT_DISABLE_TELEMETRY", "1");

/// The library's file name on this system.
pub fn library_name() -> String {
    format!("{}onnxruntime{}", env::consts::DLL_PREFIX, env::consts::DLL_SUFFIX)
}

/// The library as kalino's wheel carries it: xz-compressed, under its name and PACKED; beside it, under its name and
/// SUMMED, the SHA-256 of the library itself, a line as sha256sum writes it. The packaging makes the wheel with these
/// two names (its own PACKED and SUMMED, which a test holds to these).
pub const PACKED: &str = ".xz";
pub const SUMMED: &str = ".sha256";

/// How the install has the library: as it is, or packed (kalino's wheel), to be unpacked at its first use.
enum Kept {
    Plain(PathBuf),
    Packed(PathBuf),
}

/// Where the library is: ORT_DYLIB_PATH, else beside this program (its own file, when it was started through a link),
/// else where the install keeps what goes with the program (install): in share/kalino beside the program's folder, as
/// kalino's wheel puts it, and on Windows in the environment uv keeps kalino in, whose program uv copied out; in the
/// same places packed, where kalino's wheel has it. The system is not searched for it by name: what it finds may be
/// another version's (Windows has an old one of its own in System32).
fn kept() -> Kept {
    if let Some(p) = env::var_os("ORT_DYLIB_PATH").filter(|p| !p.is_empty()) {
        return Kept::Plain(PathBuf::from(p));
    }
    // a Mac names the program as it was started, link and all; Windows' names need no resolving (and resolved, they
    // take the \\?\ form)
    let exe = env::current_exe().ok().map(|e| if cfg!(unix) { e.canonicalize().unwrap_or(e) } else { e });
    let folder = exe.as_deref().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default();
    let tool = if cfg!(windows) { install::uv_tool() } else { None };
    let plain = install::find(&library_name(), &folder, tool.as_deref());
    if plain.is_file() {
        return Kept::Plain(plain);
    }
    let packed = install::find(&format!("{}{PACKED}", library_name()), &folder, tool.as_deref());
    if packed.is_file() { Kept::Packed(packed) } else { Kept::Plain(plain) }
}

/// Where the library is loaded from (kept): where the install has it, or, where it has it packed, where it is
/// unpacked to in the cache (unpacked_in).
pub fn library() -> PathBuf {
    match kept() {
        Kept::Plain(lib) => lib,
        Kept::Packed(xz) => summed(&xz).map(|sha| unpacked_in(&models::cache(), &sha)).unwrap_or(xz),
    }
}

/// Whether the install has the library, as it is or packed.
pub fn installed() -> bool {
    match kept() {
        Kept::Plain(lib) => lib.is_file(),
        Kept::Packed(_) => true,
    }
}

/// The SHA-256 the file beside the packed library `xz` gives the library: its first word, in lower case.
fn summed(xz: &Path) -> Result<String, String> {
    let file = xz.with_file_name(format!("{}{SUMMED}", library_name()));
    let said = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    said.split_whitespace().next().filter(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase).ok_or_else(|| format!("{}: no SHA-256 in it", file.display()))
}

/// Where the library whose SHA-256 is `sha` goes in the cache `cache`: a folder of this version's (the release's,
/// crate::VERSION) and of that SHA-256.
pub fn unpacked_in(cache: &Path, sha: &str) -> PathBuf {
    cache.join("onnxruntime").join(crate::VERSION).join(sha).join(library_name())
}

/// The packed library `xz` unpacked into the cache `cache` (unpacked_in), where a later start finds it, checked
/// (whole). The first start unpacks it into a file of its own in that folder, checks it against the SHA-256 beside
/// `xz`, and renames it into place whole, so a start finds all of the library there or none of it; one there that is
/// not whole (cut short, or changed since) is replaced so, once the new one is checked. Two first starts at once each
/// write their own: the second rename puts the same bytes where the first did (a start that loaded the first's keeps
/// it), or, on Windows, which replaces no library a process has loaded, fails, and the one there is taken.
pub fn unpack(xz: &Path, cache: &Path) -> Result<PathBuf, String> {
    let sha = summed(xz)?;
    let lib = unpacked_in(cache, &sha);
    if whole(&lib, &sha) {
        return Ok(lib);
    }
    let folder = lib.parent().unwrap_or(cache).to_path_buf();
    let unwritable = |e: io::Error| format!("ONNX Runtime cannot be unpacked into {} ({e}): skyvox keeps it there from \
                                             its first start on. Let skyvox write there, or name another folder in \
                                             XDG_CACHE_HOME.", folder.display());
    fs::create_dir_all(&folder).map_err(unwritable)?;
    let mut data = Vec::new();
    fs::File::open(xz).and_then(|f| xz4rust::XzReader::new(f).read_to_end(&mut data))
        .map_err(|e| format!("{}: {e}", xz.display()))?;
    let got = models::hex(&Sha256::digest(&data));
    if got != sha {
        return Err(format!("{}: unpacked, the library's SHA-256 is {got}, not the {sha} beside it", xz.display()));
    }
    static PARTS: AtomicUsize = AtomicUsize::new(0);         // this process's, each of its own
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let part = folder.join(format!("{}.{}-{}-{nanos}.part", library_name(), std::process::id(),
                                   PARTS.fetch_add(1, Ordering::SeqCst)));
    let written = OpenOptions::new().write(true).create_new(true).open(&part)
        .and_then(|mut f| f.write_all(&data).and_then(|()| f.sync_all()));
    let moved = written.and_then(|()| {
        let mut tries = 0;
        loop {
            match fs::rename(&part, &lib) {
                // a virus scanner may hold a new file a moment on Windows
                Err(_) if cfg!(windows) && tries < 5 && !whole(&lib, &sha) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
                done => return done,
            }
        }
    });
    match moved {
        Ok(()) => Ok(lib),
        Err(_) if whole(&lib, &sha) => {
            let _ = fs::remove_file(&part);
            Ok(lib)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(unwritable(e))
        }
    }
}

/// Whether the library at `lib` is there whole: its SHA-256 the one the wheel gives it. It is read whole at every start
/// that loads it, on the thread that loads the ears (16 MB on Linux, 22 MB on Windows: 40 ms for 22 MB, as measured
/// with this crate's SHA-256 on an ARM machine, beside some 4 s the ears take to load); a check by size and time would
/// save that and miss a library changed in place.
fn whole(lib: &Path, sha: &str) -> bool {
    lib.is_file() && models::sha256(lib).is_ok_and(|got| got == sha)
}

/// The library, ready to load: where library() says, unpacked there first when the install has it packed and no start
/// has unpacked it yet.
fn ready() -> Result<PathBuf, String> {
    match kept() {
        Kept::Plain(lib) if lib.is_file() => Ok(lib),
        Kept::Plain(lib) => Err(format!("ONNX Runtime is not there: {} (ORT_DYLIB_PATH names another place)",
                                        lib.display())),
        Kept::Packed(xz) => unpack(&xz, &models::cache()),
    }
}

pub fn environment() -> Result<&'static Environment, String> {
    static ENV: OnceLock<Result<Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| {
        let lib = ready()?;
        let builder = ort::init_from(&lib).map_err(|e| format!("ONNX Runtime ({}): {e}", lib.display()))?;
        builder.with_name("skyvox-voice").build().map_err(|e| e.to_string())
    }).as_ref().map_err(Clone::clone)
}

/// The library loaded: how it was built, and where it is.
pub fn loaded() -> Result<String, String> {
    environment().map(|_| format!("{} ({})", ort::info(), library().display()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionBackend {
    #[default]
    Cpu,
    DirectMl { device: i32 },
    Cuda { device: i32 },
}

impl std::str::FromStr for ExecutionBackend {
    type Err = String;
    fn from_str(name: &str) -> Result<Self, String> {
        Self::parse(name, 0)
    }
}

impl ExecutionBackend {
    pub fn parse(name: &str, device: i32) -> Result<Self, String> {
        if device < 0 { return Err("GPU id must be non-negative".into()); }
        match name {
            "cpu" => Ok(Self::Cpu),
            "directml" => Ok(Self::DirectMl { device }),
            "cuda" => Ok(Self::Cuda { device }),
            _ => Err(format!("unknown device {name:?}, expected cpu, directml or cuda")),
        }
    }

    fn provider(self) -> Result<ort::ep::ExecutionProviderDispatch, String> {
        match self {
            Self::Cpu => Ok(CPU::default().with_arena_allocator(false).build()),
            #[cfg(feature = "directml")]
            Self::DirectMl { device } => Ok(ort::ep::DirectML::default().with_device_id(device).build().error_on_failure()),
            #[cfg(feature = "cuda")]
            Self::Cuda { device } => Ok(ort::ep::CUDA::default().with_device_id(device).build().error_on_failure()),
            #[cfg(not(feature = "directml"))]
            Self::DirectMl { .. } => Err("compiled without feature directml".into()),
            #[cfg(not(feature = "cuda"))]
            Self::Cuda { .. } => Err("compiled without feature cuda".into()),
        }
    }
}

/// Element type of an ONNX tensor input or output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElemType {
    F32,
    I64,
    I32,
    Other,
}

impl ElemType {
    fn from_ort(ty: Option<TensorElementType>) -> Self {
        match ty {
            Some(TensorElementType::Float32) => Self::F32,
            Some(TensorElementType::Int64) => Self::I64,
            Some(TensorElementType::Int32) => Self::I32,
            _ => Self::Other,
        }
    }
}

/// Name, shape (-1 for dynamic dimensions), and element type of a session tensor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputSpec {
    pub name: String,
    pub shape: Vec<i64>,
    pub elem: ElemType,
}

/// A session, run by one caller at a time, with its inputs' and outputs' names and shapes (-1 for a size the graph
/// leaves open).
pub struct Net {
    backend: ExecutionBackend,
    session: Mutex<Session>,
    pub inputs: Vec<(String, Vec<i64>)>,
    pub outputs: Vec<(String, Vec<i64>)>,
    input_specs: Vec<InputSpec>,
    output_specs: Vec<InputSpec>,
}

/// The graph optimizations a session is opened with, the first whose kernels the library has: all of them; all but
/// the layout's (NCHWc and NHWC, on x86); the basic ones alone, which fuse nothing into an operator the graph does not
/// have. The reduced library keeps the kernels of the voice's models as their sessions optimize them on the machine
/// its list was taken on; another CPU may fuse them into an operator that list lacks.
pub const LEVELS: [(&str, GraphOptimizationLevel); 3] =
    [("all", GraphOptimizationLevel::All), ("extended", GraphOptimizationLevel::Level2),
     ("basic", GraphOptimizationLevel::Level1)];

/// Where in LEVELS sessions begin: at all, unless optimize_from said otherwise.
static FROM: AtomicUsize = AtomicUsize::new(0);

/// Sessions opened from now on begin at the LEVELS named `name` (for a comparison of the levels: kalino-hear bench).
pub fn optimize_from(name: &str) -> Result<(), String> {
    let at = LEVELS.iter().position(|(n, _)| *n == name)
        .ok_or_else(|| format!("{name}? the optimizations are {}", LEVELS.map(|(n, _)| n).join(", ")))?;
    FROM.store(at, Ordering::SeqCst);
    Ok(())
}

/// Why a session did not open: the library lacks a kernel for it at that level (ONNX Runtime's NotImplemented), or
/// anything else; what ONNX Runtime said.
#[derive(Debug)]
enum Unopened {
    Lacking(String),
    Other(String),
}

impl From<ort::Error> for Unopened {
    fn from(e: ort::Error) -> Unopened {
        if e.code() == ort::error::ErrorCode::NotImplemented {
            Unopened::Lacking(e.message().to_string())
        } else {
            Unopened::Other(e.to_string())
        }
    }
}

/// What `open` gives at the first of LEVELS (from `from` on) that the library has the kernels for: one it lacks some
/// for is passed over with a line in `log`; any other error is the session's.
fn first_that_opens<T>(path: &Path, from: usize, log: &Path,
                       open: &dyn Fn(GraphOptimizationLevel) -> Result<T, Unopened>) -> Result<T, String> {
    let mut lacked = String::new();
    for (i, (name, level)) in LEVELS.iter().enumerate().skip(from) {
        match open(*level) {
            Ok(got) => return Ok(got),
            Err(Unopened::Other(why)) => return Err(format!("{}: {why}", path.display())),
            Err(Unopened::Lacking(why)) => {
                let next = LEVELS.get(i + 1).map_or("none left".to_string(), |(n, _)| format!("trying {n}"));
                let line = format!("{} {}: ONNX Runtime has no kernel for it optimized at {name} ({why}); {next}\n",
                                   SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                                   path.display());
                let _ = fs::create_dir_all(log.parent().unwrap_or(Path::new(".")))
                    .and_then(|()| OpenOptions::new().create(true).append(true).open(log))
                    .and_then(|mut f| f.write_all(line.as_bytes()));
                lacked = why;
            }
        }
    }
    Err(format!("{}: {lacked}", path.display()))
}

impl Net {
    pub fn open(path: &Path, threads: usize) -> Result<Net, String> {
        Self::open_with(path, threads, ExecutionBackend::Cpu)
    }

    pub fn actual_backend(&self) -> &'static str {
        match self.backend {
            ExecutionBackend::Cpu => "cpu",
            ExecutionBackend::DirectMl { .. } => "directml",
            ExecutionBackend::Cuda { .. } => "cuda",
        }
    }

    pub fn open_with(path: &Path, threads: usize, backend: ExecutionBackend) -> Result<Net, String> {
        let env = environment()?;
        let log = crate::models::data().join("onnx.log");
        let open = |ep: ExecutionBackend| first_that_opens(path, FROM.load(Ordering::SeqCst), &log, &|level| {
            let provider = ep.provider().map_err(Unopened::Other)?;
            let session = || -> Result<Session, ort::Error> {
                Session::builder(env)?
                    .with_parallel_execution(false)?
                    .with_memory_pattern(false)?
                    .with_execution_providers([provider])?
                    .with_intra_threads(threads)?
                    .with_inter_threads(1)?
                    .with_optimization_level(level)?
                    .commit_from_file(path)
            };
            session().map_err(Unopened::from)
        });
        let (session, backend) = match open(backend) {
            Ok(session) => (session, backend),
            Err(why) if backend != ExecutionBackend::Cpu => {
                let line = format!("{backend:?} failed, falling back to CPU: {why}");
                eprintln!("{line}");
                let _ = fs::create_dir_all(crate::models::data())
                    .and_then(|_| OpenOptions::new().create(true).append(true).open(log.as_path()))
                    .and_then(|mut f| writeln!(f, "{line}"));
                (open(ExecutionBackend::Cpu)?, ExecutionBackend::Cpu)
            }
            Err(why) => return Err(why),
        };
        let spec = |o: &ort::value::Outlet| InputSpec {
            name: o.name().to_string(),
            shape: o.dtype().tensor_shape().map(|s| s.iter().copied().collect()).unwrap_or_default(),
            elem: ElemType::from_ort(o.dtype().tensor_type()),
        };
        let input_specs: Vec<InputSpec> = session.inputs().iter().map(spec).collect();
        let output_specs: Vec<InputSpec> = session.outputs().iter().map(spec).collect();
        let inputs = input_specs.iter().map(|s| (s.name.clone(), s.shape.clone())).collect();
        let outputs = output_specs.iter().map(|s| (s.name.clone(), s.shape.clone())).collect();
        Ok(Net { session: Mutex::new(session), inputs, outputs, input_specs, output_specs, backend })
    }

    /// Read a custom metadata value from the ONNX model's `custom_metadata_map`.
    pub fn meta(&self, key: &str) -> Result<Option<String>, String> {
        let session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let meta = session.metadata().map_err(|e| e.to_string())?;
        Ok(meta.custom(key))
    }

    /// Input tensor specifications (name, shape, element type) in graph order.
    pub fn input_types(&self) -> Vec<InputSpec> {
        self.input_specs.clone()
    }

    /// Output tensor specifications (name, shape, element type) in graph order.
    pub fn output_types(&self) -> Vec<InputSpec> {
        self.output_specs.clone()
    }

    /// Run the session on these inputs and hand its outputs to `read`; `stop` ends the run early from elsewhere.
    pub fn run<T>(&self, inputs: Inputs<'_>, stop: Option<&Arc<RunOptions>>,
                  read: impl FnOnce(&mut SessionOutputs<'_>) -> Result<T, String>) -> Result<T, String> {
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = match stop {
            Some(ro) => session.run_with_options(inputs, &**ro),
            None => session.run(inputs),
        }.map_err(|e| e.to_string())?;
        read(&mut out)
    }

    /// The size the graph gives a dimension of an input or output, if it gives one.
    pub fn size(&self, name: &str, dim: usize) -> Option<usize> {
        let shape = self.inputs.iter().chain(&self.outputs).find(|(n, _)| n == name)?;
        shape.1.get(dim).filter(|&&d| d > 0).map(|&d| d as usize)
    }

    /// CUDA device id when this session actually runs on the CUDA execution provider.
    pub fn cuda_device(&self) -> Option<i32> {
        match self.backend {
            ExecutionBackend::Cuda { device } => Some(device),
            _ => None,
        }
    }

    /// Create a CUDA device allocator tied to this session.
    pub fn create_cuda_allocator(&self) -> Result<ort::memory::Allocator, String> {
        let device = self.cuda_device().ok_or("session is not running on CUDA")?;
        let mem = ort::memory::MemoryInfo::new(
            ort::memory::AllocationDevice::CUDA,
            device,
            ort::memory::AllocatorType::Device,
            ort::memory::MemoryType::Default,
        ).map_err(|e| e.to_string())?;
        let session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        ort::memory::Allocator::new(&session, mem).map_err(|e| e.to_string())
    }

    /// Create an [`ort::session::IoBinding`] for device-resident inference on this session.
    pub fn create_binding(&self) -> Result<ort::session::IoBinding, String> {
        let session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        session.create_binding().map_err(|e| e.to_string())
    }

    /// Run this session using a prepared [`ort::session::IoBinding`]; `stop` ends the run early from elsewhere.
    pub fn run_binding<T>(&self, binding: &ort::session::IoBinding, stop: Option<&Arc<RunOptions>>,
                          read: impl FnOnce(&mut SessionOutputs<'_>) -> Result<T, String>) -> Result<T, String> {
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = match stop {
            Some(ro) => session.run_binding_with_options(binding, &**ro),
            None => session.run_binding(binding),
        }.map_err(|e| e.to_string())?;
        read(&mut out)
    }
}

/// Bind a raw tensor value directly via ORT's C API `BindInput`, bypassing `ort`'s defensive clone on borrowed
/// device views (such as `TensorRefMut::from_raw`).
///
/// # Safety
/// The caller must keep `value` and its backing device buffer alive and unmutated until `binding.clear_inputs()`
/// (or `binding.clear()`) is called after inference completes.
pub unsafe fn bind_input_raw<T: ort::value::ValueTypeMarker + ?Sized>(
    binding: &mut ort::session::IoBinding,
    name: &std::ffi::CStr,
    value: &ort::value::Value<T>,
) -> Result<(), String> {
    use ort::AsPointer;
    let status = (ort::api().BindInput)(binding.ptr().cast_mut(), name.as_ptr(), value.ptr());
    ort::Error::result_from_status(status).map_err(|e| e.to_string())
}

/// A float tensor's shape and values among a run's outputs.
pub fn floats<'a>(out: &'a SessionOutputs<'_>, name: &str) -> Result<(Vec<usize>, &'a [f32]), String> {
    let value = out.get(name).ok_or_else(|| format!("no output {name}"))?;
    let (shape, data) = value.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok((shape.iter().map(|&d| d as usize).collect(), data))
}

/// An int64 tensor's shape and values among a run's outputs.
pub fn i64s<'a>(out: &'a SessionOutputs<'_>, name: &str) -> Result<(Vec<usize>, &'a [i64]), String> {
    let value = out.get(name).ok_or_else(|| format!("no output {name}"))?;
    let (shape, data) = value.try_extract_tensor::<i64>().map_err(|e| e.to_string())?;
    Ok((shape.iter().map(|&d| d as usize).collect(), data))
}

/// An int32 tensor's shape and values among a run's outputs.
pub fn i32s<'a>(out: &'a SessionOutputs<'_>, name: &str) -> Result<(Vec<usize>, &'a [i32]), String> {
    let value = out.get(name).ok_or_else(|| format!("no output {name}"))?;
    let (shape, data) = value.try_extract_tensor::<i32>().map_err(|e| e.to_string())?;
    Ok((shape.iter().map(|&d| d as usize).collect(), data))
}

#[cfg(test)]
#[path = "../../../tests/rust/voice/onnx_levels.rs"]
mod level_tests;
