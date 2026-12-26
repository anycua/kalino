<p align="center"><a href="./README_ZH.md">简体中文</a>　·　<b>English</b></p>

![SkyVox — native voice control for Windows 11](./assets/skyvox-banner.png)

**SkyVox** is a Rust voice companion for Windows 11. Say **“pause the video”** while a browser is playing audio. SkyVox can address the active media session directly, even when the player controls are hidden. Your cursor stays where you left it.

[Quick start](#quick-start)　·　[Speech engines](#speech-engines)　·　[Measurements](#measurements)　·　[Architecture](#architecture)

## From speech to action

![Interaction study showing standby, live transcription, a local pause, file review and a blocked deletion](./assets/skyvox-island-demo.gif)

*Five moments in the island, illustrated at 20 fps. The two spoken requests are “Switch to Edge” and “Pause the video.” Only the second takes the media shortcut.*

The Direct2D island uses points and monospaced characters to show live words, a short confirmation or work in progress. The native renderer targets up to **120 fps** during motion and slows down at rest. The same visual language carries into settings. In daily use the interface stays out of the way, with no persistent console in the tray workflow.

- **Keep the speakers on.** WASAPI timestamps the microphone and playback streams against the same QPC clock. AEC3 tracks four conditions, from learning to active cancellation, headphone isolation or failed convergence. That last state keeps echo protection in place when a video's sound leaks back into the mic.
- **Skip the model on familiar commands.** Once a single command is final, the local parser can route playback to WinRT GSMTC, volume to Core Audio and scrolling to Windows input. Ambiguous requests and multi-step instructions go to the planner.
- **Zero-prompt everyday flow, high-risk guardrails.** Everyday actions—including sending messages, opening web pages, switching windows and scrolling—proceed directly without confirmation. Only high-risk operations such as irreversible deletion, disk formatting, payments or destructive shell commands ask for one-time approval. The animation stops before execution.

## Quick start

Build **SkyVox** on Windows 11 x64 with Rust MSVC, the Windows SDK and Visual Studio C++ Build Tools. From the repository root in PowerShell 7, run

```powershell
pwsh -File .\downstream\windows\build.ps1
.\crates\target\release\skyvox.exe start
```

The build helper expects `C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat` and produces `skyvox.exe`, `skyvox-agent.exe` and `skyvox-hear.exe` with the SkyVox icon embedded. If your tools live elsewhere, open an x64 Developer PowerShell and use the Cargo commands below.

<details>
<summary>Build with Cargo</summary>

```powershell
cargo build --locked --release --manifest-path client/win/Cargo.toml --bin skyvox-agent
cargo build --locked --release --manifest-path crates/voice/Cargo.toml --features directml,cuda --bin skyvox-hear
cargo build --locked --release --manifest-path crates/Cargo.toml -p kalino --bin skyvox --features kalino-voice/directml
```

</details>

Choose a planner at first launch, allow microphone access and let the speech models download. Play a video in Edge, then say **“pause video.”** Press `Ctrl+C` to end a terminal session.

## Speech engines

SkyVox provides three local speech tiers so you can trade latency, accuracy and GPU load per session:

| Tier | Best fit | How it works |
| --- | --- | --- |
| **X-ASR Streaming** | Ultra-low-latency short commands, mixed Chinese/English, busy GPU | Zipformer2 INT8 streaming on CPU (0 MB VRAM). Emits live partials while speaking and finalizes in ~36 ms tail latency. Window context biases hotwords such as Edge, T3, PR, VS Code, Cursor and GitHub. |
| **X-ASR Offline** | High-accuracy short/medium utterances on CPU | Zipformer2 INT8 offline bidirectional decoding on CPU (0 MB VRAM) using the full utterance once speech ends. |
| **PyTorch `qwen3-torch` (and DirectML ONNX)** | Longer, conversational requests without a curated vocabulary | `qwen3-torch` sends each completed utterance and its hotwords to a local PyTorch CUDA server (`http://127.0.0.1:18900/v1/audio/transcriptions`, model `Qwen/Qwen3-ASR-0.6B`, no API key). Alternatively run `qwen3-0.6b` directly via ONNX DirectML. |

Choose one launch profile per session. For X-ASR, point `--voice-model-dir` to a streaming or offline Zipformer2 export containing encoder, decoder and joiner ONNX files plus `tokens.txt` (auto-detected).

```powershell
# X-ASR (streaming or offline Zipformer2 ONNX directory)
.\crates\target\release\skyvox.exe start --voice-model-dir "D:\Models\X-ASR" --hotwords "Edge,T3,PR,VS Code,Cursor,GitHub"

# Qwen3-ASR via ONNX DirectML
.\crates\target\release\skyvox.exe start --voice-preset qwen3-0.6b --voice-device directml

# Qwen3-ASR via an already running local PyTorch server
.\crates\target\release\skyvox.exe start --voice-preset qwen3-torch
```

**Privacy boundary.** All three local tiers can transcribe entirely on the PC once the models are cached. A cloud planner can still receive transcripts and screenshots. Choose a local planner and local tools for an offline workflow.

## Measurements

![X-ASR measurements on Windows 11. Streaming tail 36.1 ms, short-phrase medians 48 and 71.6 ms, local fast path under 200 ms, zero MB of VRAM](./assets/skyvox-benchmark.png)

The **36.1 ms** result is the time left to finalize one **18.2 s** recording after speech ended. For short phrases, median latency was **48 ms** streaming and **71.6 ms** offline. The CPU profile used **312 MB RAM** and **0 MB VRAM**.

The project recorded **under 200 ms** end to end for supported local commands with **zero LLM calls**. Separate cloud trials using visual clicks took **5,410–7,110 ms**. These are different execution paths on the test setup. They do not predict latency for every command or machine.

## Architecture

| Stage | Responsibility |
| --- | --- |
| `client/win` | Native desktop agent, WASAPI capture, Direct2D island, settings and tray |
| `crates/voice` | Echo suppression, turn detection and local recognition |
| `crates/engine` + `crates/desktop` | Command matching, planning, approval checks and native execution |
| `crates/kalino` | Session lifecycle, model selection and embedded recognition |

One command starts the session. The Windows build produces `skyvox.exe` (core), `skyvox-agent.exe` (desktop agent) and `skyvox-hear.exe` (optional standalone speech gateway). Project testing reports **128+ passing regression tests** across audio alignment, both recognition modes, cancellation during final decoding, local commands and guardrails.

## License and attribution

Released under the [Apache License, Version 2.0](./LICENSE), derived from [anycua/kalino](https://github.com/anycua/kalino) (upstream copyright and attribution notices retained).
