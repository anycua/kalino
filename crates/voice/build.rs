//! The release's version, said once: in the core's workspace (crates/Cargo.toml, its workspace.package.version). This
//! crate is built on its own as well, outside that workspace, and takes no version of its own: it reads that one into
//! KALINO_VERSION, which is the crate's VERSION (kalino-hear --version says it, and ONNX Runtime's library is unpacked
//! into a folder of it).

use std::path::PathBuf;

fn main() {
    let workspace = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("..").join("Cargo.toml");
    println!("cargo:rerun-if-changed={}", workspace.display());
    let text = std::fs::read_to_string(&workspace).unwrap_or_else(|e| panic!("{}: {e}", workspace.display()));
    let version = said(&text).unwrap_or_else(|| panic!("{}: no version in [workspace.package]", workspace.display()));
    println!("cargo:rustc-env=KALINO_VERSION={version}");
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
