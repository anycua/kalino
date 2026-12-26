//! What the tests of this crate share: a home of their own for the whole test run, so that nothing a test does reaches
//! the user's settings, keys or records. Every test that reads where
//! things are kept calls home() first. Nor the user's own API keys: a provider whose environment variable gives a key
//! has none here.

use std::path::PathBuf;
use std::sync::OnceLock;

/// The test run's home, its settings in .config and its records in .local/share, set once for the process; the user's
/// language English.
pub fn home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = std::env::temp_dir().join(format!("skyvox-tests-{}", std::process::id())).join("u");
        std::fs::create_dir_all(home.join(".config")).expect("a home for the tests");
        std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
        std::env::set_var("XDG_DATA_HOME", home.join(".local").join("share"));
        std::env::set_var("SKYVOX_LANG", "en");
        std::env::set_var("KALINO_LANG", "en");
        for v in ["ANTHROPIC_API_KEY", "DEEPSEEK_API_KEY", "GEMINI_API_KEY", "OPENAI_API_KEY", "OPENAI_BASE_URL",
                  "ANTHROPIC_BASE_URL"] {
            std::env::remove_var(v);
        }
        home
    })
}

/// Text written with the test run's home in it, as written with the home the fixtures were recorded with (/home/u).
pub fn as_recorded(text: &str) -> String {
    text.replace(&home().display().to_string(), "/home/u")
}

/// Held by a test that writes the test run's own settings file, or reads what others may write there, so that each
/// sees the file as it left it.
pub static SETTINGS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// SETTINGS held, a test that failed holding it notwithstanding.
pub fn settings_held() -> std::sync::MutexGuard<'static, ()> {
    SETTINGS.lock().unwrap_or_else(|e| e.into_inner())
}
