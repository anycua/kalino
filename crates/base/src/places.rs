//! Where SkyVox keeps things on this machine: settings and sign-ins (each file readable by the user alone), and the
//! records of each run (screenshots, trace, timings); and where an agent listens. On first access, if the `skyvox`
//! directory does not exist yet while a sibling legacy `kalino` directory exists, configuration files and credentials
//! are copied losslessly into `skyvox` without modifying or deleting the legacy directory.

use crate::json;
use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// skyvox-agent's port unless started with --port.
pub const AGENT_PORT: u16 = 28765;

/// What a line ends with in a file Python writes as text: Windows turns each new line into two characters.
pub const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// The user's home folder.
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// Guards one-time lossless migration from legacy `kalino` to `skyvox` directories.
static MIGRATE_LOCK: Mutex<()> = Mutex::new(());

fn is_transient_file(name: &str) -> bool {
    name.ends_with(".lock") || name.ends_with(".tmp") || name.ends_with(".new")
}

/// Copies regular non-transient files from `src_dir` into `dst_dir` without touching or deleting `src_dir`.
fn copy_dir_files(src_dir: &Path, dst_dir: &Path) {
    let Ok(entries) = fs::read_dir(src_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        if is_transient_file(&name.to_string_lossy()) {
            continue;
        }
        let dst = dst_dir.join(name);
        if dst.exists() {
            continue;
        }
        if fs::copy(&path, &dst).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
            }
        }
    }
}

/// One-time lossless migration from `<base>/kalino` to `<base>/skyvox` when `skyvox` does not exist yet.
/// Never deletes or modifies anything in `<base>/kalino`.
fn resolve_in(base: &Path, subdirs: &[&str]) -> PathBuf {
    let target = base.join("skyvox");
    let legacy = base.join("kalino");
    if !target.exists() && legacy.is_dir() {
        let _guard = MIGRATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !target.exists() && legacy.is_dir() && private_folder(&target).is_ok() {
            copy_dir_files(&legacy, &target);
            for sub in subdirs {
                let src_sub = legacy.join(sub);
                if src_sub.is_dir() {
                    let dst_sub = target.join(sub);
                    if private_folder(&dst_sub).is_ok() {
                        copy_dir_files(&src_sub, &dst_sub);
                    }
                }
            }
        }
    }
    target
}

/// SkyVox's folder in the folder $`var` names, or, when it is unset or empty, in `fallback` under the home folder.
fn skyvox_in(var: &str, fallback: &[&str], subdirs: &[&str]) -> PathBuf {
    let base = match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => fallback.iter().fold(home(), |p, part| p.join(part)),
    };
    resolve_in(&base, subdirs)
}

/// Settings and sign-ins.
pub fn config() -> PathBuf {
    skyvox_in("XDG_CONFIG_HOME", &[".config"], &[])
}

/// The records of each run.
pub fn data() -> PathBuf {
    skyvox_in("XDG_DATA_HOME", &[".local", "share"], &["spend"])
}

/// The user's prices for models SkyVox has none for (models' spend).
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let dir = std::env::temp_dir().join(format!("skyvox_places_{tag}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lossless_migration_copies_legacy_config_once_and_preserves_legacy() {
        let base = scratch_dir("migrate_cfg");
        let legacy = base.join("kalino");
        fs::create_dir_all(&legacy).unwrap();
        let files = [
            ("providers.json", r#"{"use":"deepseek"}"#),
            ("keys.json", r#"{"deepseek":{"key":"sk-test"}}"#),
            ("chatgpt.json", r#"{"access_token":"tok"}"#),
            ("agent.token", "token-123"),
            ("prices.json", r#"{"m":{"input":1,"output":2}}"#),
            ("settings.json", r#"{"lang":"zh"}"#),
        ];
        for (name, body) in files {
            fs::write(legacy.join(name), body).unwrap();
        }
        fs::write(legacy.join("keys.json.lock"), "").unwrap();

        let migrated = resolve_in(&base, &[]);
        assert_eq!(migrated, base.join("skyvox"));
        for (name, body) in files {
            assert_eq!(fs::read_to_string(migrated.join(name)).unwrap(), body, "migrated {name}");
            assert_eq!(fs::read_to_string(legacy.join(name)).unwrap(), body, "legacy preserved {name}");
        }
        assert!(!migrated.join("keys.json.lock").exists());

        // Subsequent accesses must not overwrite user updates in skyvox.
        fs::write(migrated.join("settings.json"), r#"{"lang":"en"}"#).unwrap();
        let again = resolve_in(&base, &[]);
        assert_eq!(again, migrated);
        assert_eq!(fs::read_to_string(migrated.join("settings.json")).unwrap(), r#"{"lang":"en"}"#);
    }

    #[test]
    fn lossless_migration_copies_data_spend_ledger_without_touching_legacy() {
        let base = scratch_dir("migrate_data");
        let legacy = base.join("kalino");
        fs::create_dir_all(legacy.join("spend")).unwrap();
        fs::write(legacy.join("checked.json"), r#"{"ok":true}"#).unwrap();
        fs::write(legacy.join("start.lock"), "").unwrap();
        fs::write(legacy.join("spend").join("deepseek.json"), r#"{"spent":1.2}"#).unwrap();

        let migrated = resolve_in(&base, &["spend"]);
        assert_eq!(fs::read_to_string(migrated.join("checked.json")).unwrap(), r#"{"ok":true}"#);
        assert_eq!(fs::read_to_string(migrated.join("spend").join("deepseek.json")).unwrap(), r#"{"spent":1.2}"#);
        assert!(!migrated.join("start.lock").exists());
        assert!(legacy.join("spend").join("deepseek.json").is_file());
    }

    #[test]
    fn fresh_base_without_legacy_returns_skyvox_path() {
        let base = scratch_dir("fresh");
        let target = resolve_in(&base, &[]);
        assert_eq!(target, base.join("skyvox"));
        assert!(!target.exists());
    }
}
