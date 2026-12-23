//! The controls under and round a point of the screen, read off the tree a system keeps of a window's (UI Automation's
//! on Windows): what a click is about to land on, and what bears the name it was given when it lands beside it. The
//! walk is here; how a tree is read is the platform's (Tree).

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::time::Instant;

/// A box on the screen, in logical units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Area {
    fn holds(&self, b: &Area) -> bool {
        b.x >= self.x && b.y >= self.y && b.x + b.w <= self.x + self.w && b.y + b.h <= self.y + self.h
    }

    fn meets(&self, b: &Area) -> bool {
        b.x < self.x + self.w && self.x < b.x + b.w && b.y < self.y + self.h && self.y < b.y + b.h
    }
}

/// What a control is, by the name AT-SPI has for it, whatever the system calls it: the core knows by these which ones
/// do something when clicked, and asks the user about a button that sends or deletes (CONTROL_ROLES in
/// kalino/judge/safety.py). One it does not know would go by without a question.
pub mod role {
    pub const BUTTON: &str = "push button";
    pub const MENU_ITEM: &str = "menu item";
    pub const LINK: &str = "link";
    pub const MENU: &str = "menu";
    pub const WINDOW: &str = "frame";
    pub const PAGE: &str = "document frame";
    pub const PANEL: &str = "panel";
}

/// Roles whose name is that of a place, not of a thing in it to click.
const PLACES: [&str; 13] = [role::WINDOW, role::PAGE, role::PANEL, role::MENU, "menu bar", "tool bar", "status bar", "list",
                            "tree", "table", "page tab list", "scroll bar", "separator"];

/// A control as its tree describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub role: &'static str,
    pub label: String,
    pub area: Option<Area>,         // None: it has none of its own, and what it holds may be anywhere
    pub live: bool,                 // it shows and can be used
}

pub trait Tree {
    type Node;
    fn read(&self, node: &Self::Node) -> Control;
    /// What holds it; None for the topmost.
    fn parent(&self, node: &Self::Node) -> Option<Self::Node>;
    /// What it holds; None when the app does not say in time.
    fn children(&self, node: &Self::Node) -> Option<Vec<Self::Node>>;
    /// Whether no other window lies over the middle of a control.
    fn clear(&self, area: &Area) -> bool;
}

const DEEPEST: usize = 12;          // controls read from the one at the point up to its window
const HIGHEST: usize = 40;          // steps up to the one that holds the whole reach
const MOST: usize = 600;            // controls read round a point

/// The controls at (x, y), [role, label], from the deepest, `at`, up to their window. Where the system's answer is a bare
/// panel (over a title bar the app draws), what lies there is looked for in the whole window, the smallest first. None
/// when nothing but the window and its panels is read by `until`, as of an app that draws its own controls: the core goes
/// by the model's words then.
pub fn path<T: Tree>(tree: &T, at: T::Node, (x, y): (f64, f64), until: Instant) -> Vec<[String; 2]> {
    let mut out = Vec::new();
    let mut top = at;
    loop {
        let c = tree.read(&top);
        let on = c.role != role::WINDOW && out.len() + 1 < DEEPEST;
        out.push([c.role.to_string(), c.label]);
        match if on { tree.parent(&top) } else { None } {
            Some(p) => top = p,
            None => break,
        }
    }
    if out.iter().any(|[r, _]| r != role::WINDOW && r != role::PANEL) {
        return out;
    }
    let mut there = within(tree, top, &Area { x, y, w: 0.0, h: 0.0 }, until).unwrap_or_default();
    let size = |c: &Control| c.area.map_or(0.0, |a| a.w * a.h);
    there.sort_by(|a, b| size(a).total_cmp(&size(b)));
    there.into_iter().map(|c| [c.role.to_string(), c.label]).collect()
}

/// What bears a name within `reach` of (x, y), where `at` is the deepest control: looked for in the smallest one above it
/// that holds the whole reach (its window or page at most). None when not all of it could be read by `until`: with one
/// of two buttons of a name missing, the other would look like the one meant.
pub fn near<T: Tree>(tree: &T, at: T::Node, (x, y): (f64, f64), reach: f64, until: Instant) -> Option<Vec<Control>> {
    let round = Area { x: x - reach, y: y - reach, w: 2.0 * reach, h: 2.0 * reach };
    let mut top = at;
    for _ in 0..HIGHEST {
        let c = tree.read(&top);
        if c.role == role::WINDOW || c.role == role::PAGE || c.area.map_or(false, |a| a.holds(&round)) {
            break;
        }
        match tree.parent(&top) {
            Some(p) => top = p,
            None => break,
        }
    }
    within(tree, top, &round, until)
}

/// What bears a name in a box, read breadth first from `top`, into what comes into the box only; None when not all of it
/// could be.
fn within<T: Tree>(tree: &T, top: T::Node, round: &Area, until: Instant) -> Option<Vec<Control>> {
    let mut queue = VecDeque::from([top]);
    let mut out = Vec::new();
    let mut read = 0;
    while let Some(node) = queue.pop_front() {
        if read == MOST || Instant::now() >= until {
            return None;
        }
        read += 1;
        let c = tree.read(&node);
        if c.area.map_or(false, |a| !a.meets(round)) {
            continue;                       // nor what it holds
        }
        queue.extend(tree.children(&node)?);
        let named = !c.label.trim().is_empty() && !PLACES.contains(&c.role);
        if c.live && named && c.area.map_or(false, |a| tree.clear(&a)) {
            out.push(c);
        }
    }
    Some(out)
}

/// GET /near's answer, and /element's, `ms` milliseconds after they were asked for.
pub fn near_json(found: &[Control], ms: f64) -> Value {
    let one = |c: &Control| c.area.map(|a| json!({"role": c.role, "label": c.label,
                                                  "frame": {"x": a.x, "y": a.y, "w": a.w, "h": a.h}}));
    json!({"near": found.iter().filter_map(one).collect::<Vec<_>>(), "ms": ms})
}

pub fn path_json(path: &[[String; 2]], ms: f64) -> Value {
    json!({"path": path, "ms": ms})
}
