//! The ears of kalino start: speech recognition (Qwen3-ASR-0.6B) and the microphone's turns (Silero VAD and Smart
//! Turn), crates/voice's, loaded in this process while the model is picked, their models fetched the first time; how
//! far that is, for the user. Python's kalino start has its kalino-hear do this beside it (voice/hearing.py); here no
//! program runs beside, and the engine hears the agent's microphone through them (engine's ears).
//!
//! The models are fetched here, into Hugging Face's cache as huggingface_hub lays it out (so the two find each other's
//! downloads), through the HTTP every request to a model goes by (kalino_models::api): the proxy the environment or
//! the system names, and the system's certificates. The voice crate under this one only loads what is in the cache.
//! A file there that is not what it should be is fetched again; a download cut short goes on from where it stopped,
//! at once and at the next start.
//!
//! Built with the feature stand-in-ears, the ears are stand-ins that load no model: speech where the samples are loud,
//! a turn over at the first quiet the turn's judge is asked about, and a recognizer that hears how long it is spoken
//! to. For the tests of the whole start, with an agent whose microphone records what it is told to.
#![cfg_attr(feature = "stand-in-ears", allow(dead_code))]

use kalino_base::lang::tr;
use kalino_models::api::{self, Answer, Header};
use kalino_voice::gateway::Ears;
use kalino_voice::models::{check, data, hub, Model};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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

/// Why there are no ears here, for the user; empty when there are. The ears need ONNX Runtime's library, beside this
/// program or where ORT_DYLIB_PATH names it; stand-in ears need nothing.
pub fn missing() -> String {
    if cfg!(feature = "stand-in-ears") || kalino_voice::onnx::library().is_file() { String::new() } else { no_ears() }
}

