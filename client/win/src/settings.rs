//! What the user has set, kept in a file from one start to the next: the key they tap to be
//! heard, whether they are heard all the time, whether the conversation panel shows, and where they put it.

use crate::hand::RIGHT_CTRL;
use crate::hotkey::{HotkeyAction, HotkeyConfig};
use crate::lang;
use crate::motion::MouseGuard;
use crate::wire::Json;
use serde_json::{json, Value};
use std::path::Path;

/// A left, a top, a width and a height, in logical units.
pub type Place = [f64; 4];

/// Selectable speech-recognition (ASR) backend persisted in `settings.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AsrBackend {
    #[default]
    XAsrOffline,
    XAsrStream,
    Qwen3Torch,
    CustomApi,
}

impl AsrBackend {
    pub const ALL: [AsrBackend; 4] = [
        AsrBackend::XAsrOffline,
        AsrBackend::XAsrStream,
        AsrBackend::Qwen3Torch,
        AsrBackend::CustomApi,
    ];

    /// Stable CLI & JSON mode identifier.
    pub const fn cli_mode(self) -> &'static str {
        match self {
            AsrBackend::XAsrStream => "xasr-stream",
            AsrBackend::XAsrOffline => "xasr-offline",
            AsrBackend::Qwen3Torch => "qwen3-torch",
            AsrBackend::CustomApi => "custom-api",
        }
    }

    pub const fn as_str(self) -> &'static str {
        self.cli_mode()
    }

    pub fn from_str_or_default(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "xasr-stream" | "xasr_stream" | "stream" => AsrBackend::XAsrStream,
            "xasr-offline" | "xasr_offline" | "offline" => AsrBackend::XAsrOffline,
            "qwen3-torch" | "qwen3_torch" | "qwen3" | "qwen" => AsrBackend::Qwen3Torch,
            "custom-api" | "custom_api" | "custom" => AsrBackend::CustomApi,
            _ => AsrBackend::XAsrOffline,
        }
    }

    /// Short label rendered inside the 4-segment Control Center picker.
    pub fn label(self) -> &'static str {
        let zh = lang::code() == "zh";
        match (self, zh) {
            (AsrBackend::XAsrStream, true) => "X-ASR 流式",
            (AsrBackend::XAsrStream, false) => "X-ASR Stream",
            (AsrBackend::XAsrOffline, true) => "X-ASR 离线",
            (AsrBackend::XAsrOffline, false) => "X-ASR Offline",
            (AsrBackend::Qwen3Torch, true) => "Qwen3 GPU",
            (AsrBackend::Qwen3Torch, false) => "Qwen3 GPU",
            (AsrBackend::CustomApi, true) => "自定义 API",
            (AsrBackend::CustomApi, false) => "Custom API",
        }
    }

    /// Concise capability description shown beneath the picker.
    pub fn description(self) -> &'static str {
        let zh = lang::code() == "zh";
        match (self, zh) {
            (AsrBackend::XAsrStream, true) => "0 显存 · 36ms 边说边出字",
            (AsrBackend::XAsrStream, false) => "0 VRAM · 36ms live streaming",
            (AsrBackend::XAsrOffline, true) => "0 显存 · 71ms 双向高精度",
            (AsrBackend::XAsrOffline, false) => "0 VRAM · 71ms high-accuracy offline",
            (AsrBackend::Qwen3Torch, true) => "本地 GPU · PyTorch 或 DirectML",
            (AsrBackend::Qwen3Torch, false) => "Local GPU · PyTorch or DirectML",
            (AsrBackend::CustomApi, true) => "OpenAI 兼容语音转写接口（URL / 模型 / Key）",
            (AsrBackend::CustomApi, false) => "OpenAI-compatible STT API (URL / model / key)",
        }
    }
}

/// Idle GPU VRAM management policy for local Qwen3-ASR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QwenIdlePolicy {
    KeepInVram,
    #[default]
    OffloadToRam,
    FullUnload,
}

