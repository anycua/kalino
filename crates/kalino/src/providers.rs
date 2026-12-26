//! The model providers there are and what each needs (providers(), the one definition the menu and the questions in
//! a terminal are drawn from), and the user's settings for them: one file only the user can read, the secrets in
//! another beside it (keys.json). The files are those of earlier versions, so what they wrote is read here, save the
//! keys they kept in the system's keychain (base's vault).
//!
//! Four kinds of provider: a sign-in (a ChatGPT plan), an API with the user's key (Claude, DeepSeek, Gemini, OpenAI), a
//! server of the user's own (vLLM, llama.cpp, Ollama or LM Studio, any model it serves), or another API that speaks
//! OpenAI's Chat Completions, which the user defines in the settings file's "providers" section as Codex's
//! model_providers are defined (name, base_url, env_key, and a model and prices if they like). What the user gives is
//! kept in providers_file(), a secret in keys_of() that file. There is the one place a provider's
//! settings live: the menu, kalino login and kalino start all read and write it, and a run started without a model
//! uses the one in use there.

use kalino_base::lang::tr;
use kalino_base::lexicon::unpriced_line;
use kalino_base::vault;
use kalino_base::{hosts, locks, places, py};
use kalino_models::api::split;
use kalino_models::chat::APIS;
use kalino_models::chatgpt::PLAN_SCOPE;
use kalino_models::claude::URL as CLAUDE_URL;
use kalino_models::server::qwen_form;
use kalino_models::spend::{cap_of, prices_from, priced, priced_like, Prices};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// A provider's settings, as the file keeps them.
pub type Cfg = Map<String, Value>;

/// The settings file.
pub fn providers_file() -> PathBuf {
    places::config().join("providers.json")
}

// ---------------------------------------------------------------------------------------------- the secrets

/// What a secret file keeps (base's vault): the keys, the ChatGPT sign-in; {} when nothing is, or it cannot be read.
pub fn read_secret(path: &Path) -> Map<String, Value> {
    match vault::read_secret(path) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// US dollars a paid API may spend until the user sets another cap.
pub const DEFAULT_CAP: &str = "5";

/// A setting a provider needs: its name in the settings file, its title as the menu shows it (in English, the
/// languages file's key), whether it is a secret, and whether it may be left out.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: &'static str,
    pub title: &'static str,
    pub secret: bool,
    pub optional: bool,
}

pub const KEY: Field = Field { name: "key", title: "API key", secret: true, optional: false };
pub const MODEL: Field = Field { name: "model", title: "Model", secret: false, optional: false };
pub const CAP: Field = Field { name: "cap", title: "Spending cap (USD)", secret: false, optional: false };

#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub title: String,
    pub group: &'static str,
    pub fields: Vec<Field>,
    pub defaults: Vec<(&'static str, String)>,
    pub login: &'static str,             // the menu item that signs in, for a provider reached by signing in
    pub env: String,                     // the environment variable that gives its key, used when none is kept
    pub url: String,                     // where an API the user defined is reached (its base_url)
    pub prices: Option<Prices>,          // what such an API costs, when the user wrote it down: then it is capped
}

/// The groups the menu and the first question show, in their order (each in the user's language).
pub const GROUPS: [&str; 4] = ["ChatGPT account", "API", "Self-hosted", OTHER];
/// The group of the APIs the user defines.
pub const OTHER: &str = "Other APIs";

fn api(title: &str, model: &str, env: &str) -> Provider {
    let mut defaults = Vec::new();
    if !model.is_empty() {
        defaults.push(("model", model.to_string()));
    }
    defaults.push(("cap", DEFAULT_CAP.to_string()));
    Provider { title: title.into(), group: "API", fields: vec![KEY, MODEL, CAP], defaults, login: "", env: env.into(),
               url: String::new(), prices: None }
}

fn api_model(kind: &str) -> &'static str {
    APIS.iter().find(|(k, _, _)| *k == kind).map(|(_, _, m)| *m).unwrap_or("")
}

/// The built-in providers, in their order.
pub fn providers() -> Vec<(&'static str, Provider)> {
    vec![
        ("claude", api("Claude", "claude-haiku-5-5", "ANTHROPIC_API_KEY")),
        ("deepseek", api("DeepSeek", api_model("deepseek"), "DEEPSEEK_API_KEY")),
        ("gemini", api("Gemini", api_model("gemini"), "GEMINI_API_KEY")),
        ("openai", api("OpenAI", api_model("openai"), "OPENAI_API_KEY")),
        ("chatgpt", Provider { title: "ChatGPT plan".into(), group: "ChatGPT account", fields: vec![MODEL],
                               defaults: Vec::new(), login: "Sign in with ChatGPT…", env: String::new(),
                               url: String::new(), prices: None }),
        ("server", Provider { title: "Your own server".into(), group: "Self-hosted",
                              fields: vec![Field { name: "url", title: "Address", secret: false, optional: false },
                                           Field { name: "key", title: "Key", secret: true, optional: true }, MODEL],
                              defaults: Vec::new(), login: "", env: String::new(), url: String::new(), prices: None }),
    ]
}

