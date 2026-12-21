# kalino-agent for Windows (preview)

The Windows side of Kalino.

## Build

On Linux or WSL, with Rust and mingw-w64:

```bash
sudo apt install gcc-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
cd client/win
cargo build --release --target x86_64-pc-windows-gnu    # target/x86_64-pc-windows-gnu/release/kalino-agent.exe
```

## Run

Put `kalino-agent.exe` in `%LOCALAPPDATA%\Kalino\` and start it. It serves `127.0.0.1:28765`. Then, in WSL:

```bash
kalino live --computer http://127.0.0.1:28765 --computer-token-file /mnt/c/Users/$USER/.config/kalino/agent.token \
    --model deepseek:deepseek-flash "open Notepad"
```
