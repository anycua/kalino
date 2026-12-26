//! The ears of kalino start: speech recognition (Qwen3-ASR-0.6B) and the microphone's turns (Silero VAD and Smart
//! Turn), crates/voice's, loaded in this process while the model is picked, their models fetched the first time; how
//! far that is, for the user. No program runs beside it: the engine hears the agent's microphone through them
//! (engine's ears).
//!
//! The models are fetched here, into Hugging Face's cache as huggingface_hub lays it out (so the two find each other's
//! downloads), through the HTTP every request to a model goes by (kalino_models::api): the proxy the environment or
//! the system names, and the system's certificates. The voice crate under this one only loads what is in the cache.
//! A file there that is not what it should be is fetched again; a download cut short goes on from where it stopped,
//! at once and at the next start. They come from the hub HF_ENDPOINT names, else from Hugging Face, and from its
//! mirror hf-mirror.com once Hugging Face fails before a file's first byte (in mainland China it does not answer).
//!
//! Built with the feature stand-in-ears, the ears are stand-ins that load no model: speech where the samples are loud,
//! a turn over at the first quiet the turn's judge is asked about, and a recognizer that hears how long it is spoken
//! to. For the tests of the whole start, with an agent whose microphone records what it is told to.
#![cfg_attr(feature = "stand-in-ears", allow(dead_code))]

use kalino_base::lang::tr;
use kalino_models::api::{self, Answer, Header};
use kalino_voice::gateway::Ears;
use kalino_voice::hear::LocalAsr;
use crate::stt::{Config, OpenAiSttTake};
use kalino_voice::models::{check, data, hub, Model, Unchecked};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How an error begins when the hub did not answer, its host after it: the user is told by this (did_not_come).
pub const UNREACHED: &str = "cannot reach";
const TRIES: u32 = 5;                // in a row that bring nothing more, before a download is given up
const AT_FIRST: u32 = 2;             // and before any of it has come (no network, most likely)
const STALLED: f64 = 10.0;           // seconds a connection may bring nothing before it is dropped
const HOPS: usize = 10;              // redirects followed at most, from the hub to where its files are
const TELLS_EVERY: Duration = Duration::from_millis(250);    // between two words on how much of a file has come

/// What there is to do without a voice, for the user.
pub fn typing() -> String {
    tr("To type instead: kalino --no-mic \"open the calculator\"", &[])
}

/// That this install hears nobody, and what there is to do, for the user (Python's words, whose kalino-hear is these
/// ears in a program of their own).
pub fn no_ears() -> String {
    tr("This install has no speech recognition (kalino-hear): install kalino again (from source without Rust: \
        kalino[ears]).", &[]) + "\n" + &typing()
}

/// Why there are no ears here, for the user; empty when there are. The ears need ONNX Runtime's library, as it is or
/// packed, beside this program or in its share/kalino, or where ORT_DYLIB_PATH names it; stand-in ears need nothing.
pub fn missing() -> String {
    if cfg!(feature = "stand-in-ears") || kalino_voice::onnx::installed() { String::new() } else { no_ears() }
}

/// The models were not fetched: what that is to the user, and what there is to do. The hubs that did not answer are
/// named (Hugging Face and its mirror both, when neither did), with what to do about it; anything else (a full disk,
/// a file that is not what it should be) is said as the fetch says it.
pub fn did_not_come(why: &str) -> String {
    let mut hosts: Vec<&str> = Vec::new();
    for (at, word) in why.match_indices(&format!("{UNREACHED} ")) {
        let host = why[at + word.len()..].split(char::is_whitespace).next().unwrap_or("");
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let first = match hosts[..] {
        [] => return tr("The voice models did not come ({error}). Run kalino again to go on from there.",
                        &[("error", why)]) + "\n" + &typing(),
        [host] => tr("The voice models did not come: {host} cannot be reached.", &[("host", host)]),
        [host, other, ..] => tr("The voice models did not come: neither {host} nor {other} can be reached.",
                                &[("host", host), ("other", other)]),
    };
    let hint = tr("To go through a proxy, set HTTPS_PROXY to its address; to use another mirror of huggingface.co, set HF_ENDPOINT to its address.", &[]);
    [first, tr("Once the network is back, run kalino again: what has come already stays.", &[]), hint, typing()]
        .join("\n")
}

/// The ears did not start: why, for the user.
pub fn did_not_start(why: &str) -> String {
    tr("Speech recognition did not start:", &[]) + "\n" + why
}

/// How far the models' download is: the bytes here and in all, and how many come a second just now (None before that
/// can be told).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Download {
    pub done: u64,
    pub total: u64,
    pub pace: Option<f64>,
}