impl QwenIdlePolicy {
    pub const ALL: [QwenIdlePolicy; 3] = [
        QwenIdlePolicy::KeepInVram,
        QwenIdlePolicy::OffloadToRam,
        QwenIdlePolicy::FullUnload,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            QwenIdlePolicy::KeepInVram => "keep",
            QwenIdlePolicy::OffloadToRam => "ram",
            QwenIdlePolicy::FullUnload => "unload",
        }
    }

    pub fn from_str_or_default(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "keep" | "vram" | "resident" => QwenIdlePolicy::KeepInVram,
            "ram" | "cpu" | "offload" => QwenIdlePolicy::OffloadToRam,
            "unload" | "evict" | "full" => QwenIdlePolicy::FullUnload,
            _ => QwenIdlePolicy::OffloadToRam,
        }
    }

    pub fn label(self) -> &'static str {
        let zh = lang::code() == "zh";
        match (self, zh) {
            (QwenIdlePolicy::KeepInVram, true) => "常驻显存",
            (QwenIdlePolicy::KeepInVram, false) => "Keep VRAM",
            (QwenIdlePolicy::OffloadToRam, true) => "卸回内存",
            (QwenIdlePolicy::OffloadToRam, false) => "Offload to RAM",
            (QwenIdlePolicy::FullUnload, true) => "彻底卸载",
            (QwenIdlePolicy::FullUnload, false) => "Full Unload",
        }
    }

    pub fn description(self, mins: u16) -> String {
        let zh = lang::code() == "zh";
        match (self, zh) {
            (QwenIdlePolicy::KeepInVram, true) => "保持常驻显存（零唤醒延迟）".into(),
            (QwenIdlePolicy::KeepInVram, false) => "Stay resident in VRAM (zero wake latency)".into(),
            (QwenIdlePolicy::OffloadToRam, true) => {
                format!("空闲 {mins} 分钟后移至内存 · 快速唤醒")
            }
            (QwenIdlePolicy::OffloadToRam, false) => {
                format!("Move to RAM after {mins} min · Fast wake")
            }
            (QwenIdlePolicy::FullUnload, true) => {
                format!("空闲 {mins} 分钟后释放模型 · 下次需重新加载")
            }
            (QwenIdlePolicy::FullUnload, false) => {
                format!("Unload after {mins} min · Cold start next time")
            }
        }
    }
}

pub const DEFAULT_QWEN_IDLE_MINS: u16 = 5;

pub fn next_qwen_idle_mins(current: u16) -> u16 {
    match current {
        0..=3 => 5,
        4..=5 => 10,
        _ => 3,
    }
}

/// Resolves the Hugging Face hub cache directory (`HF_HUB_CACHE` / `HUGGINGFACE_HUB_CACHE` / `HF_HOME` / `~/.cache/huggingface/hub`).
pub fn hf_hub_dir() -> std::path::PathBuf {
    let env_path = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    if let Some(p) = env_path("HF_HUB_CACHE").or_else(|| env_path("HUGGINGFACE_HUB_CACHE")) {
        return p;
    }
    if let Some(hf) = env_path("HF_HOME") {
        return hf.join("hub");
    }
    let cache = env_path("XDG_CACHE_HOME").unwrap_or_else(|| {
        env_path("HOME")
            .or_else(|| env_path("USERPROFILE"))
            .unwrap_or_default()
            .join(".cache")
    });
    cache.join("huggingface").join("hub")
}

/// Checks whether the local model files required for `backend` are already installed on disk.
/// Never initiates any network download.
pub fn asr_model_ready(backend: AsrBackend, install_dir: Option<&Path>, hf_hub: &Path) -> bool {
    asr_model_ready_in(backend, install_dir, hf_hub, true)
}

pub fn asr_model_ready_in(
    backend: AsrBackend,
    install_dir: Option<&Path>,
    hf_hub: &Path,
    check_dev_fallback: bool,
) -> bool {
    let extra = check_dev_fallback.then(|| std::env::var_os("SKYVOX_RUNTIME_DIR"))
        .flatten().filter(|p| !p.is_empty()).map(std::path::PathBuf::from);
    let exists = |relative: &str| {
        install_dir.into_iter().chain(extra.as_deref()).any(|dir| dir.join(relative).is_file())
    };
    let has_zipformer = |sub: &str| exists(&format!("models/{sub}/tokens.txt"));
    let has_qwen3_torch = || {
        exists("qwen3-torch-venv/Scripts/python.exe")
            && exists("qwen3_torch_stt_server.py")
            && exists("models/Qwen3-ASR-0.6B/config.json")
    };
    let has_qwen3_onnx = || {
        let snap = hf_hub
            .join("models--csukuangfj2--sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25")
            .join("snapshots")
            .join("68818b2313fe77bd06f6a7c5068ff3ef59d02b8a");
        ["conv_frontend.onnx", "encoder.int8.onnx", "decoder.int8.onnx"]
            .iter()
            .all(|f| snap.join(f).is_file())
    };
    match backend {
        AsrBackend::XAsrStream => has_zipformer("zipformer-480ms"),
        AsrBackend::XAsrOffline => has_zipformer("zipformer-offline"),
        AsrBackend::Qwen3Torch => has_qwen3_torch() || has_qwen3_onnx(),
        AsrBackend::CustomApi => true,
    }
}

