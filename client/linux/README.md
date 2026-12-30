# Kalino agent for Linux

The Rust executable runs on a 24-bit Xorg desktop or, experimentally, on [Wayland](#wayland). It speaks the structured computer protocol shared with Windows and macOS. The core can run separately. The executable does not require Python. An installed Kalino carries it beside `kalino`, which starts it. `agent.py` and its native helper beside it are for the virtual machines of OSWorld, a benchmark.

## Build and run

Run from the repository root with a recent stable Rust toolchain.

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

On X11, after a successful click the agent marks the landing point with a blue ring for 450 ms. The ring lets input through and is excluded from agent screenshots. It confirms input delivery only. The application may still ignore a click.

## Desktop support

The display and input features below apply to X11. See [Wayland](#wayland) for the preview.

- XTEST and XInput 2 are required. The agent reports real input and Esc, releases held buttons and keys on takeover, and rejects stale actions until a new observation. Use Ctrl+C in the agent terminal to exit.
- XFixes adds the pointer. DAMAGE reports redraws when available. The fallback polls for changed frames. The X screen is a single coordinate space in physical pixels. JPEG, PNG, changed tiles, push, look and settle use the shared Rust implementation.
- Key combinations use the X keyboard map. Characters missing from the first two levels are lent unassigned keycodes, which are given back a second later. Text entry does not replace the clipboard. An input method that is on (fcitx or IBus) is put off while text is typed and back on after it.
- AT-SPI provides the control path at a point and nearby named controls when the session bus and application support it. The core can adjust a slightly misplaced named click via `GET /near?x=173&y=522&reach=40`. The agent checks visibility, sensitivity and the control at the proposed center. The existing core decides whether one name matches unambiguously. An unavailable or oversized tree, timeout or ambiguous window title leaves the original coordinates in use. Dragging and unnamed clicks retain their coordinates. An application is opened by the name the menus show, in the user's language or its own, and brought in front when it has a window already.
- Microphone streaming uses the first executable available from `parec`, `pw-record`, `arecord`. The health check reports recorder availability. The session must have a working input device. Audio is mono 16 kHz signed 16-bit little endian. With PulseAudio or PipeWire, `GET /mic?played=1` gives what the computer plays beside it, for the core to take it out of the microphone.

## Wayland

Kalino selects the Wayland backend automatically in a Wayland session. It supports screen capture, application launching, clicks, scrolling, dragging, keyboard shortcuts and text entry. After a launch request, Kalino checks the screen again before planning further actions.

The CLI keeps the chat panel closed. To open the optional window, run `kalino-agent --app`.

### Build and check

The desktop needs PipeWire and an XDG Desktop Portal backend with [ScreenCast](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html) and [RemoteDesktop](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html). The agent reads frames through GStreamer 1.0 (`pipewiresrc`, `videoconvert`, `appsink`). It uses EIS with libxkbcommon for input when available and the portal's input methods on older backends.

Build the core and agent together from the repository root. Run the check in your graphical session.

```sh
target="${CARGO_TARGET_DIR:-crates/target}"
cargo build --locked --manifest-path crates/Cargo.toml --target-dir "$target" -p kalino-linux -p kalino
"$target/debug/kalino-agent" --check-wayland
```

Choose the monitors to share if offered and allow remote interaction. The check reports the screen dimensions and input backend, then exits without saving the picture, sending input or contacting a model. If the desktop grants input access without a screen, set `KALINO_WAYLAND_SEPARATE=1` to request screen sharing and input separately. This requires EIS.

With a model configured, run `"$target/debug/kalino" --no-mic "Open the calculator"` to try a task. **Check the sharing selection first.** Screenshots sent to your model can include every shared monitor. Keyboard input follows desktop focus, even on unshared displays.

### Sharing multiple monitors

Kalino requests one or more monitors by default. It combines shared screens into one image, accounts for different scale factors and supports cross-screen dragging. If the layout is ambiguous, share one monitor. Restart sharing after changing the layout or scale.

A single stream can cover the whole desktop. `KALINO_WAYLAND_MULTI=0` requests one stream. To restrict sharing to a particular monitor, select it in the desktop dialog and check the reported dimensions.

### Checking text input

Run `"$target/debug/kalino-agent" --check-wayland-text` and focus an empty field within five seconds. The check inspects accessibility information without reading the text or typing. Characters outside the keyboard layout require EIS text support or a compatible field exposed through AT-SPI. Kalino leaves the clipboard unchanged.

In compatible fields Kalino inserts long text in blocks. If it loses confirmation after sending text or a keystroke, it pauses. Check the field before resuming to avoid duplicate text.

- Release held modifiers before typing. EIS accounts for Caps Lock and may refuse input when other modifiers are active.
- If several windows report themselves active, switch away from the target window and back while Kalino is running.
- Keep sensitive fields out of tasks. Applications may expose hidden text fields as plain entries. Set `KALINO_WAYLAND_STRICT_INPUT=1` to require a verifiable writable field and reject ambiguous entries.
- If a field lacks direct insertion, `KALINO_WAYLAND_TEXT_FALLBACK=unicode` enables the optional Ctrl+Shift+U shortcut. Verify support in a disposable field first.

### Control and limitations

Use Stop in Kalino, press Esc with its window focused or use Ctrl+C in the terminal. Ending sharing stops the agent. On desktops with the GlobalShortcuts portal, `KALINO_STOP_SHORTCUT=CTRL+ALT+k` requests a dedicated stop shortcut.

The agent cannot detect global Esc or automatically pause when you take over the mouse or keyboard. It uses screenshot coordinates and cannot list all windows or identify controls under the pointer. The `/user`, `/elements`, `/element` and `/near` endpoints are unavailable on Wayland.

### Automated checks

With `dbus-daemon`, the GStreamer base plugins and libxkbcommon installed, run `cargo test --locked --manifest-path crates/Cargo.toml -- --include-ignored` from the repository root. The Wayland tests use private message buses, simulated input devices and synthetic video. They require no desktop permissions.