/// The built-in APIs reached with the user's key, by name.
pub fn built_in_apis() -> Vec<&'static str> {
    providers().into_iter().filter(|(_, p)| p.group == "API").map(|(k, _)| k).collect()
}

/// The built-in providers whose calls cost money, counted against the user's cap.
pub const PAID: [&str; 4] = ["claude", "deepseek", "gemini", "openai"];
/// The variable its makers' own tools read another address from.
pub const ELSEWHERE: [(&str, &str); 2] = [("claude", "ANTHROPIC_BASE_URL"), ("openai", "OPENAI_BASE_URL")];
/// The settings file's section where the user defines APIs of their own.
pub const DEFINED: &str = "providers";
/// Names in the settings file that are no provider's.
pub const RESERVED: [&str; 3] = ["use", DEFINED, "stt"];

/// A CLI URL selects a separate endpoint. Never forward a stored endpoint's key to a new host.
pub fn speech(store: &Path, o: &mut crate::session::Options) -> Result<(), SettingsError> {
    let settings = settings(store)?;
    let section = settings.get("stt").unwrap_or(&Value::Null);
    let explicit = !o.voice_preset.is_empty();
    let saved = section.get("enabled") != Some(&Value::Bool(false)) && o.stt.url.is_empty()
        && o.local_asr.model_dir.is_none() && !explicit;
    let name = if saved { section["preset"].as_str().unwrap_or("") } else { &o.voice_preset };
    if name.is_empty() {
        if saved || !o.stt.url.is_empty() { o.stt = stt(store, &o.stt)?; }
        return Ok(());
    }
    let catalog: Value = serde_json::from_str(kalino_voice::models::MODELS).expect("voice presets");
    let preset = &catalog["presets"][name];
    if preset.is_null() { return Err(SettingsError(format!("Unknown STT preset: {name}"))); }
    if let Some(url) = preset["url"].as_str() {
        if o.local_asr.model_dir.is_some() || !o.stt.url.is_empty() {
            return Err(SettingsError("Choose a cloud preset or a custom endpoint/model directory".into()));
        }
        o.stt.url = url.into();
        for (key, dest) in [("model",&mut o.stt.model),("key_env",&mut o.stt.key_env)] {
            if dest.is_empty() {
                *dest = section[key].as_str().filter(|_| saved).unwrap_or_else(||preset[key].as_str().unwrap()).into();
            }
        }
        if saved { o.stt.language = section["language"].as_str().map(str::to_owned); }
        o.stt.endpoint().map_err(SettingsError)?;
    } else {
        if !o.stt.url.is_empty() { return Err(SettingsError("Local preset conflicts with --stt-url".into())); }
        if saved {
            o.local_asr.model_dir = section["model_dir"].as_str().filter(|s| !s.is_empty()).map(Into::into);
            for (key, dest) in [("device",&mut o.local_asr.encoder_backend),("decoder_device",&mut o.local_asr.decoder_backend)] {
                if let Some(device) = section[key].as_str() {
                    *dest = kalino_voice::onnx::ExecutionBackend::parse(device, 0).map_err(SettingsError)?;
                }
            }
        }
        if o.local_asr.model_dir.is_none() {
            if let Some(key) = preset["model"].as_str().filter(|k| *k != "recognizer") {
                o.local_asr.model_dir = Some(kalino_voice::models::model(key).snapshot(""));
            }
        }
    }
    Ok(())
}

pub fn stt(store: &Path, cli: &crate::stt::Config) -> Result<crate::stt::Config, SettingsError> {
    let mut config = cli.clone();
    let settings = settings(store)?;
    if let Some(section) = settings.get("stt") {
        let section = section.as_object().ok_or_else(|| SettingsError("stt must be a JSON object".into()))?;
        let url = section.get("url").or_else(|| section.get("base_url")).and_then(Value::as_str).unwrap_or("");
        if config.url.is_empty() && section.get("enabled") != Some(&Value::Bool(false)) {
            config.url = url.to_owned();
        }
        if !config.url.is_empty() && config.url == url {
            if config.model.is_empty() { config.model = value(section, "model"); }
            if config.key_env.is_empty() {
                config.key_env = section.get("key_env").or_else(|| section.get("env_key"))
                    .and_then(Value::as_str).unwrap_or("").to_owned();
            }
            config.language = section.get("language").and_then(Value::as_str).map(str::to_owned);
        }
    }
    if !config.url.is_empty() { config.endpoint().map_err(SettingsError)?; }
    Ok(config)
}

