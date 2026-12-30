//! Keyboard focus on Wayland. The accessibility bus can identify a window and its focused field even
//! when the compositor gives us no window coordinates. Don't guess from a title or a partial tree.
use super::{
    activation::{Session, Window, AMBIGUOUS, CHANGED},
    bus, real, registry,
    state::*,
    Access, Atspi, Dbus, Node, ACC, EDITABLE_TEXT, OBJECTS, TEXT, TIMEOUT,
};
use kalino_agent_core::{
    controls,
    wire::{input_uncertain, unable, Error},
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

const ACTIVE: u64 = 1 << 1;
const DEFUNCT: u64 = 1 << 6;
const FOCUSED: u64 = 1 << 12;
const MULTI_LINE: u64 = 1 << 17;
const STALE: u64 = 1 << 27;
const READ_ONLY: u64 = 1 << 43;
const WINDOW: u64 = ACTIVE | VISIBLE | SHOWING;
const FIELD: u64 = FOCUSED | EDITABLE | ENABLED | SENSITIVE | VISIBLE | SHOWING;
const ROLE_PASSWORD_TEXT: u32 = 40;
const ROLE_UNKNOWN: u32 = 67;
const MAX_KEY_TARGETS: usize = 8;

pub(super) type Probe<T> = Result<T, &'static str>;

#[derive(Clone, Copy)]
enum FocusSource {
    Collection,
    Tree,
}

/// A target discovered on the accessibility bus. Pin the connection too: a
/// replacement bus could reuse the same object paths for another application.
#[derive(Clone)]
pub(crate) struct Focus {
    window: Window,
    field: Node,
    source: FocusSource,
    toolkit: Toolkit,
    strict: bool,
}

impl Focus {
    /// Don't follow focus to another field during a run, even in the same window.
    fn check(&self) -> Probe<u64> {
        let state = self.inspect(self.strict)?;
        self.check_unique()?;
        Ok(state)
    }

    // Recheck the same source without discovery retries. A stale FOCUSED bit on
    // the original node cannot tell us that a second field took the keyboard.
    fn check_unique(&self) -> Probe<()> {
        let dbus = Dbus(&self.window.session.conn);
        let top = &self.window.top;
        let current = match self.source {
            FocusSource::Collection => dbus.matches(top).map_err(|_| "cannot recheck focus")?,
            FocusSource::Tree => dbus.tree_focus(top, Instant::now() + TIMEOUT * 3)?,
        };
        same_focus(std::slice::from_ref(&self.field), &current, |n| n)?;
        self.window.check()
    }

    fn inspect(&self, require_attributes: bool) -> Probe<u64> {
        let dbus = Dbus(&self.window.session.conn);
        self.window.check()?;
        let control = dbus.on(&self.field, ACC).map_err(|_| "cannot inspect focused control")?;
        // GTK 4 returns "text box" even for GtkPasswordEntry. The numeric role
        // still identifies it. Do not use the field's label or value as a hint.
        let number: u32 = control.call("GetRole", &()).map_err(|_| "cannot read field role")?;
        let role = dbus.role(&self.field).map_err(|_| "cannot read field role")?;
        let attributes: zbus::Result<HashMap<String, String>> = control.call("GetAttributes", &());
        if require_attributes && attributes.is_err() {
            return Err("cannot check field attributes");
        }
        let state = dbus.states(&self.field).map_err(|_| "cannot recheck field")?;
        if !active(dbus.states(&self.window.top).map_err(|_| "cannot recheck active window")?) {
            return Err("window_changed: active window changed during typing");
        }
        self.window.check()?;
        check_field(number, &role, attributes.as_ref().ok(), state, self.toolkit, self.strict)?;
        Ok(state)
    }

    fn position(&self) -> Probe<(i32, i32)> {
        // Reject a protected field before even asking about its length or caret.
        self.check()?;
        let dbus = Dbus(&self.window.session.conn);
        let info = dbus.on(&self.field, TEXT).map_err(|_| "cannot inspect text field")?;
        let count = info.get_property("CharacterCount").map_err(|_| "cannot read character count")?;
        let caret = info.get_property("CaretOffset").map_err(|_| "cannot read caret offset")?;
        let selections = info.call("GetNSelections", &()).map_err(|_| "cannot check selection")?;
        if !active(dbus.states(&self.window.top).map_err(|_| "cannot recheck active window")?) {
            return Err("window_changed: focus changed during insertion check");
        }
        validate(
            dbus.states(&self.field).map_err(|_| "cannot recheck field")?,
            self.toolkit,
            caret,
            count,
            selections,
        )?;
        self.check_unique()?;
        Ok((caret, count))
    }

    pub(crate) fn check_keys(&self) -> Result<(), Error> {
        self.check().map(|_| ()).map_err(input_error)
    }

    fn multiline_count(&self) -> Option<i32> {
        let dbus = Dbus(&self.window.session.conn);
        let state = dbus.states(&self.field).ok()?;
        if state & (MULTI_LINE | EDITABLE) != (MULTI_LINE | EDITABLE) {
            return None;
        }
        dbus.on(&self.field, TEXT).ok()?.get_property("CharacterCount").ok()
    }

    /// An EIS frame is no acknowledgement that a browser processed Tab or
    /// Return. Before typing a suffix, wait for a focus change or evidence
    /// that the current multiline editor consumed the character itself.
    fn wait_for_navigation(&self, before: Option<i32>) -> Result<(), Error> {
        let dbus = Dbus(&self.window.session.conn);
        let until = Instant::now() + TIMEOUT;
        while Instant::now() < until {
            self.window.check().map_err(input_error)?;
            let state = dbus.states(&self.field).map_err(|_| input_error("cannot verify navigation"))?;
            let after = before.and_then(|_| self.multiline_count());
            if navigation_confirmed(state, before, after) {
                return if state & FOCUSED == 0 { Ok(()) } else { self.check_keys() };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        unable("could not confirm Tab or Return before typing more text")
    }
}

/// A browser can keep the page focused while its address bar takes keys.
/// In compatibility mode only, let the compositor route ordinary keys if
/// every reported candidate is safe. Never pick one for direct insertion.
pub(crate) struct KeyFocus(Vec<Focus>);

impl KeyFocus {
    /// Only upgrade ordinary keys to bulk insertion on the same pinned field.
    /// If the interface is absent, direct keys retain all their normal checks.
    pub(crate) fn bulk_target(&self) -> Option<Insertion> {
        let [field] = self.0.as_slice() else { return None };
        field.clone().insertion().ok().filter(Insertion::editable_text)
    }

    /// Only consecutive actions need a handoff. For a later command the
    /// caller discovers the current focus afresh, including in a new window.
    pub(crate) fn recent(sent: Instant) -> bool {
        sent.elapsed() < TIMEOUT
    }

    fn single(mut self) -> Probe<Focus> {
        if self.0.len() != 1 {
            return Err("expected one focused control");
        }
        Ok(self.0.remove(0))
    }

    pub(crate) fn check_keys(&self) -> Result<(), Error> {
        if let [focus] = self.0.as_slice() {
            return focus.check_keys();
        }
        let Some(first) = self.0.first() else { return unable("no focused control") };
        let current = Dbus(&first.window.session.conn)
            .matches(&first.window.top)
            .map_err(|_| input_error("cannot recheck focus"))?;
        check_candidates(&self.0, &current, |t| &t.field, |t| t.inspect(true)).map_err(input_error)
    }

    pub(crate) fn multiline_count(&self) -> Option<i32> {
        let [field] = self.0.as_slice() else { return None };
        field.multiline_count()
    }

    pub(crate) fn wait_for_navigation(&self, before: Option<i32>) -> Result<(), Error> {
        let [field] = self.0.as_slice() else {
            return unable("cannot confirm navigation with multiple focused controls");
        };
        field.wait_for_navigation(before)
    }
}

fn navigation_confirmed(state: u64, before: Option<i32>, after: Option<i32>) -> bool {
    state & FOCUSED == 0 || (state & MULTI_LINE != 0 && matches!((before, after), (Some(a), Some(b)) if a != b))
}

fn same_focus<T>(pinned: &[T], current: &[Node], node: impl Fn(&T) -> &Node) -> Probe<()> {
    if current.len() != pinned.len() || pinned.iter().any(|t| !current.contains(node(t))) {
        return Err("window_changed: focused controls changed");
    }
    Ok(())
}

/// Compare the complete set before inspecting each member. A protected
/// candidate must veto the operation even if we already saw a writable one.
fn check_candidates<T>(
    pinned: &[T],
    current: &[Node],
    node: impl Fn(&T) -> &Node,
    inspect: impl Fn(&T) -> Probe<u64>,
) -> Probe<()> {
    same_focus(pinned, current, node)?;
    let mut editable = false;
    for target in pinned {
        let state = inspect(target)?;
        if state & (SHOWING | VISIBLE) != (SHOWING | VISIBLE) {
            return Err("cannot confirm visibility of all focused controls");
        }
        editable |= state & EDITABLE != 0;
    }
    if !editable {
        return Err("multiple focused controls without a text field");
    }
    Ok(())
}

pub(crate) struct Insertion {
    pub(crate) focus: Focus,
    caret: i32,
    count: i32,
    editable_text: bool,
}

impl Insertion {
    pub(crate) fn editable_text(&self) -> bool {
        self.editable_text
    }

    fn confirmed_position(&self, text: &str, keys: bool) -> Option<(i32, i32)> {
        let info = Dbus(&self.focus.window.session.conn).on(&self.focus.field, TEXT).ok()?;
        let count = confirmed(self.count, text, keys, || info.get_property("CharacterCount").ok())?;
        self.focus.position().ok().filter(|&(_, current)| current == count)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Toolkit {
    Gtk4,
    Qt,
    Other,
}

fn strict_input() -> bool {
    std::env::var("KALINO_WAYLAND_STRICT_INPUT").as_deref() == Ok("1")
}

fn protected(attributes: &HashMap<String, String>) -> bool {
    attributes.iter().any(|(name, value)| {
        let matches = |s: &str| value.trim().eq_ignore_ascii_case(s);
        match name.to_ascii_lowercase().as_str() {
            "text-input-type" | "input-type" | "html-type" | "type" => matches("password"),
            "input-purpose" | "text-input-purpose" => matches("password") || matches("pin"),
            "password" | "secure" | "protected" => matches("true") || matches("1"),
            "autocomplete" | "html-autocomplete" => value.split_ascii_whitespace().any(|s| {
                matches!(s.to_ascii_lowercase().as_str(), "current-password" | "new-password" | "one-time-code")
            }),
            _ => false,
        }
    })
}

fn check_field(
    number: u32,
    role: &str,
    attributes: Option<&HashMap<String, String>>,
    state: u64,
    toolkit: Toolkit,
    strict: bool,
) -> Probe<()> {
    if state & (STALE | DEFUNCT | FOCUSED) != FOCUSED {
        return Err("window_changed: field lost focus");
    }
    if matches!(number, 0 | ROLE_PASSWORD_TEXT | ROLE_UNKNOWN)
        || role.is_empty()
        || role.eq_ignore_ascii_case("unknown")
        || controls::secret(role)
        || attributes.is_some_and(protected)
    {
        return Err("protected or unknown field");
    }
    if strict {
        writable(state, toolkit)?;
        // A GtkEntry with visibility=false can expose exactly the same metadata
        // as a plain entry. GtkTextView reports MULTI_LINE and is distinct.
        if toolkit == Toolkit::Gtk4 && state & MULTI_LINE == 0 {
            return Err("strict input: GTK 4 cannot confirm whether this field hides characters");
        }
    }
    Ok(())
}

/// Advisory only. Applications can opt in independently of the desktop setting.
fn enabled() -> Option<bool> {
    let session = zbus::blocking::connection::Builder::session().ok()?.method_timeout(TIMEOUT).build().ok()?;
    let status = zbus::blocking::Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status").ok()?;
    status.get_property("IsEnabled").ok()
}

fn id(window: &Node) -> String {
    format!("{}{}", window.0, window.1)
}

fn active(state: u64) -> bool {
    state & (WINDOW | DEFUNCT | STALE) == WINDOW
}

/// A partial reading cannot establish which windows are active.
fn active_windows(
    children: impl Fn(&Node) -> Option<Vec<Node>>,
    states: impl Fn(&Node) -> Option<u64>,
) -> Option<Vec<(Node, Node)>> {
    let until = Instant::now() + TIMEOUT;
    let apps = children(&registry())?;
    let mut left = OBJECTS.checked_sub(apps.len())?;
    let mut found = Vec::new();
    for app in apps {
        if !real(&app) || Instant::now() >= until {
            return None;
        }
        let windows = children(&app)?;
        left = left.checked_sub(windows.len())?;
        for window in windows {
            if !real(&window) || Instant::now() >= until {
                return None;
            }
            if active(states(&window)?) {
                if window.0 != app.0 || found.iter().any(|(_, w)| w == &window) {
                    return None;
                }
                found.push((app.clone(), window));
            }
        }
    }
    (Instant::now() < until).then_some(found)
}

impl Dbus<'_> {
    /// Fetch one extra match to detect truncation. Never authorize keys from
    /// an incomplete set of controls.
    fn matches(&self, window: &Node) -> zbus::Result<Vec<Node>> {
        let all = 1i32; // ATSPI_Collection_MATCH_ALL
        let rule = (
            vec![FOCUSED as i32, 0],
            all,
            HashMap::<String, String>::new(),
            all,
            vec![0i32; 4],
            all,
            Vec::<String>::new(),
            all,
            false,
        );
        self.on(window, "org.a11y.atspi.Collection")?
            .call("GetMatches", &(rule, 1u32, MAX_KEY_TARGETS as i32 + 1, true))
    }

    fn focused_fields(&self, window: &Node, direct: bool) -> Probe<Option<(FocusSource, Vec<Node>)>> {
        let until = Instant::now() + TIMEOUT * 3;
        // A browser can initially publish only its frame. Asking about embedded
        // documents (GetRelationSet) may populate the tree asynchronously. Still
        // query the whole window since the address bar can also have focus.
        match self.matches(window) {
            Ok(nodes) if !nodes.is_empty() => {
                return candidates(window, nodes, direct).map(|v| Some((FocusSource::Collection, v)))
            }
            Ok(_) if self.embeds(window).is_ok() => {
                let field = loaded_focus(|| {
                    std::thread::sleep(Duration::from_millis(10));
                    if Instant::now() >= until {
                        return Err("focus query timed out");
                    }
                    let nodes = self.matches(window).map_err(|_| "cannot recheck focus")?;
                    if nodes.is_empty() {
                        return Ok(None);
                    }
                    let fields = candidates(window, nodes, direct)?;
                    for field in &fields {
                        let state = self.states(field).map_err(|_| "cannot read focus state")?;
                        // A bridge can briefly return an already defunct placeholder.
                        if state & DEFUNCT != 0 {
                            return Ok(None);
                        }
                        if state & (FOCUSED | STALE) != FOCUSED {
                            return Err("window_changed: field lost focus during discovery");
                        }
                    }
                    Ok(Some(fields))
                })?;
                if let Some(fields) = field {
                    return Ok(Some((FocusSource::Collection, fields)));
                }
            }
            Err(ref e) if super::timed_out(e) => return Err("focus query timed out"),
            _ => (),
        }
        // Some toolkits have no Collection support or return an empty list. Only
        // trust the fallback when we can examine the entire visible tree.
        let found = self.tree_focus(window, until)?;
        if found.is_empty() {
            return Ok(None);
        }
        candidates(window, found, false).map(|v| Some((FocusSource::Tree, v)))
    }

    fn tree_focus(&self, window: &Node, until: Instant) -> Probe<Vec<Node>> {
        let mut pending = vec![window.clone()];
        let mut found = Vec::new();
        let mut left = OBJECTS;
        while let Some(n) = pending.pop() {
            if !real(&n) {
                return Err("focus tree is incomplete");
            }
            if n.0 != window.0 {
                return Err("focus tree crosses application boundaries");
            }
            if Instant::now() >= until {
                return Err("focus tree timed out");
            }
            left = left.checked_sub(1).ok_or("focus tree too large")?;
            let state = self.states(&n).map_err(|_| "cannot read focus state")?;
            if state & SHOWING == 0 {
                continue;
            }
            if state & FOCUSED != 0 {
                found.push(n.clone());
                if found.len() == 2 {
                    break;
                }
            }
            let held = self.children(&n).map_err(|_| "cannot read focus tree")?;
            if held.len() > left - pending.len() {
                return Err("focus tree too large");
            }
            pending.extend(held);
        }
        if Instant::now() >= until {
            return Err("focus tree timed out");
        }
        Ok(found)
    }
}

impl Session {
    fn current(self: &Arc<Self>) -> Probe<(Node, Window)> {
        let dbus = Dbus(&self.conn);
        let revision = self.revision();
        let windows = active_windows(|n| dbus.children(n).ok(), |n| dbus.states(n).ok())
            .ok_or("incomplete active window list")?;
        self.choose(revision, windows)
    }

    /// Never use a caller-supplied window identifier as a D-Bus address.
    fn focus(self: &Arc<Self>, window: Option<&str>, direct: bool) -> Probe<Option<KeyFocus>> {
        let (app, current) = self.current()?;
        let top = &current.top;
        let dbus = Dbus(&self.conn);
        if window.is_some_and(|expected| id(top) != expected) {
            return Err("window_changed: focus changed before typing");
        }
        let strict = strict_input();
        let Some((source, fields)) = dbus.focused_fields(top, direct && !strict)? else {
            current.check()?;
            return Ok(None);
        };
        let application = dbus.on(&app, "org.a11y.atspi.Application").map_err(|_| "cannot inspect application")?;
        let name: String = application.get_property("ToolkitName").map_err(|_| "cannot identify toolkit")?;
        let toolkit = if name.eq_ignore_ascii_case("gtk") {
            match application.get_property::<String>("Version") {
                Ok(v) if v.starts_with("4.") => Toolkit::Gtk4,
                Ok(v) if v.starts_with("3.") || v.starts_with("2.") => Toolkit::Other,
                _ if strict => return Err("strict input: cannot identify GTK version"),
                _ => Toolkit::Other,
            }
        } else if name.eq_ignore_ascii_case("qt") {
            Toolkit::Qt
        } else if strict && name.trim().is_empty() {
            return Err("strict input: cannot identify toolkit");
        } else {
            Toolkit::Other
        };
        current.check()?;
        let targets =
            fields.into_iter().map(|field| Focus { window: current.clone(), field, source, toolkit, strict }).collect();
        Ok(Some(KeyFocus(targets)))
    }

    fn insertion(self: &Arc<Self>, window: Option<&str>) -> Probe<Insertion> {
        let targets = self.focus(window, false)?.ok_or("no focused control reported")?;
        targets.single()?.insertion()
    }
}

impl Focus {
    fn insertion(self) -> Probe<Insertion> {
        let focus = self;
        let interfaces =
            Dbus(&focus.window.session.conn).interfaces(&focus.field).map_err(|_| "cannot inspect field interfaces")?;
        let editable_text = interfaces.iter().any(|i| i == EDITABLE_TEXT);
        let (caret, count) = focus.position()?;
        Ok(Insertion { focus, caret, count, editable_text })
    }
}

/// Only poll during initial discovery. Once we see a live candidate, a
/// disappearing or different control is a focus change, never a retry.
fn loaded_focus<T: PartialEq>(mut query: impl FnMut() -> Probe<Option<T>>) -> Probe<Option<T>> {
    for _ in 0..4 {
        if let Some(field) = query()? {
            return match query()? {
                Some(again) if again == field => Ok(Some(field)),
                _ => Err("window_changed: field changed during discovery"),
            };
        }
    }
    Ok(None)
}

fn candidates(window: &Node, nodes: Vec<Node>, direct: bool) -> Probe<Vec<Node>> {
    if !direct || nodes.len() <= 1 {
        return unique_field(window, nodes).map(|field| vec![field]);
    }
    if nodes.len() > MAX_KEY_TARGETS {
        return Err("too many focused controls");
    }
    for (i, n) in nodes.iter().enumerate() {
        if !real(n) || n.0 != window.0 || nodes[..i].contains(n) {
            return Err("invalid focused controls");
        }
    }
    Ok(nodes)
}

fn unique_field(window: &Node, nodes: Vec<Node>) -> Probe<Node> {
    let mut nodes = nodes.into_iter();
    let field = nodes.next().ok_or("no focused control reported")?;
    if nodes.next().is_some() {
        return Err("multiple focused controls");
    }
    if !real(&field) || field.0 != window.0 {
        return Err("focused control does not belong to the active application");
    }
    Ok(field)
}

/// InsertText uses a byte count, except on Qt where the adapter resizes a QString to that length.
fn length(text: &str, toolkit: Toolkit) -> Option<i32> {
    i32::try_from(if toolkit == Toolkit::Qt { text.encode_utf16().count() } else { text.len() }).ok()
}

fn writable(state: u64, toolkit: Toolkit) -> Probe<()> {
    if state & (STALE | DEFUNCT | FOCUSED) != FOCUSED {
        return Err("field lost focus");
    }
    // GTK 4 reports SENSITIVE without ENABLED, including on a normal GtkEntry.
    let required = if toolkit == Toolkit::Gtk4 { FIELD & !ENABLED } else { FIELD };
    if state & (required | READ_ONLY) != required {
        return Err("focused control is not a visible, writable text field");
    }
    Ok(())
}

fn validate(state: u64, toolkit: Toolkit, caret: i32, count: i32, selections: i32) -> Probe<()> {
    writable(state, toolkit)?;
    if !(0..=count).contains(&caret) {
        return Err("no valid text insertion point");
    }
    if selections != 0 {
        return Err("clear the text selection before typing");
    }
    Ok(())
}

/// Some bridges acknowledge InsertText even when the application ignored it.
/// Poll only a length, never the text. A timeout must not cause a second write.
fn confirmed(before: i32, text: &str, keys: bool, mut read: impl FnMut() -> Option<i32>) -> Option<i32> {
    let deadline = Instant::now() + TIMEOUT;
    let characters = text.chars().count();
    let utf16 = text.encode_utf16().count();
    let mut previous = None;
    while let Some(after) = read() {
        // Some toolkits count UTF-16 code units rather than Unicode scalars.
        let added = after.saturating_sub(before);
        if added > 0 && (added as usize == characters || added as usize == utf16) {
            // A keyboard composition can temporarily expose a literal "u" or
            // hex digits. Wait for two matching samples before checking focus.
            if !keys || previous == Some(after) {
                return Some(after);
            }
        } else if !keys && after != before {
            break;
        }
        previous = Some(after);
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

impl Access {
    /// Probe direct AT-SPI insertion without writing or starting a portal session.
    pub fn check_text(&self) -> Probe<bool> {
        if enabled() == Some(false) {
            eprintln!("Desktop accessibility is off. Applications must enable AT-SPI themselves.");
        }
        let conn = self.connection().ok_or("cannot connect to the accessibility bus")?;
        let target = conn.insertion(None)?;
        if target.focus.toolkit == Toolkit::Gtk4 && target.focus.check()? & MULTI_LINE == 0 {
            eprintln!(
                "GTK 4 can report hidden characters as plain text. KALINO_WAYLAND_STRICT_INPUT=1 blocks these entries."
            );
        }
        Ok(target.editable_text())
    }

    /// Start listening before a portal prompt or the text check gives the user time to switch windows.
    pub fn watch_activation(&self) {
        let _ = self.connection();
    }

    fn connection(&self) -> Option<Arc<Session>> {
        let mut session = self.keyboard.lock().unwrap();
        if session.as_ref().is_none_or(|s| s.conn.is_closed()) {
            *session = bus().ok().map(|conn| Arc::new(Session::new(conn)));
        }
        session.clone()
    }

    pub fn active(&self) -> (String, String) {
        let current = self.connection().ok_or("no accessibility bus").and_then(|s| s.current());
        let mut result = (String::new(), String::new());
        *self.active.lock().unwrap() = Some(current.and_then(|(app, window)| {
            let name = Dbus(&window.session.conn).name(&app).unwrap_or_default();
            window.check()?;
            result = (id(&window.top), name);
            Ok(window)
        }));
        result
    }

    /// During typing one GetState on the window we found suffices. Never use a caller's id as a bus address.
    pub fn still_active(&self, window: &str) -> bool {
        let Some(Ok(known)) = self.active.lock().unwrap().clone() else { return false };
        id(&known.top) == window
            && Dbus(&known.session.conn).states(&known.top).is_ok_and(active)
            && known.check().is_ok()
    }

    /// Tab can take the user out of a protected field. It should remain
    /// possible even if we cannot authorize text input at the current focus.
    pub(crate) fn navigation_target(&self) -> Option<KeyFocus> {
        self.connection()?.focus(None, false).ok().flatten()
    }

    fn window_problem(&self) -> Option<&'static str> {
        self.active.lock().unwrap().as_ref().and_then(|r| r.as_ref().err().copied())
    }

    /// Plain keys also work without AT-SPI in compatibility mode. Once a
    /// control is identified, never downgrade a failed check to unguarded keys.
    pub(crate) fn keyboard_target(&self, window: &str) -> Result<Option<KeyFocus>, Error> {
        let target = if window.is_empty() {
            // An observed conflict is different from a desktop without AT-SPI.
            if let Some(reason @ (AMBIGUOUS | CHANGED)) = self.window_problem() {
                return Err(input_error(reason));
            }
            None
        } else {
            let conn = self.connection().ok_or_else(|| input_error("lost accessibility bus"))?;
            conn.focus(Some(window), true).map_err(input_error)?
        };
        if target.is_none() && strict_input() {
            return unable("strict input: cannot confirm a focused field");
        }
        if let Some(focus) = &target {
            focus.check_keys()?;
        }
        Ok(target)
    }

    /// A toolkit can expose a writable text field without implementing InsertText.
    pub(crate) fn prepare_insert(&self, window: &str) -> Result<Insertion, Error> {
        if window.is_empty() {
            return Err(unavailable(self.window_problem().unwrap_or("no active window")));
        }
        let Some(conn) = self.connection() else { return unable("no accessibility bus for Unicode input") };
        conn.insertion(Some(window)).map_err(unavailable)
    }

    pub(crate) fn still_focused(&self, target: &Insertion) -> bool {
        target.focus.position().is_ok()
    }

    /// Text is cumulative since prepare_insert. Only observe changes in length.
    pub(crate) fn confirmed_key_text(&self, target: &Insertion, text: &str) -> bool {
        target.confirmed_position(text, true).is_some()
    }

    pub(crate) fn insert_prepared(
        &self,
        mut target: Insertion,
        text: &str,
        mut check: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if text.is_empty() || text.contains(['\0', '\n', '\r', '\t']) {
            return unable("Unicode input needs a single text run");
        }
        if !target.editable_text() {
            return unable("focused control does not expose EditableText");
        }
        insert_blocks(text, |block| {
            let (caret, count) = self.insert_block(&target, block, &mut check)?;
            target.caret = caret;
            target.count = count;
            Ok(())
        })
    }

    fn insert_block(
        &self,
        target: &Insertion,
        text: &str,
        check: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<(i32, i32), Error> {
        let dbus = Dbus(&target.focus.window.session.conn);
        let Some(length) = length(text, target.focus.toolkit) else { return unable("text too long") };
        let edit = dbus
            .on(&target.focus.field, EDITABLE_TEXT)
            .map_err(|_| Error::Unable("no editable text interface".into()))?;
        if target.focus.position() != Ok((target.caret, target.count)) {
            return unable("window_changed: field or insertion point changed");
        }
        check()?;
        target.focus.window.check().map_err(input_error)?;
        let unconfirmed = || input_uncertain("AT-SPI could not confirm insertion");
        if !matches!(edit.call("InsertText", &(target.caret, text, length)), Ok(true)) {
            return Err(unconfirmed());
        }
        let (caret, count) = target.confirmed_position(text, false).ok_or_else(unconfirmed)?;
        let expected = target.caret + (count - target.count);
        if target.focus.toolkit == Toolkit::Gtk4 {
            // GtkEntry can insert successfully while leaving its caret before
            // the new text. Do not move a caret the user has already moved.
            let uncertain = || input_uncertain("text inserted, but the caret could not be confirmed");
            if caret != expected {
                let info = dbus.on(&target.focus.field, TEXT).map_err(|_| uncertain())?;
                if caret != target.caret
                    || check().is_err()
                    || target.focus.window.check().is_err()
                    || !matches!(info.call("SetCaretOffset", &(expected,)), Ok(true))
                    || info.get_property::<i32>("CaretOffset").ok() != Some(expected)
                {
                    return Err(uncertain());
                }
            }
        } else if caret != expected {
            return Err(input_uncertain("text inserted, but the caret moved"));
        }
        Ok((expected, count))
    }
}

/// Keep focus and the insertion point pinned across calls. No failed block
/// is retried, even when the application acknowledged every previous block.
fn insert_blocks(mut text: &str, mut write: impl FnMut(&str) -> Result<(), Error>) -> Result<(), Error> {
    let mut written = false;
    while !text.is_empty() {
        let (block, tail) = text.split_at(text.floor_char_boundary(512.min(text.len())));
        if let Err(e) = write(block) {
            return Err(if written { input_uncertain("could not confirm the rest of the text") } else { e });
        }
        written = true;
        text = tail;
    }
    Ok(())
}

fn input_error(reason: &str) -> Error {
    Error::Unable(format!("Keyboard input (AT-SPI): {reason}"))
}

fn unavailable(reason: &str) -> Error {
    let hint = if enabled() == Some(false) { " Desktop accessibility is off." } else { "" };
    Error::Unable(format!("Unicode input (AT-SPI): {reason}.{hint}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str) -> Node {
        (":1.5".into(), format!("/{}", name).try_into().unwrap())
    }

    #[test]
    fn long_runs_stop_after_the_first_unconfirmed_block() {
        for text in ["a".repeat(4000), "a".repeat(511) + &"你好🙂".repeat(300)] {
            let mut delivered = String::new();
            insert_blocks(&text, |block| {
                assert!(block.len() <= 512);
                delivered.push_str(block);
                Ok(())
            })
            .unwrap();
            assert_eq!(delivered, text);

            let mut attempted = 0;
            let err = insert_blocks(&text, |_| {
                attempted += 1;
                if attempted == 2 {
                    unable("field lost focus")
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert_eq!(attempted, 2);
            assert!(err.to_string().starts_with("input_uncertain:"));
            let first = insert_blocks(&text, |_| unable("not started")).unwrap_err();
            assert_eq!(first.to_string(), "not started");
        }
    }

    #[test]
    fn a_single_pinned_focus_must_remain_the_only_candidate() {
        let (a, b) = (node("a"), node("b"));
        let pinned = std::slice::from_ref(&a);
        let check = |current: &[Node]| same_focus(pinned, current, |n| n);
        assert!(check(pinned).is_ok());
        for changed in [vec![b.clone()], vec![a.clone(), b], vec![]] {
            assert!(check(&changed).is_err());
        }
    }

    #[test]
    #[ignore = "needs dbus-daemon and permission to bind a private Unix socket"]
    fn a_stale_focused_bit_cannot_authorize_another_key() -> Result<(), Box<dyn std::error::Error>> {
        use crate::test_bus::private_bus;
        use std::sync::Mutex;
        use zbus::{
            blocking::{connection::Builder, MessageIterator},
            message::Type,
        };

        let (_bus, address) = private_bus()?;
        let connect = || Builder::address(address.trim()).unwrap().method_timeout(Duration::from_secs(2)).build();
        let server = connect()?;
        let session = Arc::new(Session::new(connect()?));
        let name = server.unique_name().unwrap().to_string();
        let at = |path| (name.clone(), node(path).1);
        let (top, a, b) = (at("window"), at("a"), at("b"));
        let (_, window) = session.choose(0, vec![(at("root"), top.clone())])?;
        let matches = Arc::new(Mutex::new(vec![a.clone()]));
        let fields = matches.clone();
        let calls = MessageIterator::from(&server);
        let mock = std::thread::spawn(move || {
            for message in calls {
                let Ok(message) = message else { break };
                let header = message.header();
                if header.message_type() != Type::MethodCall {
                    continue;
                }
                let window = header.path().unwrap().as_str() == "/window";
                // A keeps reporting FOCUSED even when only B is in the tree.
                match header.member().unwrap().as_str() {
                    "GetState" => server.reply(&header, &vec![if window { WINDOW } else { FIELD } as u32, 0]),
                    "GetRole" => server.reply(&header, &79u32),
                    "GetRoleName" => server.reply(&header, &"entry"),
                    "GetAttributes" => server.reply(&header, &HashMap::<String, String>::new()),
                    "GetChildren" if !window => server.reply(&header, &Vec::<Node>::new()),
                    "GetChildren" | "GetMatches" => server.reply(&header, &*fields.lock().unwrap()),
                    "Done" => {
                        server.reply(&header, &()).unwrap();
                        break;
                    }
                    other => panic!("unexpected query: {other}"),
                }
                .unwrap();
            }
        });
        for source in [FocusSource::Collection, FocusSource::Tree] {
            let target = KeyFocus(vec![Focus {
                window: window.clone(),
                field: a.clone(),
                source,
                toolkit: Toolkit::Other,
                strict: true,
            }]);
            for changed in [vec![b.clone()], vec![a.clone(), b.clone()], vec![]] {
                *matches.lock().unwrap() = vec![a.clone()];
                target.check_keys().unwrap();
                *matches.lock().unwrap() = changed;
                let err = target.check_keys().unwrap_err().to_string();
                assert!(err.contains("focused controls changed"), "{err}");
            }
        }
        session.conn.call_method(Some(name.as_str()), "/window", Some(ACC), "Done", &())?;
        mock.join().unwrap();
        Ok(())
    }

    #[test]
    fn only_a_complete_reading_can_establish_focus() {
        let tree = |n: &Node| match n.1.as_str() {
            "/app" => Some(vec![node("first"), node("second")]),
            _ => Some(vec![node("app")]),
        };
        let unique = active_windows(tree, |n| Some(if *n == node("first") { WINDOW } else { VISIBLE }));
        assert_eq!(id(&unique.unwrap()[0].1), ":1.5/first");
        assert_eq!(active_windows(tree, |_| Some(WINDOW)).unwrap().len(), 2);
        assert!(active_windows(tree, |_| Some(WINDOW | DEFUNCT)).unwrap().is_empty());
        assert_eq!(active_windows(tree, |n| (*n == node("first")).then_some(WINDOW)), None);
        assert_eq!(active_windows(|_| Some(vec![node("app"); OBJECTS + 1]), |_| Some(WINDOW)), None);
    }

    #[test]
    fn loading_a_tree_must_not_follow_focus_to_a_second_control() {
        let field = node("first");
        let ready = Some(field.clone());
        let mut late = [None, None, ready.clone(), ready.clone()].into_iter();
        assert_eq!(loaded_focus(|| Ok(late.next().unwrap())), Ok(ready.clone()));
        for moved in [None, Some(node("second"))] {
            let mut changed = [ready.clone(), moved, ready.clone()].into_iter();
            assert!(loaded_focus(|| Ok(changed.next().unwrap())).is_err());
            assert_eq!(changed.len(), 1);
        }
        assert_eq!(loaded_focus::<Node>(|| Ok(None)), Ok(None));
        assert!(loaded_focus::<Node>(|| Err("ambiguous")).is_err());
    }

    #[test]
    fn only_ordinary_keys_can_use_an_unchanged_set_of_safe_controls() {
        let window = node("window");
        let fields = [node("address"), node("page")];
        assert_eq!(candidates(&window, fields.to_vec(), true).unwrap(), fields);
        assert!(candidates(&window, fields.to_vec(), false).is_err());
        assert!(candidates(&window, vec![node("same"); 2], true).is_err());
        assert!(candidates(&window, vec![node("address"), node("null")], true).is_err());
        let other = (":1.9".into(), fields[0].1.clone());
        assert!(candidates(&window, vec![node("address"), other], true).is_err());
        let oversized = (0..=MAX_KEY_TARGETS).map(|n| node(&format!("n{n}"))).collect();
        assert!(candidates(&window, oversized, true).is_err());
        let verify = |current: &[Node], page| {
            check_candidates(&fields, current, |n| n, |n| if n == &fields[0] { Ok(FIELD) } else { page })
        };
        let reversed = [fields[1].clone(), fields[0].clone()];
        assert!(verify(&reversed, Ok(FIELD & !EDITABLE)).is_ok());
        assert!(verify(&fields, Err("protected or unknown field")).is_err());
        assert!(verify(&fields, Err("cannot read field role")).is_err());
        assert!(verify(&fields, Ok(FIELD & !VISIBLE)).is_err());
        assert!(verify(&fields[..1], Ok(FIELD)).is_err());
        assert!(verify(&[node("address"), node("changed")], Ok(FIELD)).is_err());
    }

    #[test]
    fn navigation_needs_a_focus_change_or_an_edit_in_a_multiline_field() {
        assert!(navigation_confirmed(FIELD & !FOCUSED, None, None));
        assert!(navigation_confirmed(FIELD | MULTI_LINE, Some(3), Some(4)));
        assert!(!navigation_confirmed(FIELD, Some(3), Some(4)));
        assert!(!navigation_confirmed(FIELD | MULTI_LINE, Some(3), None));
        assert!(!navigation_confirmed(FIELD | MULTI_LINE, Some(3), Some(3)));
        assert!(!navigation_confirmed(FIELD, None, None));
    }

    #[test]
    fn a_background_browser_can_keep_its_focused_field() {
        let tree = |n: &Node| match n.1.as_str() {
            "/app" => Some(vec![node("browser"), node("editor")]),
            _ => Some(vec![node("app")]),
        };
        let background = FIELD | VISIBLE | SHOWING;
        assert!(active_windows(tree, |_| Some(background)).unwrap().is_empty());
        let found = active_windows(tree, |n| Some(if *n == node("editor") { WINDOW } else { background }));
        assert_eq!(found.unwrap()[0].1, node("editor"));
        assert!(!active(WINDOW | STALE));
        assert!(!active(WINDOW & !SHOWING));
    }

    #[test]
    fn password_roles_and_attributes_block_even_plain_keyboard_input() {
        for strict in [false, true] {
            let allowed = |number, role, attrs: &HashMap<String, String>| {
                check_field(number, role, Some(attrs), FIELD, Toolkit::Other, strict).is_ok()
            };
            let empty = HashMap::new();
            assert!(allowed(61, "text box", &empty));
            assert!(!allowed(ROLE_PASSWORD_TEXT, "text box", &empty));
            assert!(!allowed(61, "password text", &empty));
            assert!(!allowed(61, "secure entry", &empty));
            assert!(!allowed(ROLE_UNKNOWN, "text", &empty));
            assert!(!allowed(0, "text", &empty));
            for (key, value) in [
                ("text-input-type", "password"),
                ("html-type", "PASSWORD"),
                ("input-purpose", "pin"),
                ("protected", "true"),
                ("autocomplete", "section-login current-password"),
                ("html-autocomplete", "one-time-code"),
            ] {
                let attrs = HashMap::from([(key.into(), value.into())]);
                assert!(!allowed(79, "entry", &attrs), "{key}");
            }
            let attrs = HashMap::from([("password".into(), "false".into()), ("description".into(), "password".into())]);
            assert!(allowed(79, "entry", &attrs));
        }
    }

    #[test]
    fn strict_input_excludes_ambiguous_gtk4_entries_but_allows_text_views() {
        let attrs = HashMap::new();
        let gtk = FIELD & !ENABLED;
        let entry = |state, strict| check_field(61, "text box", Some(&attrs), state, Toolkit::Gtk4, strict);
        assert!(entry(gtk, false).is_ok());
        assert!(entry(gtk, true).is_err());
        assert!(entry(gtk | MULTI_LINE, true).is_ok());
        assert!(entry(gtk | MULTI_LINE | READ_ONLY, true).is_err());
        for strict in [false, true] {
            assert!(check_field(ROLE_PASSWORD_TEXT, "text box", Some(&attrs), gtk, Toolkit::Gtk4, strict).is_err());
            assert!(check_field(61, "text", Some(&attrs), FIELD, Toolkit::Qt, strict).is_ok());
            for state in [gtk | STALE, gtk | DEFUNCT, gtk & !FOCUSED] {
                assert!(entry(state, strict).is_err());
            }
        }

        assert!(check_field(61, "text", Some(&attrs), FIELD & !EDITABLE, Toolkit::Other, true).is_err());
    }

    #[test]
    fn unicode_insertion_requires_a_live_caret_without_selection() {
        let writable = |s, pos, count, n| validate(s, Toolkit::Other, pos, count, n).is_ok();
        assert!(writable(FIELD, 0, 0, 0));
        assert!(writable(FIELD, 4, 4, 0));
        assert!(!writable(FIELD, -1, 4, 0));
        assert!(!writable(FIELD, 5, 4, 0));
        assert!(!writable(FIELD, 2, 4, 1));
        for state in [FIELD ^ FOCUSED, FIELD ^ EDITABLE, FIELD | READ_ONLY, FIELD | STALE] {
            assert!(!writable(state, 2, 4, 0));
        }
        assert_eq!(length("你好🐈", Toolkit::Gtk4), Some(10));
        assert_eq!(length("你好🐈", Toolkit::Qt), Some(4));
    }

    #[test]
    fn only_gtk4_can_omit_enabled_and_still_requires_sensitive() {
        let gtk = FIELD & !ENABLED;
        assert!(validate(gtk, Toolkit::Gtk4, 0, 0, 0).is_ok());
        assert!(validate(gtk, Toolkit::Other, 0, 0, 0).is_err());
        assert!(validate(gtk, Toolkit::Qt, 0, 0, 0).is_err());
        for missing in [SENSITIVE, FOCUSED, EDITABLE, SHOWING, VISIBLE] {
            assert!(validate(gtk & !missing, Toolkit::Gtk4, 0, 0, 0).is_err());
        }
        for flag in [STALE, DEFUNCT, READ_ONLY] {
            assert!(validate(gtk | flag, Toolkit::Gtk4, 0, 0, 0).is_err());
        }
        assert!(validate(gtk, Toolkit::Gtk4, 0, 1, 1).is_err());
    }

    #[test]
    fn focus_must_be_unique_and_local_to_the_active_app() {
        let window = node("top");
        let field = node("field");
        let foreign = (":1.8".into(), field.1.clone());
        assert_eq!(unique_field(&window, vec![field.clone()]), Ok(field.clone()));
        assert!(unique_field(&window, vec![]).is_err());
        assert!(unique_field(&window, vec![field, node("other")]).is_err());
        assert!(unique_field(&window, vec![foreign]).is_err());
        assert!(unique_field(&window, vec![node("null")]).is_err());
    }

    #[test]
    fn check_async_insert_without_reading_text_or_repeating_input() {
        let mut counts = [3, 7].into_iter();
        assert_eq!(confirmed(3, "你好世界", false, || counts.next()), Some(7));
        assert_eq!(confirmed(4, "🐈", false, || Some(5)), Some(5));
        assert_eq!(confirmed(4, "🐈", false, || Some(6)), Some(6));
        assert_eq!(confirmed(3, "你好世界", false, || Some(4)), None); // partial update
        assert_eq!(confirmed(3, "你好世界", false, || Some(11)), None); // duplicate
        let mut unchanged = [3].into_iter();
        assert_eq!(confirmed(3, "你好世界", false, || unchanged.next()), None);
        assert_eq!(confirmed(3, "你好世界", false, || None), None); // field disappeared
    }

    #[test]
    fn keyboard_composition_needs_stable_growth() {
        let mut composed = [0, 1, 5, 1, 1].into_iter();
        assert_eq!(confirmed(0, "你", true, || composed.next()), Some(1));
        assert_eq!(composed.len(), 0);
        let mut literal = [1, 5, 6].into_iter();
        assert_eq!(confirmed(0, "你", true, || literal.next()), None);
        let mut cumulative = [5, 9, 6, 6].into_iter();
        assert_eq!(confirmed(4, "你好", true, || cumulative.next()), Some(6));
    }

    #[test]
    fn a_known_window_conflict_never_falls_back_to_unguarded_keys() {
        let access = Access::default();
        for reason in [AMBIGUOUS, CHANGED] {
            *access.active.lock().unwrap() = Some(Err(reason));
            let Err(Error::Unable(why)) = access.keyboard_target("") else { panic!("unguarded keys") };
            assert!(why.contains(reason));
        }
    }

    #[test]
    fn a_caller_cannot_choose_a_bus_object_for_typing() {
        let access = Access::default();
        assert!(!access.still_active(""));
        assert!(!access.still_active(":1.5/first"));
        *access.active.lock().unwrap() = Some(Err("incomplete active window list"));
        assert!(!access.still_active(":1.6/first"));
        assert!(!access.still_active(":1.5/first")); // connection lost
    }
}