/// A download under way: how far it is, each file's word so far, and since when and from how many bytes come in this
/// start the pace is counted.
type Fetching = (Download, Vec<(String, Came)>, Instant, u64);

/// How far the download is, while there is one (None when nothing has to come, or comes any more), and what the user
/// is to be told of it and has not been yet.
#[derive(Default)]
pub struct Coming {
    now: Mutex<Option<Fetching>>,
    news: Mutex<Vec<String>>,
}

/// Whether bytes of the files came in this start.
fn flowing(files: &[(String, Came)]) -> bool {
    files.iter().any(|(_, c)| c.done > c.had)
}

impl Coming {
    /// How far the download is, once bytes come: before (the hub not answered yet, or not at all) the models are only
    /// loading, as Python's start says until its fetch tells of what came.
    pub fn now(&self) -> Option<Download> {
        self.now.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(_, files, ..)| flowing(files)).map(|(d, ..)| *d)
    }

    /// What the user is to be told of the download (where the models come from), each line once: taken by whoever
    /// tells it.
    pub fn news(&self) -> Vec<String> {
        std::mem::take(&mut *self.news.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn tell(&self, line: &str) {
        self.news.lock().unwrap_or_else(|e| e.into_inner()).push(line.to_string());
    }

    /// One file's word, the first on each saying it is to come: the sum of all, and the pace of what came in this start
    /// (what an earlier one left is no speed) over the last second or more since bytes began to come.
    fn came(&self, name: &str, came: Came) {
        let mut held = self.now.lock().unwrap_or_else(|e| e.into_inner());
        let (d, files, since, then) = held.get_or_insert_with(|| (Download::default(), Vec::new(), Instant::now(), 0));
        let began = !flowing(files);
        match files.iter_mut().find(|(n, _)| n == name) {
            Some(f) => f.1 = came,
            None => files.push((name.to_string(), came)),
        }
        d.done = files.iter().map(|(_, c)| c.done).sum();
        d.total = files.iter().map(|(_, c)| c.total).sum();
        let new = d.done.saturating_sub(files.iter().map(|(_, c)| c.had).sum());
        if began && flowing(files) {
            (*since, *then) = (Instant::now(), 0);
        }
        let took = since.elapsed().as_secs_f64();
        if took >= 1.0 {
            d.pace = Some(new.saturating_sub(*then) as f64 / took);
            *since = Instant::now();
            *then = new;
        }
    }

    /// Nothing is coming any more.
    fn end(&self) {
        *self.now.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Whether the start wants the ears it loads behind, as it comes to know it: not known while its agent comes up, then
/// yes (a microphone is there) or no (none is, and the session goes on typed). Their models are fetched only after a
/// yes; at a no, what is loading from the cache is let go once the part under way is loaded.
#[derive(Default)]
pub struct Wanted {
    said: Mutex<Option<bool>>,
    told: Condvar,
}

impl Wanted {
    /// Wanted from the start: kalino live's ears, and kalino hear's.
    pub fn yes() -> Wanted {
        Wanted { said: Mutex::new(Some(true)), told: Condvar::new() }
    }

    /// The start knows now.
    pub fn say(&self, wanted: bool) {
        *self.said.lock().unwrap_or_else(|e| e.into_inner()) = Some(wanted);
        self.told.notify_all();
    }

    /// Whether they are wanted, once the start knows.
    fn known(&self) -> bool {
        let said = self.said.lock().unwrap_or_else(|e| e.into_inner());
        *self.told.wait_while(said, |s| s.is_none()).unwrap_or_else(|e| e.into_inner()) == Some(true)
    }

    /// Whether the start said they are not.
    fn refused(&self) -> bool {
        *self.said.lock().unwrap_or_else(|e| e.into_inner()) == Some(false)
    }
}

/// Why ears were let go before they were loaded: the session goes on typed.
const NOT_WANTED: &str = "not wanted: the session goes on typed";

/// A time as one says it: tens of seconds, then minutes, then hours.
pub fn about(seconds: f64) -> String {
    if seconds < 55.0 {
        return tr("{n} s", &[("n", &(10.0 * (seconds / 10.0).ceil()).max(10.0).to_string())]);
    }
    if seconds < 5400.0 {
        tr("{n} min", &[("n", &(seconds / 60.0).ceil().to_string())])
    } else {
        tr("{n} h", &[("n", &(seconds / 3600.0).round_ties_even().to_string())])
    }
}

/// How far the models' download is: how much of all, how fast, how much longer.
pub fn far(coming: Option<Download>) -> String {
    let Some(c) = coming else { return String::new() };
    let far = format!("{:.0}/{:.0} MB", c.done as f64 / 1e6, c.total as f64 / 1e6);
    match c.pace {
        None => far,
        Some(pace) if pace < 1e3 => far + &tr(", nothing is coming just now", &[]),
        Some(pace) => far + &tr(", {pace} MB/s, about {left} left", &[("pace", &format!("{:.1}", pace / 1e6)),
                                ("left", &about(c.total.saturating_sub(c.done) as f64 / pace))]),
    }
}

// ------------------------------------------------------------------------------------------ the models fetched

/// How much of a file there is: of all its bytes, and of these, what an earlier start had left here.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Came {
    pub done: u64,
    pub total: u64,
    pub had: u64,
}

/// Hears how much of a file there is, by its name.
pub type Progress<'a> = &'a dyn Fn(&str, Came);

/// The models fetched as `coming` hears, once they are `wanted`, then nothing coming any more, however that ended: what
/// the start shows next is the models loading.
fn get(models: &[Model], coming: &Coming, wanted: &Wanted) -> Result<(), String> {
    let fetched = fetch_from(&hubs(), FIRST, models, &|name, came| coming.came(name, came), &|line| coming.tell(line),
                             wanted);
    coming.end();
    fetched.map_err(|e| e.told())
}

/// These models' files in Hugging Face's cache, each fetched when it is not there, or is there and not what it
/// should be (changed or cut short, a name whose file is gone, a file where its name should be): left so, it would
/// stop every start after this one. Nothing is taken away for it: what is fetched is checked, then put in the place of
/// what was wrong (a blob other snapshots' names lead to among it, which is wrong for them too), and its name made to
/// lead to it; where the name led before (another blob, a file of the user's) stays as it was. A file that cannot be
/// read is not known to be wrong: it is left as it is, and said. Only what is to come asks the network, the hubs of `hubs()` in turn, through the
/// proxy and with the certificates every request to a model goes by (kalino_models::api). `progress` hears of every
/// file that is to come before any does, so all there is to wait for is known from the start; `told` hears what the
/// user is to be told besides (that the models come from the mirror).
pub fn fetch(models: &[Model], progress: Progress, told: &dyn Fn(&str)) -> Result<(), String> {
    fetch_from(&hubs(), FIRST, models, progress, told, &Wanted::yes()).map_err(|e| e.to_string())
}

/// Hugging Face, where the voice models are.
const HUGGING_FACE: &str = "https://huggingface.co";
/// The mirror of Hugging Face most used in mainland China, where huggingface.co does not answer: its addresses are
/// Hugging Face's (/{repo}/resolve/{revision}/{file}), and outside China it sends each request on to huggingface.co.
const MIRROR: &str = "https://hf-mirror.com";
/// Seconds Hugging Face has to answer a file's first request, all of it (the name looked up, the connection and TLS
/// opened, the answer), before its mirror is asked. On a working network that takes under a second, and two or three
/// over a satellite link or a proxy far away; where huggingface.co is blocked, a connection may hang until the system
/// gives up (20 s and more), and a name lookup the system's resolver has to try again takes 5 s a try.
const FIRST: f64 = 5.0;

/// The hubs the models come from, in turn: the one HF_ENDPOINT names, alone, when that is set (a mirror of Hugging
/// Face, as huggingface_hub takes it); else Hugging Face, then its mirror.
fn hubs() -> Vec<String> {
    match std::env::var("HF_ENDPOINT").ok().filter(|e| !e.is_empty()) {
        Some(named) => vec![named.trim_end_matches('/').to_string()],
        None => vec![HUGGING_FACE.into(), MIRROR.into()],
    }
}

/// fetch, from the first of `hubs` until it fails before a byte of a file came (not reached, or not answering within
/// `first` seconds, or a 5xx), then from the next for the rest of this start, the user told. A file that came and is
/// not what it should be is not kept and is fetched once more, from the other hub. A file that does not come: what
/// each hub asked for it said, in turn. Nothing is asked of a hub before the files are `wanted`.
fn fetch_from(hubs: &[String], first: f64, models: &[Model], progress: Progress, told: &dyn Fn(&str), wanted: &Wanted)
              -> Result<(), NotFetched> {
    let (hub, record) = (hub(), data().join("checked.json"));
    let mut coming = Vec::new();
    for m in models {
        for (name, bytes, sha) in &m.files {
            match check(&m.snapshot(name), sha, &record) {
                Ok(()) => {}
                Err(Unchecked::Unread(why)) => return Err(NotFetched::of(m, name, &[Missed::Failed(why)])),
                Err(Unchecked::Missing(_) | Unchecked::Other(_)) => coming.push((m, name, *bytes, sha)),
            }
        }
    }
    if !coming.is_empty() && !wanted.known() {
        return Err(NotFetched { whole: NOT_WANTED.into(), last: NOT_WANTED.into(), unanswered: false });
    }
    for (_, name, total, _) in &coming {
        progress(name, Came { total: *total, ..Came::default() });
    }
    let mut at = 0;                                // the hub in use
    for (m, name, total, sha) in coming {
        // a hub with another behind it has `first` seconds to answer, and is not asked twice before a byte came
        let from = |at: usize| {
            let within = (at + 1 < hubs.len()).then_some(first);
            download(&hubs[at], &hub, &record, &m.repo, &m.revision, name, total, sha, within, Duration::from_secs(1),
                     progress)
        };
        let mut tried = Vec::new();                // what the hubs asked before said
        let mut went = from(at);
        if matches!(went, Err(Missed::Unanswered(_))) && at + 1 < hubs.len() {
            at += 1;
            told(&tr("{hub} did not answer, so the voice models come from {mirror}",
                     &[("hub", &host(&hubs[0])), ("mirror", &host(&hubs[at]))]));
            tried.extend(went.err());
            went = from(at);
        }
        if let Err(Missed::Wrong(why)) = &went {
            if hubs.len() > 1 {
                let (gave, other) = (host(&hubs[at]), if at == 0 { 1 } else { 0 });
                tried.push(Missed::Wrong(format!("{why}, from {gave}")));
                went = from(other);
            }
        }
        if let Err(last) = went {
            tried.push(last);
            return Err(NotFetched::of(m, name, &tried));
        }
    }
    Ok(())
}

/// Why the models did not come: a file of theirs, and what each hub asked for it said, in turn; the last is why.
#[derive(Debug)]
pub struct NotFetched {
    /// the file and every hub's word, as kalino hear says it
    whole: String,
    /// the file and the last hub's word
    last: String,
    /// the last hub could not be reached either
    unanswered: bool,
}

impl NotFetched {
    fn of(m: &Model, name: &str, tried: &[Missed]) -> NotFetched {
        let said: Vec<String> = tried.iter().map(Missed::to_string).collect();
        NotFetched { whole: m.about(name, said.join("; ")), last: m.about(name, said.last().cloned().unwrap_or_default()),
                     unanswered: matches!(tried.last(), Some(Missed::Unanswered(_))) }
    }

    /// What the user is told (did_not_come): when the last hub could not be reached either, every hub that could
    /// not; else why the last one failed (the mirror's 404 after Hugging Face did not answer is a 404).
    pub fn told(&self) -> String {
        did_not_come(if self.unanswered { &self.whole } else { &self.last })
    }
}

impl std::fmt::Display for NotFetched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.whole)
    }
}

