// kalino-agent: the Windows hands and eyes of the Kalino core, a small HTTP server on the loopback address.
//
//     kalino-agent [--port 28765] [--token-file PATH | --token T | --no-token] [--keys] [--fake]
//     kalino-agent --pipe 28765
//
// Global hotkeys (Ctrl+Alt+Space / Ctrl+Alt+Esc / Ctrl+Alt+K by default) are registered via Win32 RegisterHotKey
// without a low-level keyboard hook. --keys additionally installs a low-level keyboard hook for single-key tap
// dictation and bare Esc; enterprise antivirus may take a low-level hook for a key logger. --fake serves a
// stand-in desktop (fake.rs), the only one a build for another system has. The token guards the port: any program
// on the machine could otherwise move the mouse through it. Without --token, a token is read from the token file,
// made there the first time. --pipe joins its standard input and output to the agent's port on this machine's
// loopback address: a way in from where that address cannot be reached (WSL's mirrored network behind a firewall,
// say: client/win/relay.py there runs it once a connection).
#![cfg_attr(windows, windows_subsystem = "windows")]

use kalino_agent::launch::fail;
use kalino_agent::place::log;
use kalino_agent::*;
use std::sync::Arc;

#[cfg(windows)]
fn real_desktop() -> Arc<dyn desktop::Desktop> {
    win::init();
    win::follow_parent();
    if !win::first_instance() {
        fail("kalino-agent is already running");
    }
    win::desktop()
}

#[cfg(not(windows))]
fn real_desktop() -> Arc<dyn desktop::Desktop> {
    fail("only --fake runs here: the real desktop is Windows'")
}

fn main() {
    launch::start(
        real_desktop,
        log,
        |agent, keys, server| {
            #[cfg(windows)]
            {
                // Always enable the /esc stop channel before serving HTTP so tray stop and global
                // hotkeys work reliably even without the --keys low-level keyboard hook.
                agent.hand.hearing();
                std::thread::spawn(move || server.serve_forever());
                win::run(agent, keys);
            }
            #[cfg(not(windows))]
            let _ = (agent, keys, server);
        },
        true,
    );
}
