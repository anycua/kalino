//! Shared command line and loopback server. Only the platform supplies the real desktop.
use crate::agent::{Agent, VERSION};
use crate::desktop::Desktop;
use crate::fake::FakeDesktop;
use crate::http::Server;
use crate::wire::PORT;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

pub fn fail(why: &str) -> ! {
    if let Some(log) = LOGGER.get() { log(why); }
    eprintln!("{why}");
    std::process::exit(2);
}


/// 24 bytes from the operating system, encoded as hex for the bearer header.
fn new_token() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).unwrap_or_else(|e| fail(&format!("cannot generate an agent token: {e}")));
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
        let _ = crate::folder::private_folder(dir);     // Kalino's folder, the user's alone, when this makes it
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);    // an empty one (a write cut short) is written anew
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if options.open(path).and_then(|mut f| writeln!(f, "{t}")).is_err() {
        fail(&format!("cannot write the token to {}", path.display()));
    }
    t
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

static LOGGER: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// How the agent was started, for the platform's part: whether it watches the keys (--keys); whether it is the app the
/// user opened (--app), which runs the core as its child on this agent, its token in `token_file`.
pub struct Started {
    pub keys: bool,
    pub app: bool,
    pub token_file: PathBuf,
}

pub fn start(real_desktop: impl FnOnce() -> Arc<dyn Desktop>, log: fn(&str),
             run: impl FnOnce(Arc<Agent>, Started, Server), allow_no_token: bool) {
    let _ = LOGGER.set(log);
    let mut port = None;
    let mut token: Option<String> = None;
    let mut file = kalino_wire::folder::agent_token();
    let mut fake = false;
    let mut keys = false;
    let mut app = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = Some(args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| fail("--port needs a number"))),
            "--token" => token = Some(args.next().filter(|v| !v.is_empty()).unwrap_or_else(|| fail("--token needs a value"))),
            "--no-token" if allow_no_token => token = Some(String::new()),
            "--token-file" => file = args.next().map(PathBuf::from).unwrap_or_else(|| fail("--token-file needs a path")),
            "--fake" => fake = true,
            "--keys" => keys = true,
            "--app" => app = true,
            "--pipe" => return pipe(args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| fail("--pipe needs a port"))),
            "-h" | "--help" => {
                let extra = if allow_no_token { " | --no-token" } else { "" };
                println!("kalino-agent [--port {PORT}] [--token-file PATH | --token T{extra}] [--keys] [--fake] [--app] | --pipe PORT");
                #[cfg(target_os = "linux")]
                {
                    println!("kalino-agent --check-wayland    Request screen and input access, check one frame and devices, then exit without sending input");
                    println!("kalino-agent --check-wayland-text    Check the focused AT-SPI text field after five seconds without sending input");
                }
                return;
            }
            _ => fail(&format!("unknown argument {a}")),
        }
    }
    if app && token.is_some() {
        fail("--app takes its token from its file, which the core it runs reads (--token-file)");
    }
    std::panic::set_hook(Box::new(move |info| log(&format!("panic: {info}"))));
    let token = token.unwrap_or_else(|| read_or_make_token(&file));
    let port = port.unwrap_or(if app { 0 } else { PORT });     // the app takes a port of its own
    let desktop: Arc<dyn Desktop> = if fake {
        Arc::new(FakeDesktop::new())
    } else {
        real_desktop()
    };
    let agent = Agent::new(desktop.clone());
    let handler = agent.clone();
    let server = Server::bind(port, &token, Arc::new(move |r| handler.handle(r)))
        .unwrap_or_else(|e| fail(&format!("cannot listen on 127.0.0.1:{port}: {e}")));
    let line = format!("kalino-agent {} on 127.0.0.1:{}", VERSION, server.port());
    log(&line);
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    if fake {
        server.serve_forever();
        return;
    }
    run(agent, Started { keys, app, token_file: file }, server);
}