/// The models were not fetched: what that is to the user, and what there is to do. A hub that did not answer is
/// named, with what to do about it; anything else (a full disk, a file that is not what it should be) is said as the
/// fetch says it.
pub fn did_not_come(why: &str) -> String {
    let unreached = why.find(&format!("{UNREACHED} ")).map(|at| {
        let rest = &why[at + UNREACHED.len() + 1..];
        rest.split(char::is_whitespace).next().unwrap_or("").to_string()
    }).filter(|host| !host.is_empty());
    match unreached {
        Some(host) => [tr("The voice models did not come: {host} cannot be reached.", &[("host", &host)]),
                       tr("Once the network is back, run kalino again: what has come already stays.", &[]),
                       tr("With a mirror of huggingface.co, name it in HF_ENDPOINT first.", &[]), typing()].join("\n"),
        None => tr("The voice models did not come ({error}). Run kalino again to go on from there.", &[("error", why)])
            + "\n" + &typing(),
    }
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

/// How far the download is, while there is one; None when nothing has to come, or comes any more.
#[derive(Default)]
pub struct Coming(Mutex<Option<Fetching>>);

/// Whether bytes of the files came in this start.
fn flowing(files: &[(String, Came)]) -> bool {
    files.iter().any(|(_, c)| c.done > c.had)
}

impl Coming {
    /// How far the download is, once bytes come: before (the hub not answered yet, or not at all) the models are only
    /// loading, as Python's start says until its fetch tells of what came.
    pub fn now(&self) -> Option<Download> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(_, files, ..)| flowing(files)).map(|(d, ..)| *d)
    }

    /// One file's word, the first on each saying it is to come: the sum of all, and the pace of what came in this start
    /// (what an earlier one left is no speed) over the last second or more since bytes began to come.
    fn came(&self, name: &str, came: Came) {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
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
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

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

/// The models fetched as `coming` hears, then nothing coming any more, however that ended: what the start shows next
/// is the models loading.
fn get(wanted: &[Model], coming: &Coming) -> Result<(), String> {
    let fetched = fetch(wanted, &|name, came| coming.came(name, came));
    coming.end();
    fetched.map_err(|why| did_not_come(&why))
}

/// These models' files in Hugging Face's cache, each fetched when it is not there, or is there and not what it
/// should be (changed or cut short, a name whose file is gone, a file where its name should be): left so, it would
/// stop every start after this one. Only what is to come asks the network: the hub at HF_ENDPOINT when that is set,
/// through the proxy and with the certificates every request to a model goes by (kalino_models::api). `progress`
/// hears of every file that is to come before any does, so all there is to wait for is known from the start.
pub fn fetch(models: &[Model], progress: Progress) -> Result<(), String> {
    let (endpoint, hub, record) = (endpoint(), hub(), data().join("checked.json"));
    let mut wanted = Vec::new();
    for m in models {
        for (name, bytes, sha) in &m.files {
            let path = m.snapshot(name);
            if path.is_file() && check(&path, sha, &record).is_ok() {
                continue;
            }
            discard(&path);
            wanted.push((m, name, *bytes, sha));
        }
    }
    for (_, name, total, _) in &wanted {
        progress(name, Came { total: *total, ..Came::default() });
    }
    wanted.into_iter().try_for_each(|(m, name, total, sha)| {
        download(&endpoint, &hub, &record, &m.repo, &m.revision, name, total, sha, Duration::from_secs(1), progress)
            .map_err(|e| m.about(name, e))
    })
}

/// The hub: HF_ENDPOINT when that is set (a mirror of it), else Hugging Face.
fn endpoint() -> String {
    std::env::var("HF_ENDPOINT").ok().filter(|e| !e.is_empty()).unwrap_or_else(|| "https://huggingface.co".into())
        .trim_end_matches('/').to_string()
}

/// A name in the cache and the file it links to, gone; a name whose file is gone, alone.
fn discard(path: &Path) {
    let real = fs::canonicalize(path);
    let _ = fs::remove_file(path);
    let _ = real.map(fs::remove_file);
}

/// The hub at `url` did not answer, or went silent.
fn unreached(url: &str, why: impl std::fmt::Display) -> String {
    let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or(url);
    format!("{UNREACHED} {host} ({why})")
}

/// The blob name huggingface_hub gives the file at `url`: its ETag, the LFS one when the file is in LFS.
fn tag_of(url: &str) -> Result<String, String> {
    let head = api::exchange("HEAD", url, &[], STALLED).map_err(|e| unreached(url, e))?;
    if !(200..400).contains(&head.status) {
        return Err(format!("HTTP {} from {url}", head.status));
    }
    let raw = head.headers.get("x-linked-etag").or_else(|| head.headers.get("etag")).unwrap_or("");
    let tag = raw.trim_start_matches("W/").trim_matches('"').to_string();
    if tag.is_empty() || tag.contains(['/', '\\']) { Err(format!("no ETag from {url}")) } else { Ok(tag) }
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
    Err(format!("more than {HOPS} redirects from {url}"))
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
            return Err(format!("HTTP {status} from {url}"));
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
/// blob here already is taken when it is what it should be (another revision's), and fetched anew when it is not.
#[allow(clippy::too_many_arguments)]
fn download(endpoint: &str, hub: &Path, record: &Path, repo: &str, revision: &str, name: &str, total: u64, sha: &str,
            wait: Duration, progress: Progress) -> Result<(), String> {
    let url = format!("{endpoint}/{repo}/resolve/{revision}/{name}");
    let folder = hub.join(format!("models--{}", repo.replace('/', "--")));
    let (mut tries, mut most, mut tag, mut part) = (0, AT_FIRST, None, PathBuf::new());
    let (mut done, mut h, mut fresh, mut had) = (0, Sha256::new(), true, 0);
    let blob = loop {
        let mut before = done;
        let went = tag.clone().map_or_else(|| tag_of(&url), Ok).and_then(|t| {
            let blob = folder.join("blobs").join(&t);
            tag = Some(t);
            if blob.is_file() {
                if check(&blob, sha, record).is_ok() {
                    return Ok(blob);
                }
                let _ = fs::remove_file(&blob);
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
        match went {
            Ok(blob) if blob.is_file() => break blob,
            Ok(blob) => {
                let got: String = std::mem::take(&mut h).finalize().iter().map(|b| format!("{b:02x}")).collect();
                if got == sha {
                    fs::rename(&part, &blob).map_err(|e| e.to_string())?;
                    break blob;
                }
                let _ = fs::remove_file(&part);
                if fresh {
                    return Err(format!("SHA-256 {}, expected {}", &got[..12], &sha[..sha.len().min(12)]));
                }
                (done, fresh, had) = (0, true, 0);       // what was left of it was no good: once more, from the start
            }
            Err(e) => {
                (tries, most) = if done > before { (1, TRIES) } else { (tries + 1, most) };
                if tries >= most || e.starts_with("HTTP 4") {
                    return Err(e);
                }
                std::thread::sleep(wait * (1 << (tries - 1)));
            }
        }
    };
    let snapshot = folder.join("snapshots").join(revision).join(name);
    fs::create_dir_all(snapshot.parent().unwrap()).map_err(|e| e.to_string())?;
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
        fs::rename(&blob, &snapshot).map_err(|e| e.to_string())?;   // huggingface_hub does so without links
    }
    check(&snapshot, sha, record)
}

// ------------------------------------------------------------------------------------------ the ears loaded

/// The models the ears are made of, fetched first when they are not here yet or not what they should be (how far
/// that is in `coming`), then loaded: the recognizer with `threads` CPU threads.
#[cfg(not(feature = "stand-in-ears"))]
pub fn load(threads: usize, coming: &Coming) -> Result<Arc<Ears>, String> {
    use kalino_voice::asr::{Qwen3Asr, Spoken};
    use kalino_voice::endpoint::Judge;
    use kalino_voice::gateway::{Recognizer, Take};
    use kalino_voice::listen::{Listener, LocalJudge};
    use kalino_voice::models::model;
    let wanted: Vec<Model> = ["recognizer", "silero", "smart_turn"].iter().map(|k| model(k)).collect();
    get(&wanted, coming)?;
    let listener = Arc::new(Listener::load().map_err(|why| did_not_start(&why))?);
    let model = Arc::new(Qwen3Asr::load(threads).map_err(|why| did_not_start(&why))?);
    let recognizer: Recognizer = Box::new(move |context, language| {
        Ok(Arc::new(Spoken::new(model.clone(), context, language)?) as Arc<dyn Take>)
    });
    let judges = Box::new(move || Box::new(LocalJudge::new(listener.clone())) as Box<dyn Judge>);
    Ok(Arc::new(Ears { recognizer: Some(recognizer), judges }))
}

/// The stand-ins take as long to load as KALINO_TEST_EARS_LOAD says (seconds; none when not set), as real ears take a
/// while: a test of the start sees what it shows meanwhile.
#[cfg(feature = "stand-in-ears")]
pub fn load(_threads: usize, _coming: &Coming) -> Result<Arc<Ears>, String> {
    let taking = std::env::var("KALINO_TEST_EARS_LOAD").ok().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    std::thread::sleep(std::time::Duration::from_secs_f64(taking.clamp(0.0, 60.0)));
    Ok(stand_in::ears())
}

/// kalino hear: speech recognition served on this CPU for kalino live --qvoice, in the foreground until it is stopped,
/// as Python's kalino hear runs its kalino-hear (whose ears these are, here in this process): the same lines, and
/// when it fails, kalino-hear's words for why and its exit code. The host, port and threads as kalino-hear takes them
/// (empty: not given). Started by a process of Kalino's (KALINO_PARENT names it), it ends with that process.
pub fn hear(host: &str, port: &str, threads: &str) -> i32 {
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
    match served(&host, port, threads.parse().unwrap_or(4)) {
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
fn served(host: &str, port: u16, threads: usize) -> Result<(), String> {
    fetch(&kalino_voice::hear::models(false), &|name, came| {
        eprintln!("Downloading {name}: {:.0} of {:.0} MB", came.done as f64 / 1e6, came.total as f64 / 1e6);
    })?;
    kalino_voice::hear::serve(host, port, threads, false)
}

/// The stand-ins served as the ears would be, with the line the ears' serving says.
#[cfg(feature = "stand-in-ears")]
fn served(host: &str, port: u16, threads: usize) -> Result<(), String> {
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
