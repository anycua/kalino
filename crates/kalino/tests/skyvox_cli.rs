use kalino::{cli, providers};
use std::path::Path;

#[test]
fn both_readmes_use_launchable_speech_profiles() {
    let store = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/skyvox-no-saved-profile.json");
    for readme in [include_str!("../../../README.md"), include_str!("../../../README_ZH.md")] {
        let mut profiles = 0;
        for line in readme.lines().filter(|l| l.starts_with(r".\crates\target\release\skyvox.exe start --voice-")) {
            // The examples use double quotes for the model directory and the multi-word hotword list.
            let mut args = Vec::new();
            for (i, part) in line.split('"').enumerate() {
                if i % 2 == 0 { args.extend(part.split_whitespace().map(str::to_owned)); }
                else { args.push(part.to_owned()); }
            }
            let cli::Read::Run(_, ns) = cli::read_for(&args[1..], Path::new(".")) else { panic!("{line}") };
            let mut options = cli::asked(&ns).session;
            providers::speech(&store, &mut options).unwrap();
            match options.voice_preset.as_str() {
                "qwen3-torch" => {
                    assert_eq!(options.stt.endpoint().unwrap(), "http://127.0.0.1:18900/v1/audio/transcriptions");
                    assert!(options.stt.key_env.is_empty());
                    profiles |= 1;
                }
                "qwen3-0.6b" => {
                    assert!(matches!(options.local_asr.encoder_backend, kalino_voice::onnx::ExecutionBackend::DirectMl { device: 0 }));
                    profiles |= 2;
                }
                "" => {
                    assert_eq!(options.local_asr.model_dir.as_deref(), Some(Path::new(r"D:\Models\X-ASR")));
                    assert_eq!(options.hotwords, ["Edge", "T3", "PR", "VS Code", "Cursor", "GitHub"]);
                    profiles |= 4;
                }
                name => panic!("unexpected profile {name}"),
            }
        }
        assert_eq!(profiles, 7);
    }
}

#[test]
fn cli_brand_version_help_and_error_prefix_are_skyvox() {
    let cli::Read::Ended(ver) = cli::read_for(&["--version".into()], Path::new(".")) else {
        panic!("expected --version exit");
    };
    assert_eq!(ver.code, 0);
    assert_eq!(ver.out.trim(), format!("skyvox {}", cli::VERSION));

    let cli::Read::Ended(help) = cli::read_for(&["--help".into()], Path::new(".")) else {
        panic!("expected --help exit");
    };
    assert_eq!(help.code, 0);
    assert!(help.out.contains("usage: skyvox"), "{}", help.out);
    assert!(help.out.contains("SkyVox:"), "{}", help.out);
    assert!(!help.out.to_lowercase().contains("kalino"), "legacy name in help:\n{}", help.out);

    let cli::Read::Ended(err) = cli::read_for(&["start".into(), "--unknown-flag".into()], Path::new(".")) else {
        panic!("expected error exit");
    };
    assert_eq!(err.code, 2);
    assert!(err.err.contains("skyvox: error:"), "{}", err.err);
    assert!(!err.err.to_lowercase().contains("kalino"), "legacy name in error:\n{}", err.err);
}

#[test]
fn languages_json_has_no_legacy_brand_in_values_and_key_translations_hit() {
    let raw: serde_json::Value = serde_json::from_str(kalino_base::lang::TEXT).expect("valid languages.json");
    for (lang_code, section) in raw.as_object().unwrap() {
        if let Some(lines) = section.get("lines").and_then(|v| v.as_object()) {
            for (k, v) in lines {
                let text = v.as_str().expect("translation value is string");
                assert!(
                    !text.to_lowercase().contains("kalino"),
                    "legacy brand found in languages.json [{lang_code}][{k:?}] = {text:?}"
                );
            }
        }
    }

    let check_zh = |key: &str, vals: &[(&str, &str)], expected_sub: &str| {
        kalino_base::lang::use_language("zh");
        let out = kalino_base::lang::tr(key, vals);
        assert!(out.contains(expected_sub), "zh tr({key:?}) = {out:?}");
        assert!(!out.to_lowercase().contains("kalino"), "legacy brand in zh tr({key:?}) = {out:?}");
    };
    check_zh(
        "Click the SkyVox icon at the bottom right of the taskbar (behind the ^ if it is not there), then speak; click it again to stop listening.",
        &[],
        "点一下任务栏右下角的 SkyVox 图标",
    );
    check_zh("SkyVox: {line}", &[("line", "ok")], "SkyVox：ok");
    check_zh("SkyVox Control Center", &[], "SkyVox 控制中心");
    check_zh("Quit SkyVox", &[], "退出 SkyVox");
    check_zh("Model: {name}, as last time (skyvox login changes it)", &[("name", "m")], "skyvox login");
    check_zh("Cannot reach {url}: start skyvox-agent on that computer first", &[("url", "u")], "skyvox-agent");
    check_zh(
        "This install has no speech recognition (skyvox-hear): install skyvox again (from source without Rust: skyvox[ears]).",
        &[],
        "skyvox-hear",
    );
    // Compatibility keys used by desktop client still resolve to SkyVox in both en and zh.
    kalino_base::lang::use_language("en");
    assert_eq!(kalino_base::lang::tr("Kalino Control Center", &[]), "SkyVox Control Center");
    assert_eq!(kalino_base::lang::tr("Quit Kalino", &[]), "Quit SkyVox");
    kalino_base::lang::use_language("zh");
    assert_eq!(kalino_base::lang::tr("Kalino Control Center", &[]), "SkyVox 控制中心");
    assert_eq!(kalino_base::lang::tr("Quit Kalino", &[]), "退出 SkyVox");
    kalino_base::lang::use_language("en");
}