/// Masks an API key for UI display so secrets are never shown in plain text.
pub fn mask_api_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let prefix: String = trimmed.chars().take(3).collect();
    if trimmed.chars().count() >= 6 && prefix.is_ascii() {
        format!("{prefix}••••")
    } else if lang::code() == "zh" {
        "Key 已配置".into()
    } else {
        "Key set".into()
    }
}

/// Produces a concise, secret-safe summary of the configured custom STT endpoint.
pub fn custom_stt_summary(url: &str, model: &str, key: &str) -> String {
    let zh = lang::code() == "zh";
    let url = url.trim();
    if url.is_empty() {
        return if zh {
            "未配置自定义 API，点击填写地址 / 模型 / Key".into()
        } else {
            "Custom API not set — click to configure URL / model / key".into()
        };
    }
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .trim_end_matches('/');
    let mut parts = vec![host.to_string()];
    let model = model.trim();
    if !model.is_empty() {
        parts.push(model.to_string());
    }
    let masked = mask_api_key(key);
    if !masked.is_empty() {
        parts.push(masked);
    }
    parts.join(" · ")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub trigger: Vec<u16>,
    /// Heard all the time or not, as the user chose; None until they have.
    pub always: Option<bool>,
    /// Whether the right-side conversation panel shows; None defaults to false (pure island mode).
    pub panel: Option<bool>,
    /// Where the user put the panel and how big they made it; None until they have.
    pub place: Option<Place>,
    /// Global shortcuts. The always_listen binding is independent of the root boolean.
    pub hotkeys: HotkeyConfig,
    /// Mouse guard sensitivity policy: `"relaxed"` (default), `"click_only"`, or `"strict"`.
    pub mouse_guard: MouseGuard,
    /// Whether the top Dynamic Island capsule is shown; None defaults to true.
    pub island: Option<bool>,
    /// Optional user-dragged top-left origin `[x, y]` in logical units; None means centred at the top.
    pub island_pos: Option<[f64; 2]>,
    /// Active speech recognition backend (`"xasr-offline"` default).
    pub asr_backend: AsrBackend,
    /// Custom OpenAI-compatible STT API base URL (used when `asr_backend == CustomApi`).
    pub custom_stt_url: String,
    /// Custom STT model name (optional, e.g. `"whisper-1"`).
    pub custom_stt_model: String,
    /// Custom STT API key (optional; never passed on process command lines or shown in plaintext).
    pub custom_stt_key: String,
    /// Idle GPU VRAM policy for Qwen3 (`"ram"` default: offload to RAM for ~1s hot wake).
    pub qwen_idle_policy: QwenIdlePolicy,
    /// Inactivity timeout in minutes before Qwen3 idle VRAM release triggers (default 5).
    pub qwen_idle_mins: u16,
}

