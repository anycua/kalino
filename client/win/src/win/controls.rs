//! The controls of the window at a point, through UI Automation. It is asked on a thread of its own, each call with a
//! limit: an app that has stopped answering holds up no click, which then goes by the model's words alone.

use super::screen::{logical, scale};
use crate::controls::{in_whole, most, near, near_json, path, path_json, role, Area, Control, Reading, Tree, MOST};
use crate::wire::{monotonic, unable, Error};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetForegroundWindow, GetWindowRect, WindowFromPoint, GA_ROOT};

const CALL_MS: u32 = 250;                                   // what an app is given to answer one call
const READ: Duration = Duration::from_millis(400);          // and what reading the controls at a point may take in all
const WAIT: Duration = Duration::from_millis(700);          // a click waits no longer than this for either
const START: Duration = Duration::from_secs(5);
const LONGEST: usize = 200;                                 // characters of a name
const ELEMENTS: usize = 300;                                // controls of one reading, as on a Mac
const ELEMENTS_READ: Duration = Duration::from_millis(300); // with one more call of CALL_MS still within WAIT
const ACTION_WAIT: Duration = Duration::from_secs(2);       // over the longest action: set_value's four calls and VERIFY
const VERIFY: Duration = Duration::from_millis(500);        // what an app is given to show the value it was set to
const VERIFY_STEP: Duration = Duration::from_millis(25);
const GRACE: Duration = Duration::from_millis(650);         // meet() may be reading still: READ and one call more
const SHOWN: usize = 80;                                    // characters of a value in an error

/// What a control type is by AT-SPI's name (controls::role).
fn named(kind: UIA_CONTROLTYPE_ID) -> &'static str {
    #[allow(non_upper_case_globals)]
    match kind {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => role::BUTTON,
        UIA_MenuItemControlTypeId => role::MENU_ITEM,
        UIA_HyperlinkControlTypeId => role::LINK,
        UIA_MenuControlTypeId => role::MENU,
        UIA_WindowControlTypeId => role::WINDOW,
        UIA_DocumentControlTypeId => role::PAGE,
        UIA_CheckBoxControlTypeId => "check box",
        UIA_RadioButtonControlTypeId => "radio button",
        UIA_ComboBoxControlTypeId => "combo box",
        UIA_EditControlTypeId => "entry",
        UIA_ListItemControlTypeId => "list item",
        UIA_TabItemControlTypeId => "page tab",
        UIA_TreeItemControlTypeId => "tree item",
        UIA_DataItemControlTypeId => "table cell",
        UIA_HeaderItemControlTypeId => "column header",
        UIA_TextControlTypeId => "label",
        UIA_ImageControlTypeId => "image",
        UIA_SliderControlTypeId => "slider",
        UIA_SpinnerControlTypeId => "spin button",
        UIA_ProgressBarControlTypeId => "progress bar",
        UIA_CalendarControlTypeId => "calendar",
        UIA_ToolTipControlTypeId => "tool tip",
        UIA_MenuBarControlTypeId => "menu bar",
        UIA_ToolBarControlTypeId | UIA_AppBarControlTypeId => "tool bar",
        UIA_StatusBarControlTypeId => "status bar",
        UIA_ListControlTypeId => "list",
        UIA_TreeControlTypeId => "tree",
        UIA_TableControlTypeId | UIA_DataGridControlTypeId | UIA_HeaderControlTypeId => "table",
        UIA_TabControlTypeId => "page tab list",
        UIA_ScrollBarControlTypeId | UIA_ThumbControlTypeId => "scroll bar",
        UIA_SeparatorControlTypeId => "separator",
        UIA_CustomControlTypeId => "unknown",               // an app's own: it may be something to click
        _ => role::PANEL,
    }
}

struct Uia {
    it: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    every: IUIAutomationCondition,          // the control view: without what is there for the layout alone
    wanted: IUIAutomationCacheRequest,
    full: IUIAutomationCacheRequest,        // for elements: what a control holds and can do as well
    desktop: IUIAutomationElement,
    refs: HashMap<String, IUIAutomationElement>,    // of the last reading of elements; they stay on this thread
}

