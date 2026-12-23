//! Random sessions on the live runtime, its threads and its queue, with a stand-in desktop and planner, under each way
//! of acting on words not yet final (MODES), made as the Python runtime's random sessions are made and checked against
//! the same rules:
//!
//! - still working: the run ended with the core still at work (or offline);
//! - two at once: two steps ran on the desktop at the same time;
//! - acts after stop: a step ran after a stop, a pause or a halt, with no words begun or finished since;
//! - lost: a request said with nothing stopping it never reached the model;
//! - pending: the run ended with a request or a step still awaited;
//! - threads left: threads of the run still going after it;
//! - still said to be writing: a long reply's line in the conversation still says it is being written.
//!
//! Beyond the Python sessions' eight ways, prefill: words final before they are acted on, each lull read ahead (kalino
//! live --early prefill).
//!
//! From crates/: cargo run --release --example live_stress -- N [offset] [mode ...]
//! (JOBS processes at once, 12 unless set; one session at a time in each, so its threads can be counted.)

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use kalino_base::lexicon::bare;
use kalino_base::protocol::{Action, CheckDone, CheckYes, Decision, Element, Observation, Plan, Rect, Screen, Show, Step, Window};
use kalino_desktop::drive::{Desktop, Outcome, Trouble};
use kalino_desktop::link::Fault;
use kalino_engine::live::{live_voice_core, Listen, Live, Setup, Timing, Utterances, LIVE_SESSION};
use kalino_engine::clock::{Clock, Real};
use kalino_engine::machine::{Core, CoreConfig};
use kalino_models::api;
use kalino_planner::brief::{Call, Failed, Planner, Writing};
use serde_json::{json, Value};

const MODES: [&str; 9] = ["lull", "final", "barge", "probe", "probe-settle", "model", "model-ahead", "model-ahead-hold",
                          "prefill"];

fn config(mode: &str) -> CoreConfig {
    let cfg = CoreConfig { session: true, keep_long: 0.25.into(), plan_timeout: 3.0.into(), observe_timeout: 0.8.into(),
                           action_ttl: 0.6.into(), recheck_delay: 0.03.into(), backoff: vec![0.05.into(), 0.1.into()],
                           check_done: 1, check_timeout: 1.0.into(), ..live_voice_core() };
    match mode {
        "final" | "prefill" => CoreConfig { commit: "final".into(), ..cfg },
        "barge" => CoreConfig { commit: "final".into(), barge_in: true, ..cfg },
        "probe" => CoreConfig { early: "probe".into(), ..cfg },
        "probe-settle" => CoreConfig { early: "probe".into(), settle: 0.3.into(), ..cfg },
        "model" => CoreConfig { early: "model".into(), ..cfg },
        "model-ahead" => CoreConfig { early: "model".into(), ahead: true, ..cfg },
        "model-ahead-hold" => CoreConfig { early: "model".into(), ahead: true, hold: 0.1.into(), ..cfg },
        _ => cfg,
    }
}

/// A seeded generator, with Python's random's ways of drawing.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);         // SplitMix64
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn random(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }
    fn randint(&mut self, a: i64, b: i64) -> i64 {
        a + (self.next() % (b - a + 1) as u64) as i64
    }
    fn choices<'a>(&mut self, items: &[(&'a str, f64)]) -> &'a str {
        let all: f64 = items.iter().map(|(_, w)| w).sum();
        let mut at = self.random() * all;
        for (item, w) in items {
            if at < *w {
                return item;
            }
            at -= w;
        }
        items[items.len() - 1].0
    }
}

fn sleep(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds.max(0.0)));
}