impl Settings {
    /// The settings a file holds; what it lacks is as at the first start.
    pub fn of(v: &Value) -> Settings {
        let trigger: Vec<u16> = v["trigger"].as_array().map_or(vec![], |a| {
            a.iter().filter_map(|k| k.as_u64()).filter_map(|k| u16::try_from(k).ok()).collect()
        });
        let place: Vec<f64> = v["place"].as_array().map_or(vec![], |a| a.iter().filter_map(Value::as_f64).collect());
        let island_pos: Vec<f64> = v["island_pos"]
            .as_array()
            .map_or(vec![], |a| a.iter().filter_map(Value::as_f64).filter(|n| n.is_finite()).collect());
        let hk = &v["hotkeys"];
        let hk_alt = &v["hotkeys_alt"];
        let read_pair = |action: HotkeyAction| -> (String, String) {
            let key = action.key_name();
            if let Some(arr) = hk[key].as_array() {
                let first = arr.first().and_then(Value::as_str);
                let second = arr.get(1).and_then(Value::as_str).or_else(|| hk_alt[key].as_str());
                return (
                    HotkeyConfig::normalized_or_default(action, first),
                    HotkeyConfig::normalized_optional(second),
                );
            }
            (
                HotkeyConfig::normalized_or_default(action, hk[key].as_str()),
                HotkeyConfig::normalized_optional(hk_alt[key].as_str()),
            )
        };
        let (listen, listen_alt) = read_pair(HotkeyAction::Listen);
        let (always_listen, always_listen_alt) = read_pair(HotkeyAction::AlwaysListen);
        let (stop, stop_alt) = read_pair(HotkeyAction::Stop);
        let (panel, panel_alt) = read_pair(HotkeyAction::Panel);
        let (quick, quick_alt) = read_pair(HotkeyAction::Quick);
        let hotkeys = HotkeyConfig {
            listen,
            always_listen,
            stop,
            panel,
            quick,
            listen_alt,
            always_listen_alt,
            stop_alt,
            panel_alt,
            quick_alt,
        };
        let mouse_guard = v["mouse_guard"]
            .as_str()
            .map(MouseGuard::from_str_or_default)
            .unwrap_or_default();
        let asr_backend = v["asr_backend"]
            .as_str()
            .map(AsrBackend::from_str_or_default)
            .unwrap_or_default();
        let custom_stt_url = v["custom_stt_url"].as_str().unwrap_or("").trim().to_string();
        let custom_stt_model = v["custom_stt_model"].as_str().unwrap_or("").trim().to_string();
        let custom_stt_key = v["custom_stt_key"].as_str().unwrap_or("").trim().to_string();
        let qwen_idle_policy = v["qwen_idle_policy"]
            .as_str()
            .map(QwenIdlePolicy::from_str_or_default)
            .unwrap_or_default();
        let qwen_idle_mins = v["qwen_idle_mins"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&n| (1..=120).contains(&n))
            .unwrap_or(DEFAULT_QWEN_IDLE_MINS);
        Settings {
            trigger: if trigger.is_empty() { vec![RIGHT_CTRL] } else { trigger },
            always: v["always_listen"].as_bool(),
            panel: v["panel"].as_bool(),
            place: Place::try_from(place).ok(),
            hotkeys,
            mouse_guard,
            island: v["island"].as_bool(),
            island_pos: <[f64; 2]>::try_from(island_pos).ok(),
            asr_backend,
            custom_stt_url,
            custom_stt_model,
            custom_stt_key,
            qwen_idle_policy,
            qwen_idle_mins,
        }
    }

    /// The settings as the file holds them. A choice the user has not made is left out: written down with the others,
    /// it would read as theirs from then on, whatever the first start comes to be ("always", an older agent's, was
    /// written so, and is not read).
    pub fn json(&self) -> Value {
        let mut out = Json::new();
        out.insert("trigger".into(), json!(self.trigger));
        if let Some(panel) = self.panel {
            out.insert("panel".into(), json!(panel));
        }
        if let Some(always) = self.always {
            out.insert("always_listen".into(), json!(always));
        }
        if let Some(place) = self.place {
            out.insert("place".into(), json!(place));
        }
        if let Some(island) = self.island {
            out.insert("island".into(), json!(island));
        }
        if let Some(pos) = self.island_pos {
            out.insert("island_pos".into(), json!(pos));
        }
        out.insert(
            "hotkeys".into(),
            json!({
                "listen": self.hotkeys.listen,
                "always_listen": self.hotkeys.always_listen,
                "stop": self.hotkeys.stop,
                "panel": self.hotkeys.panel,
                "quick": self.hotkeys.quick,
            }),
        );
        if self.hotkeys.has_any_alt() {
            let mut alt_map = Json::new();
            for action in HotkeyAction::ALL {
                let raw = self.hotkeys.get_slot(action, crate::hotkey::HotkeySlot::Secondary).trim();
                if !raw.is_empty() {
                    alt_map.insert(action.key_name().into(), json!(raw));
                }
            }
            out.insert("hotkeys_alt".into(), Value::Object(alt_map));
        }
        out.insert("mouse_guard".into(), json!(self.mouse_guard.as_str()));
        out.insert("asr_backend".into(), json!(self.asr_backend.as_str()));
        out.insert("qwen_idle_policy".into(), json!(self.qwen_idle_policy.as_str()));
        out.insert("qwen_idle_mins".into(), json!(self.qwen_idle_mins));
        if !self.custom_stt_url.trim().is_empty() {
            out.insert("custom_stt_url".into(), json!(self.custom_stt_url.trim()));
        }
        if !self.custom_stt_model.trim().is_empty() {
            out.insert("custom_stt_model".into(), json!(self.custom_stt_model.trim()));
        }
        if !self.custom_stt_key.trim().is_empty() {
            out.insert("custom_stt_key".into(), json!(self.custom_stt_key.trim()));
        }
        Value::Object(out)
    }

