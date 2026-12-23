//! Picking the model in a terminal, for kalino login and for kalino start with none set up yet: which kind (the
//! ChatGPT plan, an API with the user's key, a model server of the user's own, or another API that speaks OpenAI's),
//! then what that one needs. A key an environment variable gives is offered first, as Claude Code offers
//! ANTHROPIC_API_KEY, and the API is asked at once whether it takes a key that is given. What is picked is kept in the
//! settings the menu reads too (providers), so the next start begins with it. Esc, or an empty answer, leaves: nothing
//! is started then. As Python's kalino/choose.py.

use crate::args::python_float;
use crate::prompt::{ask, ask_hidden, done, note, pick, say, shell_lines, under_way, Choice};
use crate::providers::{api_names, base_url_wrong, catalog, define, defined, env_key, keep, kept, listed, provider,
                       providers_file,
                       saved, signed_in, use_of, value, wrong, Cfg, Listed, SettingsError, GROUPS, OTHER, PAID,
                       RESERVED};
use crate::screen;
use kalino_base::lang::tr;
use kalino_base::lexicon::{sign_in_failed_line, unpriced_line};
use kalino_base::{json, places};
use kalino_engine::terminal::INDENT;
use kalino_models::api::split;
use kalino_models::chatgpt::{self, SignIn};
use kalino_models::server::{gpus, local_models, ranked, servings, DEFAULT_URLS, SERVER_NAMES};
use kalino_models::spend::{priced, priced_like, user_prices};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Instant;

/// What a choice comes to: the provider and its settings; None when the user leaves.
pub type Chosen = Result<Option<(String, Cfg)>, SettingsError>;

/// What each group is, under its name in the first question.
pub const ABOUT: [(&str, &str); 4] = [
    ("ChatGPT account", "Your Plus or Pro plan, signed in with the browser"),
    ("API", "Claude, DeepSeek, Gemini or OpenAI, with your own key"),
    ("Self-hosted", "vLLM, llama.cpp, Ollama or LM Studio: the model it serves"),
    (OTHER, "Any other that speaks OpenAI's: its address, your key and a model"),
];
/// This machine's server, another one's.
pub const EXAMPLES: [&str; 2] = ["http://127.0.0.1:8000/v1", "http://192.168.1.20:8000/v1"];
pub const EXAMPLE_API: &str = "https://api.example.com/v1";

fn store() -> std::path::PathBuf {
    providers_file()
}

fn title_of(kind: &str) -> Result<String, SettingsError> {
    Ok(tr(&provider(kind, &store())?.map(|b| b.title).unwrap_or_default(), &[]))
}

/// What keep says (where a key is kept), printed as it is, as Python's keep prints what it says.
fn say_kept(line: &str) {
    screen::print(line)
}

// ---------------------------------------------------------------------------------------------- the three kinds

/// A key typed or pasted by the user, not shown, and asked for again while it holds what no key does; empty when none
/// is given.
pub fn ask_key(prompt: &str, optional: bool) -> String {
    let kept_here = tr("Not shown as you type; kept on this machine, readable by you alone", &[]);
    loop {
        let about = if optional { tr("{kept}; Enter for none", &[("kept", &kept_here)]) } else { kept_here.clone() };
        let typed = ask_hidden(prompt, &about);
        let stray = wrong("", "key", &typed);
        if stray.is_empty() {
            return typed;
        }
        say(&stray);
    }
}

/// An API asked for its models, that said meanwhile.
fn asked(kind: &str, cfg: &Cfg, about: &str) -> Listed {
    let (kind, cfg, at) = (kind.to_string(), cfg.clone(), store());
    let asking = std::thread::spawn(move || listed(&kind, &cfg, &at).unwrap_or_else(|e| Listed { why: e.0, ..Listed::default() }));
    let began = Instant::now();
    under_way(&|| about.to_string(), &|| asking.is_finished(), began, &String::new);
    asking.join().unwrap_or_default()
}

/// Whether to go on with this key, the API asked and its answer said: yes when it takes the key, and when it cannot be
/// asked now (then the key is kept as it is). An API the user defined may list its models for anyone, so its answer
/// says nothing of the key.
fn takes(kind: &str, key: &str) -> Result<bool, SettingsError> {
    let title = title_of(kind)?;
    let mut cfg = saved(kind, &store())?;
    cfg.insert("key".into(), json!(key));
    let got = asked(kind, &cfg, &tr("Asking {provider} about the key", &[("provider", &title)]));
    if got.refused {
        say(&tr("{provider} does not take this key:", &[("provider", &title)]));
        note(&got.why);
    } else if !got.why.is_empty() {
        say(&tr("{provider} could not be asked about the key, so it is kept unchecked:", &[("provider", &title)]));
        note(&got.why);
    } else if PAID.contains(&kind) {
        done(&tr("{provider} takes the key", &[("provider", &title)]), None);
    } else {
        done(&tr("{provider} answers; whether it takes the key shows at the first request", &[("provider", &title)]), None);
    }
    Ok(!got.refused)
}

