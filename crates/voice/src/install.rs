//! Where an install of Kalino keeps what goes with its program (the desktop's agent and ONNX Runtime's library) when
//! that is not beside the program: in share/kalino beside the program's folder, as kalino's wheel lays it out; and,
//! for a program copied out of the environment uv keeps kalino in as a tool, in that environment. uv copies a tool's
//! programs onto the PATH on Windows; elsewhere it links them, and the link leads back to the environment.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What goes with the program in an environment it is installed in (the wheel's data): its share/kalino.
pub fn shared(environment: &Path) -> PathBuf {
    environment.join("share").join("kalino")
}

/// The file `name` that goes with a program in `folder`: beside it, else in the share/kalino of that program's
/// environment, else in that of uv's tool environment `tool`; the one beside it when it is in none of them (which is
/// then said to be missing).
pub fn find(name: &str, folder: &Path, tool: Option<&Path>) -> PathBuf {
    let beside = folder.join(name);
    let elsewhere = folder.parent().into_iter().chain(tool).map(|environment| shared(environment).join(name));
    std::iter::once(beside.clone()).chain(elsewhere).find(|p| p.is_file()).unwrap_or(beside)
}

/// The environment uv keeps kalino in as a tool on Windows, as uv's storage reference says: in UV_TOOL_DIR, else in the
/// tools of uv's data folder, %APPDATA%\uv\data. None when neither is set.
pub fn uv_tool() -> Option<PathBuf> {
    uv_tool_in(&|name| env::var_os(name))
}

/// uv_tool, by the environment's variables as `var` gives them.
fn uv_tool_in(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let tools = var("UV_TOOL_DIR").or_else(|| var("APPDATA").map(|a| a.join("uv").join("data").join("tools")))?;
    Some(tools.join("kalino"))
}
