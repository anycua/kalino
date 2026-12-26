//! Where the agent keeps its own things (its settings, its log), and its log: under everything but the wire, so any
//! part (the tray's settings, a panic) can write a line.

use crate::wire;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;

/// Copies `settings.json` from the legacy directory into `target_dir` if `target_dir/settings.json`
/// does not yet exist. Never deletes or modifies any legacy file.
pub fn migrate_legacy_settings(target_dir: &Path, legacy_dir: &Path) -> bool {
    let target = target_dir.join("settings.json");
    if target.exists() {
        return false;
    }
    let legacy = legacy_dir.join("settings.json");
    if !legacy.is_file() {
        return false;
    }
    if std::fs::create_dir_all(target_dir).is_err() {
        return false;
    }
    std::fs::copy(&legacy, &target).is_ok()
}

/// Where the agent keeps its settings and its log: `%LOCALAPPDATA%\SkyVox` on Windows.
/// On first run, if `%LOCALAPPDATA%\SkyVox\settings.json` is absent while a legacy directory has one,
/// it copies the legacy `settings.json` non-destructively so user preferences carry over seamlessly.
pub fn home() -> PathBuf {
    let (dir, legacy) = match std::env::var_os("LOCALAPPDATA") {
        Some(d) => {
            let base = PathBuf::from(d);
            (base.join("SkyVox"), Some(base.join("Kalino")))
        }
        None => (std::env::temp_dir().join("skyvox-agent"), None),
    };
    if let Some(old) = legacy {
        static MIGRATE: Once = Once::new();
        MIGRATE.call_once(|| {
            let _ = migrate_legacy_settings(&dir, &old);
        });
    }
    dir
}

/// A line in the agent's log (a program with no console has nowhere else to say it).
pub fn log(line: &str) {
    let dir = home();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("agent.log")) {
        let _ = writeln!(f, "{} {line}", wire::wall_clock());
    }
}
