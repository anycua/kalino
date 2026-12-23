use crate::access::Access;
use crate::apps;
use crate::audio;
use crate::control::Control;
use crate::input;
use crate::screen::Screen;
use kalino_agent_core::{
    action::Action,
    desktop::Desktop,
    frame::Frame,
    hand::obj,
    picture::{encode, Format},
    rest::Redraws,
    wire::{unable, Error, Json},
};
use serde_json::{json, Value};
use std::process::{Command, Stdio};
use std::sync::{atomic::Ordering::SeqCst, Arc};

pub struct Linux {
    pub screen: Arc<Screen>,
    pub panel: crate::panel::Panel,
    pub control: Arc<Control>,
    pub access: Access,
}
impl Desktop for Linux {
    fn generation(&self) -> u64 {
        self.control.generation.load(SeqCst)
    }
    fn observed(&self, generation: u64) {
        self.control.observed.store(generation, SeqCst)
    }
    fn check_input(&self, generation: u64) -> Result<(), Error> {
        if self.generation() != generation {
            return unable("input interrupted");
        }
        self.control.check()
    }
    fn redraws(&self) -> Option<Arc<Redraws>> {
        self.screen.redraws.clone()
    }
    fn grab(&self) -> Result<Frame, Error> {
        self.screen.grab()
    }
    fn perform(&self, a: &Action) -> Result<(), Error> {
        let mut lent = self.control.action.lock().unwrap();
        let mut run = || input::perform(a, &self.control, &mut lent, &self.screen);
        let r = match a.kind.as_str() {
            "click" | "move" | "drag" | "scroll" | "mouse_down" | "mouse_up" => {
                self.screen.through(run)
            }
            _ => run(),
        };
        if lent.any() {
            self.control.give_keys_back_later()
        }
        if r.is_err() {
            self.control.release_all()
        } else if a.kind == "click" {
            self.panel.click(a.point());
        }
        r
    }
    fn composed(&self, f: &Frame, width: usize) -> Result<Frame, Error> {
        Ok(self.screen.compose(f, width))
    }
    fn encode(&self, f: &Frame, fmt: Format) -> Result<Vec<u8>, Error> {
        encode(f, fmt).map_err(Error::Unable)
    }
    fn windows(&self) -> Vec<Value> {
        self.screen.windows()
    }
    fn focus(&self) -> (String, String) {
        self.screen.focus()
    }
    fn elements(&self) -> Vec<Value> {
        vec![]
    }
    fn reads_controls(&self) -> bool {
        true
    }
    fn element_at(&self, x: i32, y: i32) -> Option<Value> {
        let windows = self.windows();
        let title = front(&windows, x, y)
            .and_then(|w| w["title"].as_str())
            .unwrap_or_default();
        Some(self.access.read(x, y, title, None))
    }
    fn near(&self, x: i32, y: i32, reach: i32) -> Option<Value> {
        let windows = self.windows();
        let (sw, sh, _) = self.screen();
        let empty = || Some(json!({"near":[],"ms":0}));
        let Some(window) = front(&windows, x, y) else {
            return empty();
        };
        let title = window["title"].as_str().unwrap_or_default();
        if title.is_empty()
            || x as f64 >= sw
            || y as f64 >= sh
            || reach as f64 > sw
            || windows.iter().filter(|w| w["title"] == title).count() != 1
        {
            return empty();
        }
        let mut answer = self.access.read(x, y, title, Some(reach));
        let current = self.windows();
        if front(&current, x, y) != Some(window) {
            return empty();
        }
        if let Some(items) = answer["near"].as_array_mut() {
            items.retain(|item| {
                let f = &item["frame"];
                let center = |p: &str, w: &str| {
                    (f[p].as_f64().unwrap_or_default() + f[w].as_f64().unwrap_or_default() * 0.5)
                        .round_ties_even() as i32
                };
                let (u, v) = (center("x", "w"), center("y", "h"));
                u >= 0
                    && v >= 0
                    && (u as f64) < sw
                    && (v as f64) < sh
                    && front(&current, u, v) == Some(window)
            })
        }
        Some(answer)
    }
    fn screen(&self) -> (f64, f64, f64) {
        let (w, h) = self.screen.size().unwrap_or_default();
        (w.into(), h.into(), 1.)
    }
    fn health(&self) -> Json {
        obj(
            json!({"platform":"Linux","apps":true,"dock":apps::dock(),"input":"xtest","missing":[],
            "permissions":{"screen":true,"input":true,"microphone":self.has_microphone()}}),
        )
    }
    fn show(&self, what: &Json) {
        self.panel.show(what)
    }
    fn open(&self, url: &str) -> bool {
        Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
    }
    fn has_microphone(&self) -> bool {
        audio::has_microphone()
    }
    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        audio::microphone(take)
    }
    fn has_playing(&self) -> bool {
        audio::has_playing()
    }
    fn playing(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        audio::playing(take)
    }
}

fn front(windows: &[Value], x: i32, y: i32) -> Option<&Value> {
    windows.iter().find(|w| {
        let pos = |k: &str| w[k].as_i64().unwrap_or(0);
        (pos("x")..pos("x") + pos("w")).contains(&(x as i64))
            && (pos("y")..pos("y") + pos("h")).contains(&(y as i64))
    })
}