impl Uia {
    unsafe fn new() -> windows::core::Result<Uia> {
        let it: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let limits: IUIAutomation2 = it.cast()?;
        limits.SetConnectionTimeout(CALL_MS)?;
        limits.SetTransactionTimeout(CALL_MS)?;
        let wanted = it.CreateCacheRequest()?;
        for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId,
                  UIA_IsEnabledPropertyId] {
            wanted.AddProperty(p)?;
        }
        let full = it.CreateCacheRequest()?;
        for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId,
                  UIA_IsPasswordPropertyId, UIA_ValueValuePropertyId, UIA_ValueIsReadOnlyPropertyId,
                  UIA_SelectionItemIsSelectedPropertyId, UIA_ToggleToggleStatePropertyId,
                  UIA_ExpandCollapseExpandCollapseStatePropertyId] {
            full.AddProperty(p)?;
        }
        for p in [UIA_InvokePatternId, UIA_TogglePatternId, UIA_SelectionItemPatternId, UIA_ValuePatternId,
                  UIA_ExpandCollapsePatternId] {
            full.AddPattern(p)?;
        }
        Ok(Uia { walker: it.ControlViewWalker()?, every: it.ControlViewCondition()?, desktop: it.GetRootElement()?, wanted,
                 full, refs: HashMap::new(), it })
    }
}

/// The tree with the windows read in front: the one at the point, or one read whole with its app's open menus and
/// popups.
struct Window<'a> {
    uia: &'a Uia,
    tops: Vec<HWND>,
    scale: f64,
}

fn window_at(x: i32, y: i32) -> HWND {
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
}

impl Tree for Window<'_> {
    type Node = IUIAutomationElement;

    fn read(&self, node: &IUIAutomationElement) -> Control {
        unsafe {
            let r = node.CachedBoundingRectangle().unwrap_or_default();
            let l = |v: i32| v as f64 / self.scale;
            let area = Area { x: l(r.left), y: l(r.top), w: l(r.right - r.left), h: l(r.bottom - r.top) };
            let yes = |b: windows::core::Result<windows::core::BOOL>| b.map_or(false, |b| b.as_bool());
            Control { role: node.CachedControlType().map_or(role::PANEL, named),
                      label: node.CachedName().map_or(String::new(), |n| String::from_utf16_lossy(&n).chars().take(LONGEST).collect()),
                      area: (area.w > 0.0 && area.h > 0.0).then_some(area),
                      live: yes(node.CachedIsEnabled()) && !yes(node.CachedIsOffscreen()) }
        }
    }

    fn parent(&self, node: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        unsafe {
            let up = self.uia.walker.GetParentElementBuildCache(node, &self.uia.wanted).ok()?;
            let desktop = self.uia.it.CompareElements(&up, &self.uia.desktop).map_or(false, |b| b.as_bool());
            (!desktop).then_some(up)
        }
    }

    fn children(&self, node: &IUIAutomationElement) -> Option<Vec<IUIAutomationElement>> {
        unsafe {
            match node.FindAllBuildCache(TreeScope_Children, &self.uia.every, &self.uia.wanted) {
                Ok(all) => Some((0..all.Length().unwrap_or(0)).filter_map(|i| all.GetElement(i).ok()).collect()),
                Err(e) if e.code().0 as u32 == UIA_E_TIMEOUT => None,
                Err(_) => Some(Vec::new()),                 // gone meanwhile, or it holds none
            }
        }
    }

    fn clear(&self, area: &Area) -> bool {
        let to = |v: f64| (v * self.scale).round() as i32;
        self.tops.contains(&window_at(to(area.x + area.w / 2.0), to(area.y + area.h / 2.0)))
    }
}

/// A point in logical units and, for what is near it (GET /near), how far that reaches, for how long it may be read
/// (controls::budget_of; without a budget as 0.2.0 read it, controls::MOST in READ) and, for a reach that covers the
/// screen, the windows read whole (their handles: the focused window, then its app's open menus and popups).
type Asked = (i32, i32, Option<(i32, Option<Duration>, Option<Vec<isize>>)>);

