// kalino-agent: the Windows hands and eyes of the Kalino core, a small HTTP server on the loopback address.
//
//     kalino-agent [--port 28765] [--token-file PATH | --token T | --no-token] [--keys] [--fake]
//     kalino-agent --pipe 28765
//
// --keys watches the user's keys as well as the mouse (a key to tap to be heard, Esc to stop), with a low-level
// keyboard hook, which enterprise antivirus may take for a key logger; without it the tray icon is clicked instead.
// --fake serves a stand-in desktop (fake.rs), the only one a build for another system has. The token guards the
// port: any program on the machine could otherwise move the mouse through it. Without --token, a token is read
// from the token file, made there the first time. --pipe joins its standard input and output to the agent's port
// on this machine's loopback address: a way in from where that address cannot be reached (WSL's mirrored network
// behind a firewall, say: client/win/relay.py there runs it once a connection).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod wire;
mod lang;
mod frame;
mod picture;
mod keys;
mod action;
mod hand;
mod rest;
mod desktop;
mod push;
mod http;
mod agent;
mod fake;
#[cfg(windows)]
mod win;

use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

const PORT: u16 = 28765;          // the core's MAC_AGENT_PORT (kalino/base/places.py)

fn fail(why: &str) -> ! {
    log(why);
    eprintln!("{why}");
    std::process::exit(2);
}

/// Where the agent keeps its settings and its log: %LOCALAPPDATA%\Kalino on Windows.
pub fn home() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Kalino"))
        .unwrap_or_else(|| std::env::temp_dir().join("kalino-agent"))
}

/// A line in the agent's log (a program with no console has nowhere else to say it).
pub fn log(line: &str) {
    let dir = home();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("agent.log")) {
        let _ = writeln!(f, "{} {line}", wire::wall_clock());
    }
}

/// Where the core looks for the token (AGENT_TOKEN in kalino/base/places.py): ~/.config/kalino/agent.token.
fn token_file() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
        PathBuf::from(home).join(".config")
    });
    config.join("kalino").join("agent.token")
}

/// 24 random bytes as hex, from the system's randomness (std's hash keys come from it).
fn new_token() -> String {
    (0..3).map(|_| format!("{:016x}", std::collections::hash_map::RandomState::new().build_hasher().finish()))
        .collect::<String>()[..48].to_string()
}

fn read_or_make_token(path: &PathBuf) -> String {
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    let t = new_token();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::write(path, format!("{t}\n")).is_err() {
        fail(&format!("cannot write the token to {}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    t
}

#[cfg(windows)]
fn real_desktop() -> Arc<dyn desktop::Desktop> {
    win::desktop()
}

#[cfg(not(windows))]
fn real_desktop() -> Arc<dyn desktop::Desktop> {
    fail("only --fake runs here: the real desktop is Windows'")
}

/// Standard input to the loopback port and what comes back to standard output, until either side closes.
fn pipe(port: u16) {
    let stream = std::net::TcpStream::connect(("127.0.0.1", port))
        .unwrap_or_else(|e| fail(&format!("cannot reach 127.0.0.1:{port}: {e}")));
    let _ = stream.set_nodelay(true);
    let mut back = stream.try_clone().unwrap_or_else(|e| fail(&format!("{e}")));
    std::thread::spawn(move || {
        let mut out = std::io::stdout().lock();
        let mut buf = vec![0u8; 65536];
        loop {
            match std::io::Read::read(&mut back, &mut buf) {
                Ok(n) if n > 0 => {
                    if out.write_all(&buf[..n]).and_then(|_| out.flush()).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        std::process::exit(0);
    });
    let mut to = stream;
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to);
    let _ = to.shutdown(std::net::Shutdown::Write);
    std::thread::sleep(std::time::Duration::from_secs(3600));
}

fn main() {
    let mut port = PORT;
    let mut token: Option<String> = None;
    let mut file = token_file();
    let mut fake = false;
    let mut keys = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| fail("--port needs a number")),
            "--token" => token = Some(args.next().filter(|v| !v.is_empty()).unwrap_or_else(|| fail("--token needs a value"))),
            "--no-token" => token = Some(String::new()),
            "--token-file" => file = args.next().map(PathBuf::from).unwrap_or_else(|| fail("--token-file needs a path")),
            "--fake" => fake = true,
            "--keys" => keys = true,
            "--pipe" => return pipe(args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| fail("--pipe needs a port"))),
            "-h" | "--help" => {
                println!("kalino-agent [--port 28765] [--token-file PATH | --token T | --no-token] [--keys] [--fake] | --pipe PORT");
                return;
            }
            _ => fail(&format!("unknown argument {a}")),
        }
    }
    std::panic::set_hook(Box::new(|info| log(&format!("panic: {info}"))));
    let token = token.unwrap_or_else(|| read_or_make_token(&file));
    #[cfg(windows)]
    if !fake {
        win::init();
        if !win::first_instance() {
            fail("kalino-agent is already running");
        }
    }
    let desktop: Arc<dyn desktop::Desktop> = if fake {
        Arc::new(fake::FakeDesktop::new())
    } else {
        real_desktop()
    };
    let agent = agent::Agent::new(desktop.clone());
    let handler = agent.clone();
    let server = http::Server::bind(port, &token, Arc::new(move |r| handler.handle(r)))
        .unwrap_or_else(|e| fail(&format!("cannot listen on 127.0.0.1:{port}: {e}")));
    let line = format!("kalino-agent {} on 127.0.0.1:{}", agent::VERSION, server.port());
    log(&line);
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    if fake {
        server.serve_forever();
        return;
    }
    #[cfg(not(windows))]
    let _ = keys;
    #[cfg(windows)]
    {
        std::thread::spawn(move || server.serve_forever());
        win::run(agent, keys);
    }
}