/// The key an API is to use, asked on a terminal once it is picked: the one kept on this machine or the one its
/// environment variable gives, when the user takes it, else one the user types; typed at once when there is neither.
/// One the API does not take is said, and another asked for. None when the user leaves, or types nothing for an API
/// that needs a key; empty for one that does not (`optional`).
pub fn key_for(kind: &str, optional: bool) -> Result<Option<String>, SettingsError> {
    let b = provider(kind, &store())?.unwrap_or_else(|| panic!("no provider {kind}"));
    let title = tr(&b.title, &[]);
    let (mine, env) = (value(&kept(kind, &store())?, "key"), env_key(kind, &store())?);
    let mut have: Vec<(String, String)> = Vec::new();
    if !mine.is_empty() {
        have.push((tr("Use the key kept on this machine", &[]), mine.clone()));
    }
    if !env.is_empty() && env != mine {
        have.push((tr("Use the key in {env}", &[("env", &b.env)]), env));
    }
    if !have.is_empty() {
        let mut options: Vec<Choice> = have.iter().map(|(name, _)| Choice::from(name.clone())).collect();
        options.push(Choice::from(tr("Type another key", &[])));
        let Some(i) = pick(&tr("Select a {provider} API key:", &[("provider", &title)]), &options, 0) else {
            return Ok(None);
        };
        if i < have.len() && takes(kind, &have[i].1)? {
            return Ok(Some(have[i].1.clone()));
        }
    }
    let typed = loop {
        let typed = ask_key(&tr("{provider} API key: ", &[("provider", &title)]), optional);
        if typed.is_empty() && !optional {
            say(&tr("Nothing given; nothing changed", &[]));
            return Ok(None);
        }
        if typed.is_empty() || takes(kind, &typed)? {
            break typed;
        }
    };
    if !typed.is_empty() {
        keep(kind, &Map::from_iter([("key".to_string(), json!(typed))]), false, &store(), &say_kept)?;
    }
    Ok(Some(typed))
}

/// An API ready to plan: its kept settings (its key, else the one its environment variable gives) with the model named
/// here over them. Its key is settled with the user (key_for) when `again` (picked in kalino login) or none is there,
/// on a terminal (`ask`); off one, read from standard input when `again` (kalino login deepseek < key.txt), and kept
/// when the API takes it. None (and why) when the API needs a key and none is given. An API with no model yet asks
/// which, when `ask`.
pub fn api(kind: &str, model: &str, ask_here: bool, again: bool) -> Chosen {
    let b = provider(kind, &store())?.unwrap_or_else(|| panic!("no provider {kind}"));
    let title = tr(&b.title, &[]);
    let mut cfg = saved(kind, &store())?;
    if !model.is_empty() {
        cfg.insert("model".into(), json!(model));
    }
    let needs_key = !b.fields.iter().find(|f| f.name == "key").is_some_and(|f| f.optional);
    if ask_here && (again || value(&cfg, "key").is_empty()) && (needs_key || again) {
        let Some(got) = key_for(kind, !needs_key)? else { return Ok(None) };
        cfg.insert("key".into(), json!(got));
    } else if again && !ask_here {
        let typed = screen::read_all().trim().to_string();
        if !typed.is_empty() {
            let stray = wrong(kind, "key", &typed);
            if !stray.is_empty() {
                say(&stray);
                return Ok(None);
            }
            if !takes(kind, &typed)? {
                return Ok(None);
            }
            cfg.insert("key".into(), json!(typed));
            keep(kind, &Map::from_iter([("key".to_string(), json!(typed))]), false, &store(), &say_kept)?;
        }
    }
    if needs_key && value(&cfg, "key").is_empty() {
        let env = if b.env.is_empty() { String::new() } else { tr(", or set {env}", &[("env", &b.env)]) };
        say(&(tr("{provider} has no key yet: kalino login {kind}", &[("provider", &title), ("kind", kind)]) + &env));
        return Ok(None);
    }
    if value(&cfg, "model").is_empty() && ask_here {     // an API with no model of its own to start with
        let got = listed_model(kind, &cfg)?;
        if got.is_empty() {
            return Ok(None);
        }
        cfg.insert("model".into(), json!(got));
    }
    let model = value(&cfg, "model");
    if ask_here && PAID.contains(&kind) && !model.is_empty() && !priced(&model) && !keep_prices(&model) {
        return Ok(None);
    }
    Ok(Some((kind.to_string(), cfg)))
}

