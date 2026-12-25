//! Where a click goes that names what it clicks: onto the thing of that name near its point, when the point misses
//! it; and whether a later click of a batch still finds that name there once the steps before it ran (found). Where
//! things near the point are read and none has the name, or the click gives no point, the thing is looked for in the
//! whole window in front (found_in_window), and taken only where it is the one thing of that name there; where nothing
//! near the point is read at all (a game, a picture: what is drawn there has no name), the click goes to its point, as
//! in 0.2.0. The things are read from the desktop's accessibility tree (their text, title or description, and frame);
//! no picture is read.

use kalino_base::protocol::{Element, Rect};
use kalino_base::py;
use std::time::Duration;

/// How far a click that names what it clicks may be moved onto the thing of that name, as a share of the screen's
/// width: models have been seen to miss a button by 70 points on a screen of 2304.
pub const REACH: f64 = 0.04;

/// How long what lies within REACH of a click's point may be read (GET /near's budget, which the core always gives, so
/// that every agent reads alike). The Linux agent of 0.2.0 gave such a reading 600 ms of its own; at 150 ms (the Mac's
/// agent's own) a full test run on a loaded machine cut it, and a click lost the second of two buttons of a name. A
/// reading cut short is taken for none (the engine's near).
pub const REACH_BUDGET: Duration = Duration::from_millis(600);

/// How long the window in front, with its app's open menus and popups, may be read for the thing a click names (GET
/// /near's budget). Reading the controls under a click took 10 ms (34 at most) on a Mac, where a model's answer takes
/// 1.8 s; the Mac's agent reckons a whole window at 30 to 150 ms where it is an app's own, 0.1 to 0.6 s with long lists,
/// and 0.3 to 2 s for a browser's full page, read level by level so that what is cut is the deepest. It is paid only
/// where nothing near the point has the name, or the click gives no point.
pub const WINDOW_BUDGET: Duration = Duration::from_millis(800);