/// Where each built-in paid API is.
pub fn official(kind: &str) -> Option<&'static str> {
    if kind == "claude" {
        return Some(CLAUDE_URL);
    }
    APIS.iter().find(|(k, _, _)| *k == kind).map(|(_, url, _)| *url)
}

fn is_built_in(name: &str) -> bool {
    providers().iter().any(|(k, _)| *k == name)
}

// ---------------------------------------------------------------------------------------------- the settings file

/// The settings file cannot be read (written by hand, and wrongly): what is wrong, in words. Nothing is written over
/// it meanwhile.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsError(pub String);

/// The settings file as written; {} when there is none.
pub fn settings(store: &Path) -> Result<Cfg, SettingsError> {
    let file = store.display().to_string();
    match places::read_private(store) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(SettingsError(tr("{file} holds no table of settings: fix it, or move it away to start over",
                                      &[("file", &file)]))),
        Err(e) => Err(SettingsError(tr("{file} is not valid JSON ({error}): fix it, or move it away to start over",
                                       &[("file", &file), ("error", &e.to_string())]))),
    }
}

fn fullmatch(s: &str, first: impl Fn(char) -> bool, rest: impl Fn(char) -> bool) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(&first) && chars.all(rest)
}

/// What is wrong with an API's address, in words; empty when nothing is (an http or https address with a host).
pub fn base_url_wrong(url: &str) -> String {
    let at = split(url.trim().trim_end_matches('/'));
    if matches!(at.scheme.as_str(), "http" | "https") && !at.netloc.is_empty() {
        return String::new();
    }
    tr("its base_url is an address such as {example}", &[("example", "https://api.example.com/v1")])
}

/// One API the user defined in the settings file, as a provider; or what is wrong with it, in words.
fn defined_one(name: &str, d: &Value) -> Result<Provider, String> {
    let small = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !fullmatch(name, small, |c| small(c) || c == '_' || c == '-') || is_built_in(name) || RESERVED.contains(&name) {
        let mut taken: Vec<&str> = providers().iter().map(|(k, _)| *k).collect();
        let mut reserved = RESERVED.to_vec();
        reserved.sort();
        taken.extend(reserved);
        return Err(tr("its name takes small letters, digits, - and _, and is none of {taken}", &[("taken", &taken.join(", "))]));
    }
    let Some(d) = d.as_object() else { return Err(tr("it takes name, base_url, env_key, model and prices", &[])) };
    let text = |k: &str| d.get(k).map(py::str_of).unwrap_or_default();
    let url = text("base_url").trim().trim_end_matches('/').to_string();
    let why = base_url_wrong(&url);
    if !why.is_empty() {
        return Err(why);
    }
    let env = text("env_key").trim().to_string();
    if !env.is_empty() && !fullmatch(&env, |c| c.is_ascii_alphabetic() || c == '_', |c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(tr("its env_key names an environment variable, such as {example}", &[("example", "EXAMPLE_API_KEY")]));
    }
    let prices = match d.get("prices") {
        Some(p) => Some(prices_from(p).map_err(|_| {
            tr("its prices are US dollars per million tokens: input, output, and cache_read if it has one", &[])
        })?),
        None => None,
    };
    let model = text("model").trim().to_string();
    let title = match d.get("name") {
        Some(v) if py::truthy(v) => py::str_of(v),
        _ => name.to_string(),
    };
    let mut fields = vec![Field { name: "key", title: "API key", secret: true, optional: true }, MODEL];
    let mut defaults = Vec::new();
    if !model.is_empty() {
        defaults.push(("model", model));
    }
    if prices.is_some() {
        fields.push(CAP);
        defaults.push(("cap", DEFAULT_CAP.to_string()));
    }
    Ok(Provider { title: title.trim().to_string(), group: OTHER, fields, defaults, login: "", env, url, prices })
}

/// Providers by name, in their order.
pub type Catalog = Vec<(String, Provider)>;