/// What the user types after `prompt` for one of the model's prices per million tokens: a finite number of 0 or more
/// (asked again until it is one); None when nothing is typed.
fn price_of(prompt: &str, model: &str) -> Option<f64> {
    loop {
        let typed = ask(prompt, &tr("What {model} costs; Enter to give up", &[("model", model)]));
        if typed.is_empty() {
            return None;
        }
        let value = python_float(typed.strip_prefix('$').unwrap_or(&typed)).unwrap_or(f64::NAN);
        if value.is_finite() && value >= 0.0 {
            return Some(value);
        }
        say(&tr("{typed} is not a price: a number of 0 or more, such as 1.25", &[("typed", &typed)]));
    }
}

/// A paid API's model Kalino has no prices for: ask the user its input and output price per million tokens, keep them
/// in the price file (the other entries there stay) and go on with the model. When the user gives up (nothing typed),
/// or the file cannot be written, the refusal is said and nothing is changed.
pub fn keep_prices(model: &str) -> bool {
    for problem in user_prices().1 {
        say(&problem);
    }
    let mut prices = Vec::new();
    for prompt in [tr("Input price, US dollars per million tokens: ", &[]), tr("Output price, US dollars per million tokens: ", &[])] {
        match price_of(&prompt, model) {
            Some(got) => prices.push(got),
            None => break,
        }
    }
    if prices.len() < 2 {
        say(&unpriced_line(model, &priced_like(model)));
        return false;
    }
    let path = places::prices_file();
    let file = path.display().to_string();
    let kept_here = (|| -> Result<(), String> {
        let mut have = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
            Err(e) => return Err(e.to_string()),
        };
        let Some(entries) = have.as_object_mut() else {
            return Err(tr("{file} should hold an object of model names with their prices", &[("file", &file)]));
        };
        entries.insert(model.to_string(), json!({"input": prices[0], "output": prices[1]}));
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        }
        let text = json::dumps(&have, json::Style { indent: Some(2), ascii: true }) + "\n";
        std::fs::write(&path, text).map_err(|e| e.to_string())
    })();
    if let Err(error) = kept_here {          // a file that is not JSON is not overwritten
        say(&tr("Cannot keep the prices in {file}: {error}", &[("file", &file), ("error", &error)]));
        say(&unpriced_line(model, &priced_like(model)));
        return false;
    }
    say(&tr("Prices of {model} kept in {file}", &[("model", model), ("file", &file)]));
    true
}

/// One of the models an API serves with its key, the user's pick (of a built-in one, those Kalino has prices for, or
/// another typed, whose prices are asked next; of one the user defined, any, or the name typed when it lists none);
/// empty when none is picked.
fn listed_model(kind: &str, cfg: &Cfg) -> Result<String, SettingsError> {
    let title = title_of(kind)?;
    let got = asked(kind, cfg, &tr("Asking {provider} which models it has", &[("provider", &title)]));
    if !got.why.is_empty() {              // a key it does not take, no network: said (and typed, for one defined)
        say(&tr("{provider} did not list its models: {error}", &[("provider", &title), ("error", &got.why)]));
        if PAID.contains(&kind) {
            return Ok(String::new());
        }
    }
    if PAID.contains(&kind) {
        let names: Vec<String> = got.models.into_iter().filter(|m| priced(m)).collect();
        if names.is_empty() {
            say(&tr("{provider} lists no model Kalino has prices for", &[("provider", &title)]));
            return Ok(model_of(&[], 0));
        }
        let other = tr("Another model, with prices you give", &[]);
        let picked = model_of(&[names, vec![other.clone()]].concat(), 0);
        return Ok(if picked == other { model_of(&[], 0) } else { picked });
    }
    Ok(model_of(&got.models, 0))
}

