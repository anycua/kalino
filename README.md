<p align="center">
  <a href="./README.md"><img src="https://img.shields.io/badge/Language-English-7C5CFF?style=for-the-badge" alt="English" /></a>
  <a href="./README_ZH.md"><img src="https://img.shields.io/badge/%E5%88%87%E6%8D%A2%E8%AF%AD%E8%A8%80-%E7%AE%80%E4%BD%93%E4%B8%AD%E6%96%87-1F2430?style=for-the-badge" alt="简体中文" /></a>
</p>

<p align="center">
  <img src="./assets/skyvox-banner.png" alt="SkyVox — Native Rust Voice Desktop Companion for Windows 11" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/zjc1772665101-source/SkyVox/releases/latest"><img src="https://img.shields.io/badge/Release-v1.0.0-7C5CFF?style=flat-square&logo=github" alt="Release v1.0.0" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D4?style=flat-square&logo=windows11&logoColor=white" alt="Windows 11 x64" />
  <img src="https://img.shields.io/badge/Written%20in-Rust%20Native-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust Native" />
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-2EA043?style=flat-square" alt="License Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/Tests-170%2B%20Passing-F59E0B?style=flat-square" alt="Tests 170+ Passing" />
</p>

<h3 align="center">
  Native Rust voice desktop companion for Windows 11 — 36.1 ms streaming ASR tail, 0 MB VRAM, &lt; 200 ms local desktop control, and a 120 fps Direct2D ASCII Dynamic Island.
</h3>

<p align="center">
  <a href="#quick-start">Quick Start</a>　·　
  <a href="#core-capabilities">Core Capabilities</a>　·　
  <a href="#interface--interaction">Interface &amp; Interaction</a>　·　
  <a href="#speech-engines">Speech Engines</a>　·　
  <a href="#benchmarks">Benchmarks</a>　·　
  <a href="#architecture">Architecture</a>　·　
  <a href="#privacy--license">Privacy &amp; License</a>
</p>

---

**SkyVox** is an open-source, local-first Windows 11 voice desktop agent — a native Rust alternative to cloud computer-use voice agents like **OpenAI Skydive**, giving you **0 MB VRAM** on-device ASR, **&lt; 200 ms** native Windows shortcuts, and full freedom to bring your own model (**ChatGPT**, **Claude**, **DeepSeek**, **Gemini**, or local servers).

Say **"pause the video"** while a browser is playing audio over your speakers. SkyVox cancels speaker playback in real time, finalizes your words on CPU, and dispatches the command straight to Windows **WinRT GSMTC** in **under 200 ms** — with **0 LLM calls**, no stolen focus, and your cursor untouched. When a request is multi-step or open-ended, it seamlessly hands off to your chosen planner with low-friction guardrails reserved strictly for irreversible risk.

---

## Core Capabilities

| Pillar | What SkyVox Delivers |
| --- | --- |
| **120 fps Direct2D ASCII UI** | Large-radius top Dynamic Island, softened obsidian Control Center, full-ASCII chat history panel, quick text bar, and 7-size HiDPI sculpted tray icon — warmed to **0 Rust heap allocations/frame**. |
| **4 Switchable Speech Backends** | One-click switching inside Control Center across **X-ASR Streaming INT8** (0 VRAM), **X-ASR Offline INT8** (0 VRAM, default), **Qwen3-ASR-0.6B GPU** (PyTorch BF16 / ONNX `IoBinding`), and **Custom OpenAI-Compatible API**. |
| **Speaker-Safe Full-Duplex Audio** | Dual-stream WASAPI aligned on a shared **QPC hardware clock** + **4-state AEC3** so YouTube / Bilibili loudspeaker playback never self-triggers or leaks narration into commands. |
| **&lt; 200 ms Local Fast Path** | Deterministic short commands (play/pause, next/prev track, mute/volume, page scroll) hit **WinRT GSMTC**, **Core Audio**, and native input directly — **0 LLM calls**, cursor stays put. |
| **Low-Friction High-Risk Guardrails** | Everyday actions — opening URLs, switching windows, scrolling, and **sending messages/submitting** — run with zero prompts. Only irreversible deletion, disk formatting, destructive shell commands, and payments trigger a **600 ms hold-to-approve** card. |
| **SHA-256 Verified Auto-Update** | Background check against `zjc1772665101-source/SkyVox` Releases with one-click download, mandatory `SHA256SUMS.txt` verification, atomic binary replacement, and automatic relaunch. |

