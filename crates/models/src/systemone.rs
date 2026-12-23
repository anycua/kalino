//! Client for a System One decision endpoint (`POST /v1/systemone`): a state and typed questions go in, one
//! probability per question comes out. Any server that speaks it works, for example `qev serve` running a OneJev
//! model on this machine.
//!
//! Answers are kept on disk per served model, keyed by the request, so a rerun asks nothing twice and gets the same
//! numbers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use kalino_base::json;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::{self, Header};
use crate::values;

pub struct SystemOne {
    pub url: String,
    pub timeout: f64,
    pub model: String,
    pub cache_path: Option<PathBuf>,
    pub cache: Map<String, Value>,
    pub asked: usize,                    // requests that reached the server in this process
    pub seconds: Vec<f64>,               // how long the caller waited for each of them
}

impl SystemOne {
    /// The client of the server at `url`, its model the first the server lists, its answers kept in `cache_dir`.
    pub fn new(url: &str, cache_dir: Option<&Path>, timeout: f64) -> Result<SystemOne, api::Error> {
        let url = url.trim_end_matches('/').to_string();
        let listed = api::get(&format!("{url}/v1/models"), &[], timeout, 0)?;
        let model = listed["models"][0]["name"].as_str()
            .ok_or_else(|| api::Error::Broken(format!("{url} lists no model")))?.to_string();
        let cache_path = cache_dir.map(|d| d.join(format!("{model}.json")));
        let cache = match &cache_path {
            Some(p) if p.exists() => {
                let text = fs::read_to_string(p).map_err(|e| api::Error::Broken(e.to_string()))?;
                match serde_json::from_str(&text) {
                    Ok(Value::Object(m)) => m,
                    _ => return Err(api::Error::Broken(format!("{} is not a cache of answers", p.display()))),
                }
            }
            _ => Map::new(),
        };
        Ok(SystemOne { url, timeout, model, cache_path, cache, asked: 0, seconds: vec![] })
    }

    /// The answers to `questions` about `state`. `media` are pictures the state shows where it says <image:N>, each
    /// {"type": "image", "data": a data URL}, as OneJev reads them.
    pub fn ask(&mut self, state: &Value, questions: &Value, media: &[Value]) -> Result<Value, api::Error> {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("state".into(), state.clone());
        body.insert("questions".into(), questions.clone());
        if !media.is_empty() {
            body.insert("media".into(), json!(media));
        }
        let body = Value::Object(body);
        let key = key_of(&body);
        if !self.cache.contains_key(&key) {
            let start = Instant::now();
            let data = json::dumps(&body, json::WIRE).into_bytes();
            let headers: [Header; 1] = [("Content-Type".into(), "application/json".into())];
            let text = api::request(&format!("{}/v1/systemone", self.url), Some(&data), &headers, self.timeout, 0,
                                    "application/json")?.text()?;
            let reply = serde_json::from_str(&text).map_err(|e| api::Error::Broken(e.to_string()))?;
            self.seconds.push(start.elapsed().as_secs_f64());
            self.asked += 1;
            self.cache.insert(key.clone(), reply);
        }
        Ok(self.cache[&key].clone())
    }

    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.cache_path else { return Ok(()) };
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(path, json::dumps(&Value::Object(self.cache.clone()), json::WIRE))
    }
}

/// A request's key in the cache: the sha256 of its JSON, keys sorted, written as it is (not escaped to ASCII).
pub fn key_of(body: &Value) -> String {
    let text = json::dumps(&values::sorted(body), json::WIRE);
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}
