//! Embed the SkyVox V2 application icon (`assets/skyvox.ico`) into Windows binaries
//! when building on Windows with the Windows SDK `rc.exe` available.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn main() {
    let icon = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/skyvox.ico");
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