/// The model the user picks of these (starting at `at`): from the list when it fits on the screen; else (an API that
/// serves hundreds) typed, and asked again with the ones like it until it is one of them; typed when there are none.
/// Empty when the user leaves.
pub fn model_of(names: &[String], at: usize) -> String {
    let (typed, about) = (tr("Model: ", &[]), tr("Its name as the API knows it; Enter to leave", &[]));
    if names.is_empty() {
        return ask(&typed, &about);
    }
    if names.len() + 6 <= screen::rows() {      // the question's rows all on the screen
        let options: Vec<Choice> = names.iter().map(|n| Choice::from(n.clone())).collect();
        return pick(&tr("Select a model:", &[]), &options, at).map(|i| names[i].clone()).unwrap_or_default();
    }
    say("");
    let some: Vec<&str> = names.iter().take(5).map(String::as_str).collect();
    say(&tr("It serves {n} models, such as {some}", &[("n", &names.len().to_string()), ("some", &some.join(", "))]));
    loop {
        let got = ask(&typed, &about);
        if got.is_empty() || names.contains(&got) {
            return got;
        }
        let like: Vec<&str> = names.iter().filter(|m| m.to_lowercase().contains(&got.to_lowercase())).take(8)
            .map(String::as_str).collect();
        let like = if like.is_empty() { String::new() } else { tr("; some like it: {names}", &[("names", &like.join(", "))]) };
        say(&tr("No model is named {name}{like}", &[("name", &got), ("like", &like)]));
    }
}

/// What the sign-in says of the page to sign in on, for the user: the page's address on a line of its own, whole, to
/// be copied where no browser opened.
fn sign_in_page(url: &str) {
    screen::print("");
    say(&tr("Sign in to ChatGPT in the browser, allow it, then come back here: this waits.", &[]));
    note(&tr("No browser opened? Open this address yourself:", &[]));
    screen::print(url);
    screen::print("");
}

/// Seconds the browser's answer is waited for.
pub const SIGN_IN_WAIT: f64 = 600.0;

/// Sign in with a ChatGPT account in the browser (models' SignIn, its answer to a listener on this machine's `port`);
/// whether the sign-in lets this app use the plan (why not, said).
pub fn plan_sign_in(store: &Path, port: u16, open_browser: bool) -> bool {
    let signed = (|| -> Result<Map<String, Value>, String> {
        let s = SignIn::new(store, &chatgpt::host_file(), port).map_err(|e| e.to_string())?;
        let back = s.listen().map_err(|e| e.to_string())?;      // listening before the browser opens
        sign_in_page(&s.url);
        if open_browser {
            kalino_desktop::own::open_page(&s.url);
        }
        let got = back.wait(SIGN_IN_WAIT).map_err(|e| e.to_string())?;
        s.finish(&got).map_err(|e| e.to_string())
    })();
    let grant = match signed {
        Ok(g) => g,
        Err(why) => {
            say(&sign_in_failed_line(&why));
            return false;
        }
    };
    let field = |k: &str| grant.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let who = if field("email").is_empty() { field("sub") } else { field("email") };
    let at = store.display().to_string();
    say(&tr("{signed}, kept in {store}", &[("signed", &tr("Signed in as {email}", &[("email", &who)])), ("store", &at)]));
    let scoped = grant.get("scopes").and_then(Value::as_array).is_some_and(|s| s.iter().any(|x| x.as_str() == Some(chatgpt::PLAN_SCOPE)));
    if !scoped {
        say(&tr("This sign-in did not allow this app to use the ChatGPT plan (it takes Plus or Pro, and agreeing on the \
                 consent page)", &[]));
        return false;
    }
    true
}

/// The models the ChatGPT plan signed in can use, as it lists them.
pub fn plan_models(store: &Path) -> Result<Vec<String>, Box<kalino_models::reply::Error>> {
    use std::sync::Arc;
    let session: Arc<dyn chatgpt::Tokens> = Arc::new(chatgpt::Session::new(store.to_path_buf()));
    chatgpt::ChatGPTClient::new("", session, Arc::new(chatgpt::Sockets::new(chatgpt::SOCKET, chatgpt::SOCKETS)))
        .models(chatgpt::API).map_err(Box::new)
}

/// A model of the ChatGPT plan: the one named, else the user's pick (when `ask_here`; else the one kept, or the
/// plan's first); signed in first (in the browser) when not yet.
pub fn plan(kind: &str, model: &str, port: u16, open_browser: bool, ask_here: bool) -> Chosen {
    let plan_store = chatgpt::store();
    if !signed_in(&plan_store) && !plan_sign_in(&plan_store, port, open_browser) {
        return Ok(None);
    }
    let names = match plan_models(&plan_store).map_err(|e| *e) {
        Ok(names) => names,
        Err(e @ kalino_models::reply::Error::Plan { .. }) => {
            say(&tr("The plan says no: {why}", &[("why", &e.to_string())]));
            return Ok(None);
        }
        Err(kalino_models::reply::Error::SignIn(why)) => {
            say(&sign_in_failed_line(&why));
            return Ok(None);
        }
        Err(e) => {
            say(&e.to_string());
            return Ok(None);
        }
    };
    if names.is_empty() {
        say(&tr("This ChatGPT plan has no models to use", &[]));
        return Ok(None);
    }
    if !model.is_empty() && !names.iter().any(|n| n == model) {
        say(&tr("The plan has no model {model}: one of {names}", &[("model", model), ("names", &names.join(", "))]));
        return Ok(None);
    }
    let now = if model.is_empty() { value(&saved(kind, &store())?, "model") } else { model.to_string() };
    let at = names.iter().position(|n| *n == now);
    if !model.is_empty() || !ask_here {
        let chosen = if at.is_some() { now } else { names[0].clone() };
        return Ok(Some((kind.to_string(), Map::from_iter([("model".to_string(), json!(chosen))]))));
    }
    let options: Vec<Choice> = names.iter().map(|n| Choice::from(n.clone())).collect();
    Ok(pick(&tr("Select a model:", &[]), &options, at.unwrap_or(0))
        .map(|i| (kind.to_string(), Map::from_iter([("model".to_string(), json!(names[i]))]))))
}