fn screen(rid: &str) -> Observation {
    let frame = Rect { x: 0.into(), y: 0.into(), w: 900.into(), h: 500.into() };
    Observation { obs_id: rid.into(), t: 0.0.into(), clock: "2025-01-06T10:00:00+00:00".into(), tz: "UTC".into(),
                  frontmost: "Files".into(), focused: "w1".into(),
                  windows: vec![Window { id: "w1".into(), app: "Files".into(), title: "下载".into(), frame, document: String::new() }],
                  elements: vec![], screen: Screen { width: 1920.into(), height: 1080.into(), scale: 1.0.into(), origin: "top-left".into() },
                  image: String::new() }
}

#[derive(Default)]
struct Hands {
    moves: i64,
    presses: i64,
    esc: i64,
    twice: i64,
    over: bool,
}

/// A desktop that answers at random speeds, fails now and then, and has a user's hand and Esc key.
struct Desk {
    r: Mutex<Rng>,
    hands: Mutex<Hands>,
    cond: Condvar,
    ran: Mutex<Vec<(String, f64, String)>>,     // each step, and when it began (the run's clock, Real)
    lines: Mutex<Vec<(String, String, String)>>,
    inflight: Mutex<i64>,
}

impl Desk {
    fn draw<T>(&self, f: impl FnOnce(&mut Rng) -> T) -> T {
        f(&mut self.r.lock().unwrap())
    }

    fn act(&self, a: &Action) -> Outcome {
        {
            let mut n = self.inflight.lock().unwrap();
            *n += 1;
            if *n > 1 {
                self.ran.lock().unwrap().push(("TWO".into(), Real.now(), a.action_id.clone()));
            }
        }
        self.ran.lock().unwrap().push((a.kind.clone(), Real.now(), a.action_id.clone()));
        sleep(self.draw(|r| r.uniform(0.002, 0.05)));
        *self.inflight.lock().unwrap() -= 1;
        if self.draw(|r| r.random()) < 0.03 { ("failed".into(), "why".into()) } else { ("done".into(), String::new()) }
    }

    fn wait(&self, seen: impl Fn(&Hands) -> bool) -> (i64, i64, i64, i64) {
        let hands = self.hands.lock().unwrap();
        let (h, _) = self.cond.wait_timeout_while(hands, Duration::from_secs(5), |h| !(seen(h) || h.over)).unwrap();
        (h.moves, h.presses, h.esc, h.twice)
    }
}

impl Desktop for Desk {
    fn observe(&self, obs_id: &str, _t: f64) -> Result<Observation, Trouble> {
        sleep(self.draw(|r| r.uniform(0.001, 0.03)));
        if self.draw(|r| r.random()) < 0.02 {
            return Err(Trouble::Link(Fault::Link(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "x"))));
        }
        Ok(screen(obs_id))
    }
    fn focused_id(&self) -> Result<String, Trouble> {
        sleep(self.draw(|r| r.uniform(0.0, 0.003)));
        Ok("w1".into())
    }
    fn execute(&self, a: &Action, _rest: bool) -> Result<Outcome, Trouble> {
        Ok(self.act(a))
    }
    fn serves(&self, name: &str) -> bool {
        ["execute_look", "settled", "elements_at", "near", "user_hand", "user_escapes", "chat", "show", "subtitle"].contains(&name)
    }
    fn execute_look(&self, a: &Action, obs_id: &str, _t: f64) -> Result<(Outcome, Option<Observation>), Trouble> {
        let out = self.act(a);
        let look = (out.0 == "done" && a.kind != "wait").then(|| screen(obs_id));
        Ok((out, look))
    }
    fn settled(&self) -> Result<bool, Trouble> {
        sleep(self.draw(|r| r.uniform(0.001, 0.06)));
        Ok(self.draw(|r| r.random()) < 0.15)
    }
    fn elements_at(&self, x: f64, _y: f64) -> Result<Vec<Element>, Trouble> {
        sleep(self.draw(|r| r.uniform(0.0, 0.01)));
        let label = if x == 500.0 { "删除" } else { "打开" };
        Ok(vec![Element { role: "AXButton".into(), label: label.into(), ..Element::default() },
                Element { role: "AXWindow".into(), label: "w".into(), ..Element::default() }])
    }
    fn near(&self, _x: f64, _y: f64, _reach: f64) -> Result<Vec<Element>, Trouble> {
        Ok(vec![])
    }
    fn user_hand(&self, after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        let (moves, presses, _, _) = self.wait(|h| h.moves > after);
        Ok(Some((moves, presses)))
    }
    fn user_escapes(&self, after: i64) -> Result<Option<(i64, i64)>, Trouble> {
        let (_, _, esc, twice) = self.wait(|h| h.esc > after);
        Ok(Some((esc, twice)))
    }
    fn show(&self, _e: &Show) -> Result<(), Trouble> {
        Ok(())
    }
    fn chat(&self, who: &str, text: &str, key: &str, _detail: &str, _tone: &str) {
        self.lines.lock().unwrap().push((who.into(), text.into(), key.into()));
    }
}

