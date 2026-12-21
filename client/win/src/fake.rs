//! A stand-in desktop for tests and for `kalino-agent --fake`, the same as the Mac agent's FakeDesktop: a 640 by
//! 400 screen that answers actions the way an app would, a little later and in two redraws (a click draws a square
//! where it landed, typing draws a line of text, a key draws a mark in the corner), two windows, and a microphone
//! playing a tone. The core's client (kalino/desktop/mac.py) is tested against it.

use crate::action::Action;
use crate::desktop::Desktop;
use crate::frame::{shrink, Frame};
use crate::keys;
use crate::picture::{png, Format};
use crate::rest::Redraws;
use crate::wire::{monotonic, unable, Error, Json};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 400;

struct Screen {
    pixels: Vec<u8>,
    focused: usize,
    caret: usize,
}

pub struct FakeDesktop {
    redraws: Arc<Redraws>,
    screen: Arc<Mutex<Screen>>,
    pub delay: f64,                 // how long an app takes to redraw after an action
    pub shown: Mutex<Vec<Json>>,
}

impl FakeDesktop {
    pub fn new() -> FakeDesktop {
        FakeDesktop { redraws: Arc::new(Redraws::new()),
                      screen: Arc::new(Mutex::new(Screen { pixels: vec![40; WIDTH * HEIGHT * 4], focused: 1, caret: 0 })),
                      delay: 0.03, shown: Mutex::new(Vec::new()) }
    }

    /// A box of one grey drawn by "the app" after `delay` and again a moment later, each a redraw.
    fn draw(&self, x: i64, y: i64, w: i64, h: i64, grey: u8) {
        let (screen, redraws, delay) = (self.screen.clone(), self.redraws.clone(), self.delay);
        std::thread::spawn(move || {
            for _ in 0..2 {
                std::thread::sleep(Duration::from_secs_f64(delay));
                {
                    let mut s = screen.lock().unwrap();
                    for row in y.max(0)..(y + h).min(HEIGHT as i64) {
                        for col in x.max(0)..(x + w).min(WIDTH as i64) {
                            let i = (row as usize * WIDTH + col as usize) * 4;
                            s.pixels[i..i + 4].copy_from_slice(&[grey, grey, grey, 255]);
                        }
                    }
                }
                redraws.note(1);
            }
        });
    }
}

impl Desktop for FakeDesktop {
    fn redraws(&self) -> Option<Arc<Redraws>> {
        Some(self.redraws.clone())
    }

    fn grab(&self) -> Result<Frame, Error> {
        Ok(Frame::new(WIDTH, HEIGHT, self.screen.lock().unwrap().pixels.clone()))
    }

    fn perform(&self, a: &Action) -> Result<(), Error> {
        match a.kind.as_str() {
            "click" => {
                if let Some((x, y)) = a.point() {
                    self.draw(x as i64 - 24, y as i64 - 24, 48, 48, 250);
                }
            }
            "type" => {
                let n = a.string("text").unwrap_or_default().chars().count() as i64;
                let caret = {
                    let mut s = self.screen.lock().unwrap();
                    let c = s.caret as i64;
                    s.caret += n as usize;
                    c
                };
                self.draw(20 + caret * 8, 300, n * 8, 16, 200);
            }
            "keys" => {
                if keys::combo(&a.string("combo").unwrap_or_default()).1 != ["escape"] {
                    self.draw(WIDTH as i64 - 48, 0, 48, 48, 120);
                }
            }
            "scroll" => self.draw(100, 100, 200, 100, 90),
            "activate_app" => {
                let Some(i) = ["Finder", "Preview"].iter().position(|&n| n == a.target) else {
                    return unable(format!("no app named {}", a.target));
                };
                self.screen.lock().unwrap().focused = i + 1;
                self.draw(0, 0, WIDTH as i64, 20, 60 + i as u8 * 40);
            }
            "press" | "select" | "set_value" => {
                if !a.target.starts_with('e') {
                    return unable(format!("no element {} in the last observation", a.target));
                }
                self.draw(300, 200, 40, 40, 180);
            }
            _ => {}                     // move, drag, mouse and key down or up: nothing to see
        }
        Ok(())
    }

    fn composed(&self, frame: &Frame, width: usize) -> Result<Frame, Error> {
        Ok(shrink(frame, width))
    }

    fn encode(&self, picture: &Frame, _format: Format) -> Result<Vec<u8>, Error> {
        png(picture).map_err(Error::Unable)      // every format as PNG: the host reads what it gets
    }

    fn windows(&self) -> Vec<Value> {
        let f = self.screen.lock().unwrap().focused;
        let all = [json!({"id": "0x00000001", "app": "Finder", "title": "Downloads", "x": 20, "y": 40, "w": 400, "h": 300, "pid": 101}),
                   json!({"id": "0x00000002", "app": "Preview", "title": "a.pdf", "x": 200, "y": 60, "w": 400, "h": 300, "pid": 102})];
        let id = format!("0x{f:08x}");
        let (mut front, back): (Vec<Value>, Vec<Value>) = all.into_iter().partition(|w| w["id"] == id.as_str());
        front.extend(back);
        front
    }

    fn focus(&self) -> (String, String) {
        let f = self.screen.lock().unwrap().focused;
        (format!("0x{f:08x}"), if f == 1 { "Finder" } else { "Preview" }.into())
    }

    fn elements(&self) -> Vec<Value> {
        vec![json!({"ref": "e1", "role": "AXButton", "label": "Open", "value": "", "actions": ["AXPress"],
                    "selected": false, "frame": {"x": 300, "y": 200, "w": 40, "h": 20}})]
    }

    fn screen(&self) -> (f64, f64, f64) {
        (WIDTH as f64, HEIGHT as f64, 1.0)
    }

    fn health(&self) -> Json {
        match json!({"fake": true, "permissions": {"screen": true, "accessibility": true, "input": true, "microphone": true},
                     "missing": []}) {
            Value::Object(m) => m,
            _ => unreachable!(),
        }
    }

    fn show(&self, what: &Json) {
        self.shown.lock().unwrap().push(what.clone());
    }

    fn has_microphone(&self) -> bool {
        true
    }

    /// A 440 Hz tone, 0.1 s a piece, on the wall clock.
    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        let mut n = 0u64;
        let start = monotonic();
        loop {
            let mut piece = Vec::with_capacity(3200);
            for _ in 0..1600 {
                let v = (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * n as f64 / 16000.0).sin()) as i16;
                piece.extend_from_slice(&v.to_le_bytes());
                n += 1;
            }
            let due = start + n as f64 / 16000.0 - monotonic();
            if due > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(due));
            }
            if !take(&piece) {
                return Ok(());
            }
        }
    }
}
