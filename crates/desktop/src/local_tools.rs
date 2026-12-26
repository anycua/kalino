//! Local Windows only. The engine checks consent before entering this module.
use serde_json::Value;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

static CANCEL_GEN: AtomicU64 = AtomicU64::new(0);

/// Signals any in-flight external local tool / CUA / MCP wait to stop promptly.
pub fn cancel_running() {
    CANCEL_GEN.fetch_add(1, Ordering::SeqCst);
}

pub fn cancel_token() -> u64 {
    CANCEL_GEN.load(Ordering::SeqCst)
}

pub fn cancelled_since(token: u64) -> bool {
    CANCEL_GEN.load(Ordering::SeqCst) != token
}

pub fn hidden(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

pub fn bounded(cmd: &mut Command, timeout: Duration, limit: usize) -> Result<String, String> {
    bounded_input(cmd, timeout, limit, None)
}

/// Reap the direct child even if Windows' tree cleanup fails or hangs.
pub(crate) fn terminate(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) { return; }
    #[cfg(windows)]
    {
        let taskkill = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows")).join(r"System32\taskkill.exe");
        if let Ok(mut killer) = hidden(&taskkill.to_string_lossy())
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        {
            let end = Instant::now() + Duration::from_secs(2);
            while matches!(killer.try_wait(), Ok(None)) && Instant::now() < end {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = killer.kill();
            let _ = killer.wait();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn bounded_input(cmd: &mut Command, timeout: Duration, limit: usize, input: Option<Vec<u8>>) -> Result<String, String> {
    let mut child = cmd
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let (Some(bytes), Some(mut pipe)) = (input, child.stdin.take()) {
        // Never let a daemon that stops consuming input block the deadline.
        thread::spawn(move || { let _ = pipe.write_all(&bytes); });
    }
    let (tx, rx) = mpsc::channel();
    let pipes: [Box<dyn Read + Send>; 2] = [
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    for (i, mut pipe) in pipes.into_iter().enumerate() {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = [0; 4096];
            let mut out = Vec::new();
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n.min(limit.saturating_add(1).saturating_sub(out.len()))]);
            }
            let cut = out.len() > limit;
            out.truncate(limit);
            let mut s = String::from_utf8_lossy(&out).into_owned();
            if cut {
                s.push_str("\n[truncated]")
            }
            let _ = tx.send((i, s));
        });
    }
    drop(tx);
    let cancel_at_start = cancel_token();
    let end = Instant::now() + timeout;
    let status = loop {
        if cancelled_since(cancel_at_start) {
            terminate(&mut child);
            return Err(
                "stopped while running; external action may have partially completed, verify state before retrying"
                    .into(),
            );
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(10)),
            _ => {
                terminate(&mut child);
                return Err("tool timeout; verify state before retrying".into());
            }
        }
    };
    let mut parts = [String::new(), String::new()];
    for _ in 0..2 {
        let (i, s) = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|_| "tool output timeout")?;
        parts[i] = s;
    }
    if status.success() {
        Ok(std::mem::take(&mut parts[0]))
    } else {
        Err(format!("{status}: {} {}", parts[1], parts[0]))
    }
}

pub fn execute(kind: &str, args: &Value) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("Windows only".into());
    }
    let mut cmd = hidden("pwsh.exe");
    cmd.args(["-NoLogo", "-NonInteractive", "-NoProfile", "-Command"]);
    let script = match kind {
        "run_command" => args["command"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("missing command")?,
        "open_url" => {
            let url = args["url"].as_str().ok_or("missing url")?;
            let rest = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .ok_or("HTTP(S) only")?;
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if authority.is_empty() || authority.starts_with(':') || authority.contains('@')
                || url.contains(['\\', '"'])
                || url.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err("invalid URL".into());
            }
            #[cfg(windows)]
            {
                #[link(name = "shell32")]
                extern "system" {
                    fn ShellExecuteW(
                        hwnd: isize,
                        verb: *const u16,
                        file: *const u16,
                        params: *const u16,
                        dir: *const u16,
                        show: i32,
                    ) -> isize;
                }
                let file: Vec<u16> = url.encode_utf16().chain([0]).collect();
                let null = std::ptr::null();
                // SAFETY: validated NUL-free HTTP(S) URL, terminated UTF-16 buffer
                // alive for this call. No shell arguments, verb or working directory.
                let code = unsafe { ShellExecuteW(0, null, file.as_ptr(), null, null, 1) };
                return if code > 32 {
                    Ok(String::new())
                } else {
                    Err(format!("ShellExecuteW: {code}"))
                };
            }
            #[cfg(not(windows))]
            return Err("Windows only".into());
        }
        "clipboard" => match args["operation"].as_str() {
            Some("read") => "Get-Clipboard -Raw",
            Some("write") => {
                cmd.env("KALINO_CLIP", args["text"].as_str().ok_or("missing text")?);
                "Set-Clipboard -Value $env:KALINO_CLIP"
            }
            _ => return Err("invalid clipboard operation".into()),
        },
        _ => return Err("unknown local tool".into()),
    };
    cmd.arg(format!("$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); {script}"));
    bounded(&mut cmd, Duration::from_secs(8), 8192)
}