/// A server's settings, as the provider "server" keeps them.
fn server_cfg(url: &str, model: &str, key: &str) -> (String, Cfg) {
    let mut cfg = Map::from_iter([("model".to_string(), json!(model)), ("url".to_string(), json!(url))]);
    if !key.is_empty() {
        cfg.insert("key".into(), json!(key));
    }
    ("server".into(), cfg)
}

/// The model to start with at one of these addresses (by default this machine's servers at their default addresses)
/// as (url, model, kind of server): a Qwen4 before an older Qwen before any other; None when none answers.
pub fn served(urls: Option<&[String]>, key: &str) -> Option<(String, String, String)> {
    let found = match urls {
        None => local_models(&DEFAULT_URLS, 0.5, key),
        Some(urls) => local_models(&urls.iter().map(String::as_str).collect::<Vec<_>>(), 5.0, key),
    };
    let best = ranked(&found.iter().map(|(_, m, _)| m.clone()).collect::<Vec<_>>());
    let first = best.first()?;
    found.into_iter().find(|(_, m, _)| m == first).map(|(u, m, k)| (u, m, k.to_string()))
}

/// The key kept for the server at this address; none for any other address (a key goes to its own server only).
pub fn server_key(url: &str) -> Result<String, SettingsError> {
    let mine = saved("server", &store())?;
    let at = value(&mine, "url");
    Ok(if !at.is_empty() && at.trim_end_matches('/') == url.trim_end_matches('/') { value(&mine, "key") } else { String::new() })
}

/// A server that answers: its address, its kind, its key and its models, best first.
type Found = (String, String, String, Vec<String>);

/// The model servers that answer: the one kept from before, asked with its kept key, then those at this machine's
/// default addresses (one that asks for a key is the user's to give).
pub fn servers() -> Result<Vec<Found>, SettingsError> {
    let mine = saved("server", &store())?;
    let mut asks: Vec<(String, String, f64)> = Vec::new();
    if !value(&mine, "url").is_empty() {
        asks.push((value(&mine, "url"), value(&mine, "key"), 5.0));
    }
    asks.extend(DEFAULT_URLS.iter().map(|u| (u.to_string(), String::new(), 0.5)));
    let (mut out, mut seen): (Vec<Found>, Vec<String>) = (Vec::new(), Vec::new());
    for (url, key, wait) in asks {
        let bare = url.trim_end_matches('/').to_string();
        if seen.contains(&bare) {
            continue;
        }
        seen.push(bare);
        let found = local_models(&[url.as_str()], wait, &key);
        if let Some((_, _, kind)) = found.first() {
            let kind = kind.to_string();
            out.push((url, kind, key, ranked(&found.iter().map(|(_, m, _)| m.clone()).collect::<Vec<_>>())));
        }
    }
    Ok(out)
}

/// The model served at one of these addresses (served), set up as the provider; None when none.
pub fn local_server(urls: Option<&[String]>, key: &str) -> Option<(String, Cfg)> {
    served(urls, key).map(|(url, model, _)| server_cfg(&url, &model, key))
}

/// A server's settings with the model it serves now: the model is the backend's to say, so one kept that it no longer
/// serves gives way to its best one. None when it does not answer (stopped, or its key refused).
pub fn following(cfg: &Cfg) -> Option<Cfg> {
    let found: Vec<String> = local_models(&[value(cfg, "url").as_str()], 5.0, &value(cfg, "key")).into_iter()
        .map(|(_, m, _)| m).collect();
    if found.is_empty() {
        return None;
    }
    if found.contains(&value(cfg, "model")) {
        return Some(cfg.clone());
    }
    let mut now = cfg.clone();
    now.insert("model".into(), json!(ranked(&found)[0]));
    Some(now)
}

