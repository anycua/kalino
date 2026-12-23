//! Secrets (API keys, the ChatGPT sign-in), each in a file of its own beside the settings (keys.json, chatgpt.json),
//! written whole in one step and readable by the user alone, as Codex keeps its sign-in in ~/.codex/auth.json: on a
//! Mac and Linux the file's mode is 0600; on Windows it is in the user's own folder, which keeps others out. A secret
//! changed by reading it and writing it back (the keys of every provider, in one file) is changed under its lock, so
//! that two kalinos keeping keys at once do not each write back what the other did not see.
//!
//! The port of Python's kalino/base/vault.py, with no keychain: a Mac's asked for the login password at every read by a
//! kalino it had not seen (an item's access list names the program, and each build is another one to it), and Linux's
//! and Windows' went with it, so a secret is in one place on every system. Python's kalino kept its secrets in the
//! system's keychain where there was one; what it left there is neither read nor deleted here, and a user it kept a key
//! or a sign-in for there logs in again.

use crate::{locks, places};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::path::Path;

/// What the secret file at `path` keeps; {} when there is none. An error for one that cannot be read.
pub fn read_secret(path: &Path) -> io::Result<Value> {
    places::read_private(path)
}

/// Keep `data` in the secret file at `path`: written whole in one step, readable by the user alone.
pub fn write_secret(path: &Path, data: &Value) -> io::Result<()> {
    places::write_private(path, data)
}

/// The secret file at `path` gone, when it is there.
pub fn forget_secret(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The lock of the secret file at `path` (the path with ".lock" after it), held until the file returned is dropped,
/// while what it keeps is read and written back; its folder made when missing.
pub fn held(path: &Path) -> io::Result<File> {
    places::private_folder(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    locks::held(&path.with_file_name(format!("{name}.lock")), true)
}