/// The APIs the user defined, and what is wrong with each one left out ("<name>: <why>").
pub fn defined(store: &Path) -> Result<(Catalog, Vec<String>), SettingsError> {
    let s = settings(store)?;
    let Some(raw) = s.get(DEFINED).cloned().or(Some(Value::Object(Map::new()))).filter(Value::is_object) else {
        return Ok((Vec::new(), vec![tr("{section}: it takes one table for each API", &[("section", DEFINED)])]));
    };
    let (mut out, mut wrong_ones) = (Vec::new(), Vec::new());
    for (name, d) in raw.as_object().unwrap() {
        match defined_one(name, d) {
            Ok(p) => out.push((name.clone(), p)),
            Err(why) => wrong_ones.push(format!("{name}: {why}")),
        }
    }
    Ok((out, wrong_ones))
}

/// Every provider: the built-in ones, then the APIs the user defined.
pub fn catalog(store: &Path) -> Result<Catalog, SettingsError> {
    let mut all: Catalog = providers().into_iter().map(|(k, p)| (k.to_string(), p)).collect();
    all.extend(defined(store)?.0);
    Ok(all)
}

/// A provider of the catalog, by name.
pub fn provider(kind: &str, store: &Path) -> Result<Option<Provider>, SettingsError> {
    Ok(catalog(store)?.into_iter().find(|(k, _)| k == kind).map(|(_, p)| p))
}

/// Keep an API's definition in the settings file (as it would be written there by hand).
pub fn define(name: &str, definition: Value, store: &Path) -> Result<(), SettingsError> {
    let mut s = settings(store)?;
    let mut section = match s.get(DEFINED) {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    section.insert(name.to_string(), definition);
    s.insert(DEFINED.into(), Value::Object(section));
    write(store, &s)
}

fn write(store: &Path, s: &Cfg) -> Result<(), SettingsError> {
    places::write_private(store, &Value::Object(s.clone())).map_err(|e| SettingsError(e.to_string()))
}

/// Reached over an API with the user's key, the generic planner's way: a built-in API or one the user defined.
pub fn keyed(kind: &str, store: &Path) -> Result<bool, SettingsError> {
    Ok(APIS.iter().any(|(k, _, _)| *k == kind) || defined(store)?.0.iter().any(|(k, _)| k == kind))
}

/// Planned in OpenAI's Chat Completions form, as an API's model is: an API reached with a key, or a model on the
/// user's own server that is no Qwen.
pub fn chat_form(kind: &str, model: &str, store: &Path) -> Result<bool, SettingsError> {
    Ok(keyed(kind, store)? || (kind == "server" && !qwen_form(model)))
}

/// Its spending is counted and kept under a cap: a built-in paid API, or one the user defined with its prices.
pub fn capped(kind: &str, store: &Path) -> Result<bool, SettingsError> {
    Ok(PAID.contains(&kind) || defined(store)?.0.iter().any(|(k, p)| k == kind && p.prices.is_some()))
}

/// The providers reached with the user's key: the built-in APIs, then those the user defined.
pub fn api_names(store: &Path) -> Result<Vec<String>, SettingsError> {
    Ok(catalog(store)?.into_iter().filter(|(_, p)| p.group == "API" || p.group == OTHER).map(|(k, _)| k).collect())
}

/// A setting as a string, as Python's cfg.get(name) would be written: empty when it is not there.
pub fn value(cfg: &Cfg, name: &str) -> String {
    match cfg.get(name) {
        None | Some(Value::Null) => String::new(),
        Some(v) => py::str_of(v),
    }
}

/// Where an API is reached: a gateway kept for it (its url), the base_url of one the user defined, the address its
/// makers' own tools would read from the environment, else its own.
pub fn api_url(kind: &str, cfg: &Cfg, store: &Path) -> Result<String, SettingsError> {
    let b = provider(kind, store)?;
    let env = ELSEWHERE.iter().find(|(k, _)| *k == kind)
        .map(|(_, var)| std::env::var(var).unwrap_or_default().trim().to_string()).unwrap_or_default();
    Ok([value(cfg, "url"), b.map(|b| b.url).unwrap_or_default(), env, official(kind).unwrap_or("").to_string()]
        .into_iter().find(|u| !u.is_empty()).unwrap_or_default())
}

/// Where all that a model is asked with goes (the words, the screenshots), as the user is told: the provider's name
/// when that is its own address, else the host too, a server on this computer told from one that is not, and plain
/// http to another computer for what it is.
pub fn goes_to(kind: &str, cfg: &Cfg, store: &Path) -> Result<String, SettingsError> {
    if kind == "chatgpt" {
        return Ok(tr("OpenAI (your ChatGPT plan)", &[]));
    }
    let url = if kind == "server" { value(cfg, "url") } else { api_url(kind, cfg, store)? };
    let title = tr(&provider(kind, store)?.map(|b| b.title).unwrap_or_default(), &[]);
    let at = split(&url);
    if Some(url.as_str()) == official(kind) {
        return Ok(title);
    }
    let name = at.hostname();
    let port = at.port().ok().flatten().map(|p| format!(":{p}")).unwrap_or_default();
    let host = name.clone().unwrap_or_else(|| url.clone()) + &port;
    let local = hosts::here(name.as_deref().unwrap_or(""));
    let where_ = if local {
        tr("{host} on this computer", &[("host", &host)])
    } else if kind == "server" || Some(title.as_str()) == name.as_deref() {
        host.clone()
    } else if official(kind).is_some() {
        tr("{host}, the address set for {provider}", &[("host", &host), ("provider", &title)])
    } else {
        format!("{title} ({host})")
    };
    Ok(if local || at.scheme != "http" { where_ } else { tr("{where} (over http, not encrypted)", &[("where", &where_)]) })
}

/// Seconds an API may take to list its models.
pub const ASKED_WITHIN: f64 = 10.0;
/// Characters of its own words on why it does not (some answer with a whole page).
pub const SAID_AT_MOST: usize = 200;
/// What it answers a key it does not take (Gemini: 400), asked for nothing but that.
pub const KEY_REFUSED: [u16; 3] = [400, 401, 403];

/// What an API says when it is asked for its models with a key, which costs nothing: the models; else why there are
/// none, and whether that was the key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub models: Vec<String>,
    pub why: String,
    pub refused: bool,
}