/// Why a file did not come from a hub.
#[derive(Debug)]
enum Missed {
    /// The hub was not reached, did not answer in time, or failed with a 5xx, before a byte of the file came from it:
    /// another hub may give it.
    Unanswered(String),
    /// What came is not the file (its SHA-256 is another one), and is not kept.
    Wrong(String),
    /// Anything else (a 4xx, a full disk, a download cut short that tries no more).
    Failed(String),
}

impl std::fmt::Display for Missed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Missed::Unanswered(e) | Missed::Wrong(e) | Missed::Failed(e) => f.write_str(e),
        }
    }
}

/// Whether a hub's failure is that it did not answer: not reached (no name, no connection, no answer in time, the
/// connection cut), or a 5xx.
fn unanswered(why: &str) -> bool {
    why.starts_with(UNREACHED) || why.starts_with("HTTP 5")
}

/// The host (and port) of an address, as the user is told of it: never the user and password before it.
fn host(url: &str) -> String {
    api::split(url).hostport().to_string()
}

/// An address as a message says it (api's Url::shown): its scheme, host and path, never a login or a query.
fn shown(url: &str) -> String {
    api::split(url).shown()
}

/// The hub at `url` did not answer, or went silent.
fn unreached(url: &str, why: impl std::fmt::Display) -> String {
    format!("{UNREACHED} {} ({why})", host(url))
}