/// The answer to one question; empty when nothing is read there. What is near a point is read for no longer than its
/// budget, over controls::most of them at most, and what was read by then is given (PARTIAL where some were left);
/// without a budget only all of it, as in 0.2.0.
fn answer(uia: &Uia, (x, y, reach): Asked) -> Value {
    let (t0, s) = (monotonic(), scale());
    let budget = reach.as_ref().and_then(|(_, budget, _)| *budget);
    let until = Instant::now() + budget.unwrap_or(READ);
    let (px, py) = ((x as f64 * s).round() as i32, (y as f64 * s).round() as i32);
    let ms = || (monotonic() - t0) * 1000.0;
    let pointed = || unsafe { uia.it.ElementFromPointBuildCache(POINT { x: px, y: py }, &uia.wanted) }.ok();
    let (w, h) = logical();
    let how = |reach: i32| Reading { reach: reach as f64, until, most: budget.map_or(MOST, most),
                                     screen: Area { x: 0.0, y: 0.0, w, h } };
    let said = |(found, all): (Vec<Control>, bool)| match (all, budget) {
        (false, None) => near_json(&[], ms(), false),
        _ => near_json(&found, ms(), !all),
    };
    match reach {
        Some((reach, _, Some(whole))) => {
            let tops: Vec<HWND> = whole.into_iter().map(|h| HWND(h as *mut core::ffi::c_void)).collect();
            let read: Vec<IUIAutomationElement> = tops.iter()
                .filter_map(|&top| unsafe { uia.it.ElementFromHandleBuildCache(top, &uia.wanted) }.ok()).collect();
            let tree = Window { uia, tops, scale: s };
            said(in_whole(&tree, read, &how(reach)))
        }
        Some((reach, _, None)) => {
            let tree = Window { uia, tops: vec![window_at(px, py)], scale: s };
            said(pointed().map_or((Vec::new(), true), |at| near(&tree, at, (x as f64, y as f64), &how(reach))))
        }
        None => {
            let tree = Window { uia, tops: vec![window_at(px, py)], scale: s };
            let found = pointed().map_or(Vec::new(), |at| path(&tree, at, (x as f64, y as f64), until));
            path_json(&found, ms())
        }
    }
}

/// The roles that act on their own, as the Mac's `acting`.
const ACTING: &[&str] = &[role::BUTTON, role::MENU_ITEM, role::LINK, "check box", "radio button", "combo box", "entry",
                          "list item", "page tab", "tree item", "table cell", "column header", "slider", "spin button"];