    /// Heard all the time, unless the user has turned it off: an agent just started is one to speak to.
    pub fn hears_always(&self) -> bool {
        self.always.unwrap_or(true)
    }

    /// Whether the right-side conversation panel is enabled (defaults to false for pure Dynamic Island mode).
    pub fn shows_panel(&self) -> bool {
        self.panel.unwrap_or(false)
    }

    /// Whether the top Dynamic Island capsule is enabled (defaults to true until hidden by the user).
    pub fn shows_island(&self) -> bool {
        self.island.unwrap_or(true)
    }

    pub fn load(file: &Path) -> Settings {
        let held = std::fs::read(file).ok();
        Settings::of(&held.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null))
    }

    pub fn save(&self, file: &Path) {
        if let Some(folder) = file.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let _ = std::fs::write(file, serde_json::to_vec_pretty(&self.json()).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asr_model_ready_checks_each_local_backend_independently() {
        let tmp = std::env::temp_dir().join(format!("skyvox-asr-ready-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let install = tmp.join("app");
        let hf = tmp.join("hf");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&hf).unwrap();

        assert!(!asr_model_ready_in(AsrBackend::XAsrStream, Some(&install), &hf, false));
        assert!(!asr_model_ready_in(AsrBackend::XAsrOffline, Some(&install), &hf, false));
        assert!(!asr_model_ready_in(AsrBackend::Qwen3Torch, Some(&install), &hf, false));
        assert!(asr_model_ready_in(AsrBackend::CustomApi, Some(&install), &hf, false));

        // Bundled X-ASR Streaming present -> only XAsrStream ready
        let stream_dir = install.join("models").join("zipformer-480ms");
        std::fs::create_dir_all(&stream_dir).unwrap();
        std::fs::write(stream_dir.join("tokens.txt"), b"a 0\n").unwrap();
        assert!(asr_model_ready_in(AsrBackend::XAsrStream, Some(&install), &hf, false));
        assert!(!asr_model_ready_in(AsrBackend::XAsrOffline, Some(&install), &hf, false));
        assert!(!asr_model_ready_in(AsrBackend::Qwen3Torch, Some(&install), &hf, false));

        // Optional X-ASR Offline downloaded -> XAsrOffline ready
        let offline_dir = install.join("models").join("zipformer-offline");
        std::fs::create_dir_all(&offline_dir).unwrap();
        std::fs::write(offline_dir.join("tokens.txt"), b"a 0\n").unwrap();
        assert!(asr_model_ready_in(AsrBackend::XAsrOffline, Some(&install), &hf, false));

        // Optional Qwen3 ONNX cached in HF hub -> Qwen3Torch (GPU) ready
        let snap = hf
            .join("models--csukuangfj2--sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25")
            .join("snapshots")
            .join("68818b2313fe77bd06f6a7c5068ff3ef59d02b8a");
        std::fs::create_dir_all(&snap).unwrap();
        for f in ["conv_frontend.onnx", "encoder.int8.onnx", "decoder.int8.onnx"] {
            std::fs::write(snap.join(f), b"ok").unwrap();
        }
        assert!(asr_model_ready_in(AsrBackend::Qwen3Torch, Some(&install), &hf, false));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