/// A server's address as typed, made whole: http:// when it has no scheme, /v1 when it has no path.
pub fn address(typed: &str) -> String {
    let url = if typed.contains("://") { typed.trim().to_string() } else { format!("http://{}", typed.trim()) };
    if matches!(split(&url).path.as_str(), "" | "/") { format!("{}/v1", url.trim_end_matches('/')) } else { url }
}

fn server_name(kind: &str) -> Option<&'static str> {
    SERVER_NAMES.iter().find(|(k, _)| *k == kind).map(|(_, n)| *n)
}

/// A model server of the user's own: one that answers (the one kept from before, one on this machine), or one at the
/// address the user gives (asked again until one answers, or nothing is typed). Its model is the one it serves: asked
/// only when it holds several.
pub fn server() -> Chosen {
    let found = servers()?;
    let got = if found.is_empty() {
        serve_hint();
        typed_server()
    } else {
        let mut options: Vec<Choice> = found.iter().map(|(u, k, _, models)| {
            let server = server_name(k).map(str::to_string).unwrap_or_else(|| tr("A model server", &[]));
            Choice::from((tr("{server} at {url}", &[("server", &server), ("url", u)]), models.join(", ")))
        }).collect();
        options.push(Choice::from(tr("Another address", &[])));
        let Some(i) = pick(&tr("Select a server:", &[]), &options, 0) else { return Ok(None) };
        if i < found.len() { Some(found[i].clone()) } else { typed_server() }
    };
    let Some((url, _, key, models)) = got else { return Ok(None) };
    let now = value(&saved("server", &store())?, "model");
    let model = if models.len() == 1 { models[0].clone() }
                else { model_of(&models, models.iter().position(|m| *m == now).unwrap_or(0)) };
    Ok((!model.is_empty()).then(|| server_cfg(&url, &model, &key)))
}

/// A server at the address the user types, with the key it asks for if any, as servers() gives each.
fn typed_server() -> Option<Found> {
    loop {
        let typed = ask(&tr("Server address: ", &[]), &tr("Such as {here} (this machine) or {there} (another one); Enter to \
                                                         leave", &[("here", EXAMPLES[0]), ("there", EXAMPLES[1])]));
        if typed.is_empty() {
            return None;
        }
        let url = address(&typed);
        let key = ask_hidden(&tr("Its key: ", &[]), &tr("Only if it asks for one; not shown as you type, Enter for none", &[]));
        let stray = wrong("server", "key", &key);
        if !stray.is_empty() {
            say(&stray);
            continue;
        }
        let found = local_models(&[url.as_str()], 5.0, &key);
        if let Some((_, _, kind)) = found.first() {
            let kind = kind.to_string();
            return Some((url, kind, key, ranked(&found.iter().map(|(_, m, _)| m.clone()).collect::<Vec<_>>())));
        }
        say(&tr("No model answers at {url}: is the server up, and the key right?", &[("url", &url)]));
    }
}

/// What to start on this machine's biggest GPU for a model of its own, printed; nothing when no GPU here holds one.
pub fn serve_hint() {
    let found = gpus();
    let gpu = found.iter().max_by(|a, b| a.gib.total_cmp(&b.gib));
    let ways = servings(gpu);
    let Some(gpu) = gpu.filter(|_| !ways.is_empty()) else { return };
    say("");
    let shared = if gpu.shared { tr(", shared with the CPU", &[]) } else { String::new() };
    say(&tr("This machine's {gpu} ({gib}{shared}) can serve Qwen4-35B-A3B itself; start it, then run kalino:",
            &[("gpu", &gpu.name), ("gib", &format!("{:.0}G", gpu.gib)), ("shared", &shared)]));
    let room = screen::columns().saturating_sub(INDENT.len() + 7);
    for s in ways {
        let lines = shell_lines(&s.command, room);
        say("");
        say(&tr("  {backend} ({weights}):", &[("backend", server_name(s.backend).unwrap_or(s.backend)), ("weights", s.weights)]));
        let shown: Vec<String> = lines.iter().enumerate()
            .map(|(i, line)| format!("{INDENT}    {}{line}", if i > 0 { "  " } else { "" })).collect();
        screen::print(&shown.join("\n"));      // as is, to copy
    }
}

