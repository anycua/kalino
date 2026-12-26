//! OpenAI-compatible transcription. One take owns one completed utterance.
use kalino_models::api::{self, Stop};
use kalino_voice::{asr::Failed, gateway::{Take, MAX_PCM}};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

const MAX_RESPONSE: usize = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub url: String,
    pub model: String,
    pub key_env: String,
    pub language: Option<String>,
}

impl Config {
    pub fn endpoint(&self) -> Result<String, String> {
        let mut u = api::split(self.url.trim());
        if !matches!(u.scheme.as_str(), "http" | "https") || u.hostname().is_none()
            || u.username().is_some() || u.port().is_err() || self.url.contains(['\\', '#'])
            || self.url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("STT requires an HTTP(S) URL without credentials".into());
        }
        let path = u.path.trim_end_matches('/');
        u.path = if path.ends_with("/audio/transcriptions") { path.to_string() }
            else if path.ends_with("/v1") { format!("{path}/audio/transcriptions") }
            else { format!("{path}/v1/audio/transcriptions") };
        Ok(u.unsplit())
    }

    pub fn notice(&self) -> String {
        let message = if self.audio_only() { "Speech audio goes to {host} after each turn." }
                      else { "Speech audio and hotwords go to {host} after each turn." };
        kalino_base::lang::tr(message,
            &[("host", api::split(&self.url).hostport())])
    }

    fn audio_only(&self) -> bool {
        api::split(&self.url).hostname().as_deref() == Some("api.siliconflow.cn")
    }
}

pub struct OpenAiSttTake {
    endpoint: String,
    model: String,
    key: Option<String>,
    prompt: String,
    language: String,
    timeout: Duration,
    pcm: Mutex<Option<Vec<u8>>>,
    stop: Stop,
    state: Mutex<(u64, Option<u64>)>, // cancelled through, final decode number
}

