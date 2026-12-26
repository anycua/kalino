use kalino::{cli, providers, session::Options};
use serde_json::json;
use std::{fs, path::Path};
#[test]
fn presets_and_overrides() {
    let store = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../target/presets-{}.json", std::process::id()));
    for (name, base, model) in [
        ("groq", "https://api.groq.com/openai", "whisper-large-v3-turbo"),
        ("openai", "https://api.openai.com", "gpt-transcribe"),
        ("siliconflow", "https://api.siliconflow.cn", "FunAudioLLM/SenseVoiceSmall"),
    ] {
        fs::write(&store, json!({"stt":{"preset":name}}).to_string()).unwrap();
        let mut o = Options::default();
        providers::speech(&store, &mut o).unwrap();
        assert_eq!(o.stt.endpoint().unwrap(), format!("{base}/v1/audio/transcriptions"));
        assert_eq!(o.stt.model, model);
        assert!(!o.stt.key_env.is_empty() && !o.stt.model.is_empty());
    }
    let mut large = Options {
        voice_preset: "qwen3-1.7b".into(),
        ..Options::default()
    };
    providers::speech(&store, &mut large).unwrap();
    let model = kalino_voice::models::model("recognizer_large");
    assert_eq!(large.local_asr.model_dir, Some(model.snapshot("")));
    assert!(model
        .files
        .iter()
        .any(|(f, n, _)| f == "decoder.int8.onnx.data" && *n > 2_000_000_000));
    for cmd in ["start", "live"] {
        let args = [
            cmd,
            "--voice-preset",
            "qwen3-1.7b",
            "--voice-model-dir",
            "model",
            "--threads",
            "3",
            "--no-cua",
            "--no-mcp",
            "--mcp-config",
            "custom.json",
        ];
        let cli::Read::Run(_, ns) = cli::read_for(&args.map(String::from), Path::new(".")) else {
            panic!()
        };
        let mut o = if cmd == "start" {
            cli::asked(&ns).session
        } else {
            cli::options(&ns)
        };
        providers::speech(&store, &mut o).unwrap();
        assert!(o.stt.url.is_empty() && o.no_cua);
        assert!(o.no_mcp && o.mcp_config == "custom.json");
        assert_eq!(o.voice_threads, 3);
        assert_eq!(o.local_asr.model_dir.as_deref(), Some(Path::new("model")));
    }
    fs::write(
        &store,
        json!({"stt":{"preset":"qwen3-1.7b","model_dir":"large","device":"directml"}}).to_string(),
    )
    .unwrap();
    let mut o = Options::default();
    providers::speech(&store, &mut o).unwrap();
    assert_eq!(o.local_asr.model_dir.as_deref(), Some(Path::new("large")));
    assert!(o.stt.url.is_empty());
}