/// What a provider still needs (providers' gaps), or what is wrong with it, and the command that gives it.
pub fn needs(kind: &str, cfg: &Cfg, missing: &[String]) -> Result<String, SettingsError> {
    let b = provider(kind, &store())?.unwrap_or_else(|| panic!("no provider {kind}"));
    let title = tr(&b.title, &[]);
    if missing.iter().any(|m| m == "login") {
        return Ok(tr("{provider} is not signed in: kalino login chatgpt", &[("provider", &title)]));
    }
    let how = if kind == "server" {
        tr("kalino --server http://…/v1 --model <name>", &[])
    } else {
        format!("kalino login {kind}{}{}", if missing.iter().any(|m| m == "cap") { " --cap 5" } else { "" },
                if missing.iter().any(|m| m == "model") { " --model <name>" } else { "" })
    };
    let said: Vec<String> = missing.iter().map(|f| wrong(kind, f, &value(cfg, f))).filter(|w| !w.is_empty()).collect();
    if let Some(first) = said.first() {
        return Ok(format!("{first} ({how})"));
    }
    let fields: Vec<String> = b.fields.iter().filter(|f| missing.iter().any(|m| m == f.name)).map(|f| tr(f.title, &[])).collect();
    Ok(tr("{provider} still needs: {fields}; {how}", &[("provider", &title), ("fields", &fields.join(&tr(", ", &[]))), ("how", &how)]))
}

/// The command that makes a model named on the command line the one kalino starts with: a server is given there anew,
/// any other with its model, when that is not the one kept for it.
pub fn for_good(kind: &str, cfg: &Cfg) -> Result<String, SettingsError> {
    let other = kind != "server" && value(cfg, "model") != value(&saved(kind, &store())?, "model");
    Ok(format!("kalino login {kind}{}", if other { format!(" --model {}", value(cfg, "model")) } else { String::new() }))
}

/// Said when there is no model and no terminal to pick one in: the commands that give one.
pub fn no_model() {
    say(&tr("No model yet: run kalino login in a terminal to pick one, or name it: kalino login deepseek (or claude, \
             gemini, openai) with your key, kalino login chatgpt for a ChatGPT plan, or kalino --server http://…/v1 for \
             a model server of your own", &[]));
    serve_hint();
}

// ---------------------------------------------------------------------------------------------- APIs the user adds

/// An API's address as typed, made whole: https:// when it has no scheme, /v1 when it has no path.
pub fn api_address(typed: &str) -> String {
    let url = if typed.contains("://") { typed.trim().to_string() } else { format!("https://{}", typed.trim()) };
    if matches!(split(&url).path.as_str(), "" | "/") { format!("{}/v1", url.trim_end_matches('/')) }
    else { url.trim_end_matches('/').to_string() }
}

/// A name for an API at this address, none of `taken`: its host's own part (openrouter for openrouter.ai, siliconflow
/// for api.siliconflow.cn), with -2, -3… when that is taken.
pub fn name_for(url: &str, taken: &[String]) -> String {
    let host = split(url).hostname().unwrap_or_default().to_lowercase();
    let parts: Vec<&str> = host.split('.').filter(|p| *p != "api" && *p != "www").collect();
    let numeric = host.replace('.', "").chars().all(|c| c.is_ascii_digit()) && !host.replace('.', "").is_empty();
    let raw = if parts.len() > 1 && !numeric { parts[0] } else { "api" };
    let mut base = String::new();
    let mut run = false;
    for c in raw.chars() {                  // each run of what is no small letter, digit, _ or - one -
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            base.push(c);
            run = false;
        } else if !run {
            base.push('-');
            run = true;
        }
    }
    let base = base.trim_matches(['-', '_']).to_string();
    let base = if base.is_empty() { "api".to_string() } else { base };
    let (mut name, mut n) = (base.clone(), 1);
    while taken.contains(&name) {
        n += 1;
        name = format!("{base}-{n}");
    }
    name
}

/// Another API that speaks OpenAI's, added here: its address, its key and a model (listed by the API, or typed), kept
/// in the settings file's providers section (as one written there by hand), its key in the keys' own file.
pub fn add_api() -> Chosen {
    let url = loop {                    // one that is no address (another scheme, no host) is said, and asked again
        let typed = ask(&tr("API address: ", &[]), &tr("Such as {example}; Enter to leave", &[("example", EXAMPLE_API)]));
        if typed.is_empty() {
            return Ok(None);
        }
        let url = api_address(&typed);
        let why = base_url_wrong(&url);
        if why.is_empty() {
            break url;
        }
        say(&why);
    };
    let key = ask_key(&tr("API key: ", &[]), true);
    let cfg = Map::from_iter([("url".to_string(), json!(url)), ("key".to_string(), json!(key))]);
    let got = asked("", &cfg, &tr("Asking {provider} which models it has", &[("provider", &url)]));
    if !got.why.is_empty() {          // an API without a model list, a key it does not take: said, and typed
        say(&tr("{provider} did not list its models: {error}", &[("provider", &url), ("error", &got.why)]));
    }
    let model = model_of(&got.models, 0);
    if model.is_empty() {
        return Ok(None);
    }
    let mut taken: Vec<String> = catalog(&store())?.into_iter().map(|(k, _)| k).collect();
    taken.extend(RESERVED.iter().map(|r| r.to_string()));
    let name = name_for(&url, &taken);
    let host = split(&url).hostname().unwrap_or_else(|| name.clone());
    define(&name, json!({"name": host, "base_url": url}), &store())?;
    keep(&name, &Map::from_iter([("key".to_string(), json!(key)), ("model".to_string(), json!(model))]), false, &store(),
         &say_kept)?;
    say(&tr("Kept as {name} in {file}. It bills you itself, with no cap here; to have one, write its prices there",
            &[("name", &name), ("file", &store().display().to_string())]));
    Ok(Some((name.clone(), saved(&name, &store())?)))
}