/// The blob name huggingface_hub gives the file at `url`: its ETag, the LFS one when the file is in LFS. Within
/// `within` seconds all told, when that is given: the request goes on in a thread of its own after that, its answer
/// left unread.
fn tag_of(url: &str, within: Option<f64>) -> Result<String, String> {
    let Some(seconds) = within else { return tagged(url, STALLED) };
    let (send, answer) = std::sync::mpsc::channel();
    let asked = url.to_string();
    std::thread::spawn(move || {
        let _ = send.send(tagged(&asked, seconds));
    });
    answer.recv_timeout(Duration::from_secs_f64(seconds))
        .unwrap_or_else(|_| Err(unreached(url, format!("no answer within {seconds} s"))))
}

/// tag_of, each request given `seconds`. A redirect with no ETag is followed: the mirror, asked from outside China,
/// sends each request on to huggingface.co (Hugging Face's own redirect, to where the bytes are, carries the ETag).
fn tagged(url: &str, seconds: f64) -> Result<String, String> {
    let mut at = url.to_string();
    for _ in 0..HOPS {
        let head = api::exchange("HEAD", &at, &[], seconds).map_err(|e| unreached(&at, e))?;
        if !(200..400).contains(&head.status) {
            return Err(format!("HTTP {} from {}", head.status, shown(&at)));
        }
        let raw = head.headers.get("x-linked-etag").or_else(|| head.headers.get("etag")).unwrap_or("");
        let to = head.headers.get("location").filter(|l| !l.is_empty());
        if let Some(to) = to.filter(|_| raw.is_empty() && api::REDIRECTS.contains(&head.status)) {
            at = api::join(&at, to);
            continue;
        }
        let tag = raw.trim_start_matches("W/").trim_matches('"').to_string();
        return if tag.is_empty() || tag.contains(['/', '\\']) { Err(format!("no ETag from {}", shown(&at))) } else { Ok(tag) };
    }
    Err(format!("more than {HOPS} redirects from {}", shown(url)))
}