/// A model that takes its time, writes long replies now and then, fails now and then, and answers each request with a
/// step until it has had enough of it.
struct Model {
    r: Mutex<Rng>,
    asked: Mutex<Vec<Plan>>,
    n: AtomicI64,
    steps: Mutex<HashMap<(i64, usize), i64>>,
    early: bool,
    writing: Mutex<Option<Writing>>,
    read: AtomicI64,
}

impl Model {
    fn draw<T>(&self, f: impl FnOnce(&mut Rng) -> T) -> T {
        f(&mut self.r.lock().unwrap())
    }
}

impl Planner for Model {
    fn plan(&self, req: &Plan) -> Result<Decision, Failed> {
        self.asked.lock().unwrap().push(req.clone());
        let key = (req.first, req.transcript.len());
        let times = {
            let mut steps = self.steps.lock().unwrap();
            let n = steps.entry(key).or_insert(0);
            *n += 1;
            *n
        };
        if self.draw(|r| r.random()) < 0.12 {
            for i in 0..self.draw(|r| r.randint(5, 12)) {
                sleep(0.05);
                let text = vec!["l"; i as usize + 1].join("\n");
                if let Some(w) = self.writing.lock().unwrap().as_ref() {
                    w(&req.request, &text, true);
                }
            }
        } else {
            sleep(self.draw(|r| r.uniform(0.005, 0.12)));
        }
        let x = self.draw(|r| r.random());
        if x < 0.03 {
            return Err(Failed::Runtime("bad".into()));
        }
        if x < 0.05 {
            return Err(Failed::Link(api::Error::Unreached("down".into())));
        }
        if times > self.draw(|r| r.randint(1, 5)) {
            return Ok(Decision { kind: "say".into(), text: "好了。".into(), ..Decision::default() });
        }
        let n = self.n.fetch_add(1, Ordering::SeqCst) + 1;
        let act = |kind: &str, args: Value, label: &str| {
            Ok(Decision { kind: "act".into(), step: Some(Step { kind: kind.into(), args: args.as_object().cloned().unwrap_or_default(),
                                                                label: label.into(), ..Step::default() }), ..Decision::default() })
        };
        if x < 0.12 {
            return act("click", json!({"x": 500, "y": 300}), "删");
        }
        if self.early && x < 0.2 {
            return act("activate_app", json!({"app": "Files"}), "切");
        }
        if x < 0.3 {
            return act("seq", json!({"steps": [{"kind": "keys", "args": {"combo": "a"}}, {"kind": "click", "args": {"x": n % 400, "y": 5}},
                                              {"kind": "type", "args": {"text": format!("x{n}")}}]}), "串");
        }
        act("click", json!({"x": n % 400, "y": 7}), "点")
    }
    fn prefill(&self, _req: &Plan) -> Result<bool, Failed> {
        sleep(self.draw(|r| r.uniform(0.005, 0.05)));
        if self.draw(|r| r.random()) < 0.05 {
            return Err(Failed::Link(api::Error::Unreached("down".into())));
        }
        self.read.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }
    fn check_yes(&self, c: &CheckYes) -> Result<bool, Failed> {
        sleep(0.02);
        Ok(c.answer.contains("可以"))
    }
    fn check_done(&self, _c: &CheckDone) -> Result<(bool, String), Failed> {
        sleep(self.draw(|r| r.uniform(0.01, 0.1)));
        Ok((self.draw(|r| r.random()) < 0.8, "没存".into()))
    }
    fn calls(&self) -> Vec<Call> {
        vec![]
    }
    fn set_writing(&self, writing: Option<Writing>) {
        *self.writing.lock().unwrap() = writing;
    }
}