impl OpenAiSttTake {
    pub fn new(config: &Config, prompt: &str, language: &str) -> Result<Self, String> {
        let key = if config.key_env.is_empty() { None } else {
            let key = std::env::var(&config.key_env).map_err(|_| format!("STT key missing in {}", config.key_env))?;
            if key.trim().is_empty() || key.chars().any(char::is_control) {
                return Err(format!("invalid STT key in {}", config.key_env));
            }
            Some(key)
        };
        let language = match config.language.as_deref().unwrap_or(language) {
            "Chinese" => "zh", "English" => "en", "auto" => "", other => other,
        };
        let (prompt, language) = if config.audio_only() { ("", "") } else { (prompt, language) };
        let endpoint = config.endpoint()?;
        let local = api::split(&endpoint).hostname().is_some_and(|host| {
            host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        });
        // The local Qwen supervisor allows 90 s for a cold load and 90 s for inference.
        let timeout = Duration::from_secs(match (local, config.model.as_str()) {
            (true, "Qwen/Qwen3-ASR-0.6B" | "Qwen3-ASR-0.6B") => 190,
            (true, _) => 60,
            _ => 15,
        });
        Ok(Self {
            endpoint,
            model: if config.model.is_empty() { "whisper-1".into() } else { config.model.clone() },
            key, prompt: prompt.into(), language: language.into(), timeout,
            pcm: Mutex::new(Some(Vec::new())), stop: Stop::new(), state: Mutex::new((0, None)),
        })
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn request(&self, pcm: Vec<u8>) -> Result<String, Failed> {
        let boundary = format!("skyvox{:x}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        let mut data = Vec::with_capacity(pcm.len() + 1024);
        let lang_field = if self.model == "gpt-transcribe" { "languages[]" } else { "language" };
        for (name, value) in [("model", &self.model), (lang_field, &self.language), ("prompt", &self.prompt)] {
            if !value.is_empty() {
                data.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").bytes());
            }
        }
        data.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n").bytes());
        let len = pcm.len() as u32;
        data.extend(b"RIFF");
        data.extend((len + 36).to_le_bytes());
        data.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        data.extend(16000u32.to_le_bytes());
        data.extend(32000u32.to_le_bytes());
        data.extend(b"\x02\0\x10\0data");
        data.extend(len.to_le_bytes());
        data.extend(pcm);
        data.extend(format!("\r\n--{boundary}--\r\n").bytes());
        let mut headers = vec![("Content-Type".into(), format!("multipart/form-data; boundary={boundary}"))];
        if let Some(key) = &self.key {
            headers.push(("Authorization".into(), format!("Bearer {key}")));
        }
        // Stop shuts down an established socket. Bound the wait even during DNS, connect and TLS.
        let (tx, rx) = mpsc::channel();
        let (url, stop, timeout) = (self.endpoint.clone(), self.stop.clone(), self.timeout);
        let began = Instant::now();
        std::thread::spawn(move || {
            let answer = api::post_once_under(&url, &data, &headers, timeout.as_secs_f64(), &stop).and_then(|mut a| {
                if !(200..300).contains(&a.status) {
                    return Err(api::Error::Broken(format!("HTTP {}", a.status)));
                }
                let mut result = Vec::new();
                let mut chunk = [0; 8192];
                loop {
                    let n = a.read(&mut chunk)?;
                    if n == 0 { return Ok(result); }
                    if result.len() + n > MAX_RESPONSE {
                        return Err(api::Error::Broken("STT response exceeds 1 MiB".into()));
                    }
                    result.extend_from_slice(&chunk[..n]);
                }
            });
            let _ = tx.send(answer);
        });
        loop {
            if self.stop.is_set() { return Err(Failed::Cancelled); }
            let left = timeout.saturating_sub(began.elapsed());
            if left.is_zero() {
                self.stop.set();
                return Err(Failed::Error(format!("STT timeout after {timeout:?}")));
            }
            match rx.recv_timeout(left.min(Duration::from_millis(20))) {
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err(Failed::Error("STT worker stopped".into())),
                Ok(_) if self.stop.is_set() => return Err(Failed::Cancelled),
                Ok(Err(api::Error::Timeout(_))) => return Err(Failed::Error("STT timeout".into())),
                Ok(Err(e)) => return Err(Failed::Error(format!("STT: {e}"))),
                Ok(Ok(bytes)) => {
                    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("STT JSON: {e}"))?;
                    return json["text"].as_str().map(str::to_owned)
                        .ok_or_else(|| Failed::Error("STT response missing text".into()));
                }
            }
        }
    }
}

impl Take for OpenAiSttTake {
    fn on_lull(&self) -> bool { false }
    fn due(&self) -> bool { false }
    fn add(&self, pcm: &[u8]) {
        let mut buffer = self.pcm.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = buffer.as_mut() {
            if pcm.len() > MAX_PCM - b.len() { *buffer = None; }
            else { b.extend_from_slice(pcm); }
        }
    }

    fn cancel(&self, n: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = state.0.max(n);
        if state.1.is_some_and(|active| active <= n) { self.stop.set(); }
    }

    fn decode(&self, n: u64, last: bool) -> Result<String, Failed> {
        if !last { return Ok(String::new()); }
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if n <= state.0 || state.1.is_some() { return Err(Failed::Cancelled); }
            state.1 = Some(n);
        }
        let pcm = self.pcm.lock().unwrap_or_else(|e| e.into_inner()).take()
            .ok_or_else(|| Failed::Error("STT audio exceeds 120 seconds".into()))?;
        if pcm.is_empty() { return Ok(String::new()); }
        if pcm.len() % 2 != 0 { return Err(Failed::Error("STT incomplete PCM16 sample".into())); }
        self.request(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_wake_budget_is_local_only() {
        for (host, model, seconds) in [
            ("127.0.0.1:18900", "Qwen/Qwen3-ASR-0.6B", 190),
            ("[::1]:18900", "Qwen3-ASR-0.6B", 190),
            ("LOCALHOST", "", 60),
            ("127.0.0.2", "", 60),
            ("127.0.0.1.example.org", "Qwen/Qwen3-ASR-0.6B", 15),
        ] {
            let config = Config { url: format!("http://{host}/v1"), model: model.into(), ..Default::default() };
            let take = OpenAiSttTake::new(&config, "", "").unwrap();
            assert_eq!(take.timeout, Duration::from_secs(seconds));
        }
    }
}