/// The answer with the file at `url` from byte `from` on, from where its redirects lead, whatever the host: the hub
/// sends a file in LFS to another, and no key goes along.
fn from_byte(url: &str, from: u64) -> Result<Answer, String> {
    let range: Vec<Header> = if from > 0 { vec![("Range".into(), format!("bytes={from}-"))] } else { Vec::new() };
    let mut at = url.to_string();
    for _ in 0..HOPS {
        let answer = api::exchange("GET", &at, &range, STALLED).map_err(|e| unreached(url, e))?;
        let to = answer.headers.get("location").filter(|l| !l.is_empty()).map(str::to_string);
        match to {
            Some(to) if api::REDIRECTS.contains(&answer.status) => at = api::join(&at, &to),
            _ => return Ok(answer),
        }
    }
    Err(format!("more than {HOPS} redirects from {}", shown(url)))
}

/// What a file that is partly here holds: its size and the hash so far.
fn begun(part: &Path) -> (u64, Sha256) {
    let mut h = Sha256::new();
    let done = fs::File::open(part).and_then(|mut f| std::io::copy(&mut f, &mut h)).unwrap_or(0);
    (done, h)
}

/// The rest of the file at `url` into `part`, from byte `done` on (from the start when the server gives it whole):
/// the bytes there are now, their hash `h` going on with them.
fn rest(url: &str, part: &Path, mut done: u64, h: &mut Sha256, tell: &dyn Fn(u64)) -> (u64, Result<(), String>) {
    let mut go = || -> Result<(), String> {
        let mut got = from_byte(url, done)?;
        let status = got.status;
        if status == 416 {
            return Ok(());                       // nothing after `done`: it was all here
        }
        if status != 200 && status != 206 {
            return Err(format!("HTTP {status} from {}", shown(url)));
        }
        if status == 200 {
            (done, *h) = (0, Sha256::new());
        }
        let left: u64 = got.headers.get("content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        let total = if left > 0 { done + left } else { 0 };
        let mut out = fs::OpenOptions::new().create(true).write(true).truncate(done == 0).append(done > 0).open(part)
            .map_err(|e| e.to_string())?;
        tell(done);
        let (mut buf, mut told) = (vec![0u8; 1 << 16], Instant::now());
        while total == 0 || done < total {
            let n = got.read(&mut buf).map_err(|e| unreached(url, e))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            h.update(&buf[..n]);
            done += n as u64;
            if told.elapsed() >= TELLS_EVERY {
                tell(done);
                told = Instant::now();
            }
        }
        tell(done);
        if done < total { Err(format!("cut short after {done} of {total} bytes")) } else { Ok(()) }
    };
    let went = go();
    (done, went)
}

/// Fetch one file from `endpoint` into the cache `hub`: the blob under its ETag, the snapshot's name a link to it (the
/// blob itself where links cannot be made), checked against its SHA-256 as it comes, the check kept in `record`. A
/// blob here already is taken when it is what it should be (another revision's), and fetched anew when it is not, the
/// new one put in its place once checked; one that cannot be read is left as it is, and said.
/// `within`, for a hub with another behind it: the seconds its first answer is waited for, and a hub that does not
/// answer before a byte came is not asked again (the other is, at once).
#[allow(clippy::too_many_arguments)]
fn download(endpoint: &str, hub: &Path, record: &Path, repo: &str, revision: &str, name: &str, total: u64, sha: &str,
            within: Option<f64>, wait: Duration, progress: Progress) -> Result<(), Missed> {
    let url = format!("{endpoint}/{repo}/resolve/{revision}/{name}");
    let folder = hub.join(format!("models--{}", repo.replace('/', "--")));
    let (mut tries, mut most, mut tag, mut part) = (0, AT_FIRST, None, PathBuf::new());
    let (mut done, mut h, mut fresh, mut had) = (0, Sha256::new(), true, 0);
    let mut came = false;                        // whether bytes of it came from this hub
    let mut unread = None;                       // a blob here that could not be read
    let blob = loop {
        let mut before = done;
        let mut here = false;                    // the blob here is what it should be: nothing came
        let went = tag.clone().map_or_else(|| tag_of(&url, within), Ok).and_then(|t| {
            let blob = folder.join("blobs").join(&t);
            tag = Some(t);
            match check(&blob, sha, record) {
                Ok(()) => {
                    here = true;
                    return Ok(blob);
                }
                Err(Unchecked::Unread(why)) => {
                    unread = Some(why.clone());
                    return Err(why);
                }
                Err(Unchecked::Missing(_) | Unchecked::Other(_)) => {}    // renamed over once one is checked
            }
            if part.as_os_str().is_empty() {     // what an earlier start left of it is kept
                fs::create_dir_all(blob.parent().unwrap()).map_err(|e| e.to_string())?;
                part = blob.with_extension("incomplete");
                (done, h) = begun(&part);
                (before, fresh, had) = (done, done == 0, done);
            }
            let tell = |done| progress(name, Came { done, total, had: had.min(done) });
            let (now, went) = rest(&url, &part, done, &mut h, &tell);
            done = now;
            went.map(|()| blob)
        });
        if let Some(why) = unread.take() {
            return Err(Missed::Failed(why));
        }
        match went {
            Ok(blob) if here => break blob,
            Ok(blob) => {
                let got: String = std::mem::take(&mut h).finalize().iter().map(|b| format!("{b:02x}")).collect();
                if got == sha {
                    fs::rename(&part, &blob).map_err(|e| Missed::Failed(e.to_string()))?;
                    break blob;
                }
                let _ = fs::remove_file(&part);
                if fresh {
                    return Err(Missed::Wrong(format!("SHA-256 {}, expected {}", &got[..12], &sha[..sha.len().min(12)])));
                }
                (done, fresh, had) = (0, true, 0);       // what was left of it was no good: once more, from the start
            }
            Err(e) => {
                came |= done > before;
                (tries, most) = if done > before { (1, TRIES) } else { (tries + 1, most) };
                let silent = !came && unanswered(&e);
                if silent && within.is_some() {
                    return Err(Missed::Unanswered(e));
                }
                if tries >= most || e.starts_with("HTTP 4") {
                    return Err(if silent { Missed::Unanswered(e) } else { Missed::Failed(e) });
                }
                std::thread::sleep(wait * (1 << (tries - 1)));
            }
        }
    };
    let snapshot = folder.join("snapshots").join(revision).join(name);
    let failed = |e: std::io::Error| Missed::Failed(e.to_string());
    fs::create_dir_all(snapshot.parent().unwrap()).map_err(failed)?;
    let _ = fs::remove_file(&snapshot);          // a name left from before, whose file is gone, gives way
    let up = "../".repeat(name.matches('/').count() + 2);
    let to = format!("{up}blobs/{}", blob.file_name().unwrap_or_default().to_string_lossy());
    let linked = {
        #[cfg(unix)]
        { std::os::unix::fs::symlink(to, &snapshot) }
        #[cfg(windows)]
        { std::os::windows::fs::symlink_file(to.replace('/', "\\"), &snapshot) }
    };
    if linked.is_err() {
        fs::rename(&blob, &snapshot).map_err(failed)?;     // huggingface_hub does so without links
    }
    check(&snapshot, sha, record).map_err(|e| Missed::Failed(e.to_string()))
}

// ------------------------------------------------------------------------------------------ the ears loaded

/// The models the ears are made of, fetched first when they are not here yet or not what they should be (how far
/// that is in `coming`; once they are `wanted`), then loaded: the recognizer with `threads` CPU threads. Not wanted,
/// what is loaded so far goes.
pub fn load(threads: usize, coming: &Coming, wanted: &Wanted) -> Result<Arc<Ears>, String> {
    load_with(threads, coming, wanted, &LocalAsr::default(), &Config::default())
}

#[cfg(not(feature = "stand-in-ears"))]
pub fn load_with(threads: usize, coming: &Coming, wanted: &Wanted, local: &LocalAsr, stt: &Config) -> Result<Arc<Ears>, String> {
    use kalino_voice::asr::Spoken;
    use kalino_voice::endpoint::Judge;
    use kalino_voice::gateway::{Recognizer, Take};
    use kalino_voice::listen::{Listener, LocalJudge};
    let still = || if wanted.refused() { Err(NOT_WANTED.to_string()) } else { Ok(()) };
    let remote = !stt.url.is_empty();
    if remote { OpenAiSttTake::new(stt, "", "")?; }
    let mut models = kalino_voice::hear::models(remote || local.model_dir.is_some());
    let large = kalino_voice::models::model("recognizer_large");
    if !remote && local.model_dir.as_ref() == Some(&large.snapshot("")) {
        models.insert(0,large);
    }
    get(&models, coming, wanted)?;
    still()?;
    let listener = Arc::new(Listener::load().map_err(|why| did_not_start(&why))?);
    still()?;
    let recognizer: Recognizer = if remote {
        let config = stt.clone();
        Box::new(move |context, language| {
            Ok(Arc::new(OpenAiSttTake::new(&config, context, language)?) as Arc<dyn Take>)
        })
    } else {
        let model = Arc::new(local.load(threads).map_err(|why| did_not_start(&why))?);
        let warmup = model.clone();
        std::thread::spawn(move || warmup.warmup_gpu());
        Box::new(move |context, language| {
            Ok(Arc::new(Spoken::new(model.clone(), context, language)?) as Arc<dyn Take>)
        })
    };
    still()?;
    let judges = Box::new(move || Box::new(LocalJudge::new(listener.clone())) as Box<dyn Judge>);
    Ok(Arc::new(Ears { recognizer: Some(recognizer), judges }))
}

/// The stand-ins take as long to load as KALINO_TEST_EARS_LOAD says (seconds; none when not set), as real ears take a
/// while: a test of the start sees what it shows meanwhile. Not wanted, they stop loading.
#[cfg(feature = "stand-in-ears")]
pub fn load_with(_threads: usize, _coming: &Coming, wanted: &Wanted, _local: &LocalAsr, _stt: &Config) -> Result<Arc<Ears>, String> {
    let taking = std::env::var("KALINO_TEST_EARS_LOAD").ok().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    let until = Instant::now() + Duration::from_secs_f64(taking.clamp(0.0, 60.0));
    while Instant::now() < until && !wanted.refused() {
        std::thread::sleep(Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())));
    }
    if wanted.refused() { Err(NOT_WANTED.into()) } else { Ok(stand_in::ears()) }
}