/// An API the user defined: one picked from those defined, or another one added here.
pub fn other() -> Chosen {
    let names: Vec<String> = defined(&store())?.0.into_iter().map(|(k, _)| k).collect();
    let i = if names.is_empty() {
        names.len()
    } else {
        let mut options = names.iter().map(|k| api_line(k)).collect::<Result<Vec<_>, _>>()?;
        options.push(Choice::from(tr("Add another…", &[])));
        match pick(&tr("Select an API:", &[]), &options, 0) {
            Some(i) => i,
            None => return Ok(None),
        }
    };
    if i < names.len() { api(&names[i], "", true, true) } else { add_api() }
}

// ---------------------------------------------------------------------------------------------- the whole choice

/// An API as the list of them shows it: its name, then its model and whether a key is kept or its environment gives
/// one.
fn api_line(kind: &str) -> Result<Choice, SettingsError> {
    let b = provider(kind, &store())?.unwrap_or_else(|| panic!("no provider {kind}"));
    let model = value(&saved(kind, &store())?, "model");
    let has = if !value(&kept(kind, &store())?, "key").is_empty() {
        tr("key kept", &[])
    } else if !env_key(kind, &store())?.is_empty() {
        tr("key from {env}", &[("env", &b.env)])
    } else {
        tr("no key yet", &[])
    };
    let about: Vec<String> = [model, has].into_iter().filter(|s| !s.is_empty()).collect();
    Ok(Choice::from((tr(&b.title, &[]), about.join(" · "))))
}

/// What each group's provider needs, asked for once it is picked (an API's key settled with the user, key_for).
fn for_group(group: &str, kind: &str) -> Chosen {
    match group {
        "ChatGPT account" => plan(kind, "", chatgpt::PORT, true, true),
        "API" => api(kind, "", true, true),
        "Self-hosted" => server(),
        _ => other(),
    }
}

/// The model the user picks in this terminal: the kind, then the provider of that kind (where there are several), then
/// what it needs (an API's key: the one kept or its environment's, if the user takes it, else typed). The choice starts
/// at the provider in use. None when the user leaves.
pub fn setup() -> Chosen {
    let (now, cat) = (use_of(&store())?, catalog(&store())?);
    let groups: Vec<&str> = GROUPS.to_vec();
    let options: Vec<Choice> = groups.iter().map(|g| {
        let about = ABOUT.iter().find(|(x, _)| x == g).map(|(_, a)| *a).unwrap_or("");
        Choice::from((tr(g, &[]), tr(about, &[])))
    }).collect();
    let at = cat.iter().find(|(k, _)| *k == now).and_then(|(_, b)| groups.iter().position(|g| *g == b.group)).unwrap_or(0);
    let Some(g) = pick(&tr("Select login method:", &[]), &options, at) else { return Ok(None) };
    if groups[g] == OTHER {
        return other();
    }
    let kinds: Vec<String> = crate::providers::providers().into_iter().filter(|(_, b)| b.group == groups[g])
        .map(|(k, _)| k.to_string()).collect();
    let i = if kinds.len() == 1 {
        0
    } else {
        let options = kinds.iter().map(|k| api_line(k)).collect::<Result<Vec<_>, _>>()?;
        match pick(&tr("Select a provider:", &[]), &options, kinds.iter().position(|k| *k == now).unwrap_or(0)) {
            Some(i) => i,
            None => return Ok(None),
        }
    };
    for_group(groups[g], &kinds[i])
}

/// Every kind kalino login can be named: the ChatGPT plan, the APIs (those the user defined too) and a server.
pub fn known(store_at: &Path) -> Result<Vec<String>, SettingsError> {
    let mut all = vec!["chatgpt".to_string()];
    all.extend(api_names(store_at)?);
    all.push("server".into());
    Ok(all)
}