/// A pattern as the last reading found it: its calls go to the app, finding it does not, so an action takes few calls
/// of CALL_MS. None where the control does not have it.
fn cached<T: Interface>(el: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Option<T> {
    unsafe { el.GetCachedPatternAs(id) }.ok()
}

fn yes(b: windows::core::Result<windows::core::BOOL>) -> bool {
    b.map_or(false, |b| b.as_bool())
}

fn clip(s: &str, longest: usize) -> String {
    s.chars().take(longest).collect()
}

/// Text with its line ends as \n: an edit control may give back others than it was given.
fn lines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// [x, y, w, h] in logical units; None for a control without a size.
fn frame(r: &RECT, scale: f64) -> Option<[i32; 4]> {
    let l = |v: i32| (v as f64 / scale).round() as i32;
    (r.right > r.left && r.bottom > r.top).then(|| [l(r.left), l(r.top), l(r.right - r.left), l(r.bottom - r.top)])
}

/// The controls of the windows in front (handles: the focused one, then its app's open menus and popups), breadth
/// first: the ones that act or say something, each with a ref that stays good until the next reading. Once the time
/// is up no more children are asked for, but what was read by then is given. Disabled ones are kept, as on a Mac.
/// The actions are named after UI Automation's patterns, not AX's: press does invoke, toggle, expand or select.
fn elements(uia: &Uia, tops: Vec<isize>) -> (Vec<Value>, HashMap<String, IUIAutomationElement>) {
    let (s, until) = (scale(), Instant::now() + ELEMENTS_READ);
    let mut queue: VecDeque<IUIAutomationElement> = tops.into_iter().take_while(|_| Instant::now() < until)
        .filter_map(|h| unsafe { uia.it.ElementFromHandleBuildCache(HWND(h as *mut core::ffi::c_void), &uia.full) }.ok())
        .collect();
    let (mut out, mut found, mut open) = (Vec::new(), HashMap::new(), true);
    while out.len() < ELEMENTS {
        let Some(el) = queue.pop_front() else { break };
        open = open && Instant::now() < until;
        if open {                                   // first, as a wrapper without a size may hold controls
            match unsafe { el.FindAllBuildCache(TreeScope_Children, &uia.every, &uia.full) } {
                Ok(all) => {
                    let count = unsafe { all.Length() }.unwrap_or(0);
                    queue.extend((0..count).filter_map(|i| unsafe { all.GetElement(i) }.ok()));
                }
                Err(e) => open = e.code().0 as u32 != UIA_E_TIMEOUT,
            }
        }
        let r = unsafe { el.CachedBoundingRectangle() }.unwrap_or_default();
        let Some(area) = frame(&r, s) else { continue };
        if yes(unsafe { el.CachedIsOffscreen() }) {
            continue;
        }
        let role = unsafe { el.CachedControlType() }.map_or(role::PANEL, named);
        let label = unsafe { el.CachedName() }.map_or(String::new(), |n| clip(&String::from_utf16_lossy(&n), LONGEST));
        let invoke = cached::<IUIAutomationInvokePattern>(&el, UIA_InvokePatternId);
        let toggle = cached::<IUIAutomationTogglePattern>(&el, UIA_TogglePatternId);
        let item = cached::<IUIAutomationSelectionItemPattern>(&el, UIA_SelectionItemPatternId);
        let text = cached::<IUIAutomationValuePattern>(&el, UIA_ValuePatternId);
        let folds = cached::<IUIAutomationExpandCollapsePattern>(&el, UIA_ExpandCollapsePatternId)
            .is_some_and(|p| unsafe { p.CachedExpandCollapseState() }.ok() != Some(ExpandCollapseState_LeafNode));
        // One that cannot be told from a password field is taken for one.
        let secret = unsafe { el.CachedIsPassword() }.map_or(true, |b| b.as_bool());
        let value = text.as_ref().filter(|_| !secret).and_then(|p| unsafe { p.CachedValue() }.ok())
            .map_or(String::new(), |v| clip(&String::from_utf16_lossy(&v), LONGEST));
        let writes = text.is_some_and(|p| !yes(unsafe { p.CachedIsReadOnly() }));
        let actions: Vec<&str> = [(invoke.is_some(), "invoke"), (toggle.is_some(), "toggle"), (item.is_some(), "select"),
                                  (writes, "set_value"), (folds, "expand")]
            .into_iter().filter(|a| a.0).map(|a| a.1).collect();
        if !ACTING.contains(&role) && actions.is_empty() && label.is_empty() && (role != "label" || value.is_empty()) {
            continue;
        }
        let selected = item.is_some_and(|p| yes(unsafe { p.CachedIsSelected() }))
            || toggle.is_some_and(|p| unsafe { p.CachedToggleState() }.ok() == Some(ToggleState_On));
        let name = format!("e{}", out.len() + 1);
        out.push(json!({"ref": name, "role": role, "label": label, "value": value, "frame": area, "actions": actions,
                        "selected": selected}));
        found.insert(name, el);
    }
    (out, found)
}

fn failed(what: &str, name: &str, e: &windows::core::Error) -> Error {
    Error::Unable(match e.code().0 as u32 {
        UIA_E_TIMEOUT => format!("{what} {name} got no answer in time: it may have gone through, look before trying again"),
        UIA_E_ELEMENTNOTAVAILABLE => format!("{what} {name} failed: it is no longer there"),
        UIA_E_ELEMENTNOTENABLED => format!("{what} {name} failed: it is disabled"),
        code => format!("{what} {name} failed (0x{code:08x})"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Toggle,
    Expand,
    Select,
}

/// What stands for a press on a control without Invoke, by what a click on such a control does.
fn steps(kind: UIA_CONTROLTYPE_ID) -> [Step; 3] {
    #[allow(non_upper_case_globals)]
    match kind {
        UIA_ComboBoxControlTypeId | UIA_MenuItemControlTypeId | UIA_SplitButtonControlTypeId =>
            [Step::Expand, Step::Toggle, Step::Select],
        UIA_RadioButtonControlTypeId | UIA_TabItemControlTypeId | UIA_ListItemControlTypeId | UIA_DataItemControlTypeId
        | UIA_TreeItemControlTypeId => [Step::Select, Step::Toggle, Step::Expand],
        _ => [Step::Toggle, Step::Expand, Step::Select],
    }
}

/// Opens what is closed and closes what is open, as a click does; None for a leaf, which has nothing to open.
fn fold(p: IUIAutomationExpandCollapsePattern) -> Option<windows::core::Result<()>> {
    match unsafe { p.CurrentExpandCollapseState() } {
        Ok(state) if state == ExpandCollapseState_LeafNode => None,
        Ok(state) if state == ExpandCollapseState_Expanded => Some(unsafe { p.Collapse() }),
        Ok(_) => Some(unsafe { p.Expand() }),
        Err(e) => Some(Err(e)),
    }
}

/// Invoke, or what stands for it. An app that opens a dialog within the call may not answer before it is closed:
/// CALL_MS is there to end the call then, and the error says that it may have gone through.
fn press(name: &str, el: &IUIAutomationElement) -> Result<(), Error> {
    if let Some(p) = cached::<IUIAutomationInvokePattern>(el, UIA_InvokePatternId) {
        return unsafe { p.Invoke() }.map_err(|e| failed("pressing", name, &e));
    }
    for step in steps(unsafe { el.CachedControlType() }.unwrap_or(UIA_CustomControlTypeId)) {
        let tried = match step {
            Step::Toggle => cached::<IUIAutomationTogglePattern>(el, UIA_TogglePatternId).map(|p| unsafe { p.Toggle() }),
            Step::Expand => cached::<IUIAutomationExpandCollapsePattern>(el, UIA_ExpandCollapsePatternId).and_then(fold),
            Step::Select => cached::<IUIAutomationSelectionItemPattern>(el, UIA_SelectionItemPatternId)
                .map(|p| unsafe { p.Select() }),
        };
        if let Some(done) = tried {
            return done.map_err(|e| failed("pressing", name, &e));
        }
    }
    Err(Error::Unable(format!("{name} cannot be pressed: click where it is")))
}

/// Selects, or else presses, as on a Mac; but not after a selection that may have gone through, as a press on what
/// is selected may open it.
fn select(name: &str, el: &IUIAutomationElement) -> Result<(), Error> {
    if let Some(p) = cached::<IUIAutomationSelectionItemPattern>(el, UIA_SelectionItemPatternId) {
        match unsafe { p.Select() } {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.code().0 as u32, UIA_E_TIMEOUT | UIA_E_ELEMENTNOTAVAILABLE) =>
                return Err(failed("selecting", name, &e)),
            Err(_) => {}
        }
    }
    press(name, el)
}

fn mismatch(name: &str, actual: &str) -> String {
    format!("setting the value of {name} was accepted, but it reads back as {:?} ({} characters)", clip(actual, SHOWN),
            actual.chars().count())
}

/// Sets a control's value and reads it back, as some apps report success and leave the value as it was. One that
/// cannot be read counts as set, and a password field is not read at all. A field that rewrites its input (a phone
/// number, a length limit) fails, with what it holds in the error.
fn set_value(name: &str, el: &IUIAutomationElement, value: &str) -> Result<(), Error> {
    let Some(p) = cached::<IUIAutomationValuePattern>(el, UIA_ValuePatternId) else {
        return Err(Error::Unable(format!("{name} takes no value: click it and type")));
    };
    if yes(unsafe { p.CurrentIsReadOnly() }) {
        return Err(Error::Unable(format!("{name} is read-only")));
    }
    unsafe { p.SetValue(&BSTR::from(value)) }.map_err(|e| failed("setting the value of", name, &e))?;
    if unsafe { el.CurrentIsPassword() }.map_or(true, |b| b.as_bool()) {
        return Ok(());
    }
    let (expected, until) = (lines(value), Instant::now() + VERIFY);
    while let Ok(actual) = unsafe { p.CurrentValue() } {
        let actual = lines(&String::from_utf16_lossy(&actual));
        if actual == expected {
            break;
        }
        if Instant::now() >= until {
            return Err(Error::Unable(mismatch(name, &actual)));
        }
        std::thread::sleep(VERIFY_STEP);
    }
    Ok(())
}

enum Act {
    Press,
    Select,
    SetValue(String),
}

fn act(uia: &Uia, name: &str, what: Act) -> Result<(), Error> {
    let Some(el) = uia.refs.get(name) else {
        return Err(Error::Unable(format!("no element {name} in the last observation")));
    };
    match what {
        Act::Press => press(name, el),
        Act::Select => select(name, el),
        Act::SetValue(value) => set_value(name, el, &value),
    }
}

enum Request {
    Ask(Asked, SyncSender<Value>),
    Elements(Vec<isize>, SyncSender<Vec<Value>>),
    Act(String, Act, SyncSender<Result<(), Error>>),
}

pub struct Controls {
    asks: Mutex<Sender<Request>>,
    busy: Arc<AtomicBool>,
    met: AtomicIsize,               // the window that was in front the last time
}

impl Controls {
    /// None where there is no UI Automation.
    pub fn new() -> Option<Controls> {
        let (asks, asked) = channel::<Request>();
        let (up, started) = sync_channel(1);
        let busy = Arc::new(AtomicBool::new(false));
        let done = busy.clone();
        std::thread::spawn(move || {
            let made = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                Uia::new()
            };
            let _ = up.send(made.is_ok());
            match made {
                Ok(mut uia) => for request in asked {
                    match request {
                        Request::Ask(what, to) => {
                            let said = answer(&uia, what);
                            done.store(false, Ordering::Release);
                            let _ = to.send(said);
                        }
                        Request::Elements(tops, to) => {
                            let (said, found) = elements(&uia, tops);
                            uia.refs = found;
                            done.store(false, Ordering::Release);
                            if to.send(said).is_err() {
                                uia.refs.clear();           // no one saw them: the caller had stopped waiting
                            }
                        }
                        Request::Act(name, what, to) => {
                            let said = act(&uia, &name, what);
                            done.store(false, Ordering::Release);
                            let _ = to.send(said);
                        }
                    }
                },
                Err(e) => crate::place::log(&format!("no UI Automation, so no control is read: {e}")),
            }
        });
        started.recv_timeout(START).unwrap_or(false).then(|| Controls { asks: Mutex::new(asks), busy, met: AtomicIsize::new(0) })
    }

    fn ask(&self, what: Asked) -> Value {
        let none = if what.2.is_some() { near_json(&[], 0.0, false) } else { path_json(&[], 0.0) };
        if self.busy.swap(true, Ordering::Acquire) {
            return none;                    // still with an app that does not answer
        }
        let wait = match &what.2 {
            Some((_, Some(budget), _)) => *budget + (WAIT - READ),
            _ => WAIT,
        };
        let (to, said) = sync_channel(1);
        let _ = self.asks.lock().unwrap().send(Request::Ask(what, to));
        said.recv_timeout(wait).unwrap_or(none)
    }

    /// The window in front, asked for its controls as it comes there, its answer not waited for: a browser makes them
    /// only once someone asks, and would have none to read at the first click.
    pub fn meet(&self) {
        let (window, mut r) = unsafe { (GetForegroundWindow(), RECT::default()) };
        if window.0 as isize == self.met.load(Ordering::Relaxed) || unsafe { GetWindowRect(window, &mut r) }.is_err() {
            return;
        }
        let (w, h, s) = (r.right - r.left, r.bottom - r.top, scale());
        let on = |&(x, y): &(i32, i32)| window_at(r.left + w * x / 4, r.top + h * y / 4) == window;    // not under another
        let Some((x, y)) = [(2, 2), (1, 2), (1, 3), (2, 3), (3, 3), (2, 1)].into_iter().find(on) else { return };
        if !self.busy.swap(true, Ordering::Acquire) {
            self.met.store(window.0 as isize, Ordering::Relaxed);
            let l = |v: i32| (v as f64 / s) as i32;
            let _ = self.asks.lock().unwrap().send(Request::Ask((l(r.left + w * x / 4), l(r.top + h * y / 4), None), sync_channel(1).0));
        }
    }

    /// GET /element's answer: the controls at a point, the deepest first, up to their window.
    pub fn at(&self, x: i32, y: i32) -> Value {
        self.ask((x, y, None))
    }

    /// GET /near's answer: what bears a name within `reach` of a point, read for no longer than `budget` (without one,
    /// as 0.2.0 read it); with `whole`, all that bears a name in those windows (handles: the focused window, then its
    /// app's open menus and popups).
    pub fn near(&self, x: i32, y: i32, reach: i32, budget: Option<Duration>, whole: Option<Vec<isize>>) -> Value {
        self.ask((x, y, Some((reach, budget, whole))))
    }

    /// Hands a request over, waiting GRACE for what is read already: a window just come to the front is being met.
    fn begin(&self, request: Request) -> bool {
        let until = Instant::now() + GRACE;
        while self.busy.swap(true, Ordering::Acquire) {
            if Instant::now() >= until {
                return false;               // still with an app that does not answer
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.asks.lock().unwrap().send(request).is_ok()
    }

    /// The controls of these windows, each with a ref that stays good until the next reading of them.
    pub fn elements(&self, tops: Vec<isize>) -> Vec<Value> {
        let (to, said) = sync_channel(1);
        if !self.begin(Request::Elements(tops, to)) {
            return Vec::new();
        }
        said.recv_timeout(WAIT).unwrap_or_default()
    }

    fn act(&self, name: String, what: Act) -> Result<(), Error> {
        let (to, said) = sync_channel(1);
        if !self.begin(Request::Act(name, what, to)) {
            return unable("UI Automation is still with an app that does not answer");
        }
        said.recv_timeout(ACTION_WAIT)
            .unwrap_or_else(|_| unable("the app did not answer in time: it may have gone through, look before trying again"))
    }

    pub fn press(&self, name: String) -> Result<(), Error> {
        self.act(name, Act::Press)
    }

    pub fn select(&self, name: String) -> Result<(), Error> {
        self.act(name, Act::Select)
    }

    pub fn set_value(&self, name: String, value: String) -> Result<(), Error> {
        self.act(name, Act::SetValue(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mismatch_shows_the_start_of_the_value() {
        let said = mismatch("e3", &"中".repeat(100));
        assert!(said.contains("(100 characters)"));
        assert!(said.contains(&"中".repeat(SHOWN)));
        assert!(!said.contains(&"中".repeat(SHOWN + 1)));
    }

    #[test]
    fn line_ends_are_one() {
        assert_eq!(lines("a\r\nb\rc\nd"), "a\nb\nc\nd");
    }

    #[test]
    fn frames_are_logical() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        assert_eq!(frame(&r(150, 300, 450, 360), 1.5), Some([100, 200, 200, 40]));
        assert_eq!(frame(&r(-200, 0, -100, 50), 2.0), Some([-100, 0, 50, 25]));
        assert_eq!(frame(&r(10, 10, 10, 20), 1.0), None);
    }

    #[test]
    fn a_press_does_what_a_click_would() {
        assert_eq!(steps(UIA_CheckBoxControlTypeId)[0], Step::Toggle);
        assert_eq!(steps(UIA_ComboBoxControlTypeId)[0], Step::Expand);
        assert_eq!(steps(UIA_TabItemControlTypeId)[0], Step::Select);
        assert_eq!(steps(UIA_TreeItemControlTypeId)[0], Step::Select);
    }
}
