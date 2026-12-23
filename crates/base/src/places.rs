//! Where Kalino keeps things on this machine: settings and sign-ins (each file readable by the user alone), and the
//! records of each run (screenshots, trace, timings); and where an agent listens. The same places and the same file
//! bytes as Python's kalino/base/places.py, so either core reads what the other wrote.

use crate::json;
use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// kalino-agent's port unless started with --port.
pub const AGENT_PORT: u16 = 28765;

/// What a line ends with in a file Python writes as text: Windows turns each new line into two characters.
pub const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// The user's home folder.
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// Kalino's folder in the folder $`var` names, or, when it is unset or empty, in `fallback` under the home folder.
fn kalino_in(var: &str, fallback: &[&str]) -> PathBuf {
    let base = match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => fallback.iter().fold(home(), |p, part| p.join(part)),
    };
    base.join("kalino")
}

/// Settings and sign-ins.
pub fn config() -> PathBuf {
    kalino_in("XDG_CONFIG_HOME", &[".config"])
}

/// The records of each run.
pub fn data() -> PathBuf {
    kalino_in("XDG_DATA_HOME", &[".local", "share"])
}

/// The user's prices for models Kalino has none for (models' spend).
pub fn prices_file() -> PathBuf {
    config().join("prices.json")
}

/// The agent's token: this computer's, or a copy of another's.
pub fn agent_token() -> PathBuf {
    config().join("agent.token")
}

/// A settings or sign-in file: written whole in one step, readable by the user alone (its folder too, when it is
/// made here), laid out as Python's json.dump(data, f, indent=1) lays it out.
pub fn write_private(path: &Path, data: &Value) -> io::Result<()> {
    private_folder(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.{}.tmp", std::process::id()));
    let mut open = OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(&tmp)?.write_all(json::dumps(data, json::FILE).replace('\n', LINE_END).as_bytes())?;
    fs::rename(&tmp, path)
}

/// What write_private wrote; {} when there is no such file, and an error of kind InvalidData when it is not JSON.
pub fn read_private(path: &Path) -> io::Result<Value> {
    if !path.exists() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_slice(&fs::read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// The folder, made when missing: its own folders as the system makes them, itself readable by the user alone.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    if folder.is_dir() {
        return Ok(());
    }
    if let Some(up) = folder.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(up)?;
    }
    match private_builder().create(folder) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && folder.is_dir() => Ok(()),
        done => done,
    }
}

/// What makes a folder readable by the user alone, where the system has such modes.
#[cfg(unix)]
fn private_builder() -> fs::DirBuilder {
    let mut builder = fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

#[cfg(not(unix))]
fn private_builder() -> fs::DirBuilder {
    fs::DirBuilder::new()
}