/// An API asked for its models with these settings. What goes wrong is told without the key in it.
pub fn listed(kind: &str, cfg: &Cfg, store: &Path) -> Result<Listed, SettingsError> {
    use kalino_models::{api, chat::ChatClient, claude, reply, values};
    let key = value(cfg, "key");
    let url = api_url(kind, cfg, store)?.trim_end_matches('/').to_string();
    let got = if kind == "claude" {           // Anthropic's own list, asked for its own way
        let headers = [("x-api-key".to_string(), key.clone()), ("anthropic-version".to_string(), claude::VERSION.to_string())];
        api::get(&format!("{url}/v1/models"), &headers, ASKED_WITHIN, 1).map(|got| {
            values::list(&got, "data").iter().filter(|m| m.get("id").is_some_and(py::truthy))
                .map(|m| py::str_of(&m["id"])).collect::<Vec<String>>()
        }).map_err(reply::Error::from)
    } else {
        ChatClient::new("", &key, &url, None, ASKED_WITHIN, false).models()
    };
    Ok(match got {
        Ok(models) => Listed { models, ..Listed::default() },
        Err(e) => {                           // turned down, no network, or an answer that is no list
            let said = match e.api() {
                Some(a) => format!("{} {}", a.status, a.message).trim().to_string(),
                None => e.to_string(),
            };
            let said = if key.is_empty() { said } else { said.replace(&key, "…") };
            let why: String = said.chars().take(SAID_AT_MOST).collect();
            let refused = e.api().is_some_and(|a| KEY_REFUSED.contains(&a.status));
            Listed { models: Vec::new(), why: if why.is_empty() { format!("{e:?}") } else { why }, refused }
        }
    })
}

/// The provider a --model names, and the model's own name: chatgpt:<model> a model of the user's ChatGPT plan,
/// deepseek:<model> (gemini:, openai:, or an API the user defined) that API, claude-* Anthropic's API, anything else
/// a model on a server.
pub fn provider_of(model: &str, store: &Path) -> Result<(String, String), SettingsError> {
    let (head, rest) = model.split_once(':').unwrap_or((model, ""));
    if head == "chatgpt" || keyed(head, store)? {
        return Ok((head.to_string(), rest.to_string()));
    }
    Ok((if model.starts_with("claude-") { "claude" } else { "server" }.to_string(), model.to_string()))
}

/// The --model that names provider `kind` with its model (provider_of the other way round).
pub fn model_arg(kind: &str, cfg: &Cfg, store: &Path) -> Result<String, SettingsError> {
    let m = value(cfg, "model");
    Ok(if kind == "chatgpt" || keyed(kind, store)? { format!("{kind}:{m}") } else { m })
}

/// The key a provider's environment variable gives (the one its makers' tools read); empty when none.
pub fn env_key(kind: &str, store: &Path) -> Result<String, SettingsError> {
    Ok(match provider(kind, store)? {
        Some(b) if !b.env.is_empty() => std::env::var(&b.env).unwrap_or_default().trim().to_string(),
        _ => String::new(),
    })
}