/// A text with its spacing made single and its case folded away.
fn spelled(text: &str) -> String {
    py::casefold(&text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Whether a control's label or value reads as the name a click gave what it clicks: the same, spaces and case aside,
/// or one holding the other where the shorter is at least two letters and a third of the longer.
pub fn reads_as(name: &str, e: &Element) -> bool {
    let n = spelled(name);
    [spelled(&e.label), spelled(&e.value)].iter().any(|t| {
        if n.is_empty() || t.is_empty() {
            return false;
        }
        let (short, long) = if t.chars().count() < n.chars().count() { (t, &n) } else { (&n, t) };
        let (s, l) = (short.chars().count(), long.chars().count());
        *t == n || (s >= 2 && long.contains(short.as_str()) && 3 * s >= l)
    })
}

/// The scripts the letters of a text are written in, each a number: Latin, Greek, Cyrillic, Han, kana, Hangul, and any
/// other letter by its block of 128 code points. Digits, marks and symbols are in none (a calculator's −, ×, =).
fn scripts(text: &str) -> Vec<u32> {
    let mut found: Vec<u32> = text.chars().filter(|c| c.is_alphabetic()).map(|c| match c as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A => 1,
        0x370..=0x3FF | 0x1F00..=0x1FFF => 2,
        0x400..=0x52F => 3,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FFFF => 4,
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => 5,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => 6,
        n => 0x100 + (n >> 7),
    }).collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Roles of what holds a whole window, page or app: their label is its title, not a control's.
const WHOLE: &[&str] = &["window", "frame", "application", "webarea", "document"];

/// Whether the control a click would press is another than the one it names (`under`, what is read where it would
/// land, the deepest first): the deepest of it that says what it is, a window, page or app aside, says it in letters of
/// a script the name is written in too, and is not the name (is_named: a label that holds the name is another, Allow in
/// Don't Allow). A name with no letters (a calculator's −) or in other letters than the label (OK on a button labelled
/// in Chinese) cannot be read against it: what the model saw drawn there and the label are other words for one thing,
/// or not, and neither tells (live's resolve). The reviews of 12-25: a dialog's Block became Allow under the point, its
/// Don't Allow Allow (in English and in Chinese), and the click went on.
pub fn other_than(name: &str, under: &[Element]) -> bool {
    let whole = |e: &Element| WHOLE.iter().any(|w| e.role.to_lowercase().replace(' ', "").contains(w));
    let Some(e) = under.iter().take(2).filter(|e| !whole(e)).find(|e| !e.label.trim().is_empty()) else {
        return false;
    };
    let named = scripts(name);
    !named.is_empty() && scripts(&e.label).iter().any(|s| named.contains(s)) && !is_named(name, e)
}

/// A label or a name as two are told the same by: its words, case and spacing aside, a typographic quote or ellipsis as
/// a typed one, a colon or dots at its end aside ("Save As…" is "Save As").
fn plain(text: &str) -> String {
    let t = spelled(text).replace(['’', '‘'], "'").replace(['“', '”'], "\"").replace('…', "...");
    t.trim_end_matches(['.', ':', ' ']).to_string()
}

/// Whether a control is the one a click names: its label or its value is the name (plain), which a label that holds
/// the name is not (Allow is not Don't Allow, in any language). What a click is checked by before it goes (other_than),
/// where reads_as finds the controls it may mean.
pub fn is_named(name: &str, e: &Element) -> bool {
    let n = plain(name);
    !n.is_empty() && (plain(&e.label) == n || plain(&e.value) == n)
}

/// A frame's area.
fn area(r: &Rect) -> f64 {
    r.w.f() * r.h.f()
}

/// The things that are the name exactly (is_named), each with its frame, the smallest first; and of those, the ones kept
/// apart (one read twice, a button and its text, counts once, as the smaller). What a click is moved onto, near its
/// point or across the window: a thing that only holds the name, or is held by it, is another (a user's run of 12-25: a
/// click on the icon that copies a password, named "copy password" in Chinese, was moved 282 points onto the label
/// "password" beside the field, which copies nothing). reads_as tells only what is at a click's point.
fn named<'a>(name: &str, things: &'a [Element]) -> (Vec<(&'a Element, Rect)>, Vec<(&'a Element, Rect)>) {
    let mut found: Vec<(&Element, Rect)> = things.iter()
        .filter_map(|e| e.frame.filter(|f| f.w.f() > 0.0 && f.h.f() > 0.0 && is_named(name, e)).map(|f| (e, f)))
        .collect();
    found.sort_by(|a, b| area(&a.1).total_cmp(&area(&b.1)));
    let mut kept: Vec<(&Element, Rect)> = Vec::new();
    for (e, f) in &found {
        if !kept.iter().any(|(_, k)| f.overlaps(k)) {
            kept.push((e, *f));
        }
    }
    (found, kept)
}

/// A frame's middle as a point to click.
fn middle(f: &Rect) -> (i64, i64) {
    let (cx, cy) = f.center();
    (cx.round_ties_even() as i64, cy.round_ties_even() as i64)
}

/// Where a click at (x, y) that names what it clicks goes instead: the middle of the one thing within `reach` that
/// reads as the name (one read twice, a button and its text, counts once, as the smaller). None where the point lies on
/// such a thing already, or none lies within reach, or another of that name lies not half as far again.
pub fn aim<'a>(x: f64, y: f64, name: &str, near: &'a [Element], reach: f64) -> Option<(i64, i64, &'a Element)> {
    let (found, kept) = named(name, near);
    if kept.is_empty() || found.iter().any(|(_, f)| f.contains(x, y)) {
        return None;
    }
    let mut ranked: Vec<(f64, usize)> = kept.iter().enumerate().map(|(i, (_, f))| (f.distance(x, y), i)).collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let (d, i) = ranked[0];
    if d > reach || (ranked.len() > 1 && ranked[1].0 < 1.5 * d) {
        return None;
    }
    let (tx, ty) = middle(&kept[i].1);
    Some((tx, ty, kept[i].0))
}

/// The thing of a name in the whole window in front (`all`, what bears a name there) nearest (x, y), the first read of
/// those as near: the middle of it, and how many things of that name there are (one read twice counts once, as the
/// smaller). None where none reads as the name.
pub fn nearest<'a>(x: f64, y: f64, name: &str, all: &'a [Element]) -> Option<(i64, i64, &'a Element, usize)> {
    let (_, kept) = named(name, all);
    let (e, f) = kept.iter().min_by(|a, b| a.1.distance(x, y).total_cmp(&b.1.distance(x, y)))?;
    let (tx, ty) = middle(f);
    Some((tx, ty, e, kept.len()))
}

