# Downstream Patch Series (`personal/windows`)

Upstream base: `anycua/kalino` `main` (`012ec2e`, v0.2.1)

## Included Features (Ready for Atomic Upstream PR Extraction)

| ID | Feature | Scope | Status | Related Issue |
| :--- | :--- | :--- | :--- | :--- |
| P0.1 | Native Windows MSVC `kalino-agent.exe` path discovery | `crates/desktop/src/own.rs` | Implemented & tested | - |
| P1.1 | ChatGPT OAuth `iat` 30s clock-skew tolerance | `crates/models/src/chatgpt.rs` | Implemented & tested | `anycua/kalino#4` |
| P1.2 | Unconditional Windows stop-channel initialization (`agent.hand.hearing()`) | `client/win/src/main.rs` | Implemented & tested | `anycua/kalino#2` |
| P1.3 | ChatGPT opt-in Fast mode (`service_tier: "priority"`) with safe single fallback | `crates/models/`, `crates/kalino/` | Implemented & tested | `anycua/kalino#1` |
| P1.4 | Persistent ChatGPT `reasoning` & `speed` prefs + context-preserving hot-switch in tray | `crates/kalino/`, `crates/planner/`, `crates/engine/`, `crates/agent/` | Implemented & tested | `anycua/kalino#2` |
| P2.1 | Hook-free Win32 `RegisterHotKey` global hotkeys (`Ctrl+Alt+Space`, `Ctrl+Alt+Esc`, `Ctrl+Alt+K`) | `client/win/src/{hotkey.rs, win/hotkey.rs}` | Implemented & tested | `anycua/kalino#2` |
| P2.2 | Assistant reply semantic field (`kind: "reply"`) & hidden-panel fading HUD bubble | `crates/desktop/`, `crates/engine/`, `client/win/src/bubble.rs` | Implemented & tested | `anycua/kalino#4` |
| P2.3 | Windows `Desktop` input generation takeover guard + comfortable deadzone mouse guard (`relaxed`/`click_only`/`strict`) | `client/win/src/{motion.rs, win/takeover.rs, win/input.rs, win/ui.rs}` | Implemented & tested | `anycua/kalino#4` |
| P2.4 | Granular ChatGPT sign-out & account switch (preserves other API keys) | `crates/kalino/src/{providers,menu}.rs`, `crates/agent/src/model_menu.rs` | Implemented & tested | `anycua/kalino#4` |
| P3.1 | Explicit `SpeechSource` enum & `kalino start --qvoice` external voice gateway support | `crates/kalino/src/{cli,session,start,live}.rs` | Implemented & tested | `anycua/kalino#3` |