/// A provider's settings: the ones kept, over the key its environment variable gives, over its defaults.
pub fn layered(kind: &str, kept_here: &Cfg, store: &Path) -> Result<Cfg, SettingsError> {
    let mut out: Cfg = provider(kind, store)?.map(|b| b.defaults).unwrap_or_default().into_iter()
        .map(|(k, v)| (k.to_string(), Value::String(v))).collect();
    let k = env_key(kind, store)?;
    if !k.is_empty() {
        out.insert("key".into(), Value::String(k));
    }
    for (k, v) in kept_here {
        out.insert(k.clone(), v.clone());
    }
    Ok(out)
}

/// A provider's secret fields.
pub fn secrets(b: &Provider) -> Vec<&'static str> {
    b.fields.iter().filter(|f| f.secret).map(|f| f.name).collect()
}

/// Where a settings file's secrets are kept: in this file beside it, readable by the user alone.
pub fn keys_of(store: &Path) -> PathBuf {
    store.with_file_name("keys.json")
}

fn joined(s: &Cfg, keys: &Cfg) -> Cfg {
    let mut out = s.clone();
    for (kind, secret) in keys {
        let mut cfg = match s.get(kind) {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        if let Value::Object(secret) = secret {
            for (k, v) in secret {
                cfg.insert(k.clone(), v.clone());
            }
        }
        out.insert(kind.clone(), Value::Object(cfg));
    }
    out
}

/// All the settings: each provider's, its secrets (from their file) with the rest (from the settings file), and which
/// provider is in use.
pub fn all_settings(store: &Path) -> Result<Cfg, SettingsError> {
    Ok(joined(&settings(store)?, &read_secret(&keys_of(store))))
}

/// A provider's settings as the user kept them, without its environment's key or its defaults.
pub fn kept(kind: &str, store: &Path) -> Result<Cfg, SettingsError> {
    Ok(match all_settings(store)?.get(kind) {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    })
}

/// A provider's settings as last kept, over its environment's key and its defaults (layered).
pub fn saved(kind: &str, store: &Path) -> Result<Cfg, SettingsError> {
    layered(kind, &kept(kind, store)?, store)
}

/// The provider in use (picked in the menu or with kalino login, or the last one started); empty when none.
pub fn use_of(store: &Path) -> Result<String, SettingsError> {
    Ok(settings(store)?.get("use").map(py::str_of).unwrap_or_default())
}

/// Keep settings for a provider (empty values left out), its secrets in their own file, readable by the user alone
/// (with any an older version left in the settings file), and make it the one in use if `use_it`; all the settings.
/// Where a secret is kept is said once it is.
pub fn keep(kind: &str, values: &Cfg, use_it: bool, store: &Path, say: &dyn Fn(&str)) -> Result<Cfg, SettingsError> {
    keep_as(kind, values, &[], use_it, store, say)
}

/// keep, with these secrets of the provider's forgotten. The keys are read and written back under their file's lock:
/// one kalino keeping a key while another does would write back the keys without the other's.
fn keep_as(kind: &str, values: &Cfg, forget: &[&str], use_it: bool, store: &Path, say: &dyn Fn(&str))
           -> Result<Cfg, SettingsError> {
    let _held = vault::held(&keys_of(store)).map_err(|e| SettingsError(e.to_string()))?;
    let (mut s, mut keys, cat) = (settings(store)?, read_secret(&keys_of(store)), catalog(store)?);
    let before = serde_json::to_string(&sorted(&keys)).unwrap_or_default();
    let secrets_of = |k: &str| cat.iter().find(|(n, _)| n == k).map(|(_, b)| secrets(b));
    for (k, cfg) in s.iter_mut() {         // secrets kept in the settings file by an older version: to their file
        if let (Some(names), Value::Object(cfg)) = (secrets_of(k), cfg) {
            for f in names {
                if let Some(v) = cfg.shift_remove(f) {
                    slot(&mut keys, k).insert(f.to_string(), v);
                }
            }
        }
    }
    // a provider with no definition here (one whose definition is wrong is left out of the catalog): its key is a
    // secret all the same, never written into the settings file
    let mine = secrets_of(kind).unwrap_or_else(|| vec!["key"]);
    for (k, v) in values {
        if kind == "chatgpt" && k == "speed" && v == "" {
            slot(&mut s, kind).shift_remove(k);
            continue;
        }
        if matches!(v, Value::Null) || matches!(v, Value::String(t) if t.is_empty()) {
            continue;
        }
        let text = Value::String(py::str_of(v).trim().to_string());
        if mine.contains(&k.as_str()) { slot(&mut keys, kind) } else { slot(&mut s, kind) }.insert(k.clone(), text);
    }
    let given = serde_json::to_string(&sorted(&keys)).unwrap_or_default() != before;    // a secret to keep
    if let Some(Value::Object(kept)) = keys.get_mut(kind) {
        for f in forget {
            kept.shift_remove(*f);
        }
        if kept.is_empty() && !forget.is_empty() {
            keys.shift_remove(kind);
        }
    }
    if serde_json::to_string(&sorted(&keys)).unwrap_or_default() != before {
        vault::write_secret(&keys_of(store), &Value::Object(keys.clone())).map_err(|e| SettingsError(e.to_string()))?;
        if given {
            say(&tr("Kept on this computer only, readable by you alone.", &[]));
        }
    }
    if use_it {
        s.insert("use".into(), Value::String(kind.to_string()));
    }
    write(store, &s)?;
    Ok(joined(&s, &keys))
}

fn slot<'a>(m: &'a mut Cfg, kind: &str) -> &'a mut Cfg {
    let entry = m.entry(kind.to_string()).or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().unwrap()
}