---

## Interface & Interaction

<p align="center">
  <img src="./assets/skyvox-island-demo.gif" alt="SkyVox five-state Dynamic Island interaction demo" width="100%" />
</p>

<p align="center">
  <em>Five Dynamic Island states rendered at 20 fps for illustration: Standby breathing → Live streaming waveform &amp; words → &lt; 200 ms local fast-path receipt → Thinking / acting matrix → 600 ms charging high-risk guard card.</em>
</p>

### 1. Five-State Dynamic Island (`Direct2D` up to 120 fps)

SkyVox replaces bulky Electron overlays with a pure-Rust **Direct2D** surface driven by deterministic SDF particle borders and monospaced ASCII typography. It targets **120 fps** during spring motion, scales down automatically at rest, and runs with **0 Rust heap allocations per frame** once warmed (verified across all 10 UI states in automated tests):

1. **Standby Breathing** — Compact pill with subtle stardust ribbon; docks magnetically at the top center (or any dragged anchor) and stays visible over maximized windows without stealing focus.
2. **Live Listening & Streaming Words** — Ember-to-nebula ASCII waveform jets animate with real mic energy while X-ASR prints live partial words as you speak.
3. **Local Fast-Path Receipt (&lt; 200 ms)** — Instant emerald confirmation badge when a familiar media, volume, or scroll command bypasses the cloud model completely.
4. **Thinking & Executing Matrix** — Rotating nebula ASCII vortex and concise step feed while a planner model executes multi-step desktop or tool actions.
5. **600 ms High-Risk Approval Card** — High-density charging block bar (`░▒▓█`) that requires deliberate confirmation before any destructive or financial action runs.

### 2. Full-Suite Native Surfaces

- **Softened Modern Control Center**: Click the island (never triggered accidentally by hover) to switch speech backends, pick models/providers, tune reasoning effort (`Off / Low / Medium / Extra high`) and `Fast` priority speed, toggle always-listen, adjust mouse guard, record shortcuts, or check for updates.
- **Full-ASCII Chat History Panel**: Optional right-side session log (`Ctrl+Alt+K`) with high-contrast semantic pills — `[ YOU ]`, `[ SKYVOX ]`, `[ TOOL ]`, `[ STEP ]`, `[ WAIT ]`, `[ OK ]`, and `[ ! GUARD ]`.
- **Quick Text Input Bar**: Press `Ctrl+Alt+Enter` anywhere to type a command silently when you prefer not to speak.
- **7-Size HiDPI Sculpted Icon (`skyvox.ico`)**: Embedded natively into `skyvox.exe`, `skyvox-agent.exe`, `skyvox-hear.exe`, taskbar, window titlebars, and system tray — zero persistent console window via `Launch-SkyVox.vbs`.

### 3. Speaker-Safe Full-Duplex Audio (QPC + 4-State AEC3)

Talking to a voice agent while watching a video on speakers usually causes two failures: echo loops or accidental transcription of video dialogue. SkyVox solves this at the driver boundary:

- **Shared QPC Hardware Clock**: WASAPI timestamps both microphone capture and system playback loopback against Windows' monotonic QPC clock (`120 ms` timed alignment buffer = `80 ms` reference lead + `40 ms` jitter absorption), tracking clock drift and device switches cleanly.
- **4-State AEC3 State Machine**: Explicitly tracks **Learning → Active Cancellation → Headphone Isolation → Convergence-Failure Guard**. Even if room acoustics prevent full filter convergence, the fallback guard stays engaged so speaker audio does not trigger phantom commands.

### 4. Low-Friction Guardrails, Mouse Guard & Global Hotkeys