/// An utterance as the user said it: its words, what it was, when it began and was finished, whether all was paused.
#[derive(Clone)]
struct Said {
    text: String,
    kind: &'static str,
    start: f64,
    end: f64,
    halted: bool,
}

/// This process's threads.
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").map_or(0, |d| d.count())
}

/// One session: what went wrong in it, by rule, how many requests were read ahead, and where its trace is.
fn one(seed: u64, mode: &str, folder: &std::path::Path) -> (Vec<(String, String)>, i64, String) {
    let cfg = config(mode);
    let early = cfg.commit == "partial" && cfg.early != "lull";
    let r = Arc::new(Mutex::new(Rng(seed)));
    let desk = Arc::new(Desk { r: Mutex::new(Rng(seed + 1)), hands: Mutex::default(), cond: Condvar::new(), ran: Mutex::default(),
                               lines: Mutex::default(), inflight: Mutex::new(0) });
    let model = Arc::new(Model { r: Mutex::new(Rng(seed + 2)), asked: Mutex::default(), n: AtomicI64::new(0),
                                 steps: Mutex::default(), early, writing: Mutex::default(), read: AtomicI64::new(0) });
    let dir = folder.join(format!("{mode}-{seed}"));
    let _ = std::fs::create_dir_all(&dir);
    let trace = dir.join("trace.jsonl");
    let base = threads();
    let mut live = Live::new(desk.clone(), model.clone(), Box::new(Core::new(LIVE_SESSION, cfg, None)), &trace,
                             Setup { look: true, prefill: mode == "prefill", ..Setup::default() })
        .unwrap();
    live.s.set_hand_rest(0.02);
    let said: Arc<Mutex<Vec<Said>>> = Arc::default();
    let (user_r, user_desk) = (r.clone(), desk.clone());
    let user = std::thread::spawn(move || {
        let n = user_r.lock().unwrap().randint(1, 4);
        for _ in 0..n {
            let (wait, k) = {
                let mut r = user_r.lock().unwrap();
                (r.uniform(0.05, 1.2), ["press", "esc", "esc", "move", "twice"][r.randint(0, 4) as usize])
            };
            sleep(wait);
            {
                let mut h = user_desk.hands.lock().unwrap();
                if k == "esc" || k == "twice" {
                    h.esc += 1;
                }
                if k == "press" {
                    h.moves += 1;
                    h.presses += 1;
                }
                if k == "move" {
                    h.moves += 1;
                }
                user_desk.cond.notify_all();
            }
            if k == "twice" {
                sleep(0.03);
                let mut h = user_desk.hands.lock().unwrap();
                h.esc += 1;
                h.twice += 1;
                user_desk.cond.notify_all();
            }
        }
    });
    let (s, heard_said, lr) = (live.s.clone(), said.clone(), r.clone());
    let listen: Listen = Box::new(move |begin: Utterances| {
        let count = lr.lock().unwrap().randint(2, 5);
        for n in 0..count {
            let kind = lr.lock().unwrap().choices(&[("ask", 6.0), ("stop", 1.2), ("go", 1.5), ("um", 0.5), ("yes", 1.0)]);
            let text = match kind {
                "ask" => format!("把文件{n}号放到桌面{n}夹里"),
                "stop" => "停一下".into(),
                "go" => "继续".into(),
                "um" => "嗯".into(),
                _ => "可以的".into(),
            };
            let chars: Vec<char> = text.chars().collect();
            let mut u = begin();
            let t0 = Real.now();
            let halted = s.core_state().halted;
            let cuts: Vec<usize> = {
                let mut r = lr.lock().unwrap();
                let k = r.randint(0, 4);
                let mut cuts: Vec<usize> = (0..k).map(|_| r.randint(1, chars.len() as i64) as usize).collect();
                cuts.sort();
                cuts.dedup();
                cuts
            };
            for c in cuts {
                let part: String = chars[..c].iter().collect();
                (u.heard)(&part, false, false);
                sleep(lr.lock().unwrap().uniform(0.005, 0.06));
                if lr.lock().unwrap().random() < 0.4 {
                    (u.heard)(&part, false, true);
                    sleep(lr.lock().unwrap().uniform(0.005, 0.2));
                }
            }
            if lr.lock().unwrap().random() < 0.85 {
                (u.heard)(&text, false, true);
                sleep(lr.lock().unwrap().uniform(0.005, 0.1));
            }
            let full = format!("{text}。");
            (u.heard)(&full, true, false);
            heard_said.lock().unwrap().push(Said { text: full, kind, start: t0, end: Real.now(), halted });
            (u.done)(Timing { started: Some(t0), speech_end: Some(0.1), closed: 0.1, endpointed: Some(true), final_at: Some(0.1),
                              ended: false, error: String::new(), windows: None });
            let pause = {
                let mut r = lr.lock().unwrap();
                if r.random() < 0.5 { r.uniform(0.01, 0.2) } else { r.uniform(0.2, 2.0) }
            };
            sleep(pause);
        }
        let end = Instant::now() + Duration::from_secs(6);
        while Instant::now() < end && ["working", "offline"].contains(&s.core_state().status.as_str()) {
            sleep(0.01);
        }
        Ok(())
    });
    let result = live.run("", 20.0, &[], 1.5, Some(listen));
    {
        desk.hands.lock().unwrap().over = true;
        desk.cond.notify_all();
    }
    let mut bad: Vec<(String, String)> = Vec::new();
    if ["working", "offline"].contains(&result.status.as_str()) {
        bad.push(("still working".into(), format!("{} {:?}", result.status, live.s.core_state().segments)));
    }
    let controls = live.s.controlled();
    let stops: Vec<&(f64, String)> = controls.iter().filter(|(_, k)| ["stop", "pause", "halt"].contains(&k.as_str())).collect();
    let said = said.lock().unwrap().clone();
    for (k, t, a) in desk.ran.lock().unwrap().iter() {
        if k == "TWO" {
            bad.push(("two at once".into(), a.clone()));
        }
        let before: Vec<&&(f64, String)> = stops.iter().filter(|(at, _)| at + 0.004 < *t).collect();
        if let Some((last, kind)) = before.last() {
            let after = said.iter().any(|q| q.start < *t && (q.start > *last || q.end > *last));
            if !after {
                bad.push(("acts after stop".into(), format!("{k} {a} {:.3} {kind}", t - last)));
            }
        }
    }
    let asked = model.asked.lock().unwrap();
    for q in said.iter().filter(|q| q.kind == "ask" && !q.halted) {
        let planned = asked.iter().any(|e| e.transcript.iter().any(|w| bare(&w.text) == bare(&q.text)));
        let stopped = controls.iter().any(|(at, _)| at + 3.0 >= q.start);
        let told = said.iter().any(|z| z.kind == "stop" && z.end > q.start);
        if !planned && !stopped && !told {
            bad.push(("lost".into(), q.text.clone()));
        }
    }
    let pending = live.pending();
    if !pending.is_empty() {
        bad.push(("pending".into(), pending.join(" ")));
    }
    let _ = user.join();
    sleep(0.3);
    let left = threads() as i64 - base as i64;
    if left > 1 {
        bad.push(("threads left".into(), left.to_string()));
    }
    let mut last: HashMap<String, String> = HashMap::new();
    for (who, text, key) in desk.lines.lock().unwrap().iter() {
        if !key.is_empty() && who == "assistant" {
            last.insert(key.clone(), text.clone());
        }
    }
    for text in last.values() {
        if text.starts_with("正在写") || text.starts_with("这一步要想") {
            bad.push(("still said to be writing".into(), text.chars().take(20).collect()));
        }
    }
    (bad, model.read.load(Ordering::SeqCst), trace.display().to_string())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    kalino_base::lang::use_language("zh");
    if args.get(1).map(String::as_str) == Some("--child") {
        let folder = std::path::PathBuf::from(&args[2]);
        for job in args[3..].iter() {                    // seed:mode, one session at a time
            let (seed, mode) = job.split_once(':').unwrap();
            let (bad, read, trace) = one(seed.parse().unwrap(), mode, &folder);
            let bad: Vec<Value> = bad.into_iter().map(|(k, why)| json!([k, why])).collect();
            println!("{}", json!({"seed": seed.parse::<u64>().unwrap(), "mode": mode, "bad": bad, "read": read, "trace": trace}));
        }
        return;
    }
    let n: u64 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(20);
    let off: u64 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(0);
    let modes: Vec<String> = if args.len() > 3 { args[3..].to_vec() } else { MODES.iter().map(|m| m.to_string()).collect() };
    let jobs: Vec<String> = modes.iter().flat_map(|m| (off..off + n).map(move |s| format!("{s}:{m}"))).collect();
    let workers: usize = std::env::var("JOBS").ok().and_then(|j| j.parse().ok()).unwrap_or(12);
    let folder = std::env::temp_dir().join(format!("kalino-live-stress-{}", std::process::id()));
    println!("traces in {}", folder.display());
    let total = jobs.len();
    let tally: Arc<Mutex<(usize, HashMap<String, HashMap<String, usize>>, Vec<String>, HashMap<String, i64>)>> = Arc::default();
    let children: Vec<_> = (0..workers).map(|w| {
        let mine: Vec<String> = jobs.iter().skip(w).step_by(workers).cloned().collect();
        let (tally, folder) = (tally.clone(), folder.clone());
        std::thread::spawn(move || {
            if mine.is_empty() {
                return;
            }
            let mut child = Command::new(std::env::current_exe().unwrap()).arg("--child").arg(&folder).args(&mine)
                .stdout(Stdio::piped()).spawn().unwrap();
            for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
                let v: Value = serde_json::from_str(&line).unwrap();
                let mut t = tally.lock().unwrap();
                t.0 += 1;
                let mode = v["mode"].as_str().unwrap().to_string();
                *t.3.entry(mode.clone()).or_default() += v["read"].as_i64().unwrap_or(0);
                let per = t.1.entry(mode.clone()).or_default();
                for b in v["bad"].as_array().unwrap() {
                    *per.entry(b[0].as_str().unwrap().to_string()).or_default() += 1;
                }
                if !v["bad"].as_array().unwrap().is_empty() {
                    t.2.push(format!("{mode} {} {} {}", v["seed"], v["bad"], v["trace"]));
                }
                if t.0 % (total / 10).max(1) == 0 {
                    println!("  {}/{} sessions", t.0, total);
                }
            }
            let _ = child.wait();
        })
    }).collect();
    for c in children {
        let _ = c.join();
    }
    let t = tally.lock().unwrap();
    for m in &modes {
        let per = t.1.get(m).cloned().unwrap_or_default();
        let read = t.3.get(m).copied().unwrap_or(0);
        let ahead = if read > 0 { format!(", {read} read ahead") } else { String::new() };
        println!("{m:18} {n} sessions, violations {} {:?}{ahead}", per.values().sum::<usize>(), per);
    }
    for e in t.2.iter().take(20) {
        println!("  {e}");
    }
}