fn sorted(m: &Cfg) -> Value {
    fn walk(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                Value::Object(keys.into_iter().map(|k| (k.clone(), walk(&m[k]))).collect())
            }
            other => other.clone(),
        }
    }
    walk(&Value::Object(m.clone()))
}

/// What a log-out could not do: the environment variables that still give a key, which only the user can unset, and
/// why a secret's file is still there (it could not be removed), if one is.
#[derive(Clone, Debug, PartialEq)]
pub struct LoggedOut {
    pub env: Vec<String>,
    pub left: String,
}

/// Logged out, as codex logout is: no provider in use, the ChatGPT sign-in and every key kept gone (their files, and
/// the settings file where an older version left one); models, caps and addresses stay. The next start asks which
/// model.
pub fn log_out(store: &Path, plan_store: &Path) -> Result<LoggedOut, SettingsError> {
    let (mut s, cat) = (settings(store)?, catalog(store)?);
    for (kind, cfg) in s.iter_mut() {
        if let (Some((_, b)), Value::Object(cfg)) = (cat.iter().find(|(k, _)| k == kind), cfg) {
            for f in secrets(b) {
                cfg.shift_remove(f);
            }
        }
    }
    s.shift_remove("use");
    if store.exists() {
        write(store, &s)?;
    }
    if let Some(folder) = plan_store.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    // The lock a ChatGPT session holds while it renews its access token: one renewing would write the sign-in back.
    // Held as that session holds it (locks::held): opened to empty it, it could not be while held on Windows.
    let name = plan_store.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let left = match locks::held(&plan_store.with_file_name(format!("{name}.lock")), true) {
        Ok(_held) => [plan_store.to_path_buf(), keys_of(store)].iter().filter_map(|p| vault::forget_secret(p).err())
            .map(|e| e.to_string()).next().unwrap_or_default(),
        Err(e) => e.to_string(),
    };
    let mut env = Vec::new();
    for (kind, b) in &cat {
        if !b.env.is_empty() && !env_key(kind, store)?.is_empty() {
            env.push(b.env.clone());
        }
    }
    Ok(LoggedOut { env, left })
}

/// Keep a provider just picked or started, as the one in use: the next start (and the menu) begins with it. A key its
/// environment variable gives stays there, out of the keys kept here; and when that is the key taken, another one kept
/// here is forgotten, else it would go first again the next time (kept settings go over the environment's).
pub fn keep_in_use(kind: &str, cfg: &Cfg, store: &Path, say: &dyn Fn(&str)) -> Result<Cfg, SettingsError> {
    let from_env = env_key(kind, store)?;
    let values: Cfg = cfg.iter().filter(|(k, v)| *k != "key" || py::str_of(v) != from_env)
        .map(|(k, v)| (k.clone(), v.clone())).collect();
    let mine = value(&kept(kind, store)?, "key");
    let took_env = !from_env.is_empty() && value(cfg, "key") == from_env && !mine.is_empty() && mine != from_env;
    keep_as(kind, &values, if took_env { &["key"] } else { &[] }, true, store, say)
}

/// A model belongs to the old plan. Keep the user's inference preferences for their next sign-in.
pub fn forget_plan_model(store: &Path) -> Result<Cfg, SettingsError> {
    let _held = vault::held(&keys_of(store)).map_err(|e| SettingsError(e.to_string()))?;
    let mut s = settings(store)?;
    if let Some(Value::Object(plan)) = s.get_mut("chatgpt") { plan.shift_remove("model"); }
    if value(&s, "use") == "chatgpt" { s.shift_remove("use"); }
    if store.exists() { write(store, &s)?; }
    Ok(joined(&s, &read_secret(&keys_of(store))))
}

