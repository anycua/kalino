//! The open models of the voice, as crates/voice/models.json names them: which files of which Hugging Face repo at
//! which revision, and how big, and where they are in Hugging Face's cache, laid out as huggingface_hub lays it out. A
//! file is checked by its SHA-256 once: its size and time go into the core's checked.json, so the 987 MB of the
//! recognizer are not read again at every start. Only what is in the cache is loaded: the program fetches the files
//! (the kalino program's hearing), through the proxy and with the certificates every request to a model goes by, so the
//! voice never reaches the network itself.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const MODELS: &str = include_str!("../models.json");

/// One model of MODELS: its repo, its revision and its files (name, size in bytes, SHA-256), and the rest of its entry.
pub struct Model {
    pub repo: String,
    pub revision: String,
    pub files: Vec<(String, u64, String)>,
    pub entry: Value,
}

pub fn model(key: &str) -> Model {
    let all: Value = serde_json::from_str(MODELS).expect("models.json");
    let entry = all[key].clone();
    let files = entry["files"].as_object().unwrap_or(&Map::new()).iter()
        .map(|(name, f)| (name.clone(), f["bytes"].as_u64().unwrap_or(0), f["sha256"].as_str().unwrap_or("").to_string()))
        .collect();
    Model {
        repo: entry["repo"].as_str().unwrap_or("").to_string(),
        revision: entry["revision"].as_str().unwrap_or("").to_string(),
        files,
        entry,
    }
}

fn home() -> PathBuf {
    env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default()
}

fn var(name: &str) -> Option<PathBuf> {
    env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The user's caches, where huggingface_hub keeps its own too: XDG_CACHE_HOME, else .cache in the home folder.
fn caches() -> PathBuf {
    var("XDG_CACHE_HOME").unwrap_or_else(|| home().join(".cache"))
}

/// Hugging Face's cache of repos, found as huggingface_hub finds it.
pub fn hub() -> PathBuf {
    if let Some(p) = var("HF_HUB_CACHE").or_else(|| var("HUGGINGFACE_HUB_CACHE")) {
        return p;
    }
    var("HF_HOME").unwrap_or_else(|| caches().join("huggingface")).join("hub")
}

/// The core's folder for what it keeps (data() in crates/base/src/places.rs).
pub fn data() -> PathBuf {
    var("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local").join("share")).join("kalino")
}

/// The voice's folder for what it can make again: ONNX Runtime's library unpacked from the wheel's (onnx::unpack).
pub fn cache() -> PathBuf {
    caches().join("kalino")
}

impl Model {
    /// Where a file of this model goes in the cache: the name huggingface_hub gives it, there or not.
    pub fn snapshot(&self, name: &str) -> PathBuf {
        hub().join(format!("models--{}", self.repo.replace('/', "--"))).join("snapshots").join(&self.revision).join(name)
    }

    /// Where a file of this model is in the cache, if it is there.
    pub fn cached(&self, name: &str) -> Option<PathBuf> {
        let path = self.snapshot(name);
        path.is_file().then_some(path)
    }

    pub fn downloaded(&self) -> bool {
        self.files.iter().all(|(name, ..)| self.cached(name).is_some())
    }

    /// A file's size and SHA-256.
    fn spec(&self, name: &str) -> Result<(u64, &str), String> {
        self.files.iter().find(|(n, ..)| n == name).map(|(_, bytes, sha)| (*bytes, sha.as_str()))
            .ok_or_else(|| format!("{} has no file {name}", self.repo))
    }

    /// A word on a file of this model.
    pub fn about(&self, name: &str, why: String) -> String {
        format!("{}/{name}@{}: {why}", self.repo, short(&self.revision))
    }

    /// A file of this model from the cache, checked by its SHA-256 (once, while its size and time stay as they were).
    pub fn file(&self, name: &str) -> Result<PathBuf, String> {
        let (_, sha) = self.spec(name)?;
        let path = self.cached(name)
            .ok_or_else(|| self.about(name, format!("not in the Hugging Face cache ({})", hub().display())))?;
        checked(&path, sha).map_err(|e| self.about(name, e))?;
        Ok(path)
    }
}

fn short(s: &str) -> &str {
    &s[..s.len().min(7)]
}

/// Check the file against its SHA-256 unless the core's checked.json says it was checked as it is now.
pub fn checked(path: &Path, sha: &str) -> Result<(), String> {
    check(path, sha, &data().join("checked.json")).map_err(|e| e.to_string())
}

/// Why a file did not pass its check: it is not there (no file, or a name whose file is gone), it could not be read
/// (then nothing is known of it: it may well be right), or it is another file (its SHA-256 is another one). What each
/// says is what the user is told.
#[derive(Clone, Debug, PartialEq)]
pub enum Unchecked {
    Missing(String),
    Unread(String),
    Other(String),
}

impl std::fmt::Display for Unchecked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unchecked::Missing(why) | Unchecked::Unread(why) | Unchecked::Other(why) => f.write_str(why),
        }
    }
}

/// Check the file against its SHA-256 unless `record` says it was checked as it is now; a check is kept there.
pub fn check(path: &Path, sha: &str, record: &Path) -> Result<(), Unchecked> {
    let failed = |at: &Path, e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => Unchecked::Missing(e.to_string()),
        _ => Unchecked::Unread(format!("{}: {e}", at.display())),
    };
    let real = plain(fs::canonicalize(path).map_err(|e| failed(path, e))?);
    let meta = fs::metadata(&real).map_err(|e| failed(&real, e))?;
    let ns = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let mark = json!([meta.len(), ns as u64, sha]);
    let key = real.to_string_lossy().into_owned();
    let mut seen: Map<String, Value> = fs::read_to_string(record).ok()
        .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if seen.get(&key) == Some(&mark) {
        return Ok(());
    }
    let got = sha256(&real).map_err(|e| failed(&real, e))?;
    if got != sha {
        return Err(Unchecked::Other(format!("SHA-256 {}, expected {}", &got[..12], &sha[..sha.len().min(12)])));
    }
    seen.insert(key, mark);
    let _ = write_private(record, &Value::Object(seen));      // not kept: checked again next time
    Ok(())
}

/// The path as Python resolves it: on Windows without the \\?\ that canonicalize puts in front, so the core and
/// this keep the same mark for a file.
fn plain(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.starts_with("UNC\\") => PathBuf::from(format!(r"\\{}", &rest[4..])),
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

/// A file's SHA-256, read whole.
pub fn sha256(path: &Path) -> std::io::Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

/// A digest as SHA-256 sums are written: in lower-case hexadecimal.
pub fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Written whole in one step, readable by the user alone, as the core's write_private writes.
fn write_private(path: &Path, data: &Value) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut folder = fs::DirBuilder::new();
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        folder.mode(0o700);
        opts.mode(0o600);
    }
    folder.recursive(true).create(dir)?;
    let tmp = dir.join(format!("{}.{}.tmp", path.file_name().unwrap_or_default().to_string_lossy(),
                               std::process::id()));
    let mut f = opts.open(&tmp)?;
    std::io::Write::write_all(&mut f, serde_json::to_string_pretty(data).unwrap_or_default().as_bytes())?;
    drop(f);
    fs::rename(&tmp, path)
}