/// What a click of a batch that names what it clicks finds as the steps before it left the screen (found,
/// found_in_window).
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// a thing of that name is at the point
    There,
    /// one is near it: the click goes to its middle, as aim moves a click
    Near(i64, i64, Element),
    /// none is near the point (or the click gives none), and the window in front holds one thing of that name: the
    /// click goes to its middle
    Window(i64, i64, Element),
    /// none is at or near the point (or the click gives none), and the window in front holds this many things of that
    /// name: no telling which is meant
    Several(usize),
    /// none is at the point, near it or in the window, as what was read says: a later click's batch ends before it
    Gone,
    /// nothing near the point says what it is (an app or a place whose controls are not read: a game, a picture), as
    /// a reading of all there is near it says: nothing to check, and the window is not asked
    Unread,
    /// what was read near the point or in the window was cut short or failed, and does not settle where the thing of
    /// that name is (what is missing from it may bear the name): a later click's batch ends before it
    Unsure,
}

/// What a reading of the controls came to: those read, and whether that is all of them (a reading its budget cut short,
/// or one that failed, is not: what it missed may bear the name, or bear it twice).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub things: Vec<Element>,
    pub whole: bool,
}

impl Reading {
    /// A reading of all there is: `things`.
    pub fn all(things: Vec<Element>) -> Reading {
        Reading { things, whole: true }
    }
}

/// What a click at (x, y) that names what it clicks finds there: `under`, the controls under the point, the deepest
/// first; `near`, what bears a name within `reach` of it, read only when the controls under the point do not have the
/// name; `window`, what bears a name in the whole window in front, read only when things near the point bear names and
/// none of them that one (with nothing near the point read, a thing of that name elsewhere would be another: Unread,
/// as in 0.2.0). A reading cut short or failed (Reading::whole) settles nothing it would have to have read all of: it
/// proves no thing the one of its name near the point, none there, none in the window, or one the only one (Unsure);
/// what it did read at the point stands.
pub fn found(x: f64, y: f64, name: &str, under: &[Element], near: impl FnOnce() -> Reading, reach: f64,
             window: impl FnOnce() -> Reading) -> Found {
    if under.iter().take(3).any(|e| reads_as(name, e)) {
        return Found::There;
    }
    let near = near();
    if near.things.iter().any(|e| reads_as(name, e) && e.frame.is_some_and(|f| f.contains(x, y))) {
        return Found::There;
    }
    if !near.whole {
        return Found::Unsure;
    }
    if let Some((tx, ty, e)) = aim(x, y, name, &near.things, reach) {
        return Found::Near(tx, ty, e.clone());
    }
    if near.things.iter().any(|e| reads_as(name, e)) {
        return Found::Gone;                 // two of the name near it, neither the nearer by half: no telling which
    }
    if near.things.is_empty() {
        return Found::Unread;
    }
    let all = window();
    match nearest(x, y, name, &all.things) {
        Some((_, _, e, _)) if e.frame.is_some_and(|f| f.contains(x, y)) => Found::There,
        Some((.., n)) if n > 1 => Found::Several(n),
        Some((tx, ty, e, _)) if all.whole => Found::Window(tx, ty, e.clone()),
        None if all.whole => Found::Gone,
        _ => Found::Unsure,
    }
}

/// What a click that names what it clicks and gives no point finds in the window in front (`window`, what bears a name
/// there): the one thing of that name; Several where more than one has the name, Gone where none has it, Unread where
/// nothing there was read, Unsure where what was read was cut short and settles neither. `from` (where the pointer is)
/// only orders things read twice.
pub fn found_in_window(from: (f64, f64), name: &str, window: &Reading) -> Found {
    match nearest(from.0, from.1, name, &window.things) {
        Some((.., n)) if n > 1 => Found::Several(n),
        Some((tx, ty, e, _)) if window.whole => Found::Window(tx, ty, e.clone()),
        None if window.things.is_empty() => Found::Unread,
        None if window.whole => Found::Gone,
        _ => Found::Unsure,
    }
}