/// Clear only this plan's grant, under the same lock as Session::refresh.
pub fn log_out_chatgpt(plan_store: &Path) -> Result<(), SettingsError> {
    let _held = vault::held(plan_store).map_err(|e| SettingsError(e.to_string()))?;
    vault::write_secret(plan_store, &Value::Object(Cfg::new())).map_err(|e| SettingsError(e.to_string()))
}

pub fn signed_in(plan_store: &Path) -> bool {
    let g = read_secret(plan_store);
    let scoped = g.get("scopes").and_then(Value::as_array).is_some_and(|s| s.iter().any(|x| x.as_str() == Some(PLAN_SCOPE)));
    g.get("access_token").is_some_and(py::truthy) && scoped
}

/// What is wrong with a value for one of a provider's fields, in words; empty when nothing is. A key with a space, a
/// line break or a letter no key has in it, a spending cap that is no sum in US dollars, or a paid API's model with no
/// prices here (its calls could not be kept under the cap).
pub fn wrong(kind: &str, field: &str, value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    if field == "key" && !value.chars().all(|c| ('!'..='~').contains(&c)) {
        return tr("That key has a space, a line break or the like in it. Copy it again.", &[]);
    }
    if field == "cap" && cap_of(value).is_err() {
        return tr("The spending cap is a sum in US dollars, such as 5; {given} is not one", &[("given", value)]);
    }
    if field == "model" && PAID.contains(&kind) && !priced(value) {
        return unpriced_line(value, &priced_like(value));
    }
    String::new()
}

/// What a provider still needs before it can plan: its fields not filled (or filled with what they cannot take), and a
/// sign-in for the ChatGPT plan.
pub fn gaps(kind: &str, cfg: &Cfg, plan_store: &Path, store: &Path) -> Result<Vec<String>, SettingsError> {
    let Some(b) = provider(kind, store)? else { return Ok(Vec::new()) };
    let mut out: Vec<String> = b.fields.iter().filter(|f| {
        let given = cfg.get(f.name).is_some_and(py::truthy);
        (!f.optional && !given) || !wrong(kind, f.name, &if given { value(cfg, f.name) } else { String::new() }).is_empty()
    }).map(|f| f.name.to_string()).collect();
    if kind == "chatgpt" && !signed_in(plan_store) {
        out.insert(0, "login".into());
    }
    Ok(out)
}

/// The provider in use (picked in the menu, or the last one started) with its settings, when it has all it needs.
pub fn in_use(store: &Path, plan_store: &Path) -> Result<Option<(String, Cfg)>, SettingsError> {
    let kind = use_of(store)?;
    if provider(&kind, store)?.is_none() {
        return Ok(None);
    }
    let cfg = saved(&kind, store)?;
    Ok(if gaps(&kind, &cfg, plan_store, store)?.is_empty() { Some((kind, cfg)) } else { None })
}

/// The model a planner on provider `kind` runs on, as its system prompt names it after "based on": the model, and the
/// provider it comes from by its title ("deepseek-flash from DeepSeek"), or the plan it comes through ("gpt-6.3-astra
/// through the ChatGPT plan"); a server's model by the name it goes by there. "" when no model is named. The settings
/// file is read only for an API the user defined there.
pub fn runs_on(kind: &str, cfg: &Cfg, store: &Path) -> Result<String, SettingsError> {
    let model = value(cfg, "model");
    if model.is_empty() || kind == "server" {
        return Ok(model);
    }
    let b = match providers().into_iter().find(|(k, _)| *k == kind) {
        Some((_, b)) => Some(b),
        None => provider(kind, store)?,
    };
    Ok(match b.map(|b| b.title).filter(|t| !t.is_empty()) {
        None => model,
        Some(title) if kind == "chatgpt" => format!("{model} through the {title}"),
        Some(title) => format!("{model} from {title}"),
    })
}

/// The model in use as the menu's first line names it.
pub fn name(kind: &str, cfg: &Cfg, store: &Path) -> Result<String, SettingsError> {
    let model = value(cfg, "model");
    if kind == "server" {
        let host = split(&value(cfg, "url")).netloc;
        return Ok(if host.is_empty() { model } else { tr("{model} ({host})", &[("model", &model), ("host", &host)]) });
    }
    if kind == "chatgpt" {
        return Ok(format!("ChatGPT {model}").trim().to_string());
    }
    let title = provider(kind, store)?.map(|b| b.title).unwrap_or_default();
    Ok(format!("{title} {model}").trim().to_string())
}
