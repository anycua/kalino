use kalino_voice::{asr::ModelFiles, onnx::{self, ExecutionBackend as Ep, Net}};
use std::{fs, path::PathBuf};

fn folder(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join(format!(
        "{name}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn devices() {
    assert_eq!("cpu".parse(), Ok(Ep::Cpu));
    assert_eq!("directml".parse(), Ok(Ep::DirectMl { device: 0 }));
    assert_eq!(Ep::parse("cuda", 2), Ok(Ep::Cuda { device: 2 }));
    assert!(Ep::parse("cuda", -1).is_err());
    assert!("gpu".parse::<Ep>().is_err());
}

#[test]
fn local_files() {
    let dir = folder("models");
    fs::create_dir(dir.join("tokenizer")).unwrap();
    for name in ["conv_frontend.onnx", "encoder.onnx", "decoder.int8.onnx", "tokenizer/vocab.json", "tokenizer/merges.txt"] {
        let err = ModelFiles::discover(&dir).unwrap_err();
        assert!(err.contains(name), "{err}");
        fs::write(dir.join(name), []).unwrap();
    }
    let files = ModelFiles::discover(&dir).unwrap();
    assert_eq!(files.encoder, dir.join("encoder.onnx"));
    assert_eq!(files.decoder, dir.join("decoder.int8.onnx"));
    fs::write(dir.join("encoder.int8.onnx"), []).unwrap();
    assert_eq!(ModelFiles::discover(&dir).unwrap().encoder, dir.join("encoder.int8.onnx"));
}

#[test]
fn cpu_fallback() {
    if !onnx::installed() {
        eprintln!("Set ORT_DYLIB_PATH to run the CPU runtime check");
        return;
    }
    // ONNX IR 8, opset 13. Identity(x: float[1]) -> y: float[1].
    let graph = b"\x0a\x10\x0a\x01x\x12\x01y\x22\x08Identity\x12\x01g\
        \x5a\x0f\x0a\x01x\x12\x0a\x0a\x08\x08\x01\x12\x04\x0a\x02\x08\x01\
        \x62\x0f\x0a\x01y\x12\x0a\x0a\x08\x08\x01\x12\x04\x0a\x02\x08\x01";
    let dir = folder("fallback");
    std::env::set_var("XDG_DATA_HOME", &dir);
    let path = dir.join("identity.onnx");
    fs::write(&path, [&[8, 8, 66, 2, 16, 13, 58, graph.len() as u8][..], graph].concat()).unwrap();
    for ep in [Ep::DirectMl { device: 999 }, Ep::Cuda { device: 999 }] {
        assert_eq!(Net::open_with(&path, 1, ep).unwrap().actual_backend(), "cpu");
    }
    let log = fs::read_to_string(dir.join("skyvox/onnx.log")).unwrap();
    assert_eq!(log.matches("falling back to CPU").count(), 2);
    assert!(log.contains("DirectMl") && log.contains("Cuda"));
}
