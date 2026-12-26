use kalino_voice::{asr::partial_interval, endpoint::*, listen::PAUSE, words::*};
#[test]
fn speech_only_noise() {
    for t in ["嗯。", "那个，嗯…", "Uh, um!", "啊哦呃", "..."] {
        assert!(filler(t));
    }
    for t in [
        "好",
        "停",
        "不",
        "7",
        "yes",
        "uh open",
        "那个文件",
        "umbrella",
    ] {
        assert!(!filler(t));
    }
    assert_eq!(
        polished("打开,github 3.5 可以吗?", &["GitHub".into()]),
        "打开，GitHub 3.5 可以吗？"
    );
}
#[test]
fn partial_budget() {
    assert_eq!(partial_interval(0.08), 0.4);
    assert!(partial_interval(0.8) > 0.8);
    assert!((4..=8).contains(&kalino_voice::hear::default_threads()));
}
struct Fake(bool, bool);
impl Judge for Fake {
    fn speech(&mut self, _: &[u8]) -> Result<f64, String> {
        Ok(if std::mem::take(&mut self.0) { 1. } else { 0. })
    }
    fn done(&mut self, _: &[u8]) -> Result<f64, String> {
        Ok(if self.1 { 1. } else { 0. })
    }
}
#[test]
fn end_after_silence() {
    for (done, n) in [(true, 4), (false, 8)] {
        let mut ep = Endpointer::new(Fake(true, done), PAUSE, THETA, HOLD);
        for i in 0..=n {
            assert_eq!(ep.feed(&[0; WINDOW * 2]).unwrap(), i == n);
        }
    }
}
