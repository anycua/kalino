use super::{matches_id, remaining, Result, Strings, TIMEOUT};
use crate::local_tools::hidden;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::Instant,
};

const FRAME: usize = 4 * 1024 * 1024;

pub(super) struct Pipe {
    child: Child,
    input: SyncSender<(Vec<u8>, SyncSender<bool>)>,
    output: Receiver<Result<(Value, bool)>>,
    framed: bool,
}

// Limit both the size and the number of queued frames. Logs and notifications
// must never extend the absolute deadline of an outstanding request.
fn read_frame(r: &mut impl BufRead) -> Result<(Value, bool)> {
    loop {
        let mut bytes = Vec::new();
        let n = r
            .by_ref()
            .take(FRAME as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| "MCP read failed")?;
        if n == 0 {
            return Err("MCP server closed stdout".into());
        }
        if n > FRAME {
            return Err("oversized MCP frame".into());
        }
        let mut framed = false;
        if let Some((name, len)) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.split_once(':'))
        {
            if name.eq_ignore_ascii_case("Content-Length") {
                let size = len
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= FRAME)
                    .ok_or("invalid MCP Content-Length")?;
                let mut headers = r.by_ref().take(8192);
                loop {
                    bytes.clear();
                    if headers
                        .read_until(b'\n', &mut bytes)
                        .map_err(|_| "MCP header read failed")?
                        == 0
                    {
                        return Err("incomplete MCP headers".into());
                    }
                    if bytes == b"\r\n" || bytes == b"\n" {
                        break;
                    }
                }
                bytes.resize(size, 0);
                r.read_exact(&mut bytes)
                    .map_err(|_| "incomplete MCP frame")?;
                framed = true;
            }
        }
        if let Ok(v) = serde_json::from_slice(&bytes) {
            return Ok((v, framed));
        }
        if framed {
            return Err("invalid MCP frame".into());
        }
    }
}

impl Pipe {
    pub(super) fn open(cmd: &str, args: &[String], env: &Strings) -> Result<Self> {
        let mut child = hidden(cmd)
            .args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("MCP process start failed: {e}"))?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut writer = child.stdin.take().unwrap();
        let (tx, output) = mpsc::sync_channel(2);
        let (input, rx) = mpsc::sync_channel::<(Vec<u8>, SyncSender<bool>)>(1);
        let pipe = Self {
            child,
            input,
            output,
            framed: false,
        };
        thread::Builder::new()
            .spawn(move || loop {
                let frame = read_frame(&mut reader);
                let done = frame.is_err();
                if tx.send(frame).is_err() || done {
                    break;
                }
            })
            .map_err(|_| "cannot start MCP reader")?;
        thread::Builder::new()
            .spawn(move || {
                while let Ok((data, ack)) = rx.recv() {
                    let ok = writer.write_all(&data).and_then(|_| writer.flush()).is_ok();
                    if ack.send(ok).is_err() || !ok {
                        break;
                    }
                }
            })
            .map_err(|_| "cannot start MCP writer")?;
        Ok(pipe)
    }

    pub(super) fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub(super) fn exchange(
        &mut self,
        bytes: &mut Vec<u8>,
        id: Option<&Value>,
        end: Instant,
    ) -> Result<Value> {
        remaining(end)?;
        let data = if self.framed {
            let mut header = format!("Content-Length: {}\r\n\r\n", bytes.len()).into_bytes();
            header.append(bytes);
            header
        } else {
            bytes.push(b'\n');
            std::mem::take(bytes)
        };
        let (ack, done) = mpsc::sync_channel(1);
        self.input
            .try_send((data, ack))
            .map_err(|_| "MCP stdin closed")?;
        if !done.recv_timeout(remaining(end)?).map_err(|_| TIMEOUT)? {
            return Err("MCP write failed".into());
        }
        let Some(id) = id else { return Ok(Value::Null) };
        let cancel_at_start = crate::local_tools::cancel_token();
        loop {
            if crate::local_tools::cancelled_since(cancel_at_start) {
                return Err(
                    "stopped waiting; external MCP tool may still be running, verify state before retrying"
                        .into(),
                );
            }
            let slice = remaining(end)?.min(std::time::Duration::from_millis(50));
            match self.output.recv_timeout(slice) {
                Ok(res) => {
                    let (response, framed) = res?;
                    if matches_id(&response, id) {
                        self.framed = framed;
                        return Ok(response);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("MCP server closed".into()),
            }
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        crate::local_tools::terminate(&mut self.child);
    }
}