- **Zero-Prompt Everyday Flow**: Opening web pages, switching apps, scrolling, clipboard reads, and **sending messages / submitting forms** execute without nagging popups.
- **Strict High-Risk Boundary**: One-time approval (`DEFAULT_ASKS = ["delete", "pay"]`) catches irreversible deletion (`rm`, `Remove-Item`, `git reset --hard`, `git clean -f`, `Shift+Delete`, Delete buttons), disk formatting (`format`, `Clear-Disk`, `Format-Volume`, `diskpart`), destructive system commands (`shutdown`, `reg delete`, `bcdedit`, `icacls`, `Invoke-Expression`), destructive/payment MCP tools, and payment/transfer confirmations. Calculator/keypad digit backspaces are recognized and never falsely blocked.
- **3-Tier Mouse Guard**:
  - **Relaxed** *(default)* — Ignores small accidental bumps; move farther or click to take over.
  - **Click Only** — Ignores mouse movement completely; click or press a key to take over.
  - **Strict** — Any mouse movement pauses the agent and hands control right back.
- **Five recordable global shortcuts**. Each action accepts a primary and a secondary binding. Tap a function key, chord, or either Ctrl, Alt, Shift, or Win key twice or three times, for example `2x Right Ctrl` or `3x Left Shift`. Press again within 380 ms of release. Multi-tap modifiers trigger on a clean final release, or after a 280 ms final hold for push-to-talk. Each chord can have only one tap count so shorter bindings cannot preempt longer ones.

| Action | Default Shortcut | Behavior |
| --- | --- | --- |
| **Talk** | `Ctrl+Alt+Space` | Tap to toggle listening, or hold for push-to-talk |
| **Always Listen** | `Ctrl+Alt+L` | Toggle continuous hands-free listening |
| **Emergency Stop** | `Ctrl+Alt+Esc` | Immediately abort speech decoding or active desktop actions |
| **Quick Text Bar** | `Ctrl+Alt+Enter` | Open the lightweight text command bar anywhere |
| **Chat History Panel** | `Ctrl+Alt+K` | Toggle the full-ASCII conversation log sidebar |

---

## Speech Engines

Switch between **4 speech recognition tiers** directly inside **Control Center → More settings** without editing config files by hand. Only **`X-ASR Offline INT8`** is bundled in the installer (highest bidirectional accuracy at just **71.6 ms** short-phrase median, **0 MB VRAM**); optional local models (**`X-ASR Streaming INT8`** and **`Qwen3-ASR-0.6B GPU`**) are **never downloaded silently in the background** — SkyVox prompts for your confirmation when you click to use them and downloads them on demand with SHA-256 verification:

| Backend | Compute &amp; Footprint | Speed (Same-Machine Measured) | Best For |
| --- | --- | --- | --- |
| **`X-ASR Offline INT8`** *(Default)* | Pure Rust CPU · **~310 MB RAM** · **0 MB VRAM** | **71.6 ms** short-phrase P50 · **635 ms** on 18.2 s utterance | Everyday default: full-utterance bidirectional context for higher Chinese/English accuracy while staying near-instant with zero VRAM usage. Includes dynamic window hotwords (`Edge`, `T3`, `PR`, `VS Code`, `Cursor`, `GitHub`). |
| **`X-ASR Streaming INT8`** | Pure Rust CPU · **~295–312 MB RAM** · **0 MB VRAM** | **36.1 ms** tail on 18.2 s utterance · **48 ms** short-phrase P50 | Live word-by-word captions while speaking and ultra-low tail latency on long continuous dictation. |
| **`Qwen3-ASR-0.6B GPU`** | Local GPU (`PyTorch CUDA BF16` server or Rust `ONNX DirectML/CUDA` with `IoBinding` GPU-resident KV cache) | Full local LLM-grade ASR (`3,720 ms` realtime tail / `6,141 ms` batch on 18.2 s utterance) | Long conversational dictation and open vocabulary. The PyTorch server supports **three idle VRAM policies** (`Keep VRAM` / `Offload to RAM` with 0 MB PyTorch VRAM & **~627 ms** hot wake / `Full Unload` terminating the GPU worker for **0 MB total VRAM + ~38 MB RAM**) with configurable `3 / 5 / 10 min` idle timeout. Changes take effect immediately. DirectML fallback does not offer these controls. |
| **`Custom OpenAI-Compatible API`** | Remote or self-hosted `/v1/audio/transcriptions` | Depends on provider (Groq, OpenAI, SiliconFlow, self-hosted Whisper, etc.) | Cloud-scale multilingual accuracy or custom Whisper deployments. Configure Base URL, model name, and API key directly in Control Center — keys are **masked in UI** and injected at runtime via **process-scoped environment variable** (`SKYVOX_CUSTOM_STT_KEY`), never passed on command lines. |

