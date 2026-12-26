//! The release's version, said once: in the core's workspace (crates/Cargo.toml, its workspace.package.version). This
//! crate is built on its own as well, outside that workspace, and takes no version of its own: it reads that one into
//! KALINO_VERSION / SKYVOX_VERSION, which is the crate's VERSION (skyvox-hear --version says it, and ONNX Runtime's
//! library is unpacked into a folder of it). On Windows, embeds `assets/skyvox.ico` into `skyvox-hear.exe`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace = manifest_dir.join("..").join("Cargo.toml");
    println!("cargo:rerun-if-changed={}", workspace.display());
    let text = fs::read_to_string(&workspace).unwrap_or_else(|e| panic!("{}: {e}", workspace.display()));
    let version = said(&text).unwrap_or_else(|| panic!("{}: no version in [workspace.package]", workspace.display()));
    println!("cargo:rustc-env=KALINO_VERSION={version}");
    println!("cargo:rustc-env=SKYVOX_VERSION={version}");
    embed_windows_icon(&manifest_dir);
}

fn embed_windows_icon(manifest_dir: &Path) {
    let icon = manifest_dir.join("../../assets/skyvox.ico");
    println!("cargo:rerun-if-changed={}", icon.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if !icon.is_file() {
        return;
    }
    let Some(rc) = find_rc_exe() else {
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_file = out_dir.join("skyvox_icon.rc");
    let res_file = out_dir.join("skyvox_icon.res");
    // Keep the .rc ASCII-only even when the checkout has a non-ASCII path.
    let rc_body = "1 ICON \"skyvox.ico\"\n";
    if fs::write(&rc_file, rc_body).is_err() {
        return;
    }

    let status = Command::new(rc)
        .current_dir(icon.parent().expect("icon directory"))
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    if matches!(status, Ok(s) if s.success()) && res_file.is_file() {
        println!("cargo:rustc-link-arg-bins={}", res_file.display());
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path) = env::var("PATH") {
        for dir in env::split_paths(&path) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(kits)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    versions.sort();
    for ver in versions.into_iter().rev() {
        let candidate = ver.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// The version line of the [workspace.package] table, as the manifest writes it: version = "X" (a comment may follow).
fn said(manifest: &str) -> Option<&str> {
    let mut table = "";
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            table = line.split('#').next().unwrap_or_default().trim();
        } else if table == "[workspace.package]" {
            let value = line.strip_prefix("version").map(str::trim_start).and_then(|rest| rest.strip_prefix('='));
            if let Some(value) = value {
                return value.trim().strip_prefix('"')?.split('"').next().filter(|v| !v.is_empty());
            }
        }
    }
    None
}