/// kalino hear: speech recognition served on this CPU for kalino live --qvoice, in the foreground until it is stopped,
/// as Python's kalino hear runs its kalino-hear (whose ears these are, here in this process): the same lines, and
/// when it fails, kalino-hear's words for why and its exit code. The host, port and threads as kalino-hear takes them
/// (empty: not given). Started by a process of Kalino's (KALINO_PARENT names it), it ends with that process.
pub fn hear(host: &str, port: &str, threads: &str) -> i32 {
    hear_with(host, port, threads, &LocalAsr::default())
}

pub fn hear_with(host: &str, port: &str, threads: &str, local: &LocalAsr) -> i32 {
    use kalino_desktop::own;
    let vars: std::collections::HashMap<String, String> = std::env::vars().collect();
    let _following = own::follow_parent(own::here(), &vars, std::time::Duration::from_secs(1));
    let why = missing();
    if !why.is_empty() {
        crate::screen::print(&why);
        return 2;
    }
    let given = |v: &str| (!v.is_empty()).then(|| v.to_string());
    let (host, port) = kalino_voice::hear::place(given(host).as_deref(), given(port).as_deref());
    match served(&host, port, threads.parse().unwrap_or_else(|_| kalino_voice::hear::default_threads()).max(1), local) {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("kalino-hear: {why}");
            1
        }
    }
}