### Supported Planning Models

While local fast-path commands execute with **0 LLM calls**, complex multi-step tasks route to whichever planner you configure via `skyvox login` or **More settings → Models and providers**:

- **ChatGPT Plan Sign-In** (interactive OAuth with Control Center reasoning effort & priority speed toggles)
- **API Keys with Optional USD Spending Cap**: Claude, DeepSeek, Gemini, OpenAI
- **Self-Hosted & Custom OpenAI-Compatible Endpoints**: vLLM, llama.cpp, Ollama, LM Studio, or any Chat Completions API

---

## Benchmarks

<p align="center">
  <img src="./assets/skyvox-benchmark.png" alt="SkyVox Windows 11 Benchmark — 36.1 ms streaming tail, under 200 ms local fast path, 0 MB VRAM" width="100%" />
</p>

Measured on the same Windows 11 machine (**Intel Core i9-13900HX · NVIDIA RTX 5060 Laptop GPU 8 GB · Windows 11 Native**, 12-WAV benchmark corpus):

### Speech Recognition Latency & Footprint

| Engine / Mode | Execution Path | Short-Phrase P50 | 18.2 s Long-Utterance Tail / Total | Memory / VRAM |
| --- | --- | --- | --- | --- |
| **SkyVox X-ASR Streaming INT8** | Pure Rust Zipformer2 (CPU) | **48 ms** | **36.1 ms** tail *(103× faster vs realtime)* | **~295–312 MB RAM · 0 MB VRAM** |
| **SkyVox X-ASR Offline INT8** | Pure Rust Zipformer2 bidirectional (CPU) | **71.6 ms** | **635 ms** full utterance | **0 MB VRAM** |
| **SenseVoice-Small INT8** *(baseline)* | CPU 8 threads | — | 350 ms | CPU RAM |
| **Qwen3-ASR-0.6B · Realtime Tail** | Local GPU (ONNX CUDA `IoBinding` KV / PyTorch BF16) | — | 3,720 ms tail | ~1,500 MB+ RAM &amp; GPU VRAM |
| **Qwen3-ASR-0.6B · Batch** | Local GPU full batch | — | 6,141 ms | ~1,500 MB+ RAM &amp; GPU VRAM |

### End-to-End Desktop Command Latency

| Execution Path | Scenario | Measured E2E Latency | LLM Calls | Cursor &amp; Focus |
| --- | --- | --- | --- | --- |
| **SkyVox Native Fast Path** | Streaming ASR + WinRT GSMTC / Core Audio / Native Scroll | **&lt; 200 ms** | **0** | Untouched |
| **Cloud Vision-Click** *(click completed)* | Screenshot → Cloud VLM → visual click | 5,410 ms | 1+ | Moves cursor / focus |
| **Cloud Vision-Click** *(final reply)* | Screenshot → Cloud VLM → click → final reply | 7,110 ms | 1+ | Moves cursor / focus |

> [!NOTE]
> Fast-path and cloud vision-click numbers represent distinct execution paths on the test machine and do not imply identical timing across every task, model, or hardware configuration.

---

## Quick Start

### Option A — Ready-to-Run Windows 11 Release *(Recommended)*

