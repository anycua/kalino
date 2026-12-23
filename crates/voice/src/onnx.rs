//! ONNX Runtime, loaded from its library at run time (ORT_DYLIB_PATH's, or the one the install has: library()), and its
//! sessions set up as the core sets up the recognizer's: intra-op threads as asked, one inter-op thread, every graph
//! optimization (fewer where the library lacks a kernel for one: LEVELS), and no memory arena (it keeps what decoding
//! once took: 1.81 G after 12 utterances where 1.39 G is left without it, for about 13 ms more an utterance).

use ort::environment::Environment;
use ort::ep::CPU;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{RunOptions, Session, SessionInputValue, SessionOutputs};
use std::borrow::Cow;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::install;

pub type Inputs<'v> = Vec<(Cow<'static, str>, SessionInputValue<'v>)>;

/// The library's own builds report to Microsoft unless this is set before they load. Each program sets it first
/// thing, before it starts a thread: setting a variable while another thread reads the environment is undefined
/// behaviour on Linux and macOS, and the library is loaded on a thread of its own.
pub const SILENT: (&str, &str) = ("ORT_DISABLE_TELEMETRY", "1");

/// The library's file name on this system.
pub fn library_name() -> String {
    format!("{}onnxruntime{}", env::consts::DLL_PREFIX, env::consts::DLL_SUFFIX)
}

/// Where the library is: ORT_DYLIB_PATH, else beside this program (its own file, when it was started through a link),
/// else where the install keeps what goes with the program (install): in share/kalino beside the program's folder, as
/// kalino's wheel puts it, and on Windows in the environment uv keeps kalino in, whose program uv copied out. The
/// system is not searched for it by name: what it finds may be another version's (Windows has an old one of its own in
/// System32).
pub fn library() -> PathBuf {
    if let Some(p) = env::var_os("ORT_DYLIB_PATH").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    // a Mac names the program as it was started, link and all; Windows' names need no resolving (and resolved, they
    // take the \\?\ form)
    let exe = env::current_exe().ok().map(|e| if cfg!(unix) { e.canonicalize().unwrap_or(e) } else { e });
    let folder = exe.as_deref().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default();
    install::find(&library_name(), &folder, if cfg!(windows) { install::uv_tool() } else { None }.as_deref())
}

fn environment() -> Result<&'static Environment, String> {
    static ENV: OnceLock<Result<Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| {
        let lib = library();
        if !lib.is_file() {
            return Err(format!("ONNX Runtime is not there: {} (ORT_DYLIB_PATH names another place)", lib.display()));
        }
        let builder = ort::init_from(&lib).map_err(|e| format!("ONNX Runtime ({}): {e}", lib.display()))?;
        builder.with_name("kalino-voice").build().map_err(|e| e.to_string())
    }).as_ref().map_err(Clone::clone)
}

/// The library loaded: how it was built, and where it is.
pub fn loaded() -> Result<String, String> {
    environment().map(|_| format!("{} ({})", ort::info(), library().display()))
}

/// A session, run by one caller at a time, with its inputs' and outputs' names and shapes (-1 for a size the graph
/// leaves open).
pub struct Net {
    session: Mutex<Session>,
    pub inputs: Vec<(String, Vec<i64>)>,
    pub outputs: Vec<(String, Vec<i64>)>,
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
        let env = environment()?;
        let log = crate::models::data().join("onnx.log");
        let session = first_that_opens(path, FROM.load(Ordering::SeqCst), &log, &|level| {
            let session = || -> Result<Session, ort::Error> {
                Session::builder(env)?
                    .with_execution_providers([CPU::default().with_arena_allocator(false).build()])?
                    .with_intra_threads(threads)?
                    .with_inter_threads(1)?
                    .with_optimization_level(level)?
                    .with_memory_pattern(false)?
                    .commit_from_file(path)
            };
            session().map_err(Unopened::from)
        })?;
        let named = |o: &ort::value::Outlet| {
            (o.name().to_string(), o.dtype().tensor_shape().map(|s| s.iter().copied().collect()).unwrap_or_default())
        };
        let inputs = session.inputs().iter().map(named).collect();
        let outputs = session.outputs().iter().map(named).collect();
        Ok(Net { session: Mutex::new(session), inputs, outputs })
    }

    /// Run the session on these inputs and hand its outputs to `read`; `stop` ends the run early from elsewhere.
    pub fn run<T>(&self, inputs: Inputs<'_>, stop: Option<&Arc<RunOptions>>,
                  read: impl FnOnce(&SessionOutputs<'_>) -> Result<T, String>) -> Result<T, String> {
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let out = match stop {
            Some(ro) => session.run_with_options(inputs, &**ro),
            None => session.run(inputs),
        }.map_err(|e| e.to_string())?;
        read(&out)
    }

    /// The size the graph gives a dimension of an input or output, if it gives one.
    pub fn size(&self, name: &str, dim: usize) -> Option<usize> {
        let shape = self.inputs.iter().chain(&self.outputs).find(|(n, _)| n == name)?;
        shape.1.get(dim).filter(|&&d| d > 0).map(|&d| d as usize)
    }
}

/// A float tensor's shape and values among a run's outputs.
pub fn floats<'a>(out: &'a SessionOutputs<'_>, name: &str) -> Result<(Vec<usize>, &'a [f32]), String> {
    let value = out.get(name).ok_or_else(|| format!("no output {name}"))?;
    let (shape, data) = value.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok((shape.iter().map(|&d| d as usize).collect(), data))
}

#[cfg(test)]
#[path = "../../../tests/rust/voice/onnx_levels.rs"]
mod level_tests;
