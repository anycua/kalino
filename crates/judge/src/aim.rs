//! Where a click goes that names what it clicks: onto the thing of that name near its point, when the point misses
//! it; and whether a later click of a batch still finds that name there once the steps before it ran (found). The
//! things are read from the desktop's accessibility tree (their text, title or description, and frame); no picture is
//! read. The port of Python's kalino/judge/aim.py.

use kalino_base::protocol::{Element, Rect};
use kalino_base::py;

/// How far a click that names what it clicks may be moved onto the thing of that name, as a share of the screen's
/// width: models have been seen to miss a button by 70 points on a screen of 2304.
pub const REACH: f64 = 0.04;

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

/// A frame's area.
fn area(r: &Rect) -> f64 {
    r.w.f() * r.h.f()
}

/// Where a click at (x, y) that names what it clicks goes instead: the middle of the one thing within `reach` that
/// reads as the name (one read twice, a button and its text, counts once, as the smaller). None where the point lies on
/// such a thing already, or none lies within reach, or another of that name lies not half as far again.
pub fn aim<'a>(x: f64, y: f64, name: &str, near: &'a [Element], reach: f64) -> Option<(i64, i64, &'a Element)> {
    let mut found: Vec<(&Element, Rect)> = near.iter()
        .filter_map(|e| e.frame.filter(|f| f.w.f() > 0.0 && f.h.f() > 0.0 && reads_as(name, e)).map(|f| (e, f)))
        .collect();
    found.sort_by(|a, b| area(&a.1).total_cmp(&area(&b.1)));
    let mut kept: Vec<(&Element, Rect)> = Vec::new();
    for (e, f) in &found {
        if !kept.iter().any(|(_, k)| f.overlaps(k)) {
            kept.push((e, *f));
        }
    }
    if kept.is_empty() || found.iter().any(|(_, f)| f.contains(x, y)) {
        return None;
    }
    let mut ranked: Vec<(f64, usize)> = kept.iter().enumerate().map(|(i, (_, f))| (f.distance(x, y), i)).collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let (d, i) = ranked[0];
    if d > reach || (ranked.len() > 1 && ranked[1].0 < 1.5 * d) {
        return None;
    }
    let (cx, cy) = kept[i].1.center();
    Some((cx.round_ties_even() as i64, cy.round_ties_even() as i64, kept[i].0))
}

/// What a later click of a batch that names what it clicks finds once the steps before it ran (found).
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// a thing of that name is at the point
    There,
    /// one is near it: the click goes to its middle, as aim moves a click
    Near(i64, i64, Element),
    /// none is at the point or near it, as what was read says: the batch ends before the click
    Gone,
    /// nothing near the point says what it is (an app or a place whose controls are not read): nothing to check
    Unread,
}

/// What a click at (x, y) that names what it clicks finds there: `under`, the controls under the point, the deepest
/// first; `near`, what bears a name within `reach` of it, read only when the controls under the point do not have the
/// name.
pub fn found(x: f64, y: f64, name: &str, under: &[Element], near: impl FnOnce() -> Vec<Element>, reach: f64) -> Found {
    if under.iter().take(3).any(|e| reads_as(name, e)) {
        return Found::There;
    }
    let near = near();
    if let Some((tx, ty, e)) = aim(x, y, name, &near, reach) {
        return Found::Near(tx, ty, e.clone());
    }
    if near.iter().any(|e| reads_as(name, e) && e.frame.is_some_and(|f| f.contains(x, y))) {
        Found::There
    } else if near.is_empty() {
        Found::Unread
    } else {
        Found::Gone
    }
}
