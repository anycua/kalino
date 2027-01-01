# Kalino agent for Linux

The Rust executable runs on a 24-bit Xorg desktop. It speaks the structured computer protocol shared with Windows and macOS. The core can run separately. The executable does not require Python. An installed Kalino carries it beside `kalino`, which starts it. `agent.py` and its native helper beside it are for the virtual machines of OSWorld, a benchmark.

## Build and run

Run from the repository root on the X11 machine with a recent stable Rust toolchain.

```sh
cargo build --locked --profile agent --manifest-path client/linux/Cargo.toml
```

`kalino` run from this checkout starts the agent built here. To start it by itself, for a core on another machine:

```sh
crates/target/agent/kalino-agent --port 28765
```

The server listens only on 127.0.0.1. It creates a private token file in Kalino's folder, `~/.kalino/agent.token` unless `KALINO_HOME` names another folder. Use `--token-file PATH` on the agent and `--computer-token-file PATH` on the core to choose another file. Keep the token private. The server can operate the desktop. It requires a bearer token even on loopback.

In another terminal, use a configured model on the existing core. For example, with a local planner serving the model named by `MODEL`:

```sh
kalino live --computer http://127.0.0.1:28765 --model "$MODEL" --look --jpeg "Click the Tags field"
```

A paid provider also needs its API key and an explicit spending cap. To test the protocol without accessing a desktop, start the agent with `--fake --port 0` and use the printed address.

## Window

Where the desktop has WebKitGTK 4.1, the agent shows Kalino's window: the page `client/ui` builds, in a web view the library `client/tauri` makes (`libkalino_window.so`, loaded from beside the agent), with a tray icon where the desktop shows AppIndicator icons. There the user talks or types to Kalino, picks a model and changes the settings. Without WebKitGTK the agent works without its window and says how to install it.

After a successful click the agent marks the landing point with a blue ring for 450 ms. The ring lets input through and is excluded from agent screenshots. It confirms input delivery only. The application may still ignore a click.

## Desktop support

- XTEST and XInput 2 are required. The agent reports real input and Esc, releases held buttons and keys on takeover, and rejects stale actions until a new observation. Use Ctrl+C in the agent terminal to exit.
- XFixes adds the pointer. DAMAGE reports redraws when available. The fallback polls for changed frames. Each RandR monitor is a display (the whole X screen is one where the server lists none). A picture is of one display: the one holding most of the active window, unless another one was asked for; its points start at that monitor's top left, in physical pixels. JPEG, PNG, changed tiles, push, look and settle use the shared Rust implementation.
- Key combinations use the X keyboard map. Characters missing from the first two levels are lent unassigned keycodes, which are given back a second later. Text entry does not replace the clipboard. An input method that is on (fcitx or IBus) is put off while text is typed and back on after it.
- AT-SPI provides the control path at a point and nearby named controls when the session bus and application support it. The core can adjust a slightly misplaced named click via `GET /near?x=173&y=522&reach=40`. The agent checks visibility, sensitivity and the control at the proposed center. The existing core decides whether one name matches unambiguously. An unavailable or oversized tree, timeout or ambiguous window title leaves the original coordinates in use. Dragging and unnamed clicks retain their coordinates. An application is opened by the name the menus show, in the user's language or its own, and brought in front when it has a window already.
- Microphone streaming uses the first executable available from `parec`, `pw-record`, `arecord`. The health check reports recorder availability. The session must have a working input device. Audio is mono 16 kHz signed 16-bit little endian. With PulseAudio or PipeWire, `GET /mic?played=1` gives what the computer plays beside it, for the core to take it out of the microphone.
- On Wayland the agent works on GNOME 46 or later, as a preview (see below).

## Wayland (GNOME, preview)

GNOME on Wayland is a preview in this version. In a Wayland session the agent asks GNOME for a screen sharing session with remote control (the RemoteDesktop and ScreenCast portals). The first time, GNOME shows its dialog: pick the screen, switch on "Allow Remote Interaction", keep "Remember This Selection" ticked and press Share. The portal's token is kept in Kalino's folder (`screen.token`, private to the user), so later starts ask nothing. While the agent runs, GNOME's top bar shows the sharing icon; stopping the sharing there stops Kalino's work, and the next task starts a new session with the token.

- The screen comes from the session's PipeWire stream. `libpipewire-0.3.so.0` is loaded while the agent runs, so the agent needs no PipeWire at build time. Coordinates are the stream's pixels.
- Kalino uses the portal's EIS connection for mouse and keyboard input when available. It loads `libxkbcommon.so.0` at runtime to read the compositor's keyboard layout. Older portals use the existing D-Bus input methods. If EIS setup fails after the portal offers a connection, Kalino opens a fresh portal session and may ask for permission again. A disconnect during an action stops input without replaying the action.
- Printable ASCII uses the session's keyboard. EIS currently maps keys with and without Shift. If a character requires AltGr, such as `@` on a standard German layout, Kalino stops before typing that ASCII run.
- For text such as Chinese or accented words, `type` uses AT-SPI to insert at the caret in a focused, writable field with no selection. This leaves the clipboard untouched. If Kalino cannot confirm the insertion, it reports the step as unconfirmed and asks the model to check the screen before continuing.
- Only a field that reports no AT-SPI `EditableText` interface uses the clipboard fallback. Kalino pastes with Ctrl+V (Ctrl+Shift+V in a terminal) and restores clipboard text. This fallback can replace a clipboard image. Where AT-SPI cannot tell which field has focus (a hidden tab's field looks the same), it pastes before writing anything.
- The list of controls is read through AT-SPI, as on X11. Each window's place on the screen comes from GNOME Shell's own accessibility tree, matched to the window by size; a GTK 4 window's place may be a few pixels low. An action by a control's ref runs the control's own action through AT-SPI (click, press, jump, check, select), gives a field the focus, or sets its text, and clicks the control's middle only where no action reaches it.
- Kalino's window runs under XWayland. No ring marks a click.
- Without a GNOME Shell extension the agent cannot hear Esc pressed in another application's window, nor bring another application's window to the front. The Stop in Kalino's window, `kalino stop` and the sharing icon's stop all work. A key or a click of the user's between Kalino's actions takes over, as on X11 (Mutter's idle monitor tells it); the mouse moved alone does not (the pointer's place on the stream tells that).
- Other Wayland desktops are not driven yet; log in with an Xorg session there.