/// The ears' models fetched here first (how far, on the error output, as kalino-hear said it when it fetched them),
/// then loaded and served.
#[cfg(not(feature = "stand-in-ears"))]
fn served(host: &str, port: u16, threads: usize, local: &LocalAsr) -> Result<(), String> {
    fetch(&kalino_voice::hear::models(local.model_dir.is_some()), &|name, came| {
        eprintln!("Downloading {name}: {:.0} of {:.0} MB", came.done as f64 / 1e6, came.total as f64 / 1e6);
    }, &|line| eprintln!("{line}"))?;
    kalino_voice::hear::serve_with(host, port, threads, false, local)
}

/// The stand-ins served as the ears would be, with the line the ears' serving says.
#[cfg(feature = "stand-in-ears")]
fn served(host: &str, port: u16, threads: usize, _local: &LocalAsr) -> Result<(), String> {
    println!("{}", kalino_voice::hear::serving(host, port, threads));
    kalino_voice::hear::served(host, port, stand_in::ears())
}

#[cfg(feature = "stand-in-ears")]
mod stand_in {
    use kalino_voice::asr::Failed;
    use kalino_voice::endpoint::Judge;
    use kalino_voice::gateway::{Ears, Take};
    use std::sync::{Arc, Mutex};

    /// Speech where the samples are loud; the turn is over as soon as that is asked.
    struct Loud;