1. Go to the [**Latest Release**](https://github.com/zjc1772665101-source/SkyVox/releases/latest) and choose either package:
   - **Installer with X-ASR Offline Built In *(Recommended)***: Download **`SkyVox-v1.0.1-Setup.exe`** and double-click to install. Bundles the **X-ASR Offline INT8** model (`models\zipformer-offline`, **71.6 ms** median, **0 MB VRAM** ready out of the box), requires no admin rights, creates desktop &amp; Start Menu shortcuts with the SkyVox icon, and launches silently into the system tray.
   - **Lightweight Portable ZIP *(No Bundled Models)***: Download **`SkyVox-v1.0.1-windows-x64.zip`**, extract to any folder (e.g. `%LOCALAPPDATA%\Programs\SkyVox`), and double-click **`Launch-SkyVox.vbs`** for silent tray launch (also used by the built-in auto-updater for fast in-place binary upgrades without re-downloading models).
2. *(Optional)* Verify file integrity against **`SkyVox-v1.0.1-SHA256SUMS.txt`**:
   ```powershell
   Get-FileHash .\SkyVox-v1.0.1-Setup.exe -Algorithm SHA256
   ```
3. Run `.\skyvox.exe login` (or open **Dynamic Island → More settings → Models and providers**) to sign in to ChatGPT or configure Claude / DeepSeek / Gemini / OpenAI / a local server.
4. Open **More settings** anytime to switch between `X-ASR Stream` / `X-ASR Offline` / `Qwen3 GPU` / `Custom API`, or click **Check for updates** for a **SHA-256 verified** one-click upgrade.

> **Try it immediately:** Play any video in Edge or Chrome over your speakers and say **"pause the video"**. *(Note: Silent tray scripts use PowerShell 7 `pwsh.exe`; if not installed yet, run `winget install Microsoft.PowerShell` or launch `skyvox.exe start` directly.)*

### Option B — Build from Source

<details>
<summary>Expand Windows 11 x64 Cargo build &amp; CLI launch profiles</summary>

#### Prerequisites

- Windows 11 x64
- Rust MSVC toolchain (`stable-x86_64-pc-windows-msvc`)
- Windows 10/11 SDK + Visual Studio C++ Build Tools

#### Build

From the repository root in PowerShell 7:

```powershell
pwsh -File .\downstream\windows\build.ps1
.\crates\target\release\skyvox.exe start
```

`build.ps1` looks for `C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat` and produces `skyvox.exe`, `skyvox-agent.exe`, and `skyvox-hear.exe` with `assets/skyvox.ico` embedded. If your Build Tools live elsewhere, open an **x64 Native Tools / Developer PowerShell** and run Cargo directly:

```powershell
cargo build --locked --release --manifest-path client/win/Cargo.toml --bin skyvox-agent
cargo build --locked --release --manifest-path crates/voice/Cargo.toml --features directml,cuda --bin skyvox-hear
cargo build --locked --release --manifest-path crates/Cargo.toml -p kalino --bin skyvox --features kalino-voice/directml
```

#### CLI Speech Launch Profiles

Point `--voice-model-dir` to a streaming or offline Zipformer2 ONNX folder (`encoder`/`decoder`/`joiner` ONNX + `tokens.txt`, auto-detected), or pick a Qwen3 GPU preset:

```powershell
# X-ASR (streaming or offline Zipformer2 ONNX directory)
.\crates\target\release\skyvox.exe start --voice-model-dir "D:\Models\X-ASR" --hotwords "Edge,T3,PR,VS Code,Cursor,GitHub"

# Qwen3-ASR via ONNX DirectML
.\crates\target\release\skyvox.exe start --voice-preset qwen3-0.6b --voice-device directml

# Qwen3-ASR via an already running local PyTorch server
.\crates\target\release\skyvox.exe start --voice-preset qwen3-torch
```

You can also target any OpenAI-compatible transcription API directly from CLI (API key read from environment variable):

```powershell
$env:SKYVOX_CUSTOM_STT_KEY = "sk-..."
.\skyvox.exe start --stt-url "https://api.openai.com/v1/audio/transcriptions" --stt-model "whisper-1" --stt-key-env SKYVOX_CUSTOM_STT_KEY
```

</details>

---

## Architecture

```mermaid
flowchart LR
    MIC["WASAPI Mic + Playback Loopback"] --> QPC["QPC Timed Aligner + 4-State AEC3"]
    QPC --> ASR["Speech Engine<br/>X-ASR Stream / Offline · Qwen3 GPU · Custom API"]
    ASR --> PARSE{"Deterministic<br/>Short Command?"}
    PARSE -- "Yes (< 200 ms, 0 LLM)" --> FAST["WinRT GSMTC / Core Audio / Native Scroll"]
    PARSE -- "No (Complex / Multi-Step)" --> PLAN["Planner Model<br/>ChatGPT · Claude · DeepSeek · Gemini · Local LLM"]
    PLAN --> GUARD{"High-Risk<br/>Guardrail?"}
    GUARD -- "Everyday Action" --> EXEC["Native Desktop / MCP / Background CUA"]
    GUARD -- "Delete / Format / Pay" --> CARD["600 ms Hold-to-Approve Card"]
    CARD -- "Approved Once" --> EXEC
    FAST --> UI["120 fps Direct2D ASCII Dynamic Island & Panel"]
    EXEC --> UI
```

### Workspace & Binaries

| Module | Responsibility |
| --- | --- |
| `client/win` (`skyvox-agent.exe`) | Native Windows 11 desktop agent, WASAPI dual-stream capture, 120 fps Direct2D ASCII Dynamic Island, Control Center, Chat Panel, quick input bar, hotkeys, and 7-size HiDPI tray. |
| `crates/voice` (`skyvox-hear.exe`) | 4-state AEC3 echo cancellation, turn endpointing, Zipformer2 INT8 streaming &amp; offline decoders, Qwen3-ASR ONNX CUDA/DirectML `IoBinding` KV-cache engine, and async cancellation. |
| `crates/engine` + `crates/desktop` | Deterministic `< 200 ms` command matcher (`fast_cmd`), WinRT GSMTC &amp; Core Audio control (`media`), MCP &amp; background CUA execution, and session orchestration. |
| `crates/judge` | High-risk safety engine (`safety.rs`) — zero-prompt everyday flow, destructive shell/UI/MCP/payment detection, and calculator keypad false-positive protection. |
| `crates/kalino` (`skyvox.exe`) | CLI entry point, provider &amp; speech profile management, model login, embedded recognition, and session lifecycle. |
| `downstream/windows/` | Zero-console launcher (`Launch-SkyVox.vbs`), 4-mode ASR switcher with automatic VRAM cleanup (`Switch-SkyVox-ASR.ps1`), and SHA-256 verified auto-updater (`Update-SkyVox.ps1`). |

### Quality Verification

- **170+ automated tests passing** (`0 warnings`, `0 failures`):
  - `client/win`: **71 passed** (including 10-state warmed Direct2D 0-heap-allocation verification, ASCII visual geometry, and Control Center hit-testing)
  - Core workspace: **67 passed** (`fast_cmd`, `hybrid`, `skyvox_cli`, `remote_stt`, `safety`, `places`)
  - `crates/voice`: **26 passed** (Zipformer2 streaming/offline, Qwen3 CUDA `IoBinding` KV residency, AEC3 states, async finalization cancel)
  - `crates/agent`: **6 passed** (QPC hardware timestamp duplex alignment &amp; menus)

---

## Privacy & License

### Privacy Boundary

- **100% On-Device Transcription**: Once model weights are cached locally, `X-ASR Streaming`, `X-ASR Offline`, and local `Qwen3-ASR` transcribe entirely on your PC with zero audio leaving the machine.
- **Secret Hygiene**: Custom STT API keys are masked in the UI and passed strictly via a process-scoped environment variable (`SKYVOX_CUSTOM_STT_KEY`) — never exposed on process command lines.
- **Cloud Planner Choice**: If you select a cloud planner (ChatGPT, Claude, DeepSeek, Gemini, OpenAI), transcripts and screen context for complex tasks are sent to that provider. For a fully air-gapped workflow, pair local X-ASR with a local OpenAI-compatible server (`Ollama` / `llama.cpp` / `vLLM` / `LM Studio`).

### License & Attribution

Released under the [**Apache License, Version 2.0**](./LICENSE).

SkyVox is an independent Windows 11 native evolution derived from [**anycua/kalino**](https://github.com/anycua/kalino), retaining all upstream copyright and attribution notices in accordance with Apache-2.0.
