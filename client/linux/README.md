# Kalino agent for Linux

The Rust executable runs on a 24-bit Xorg desktop. It speaks the structured computer protocol shared with Windows and macOS. The core can run separately. The executable does not require Python. An installed Kalino carries it as `kalino/linux/kalino-agent`, and `kalino` starts it. `agent.py` and its native helper beside it are for the virtual machines of OSWorld, a benchmark.

## Build and run

Run from the repository root on the X11 machine with a recent stable Rust toolchain.

```sh
cargo build --locked --release --manifest-path client/linux/Cargo.toml
```

`kalino` run from this checkout starts the agent built here. To start it by itself, for a core on another machine:

```sh
client/linux/target/release/kalino-agent --port 28765
```

The server listens only on 127.0.0.1. It creates a private token file under the XDG configuration directory, normally `~/.config/kalino/agent.token`. Use `--token-file PATH` on the agent and `--computer-token-file PATH` on the core to choose another file. Keep the token private. The server can operate the desktop. It requires a bearer token even on loopback.

In another terminal, use a configured model on the existing core. For example, with a local planner serving the model named by `MODEL`:

```sh
kalino live --computer http://127.0.0.1:28765 --model "$MODEL" --look --jpeg "Click the Tags field"
```

A paid provider also needs its API key and an explicit spending cap. To test the protocol without accessing a desktop, start the agent with `--fake --port 0` and use the printed address.

## Floating conversation

Start the agent as above. The first status sent by the core opens a small Kalino tab near the right edge. The first chat message expands it. Drag the header to move it, drag the lower left corner to resize, and use the wheel to read older lines. Scrolling to the bottom resumes automatic following. Click the minus button to collapse and the tab to reopen. It never asks for keyboard focus. The conversation is kept in memory for the life of the agent.

Reading, scrolling, resizing or moving the panel leaves the current task running. Keyboard input, including Esc, still reaches the takeover monitor. If the agent is holding down a key or button, user input over the panel also triggers the release.

The panel displays the core's `/show` messages. For speech, partial transcripts update the user's bubble in place. What you type in the terminal is shown too. Pause notes explain how to resume using the current session's inputs. A microphone session accepts “continue” or “继续”. Enter works in the terminal when the core is watching it. A stopped request in a listening session leaves the microphone ready for a new request. The panel has no input field, provider menu or tray icon. Use the existing core to start a task or choose a model. Set `KALINO_PANEL=0` on the agent to disable the window.

To hide the panel completely and bring it back, reserve a function key when starting the agent. For example, run `KALINO_PANEL_KEY=F8 client/linux/target/release/kalino-agent --port 28765`. Choose a mapped F1 through F24 key you do not need in other apps. The shortcut is off by default. A failed grab logs a warning and leaves the panel usable. While reserved, the key is unavailable to automated key actions. The window keeps receiving messages while hidden.

After a successful click the agent marks the landing point with a blue ring for 450 ms. The ring lets input through and is excluded from agent screenshots. It confirms input delivery only. The application may still ignore a click. Hiding or disabling the panel also hides the ring.

The panel uses X Composite and Shape and draws with the installed system fonts. Install a font covering any scripts you use, for example Noto Sans CJK for Chinese. If the required extensions are unavailable the agent logs the failure and runs without a panel. The agent excludes its panel from its own screenshots by reading backing pixmaps under it. Other screen recorders still see the panel. Root backgrounds without a wallpaper pixmap may appear black in uncovered parts of that rectangle. Compositor-specific shadows, transparency and effects can differ from the user's view.

## Desktop support

- XTEST and XInput 2 are required. The agent reports real input and Esc, releases held buttons and keys on takeover, and rejects stale actions until a new observation. Use Ctrl+C in the agent terminal to exit.
- XFixes adds the pointer. DAMAGE reports redraws when available. The fallback polls for changed frames. The X screen is a single coordinate space in physical pixels. JPEG, PNG, changed tiles, push, look and settle use the shared Rust implementation.
- Key combinations use the X keyboard map. Characters missing from the first two levels are lent unassigned keycodes, which are given back a second later. Text entry does not replace the clipboard. An input method that is on (fcitx or IBus) is put off while text is typed and back on after it.
- AT-SPI provides the control path at a point and nearby named controls when the session bus and application support it. The core can adjust a slightly misplaced named click via `GET /near?x=173&y=522&reach=40`. The agent checks visibility, sensitivity and the control at the proposed center. The existing core decides whether one name matches unambiguously. An unavailable or oversized tree, timeout or ambiguous window title leaves the original coordinates in use. Dragging and unnamed clicks retain their coordinates. An application is opened by the name the menus show, in the user's language or its own, and brought in front when it has a window already. It does not implement a full accessibility tree, actions by element reference, opening files with an application or a tray menu.
- Microphone streaming uses the first executable available from `parec`, `pw-record`, `arecord`. The health check reports recorder availability. The session must have a working input device. Audio is mono 16 kHz signed 16-bit little endian. With PulseAudio or PipeWire, `GET /mic?played=1` gives what the computer plays beside it, for the core to take it out of the microphone.
- Wayland sessions are unsupported.