    impl Judge for Loud {
        fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
            let loud = window.as_chunks::<2>().0.iter().any(|b| i16::from_le_bytes(*b).unsigned_abs() > 200);
            Ok(if loud { 1.0 } else { 0.0 })
        }

        fn done(&mut self, audio: &[u8]) -> Result<f64, String> {
            Ok(audio.len() as f64 / 1e6 + 0.5)
        }
    }

    /// A recognizer that hears how long it is spoken to.
    struct Clock(Mutex<usize>);

    impl Take for Clock {
        fn add(&self, pcm: &[u8]) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) += pcm.len() / 2;
        }
        fn due(&self) -> bool {
            false
        }
        fn cancel(&self, _n: u64) {}
        fn decode(&self, _n: u64, last: bool) -> Result<String, Failed> {
            let heard = *self.0.lock().unwrap_or_else(|e| e.into_inner()) as f64 / 16000.0;
            Ok(format!("{heard:.1} s{}", if last { "." } else { "" }))
        }
    }

    pub fn ears() -> Arc<Ears> {
        Arc::new(Ears { recognizer: Some(Box::new(|_, _| Ok(Arc::new(Clock(Mutex::new(0))) as Arc<dyn Take>))),
                        judges: Box::new(|| Box::new(Loud)) })
    }
}
