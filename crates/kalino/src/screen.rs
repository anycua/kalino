//! The terminal kalino writes its lines to and reads its answers from: whether there is one, how wide it is, a line
//! typed, a secret typed unseen, and keys one at a time. crossterm reads the keys on every system (Windows' older
//! console window too); how wide the terminal is and how Windows' console is told to act on escape sequences is the
//! engine's terminal's, which has what differs between the systems in its one table. Ctrl-C ends kalino wherever it
//! comes, with 130 as Python's kalino ends, the terminal put back first.
//!
//! A test stands in for the terminal (StandIn): what is written goes to it, the keys and lines come from it.

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use kalino_engine::terminal::last_word_taken_back;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, BufRead, IsTerminal, Write};
use std::time::Duration;

/// Seconds within which the next line of one paste comes.
pub const PASTED: f64 = 0.05;
const SHOW_CURSOR: &str = "\x1b[?25h";
const HIDE_CURSOR: &str = "\x1b[?25l";

/// A key pressed, by what it does: up and down move a pick, Enter takes it, Esc leaves; any other is its character
/// (a digit picks by number), or nothing for one with no character.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Up,
    Down,
    Enter,
    Esc,
    Char(char),
    Other,
}

/// What a test gives in place of the terminal: whether output and input are a terminal, its width, the lines typed
/// and the keys pressed, and what was written.
#[derive(Default)]
pub struct StandIn {
    pub tty: bool,
    pub input_tty: bool,
    pub columns: usize,
    pub rows: usize,
    pub lines: VecDeque<String>,
    pub keys: VecDeque<Key>,
    pub out: String,
}

thread_local! {
    static STAND_IN: RefCell<Option<StandIn>> = const { RefCell::new(None) };
}

/// `run` with `stand_in` for the terminal; what it wrote, and its answer.
pub fn standing_in<T>(stand_in: StandIn, run: impl FnOnce() -> T) -> (String, T) {
    STAND_IN.with(|s| *s.borrow_mut() = Some(stand_in));
    let got = run();
    let out = STAND_IN.with(|s| s.borrow_mut().take().map(|s| s.out).unwrap_or_default());
    (out, got)
}

fn stood_in<T>(f: impl FnOnce(&mut StandIn) -> T) -> Option<T> {
    STAND_IN.with(|s| s.borrow_mut().as_mut().map(f))
}

/// The terminal made ready for what kalino writes; once, before anything is. A panic's words go where quietly says.
pub fn prepare() {
    kalino_engine::terminal::console_escapes();
    let standard = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let record = PANICS_TO.try_lock().ok().and_then(|to| to.clone());
        if !record.is_some_and(|file| keep_panic(&file, info).is_ok()) {
            standard(info);
        }
    }));
}

/// The file of a session's record a panic is written to while its view is on the terminal (quietly).
static PANICS_TO: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
/// That file, in a session's record folder.
pub const PANICS: &str = "panics.log";

/// While this lives, a panic (one the runtime catches and takes as that place's error, as Python takes an exception
/// it catches) is written to the record in `folder`, not over the view on the terminal; once it is gone, to the
/// standard error as Rust writes it.
pub struct Quietly;

pub fn quietly(folder: &std::path::Path) -> Quietly {
    *PANICS_TO.lock().unwrap_or_else(|e| e.into_inner()) = Some(folder.join(PANICS));
    Quietly
}

impl Drop for Quietly {
    fn drop(&mut self) {
        *PANICS_TO.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// A panic's words, its thread, where it was and (with RUST_BACKTRACE) its backtrace, added to `file`.
fn keep_panic(file: &std::path::Path, info: &std::panic::PanicHookInfo) -> io::Result<()> {
    let thread = std::thread::current();
    let at = info.location().map(|l| format!(" at {}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_default();
    let said = info.payload().downcast_ref::<&str>().map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "Box<dyn Any>".into());
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(f, "thread '{}' panicked{at}:\n{said}\n{}", thread.name().unwrap_or("<unnamed>"),
             std::backtrace::Backtrace::capture())
}

// ---------------------------------------------------------------------------------------------- writing

/// Whether the output is a terminal.
pub fn tty() -> bool {
    stood_in(|s| s.tty).unwrap_or_else(|| io::stdout().is_terminal())
}

/// Whether the input is a terminal, to ask in.
pub fn input_tty() -> bool {
    stood_in(|s| s.input_tty).unwrap_or_else(|| io::stdin().is_terminal())
}

/// The terminal's width as Python's shutil.get_terminal_size has it: COLUMNS, else the standard output's terminal's,
/// else 80.
pub fn columns() -> usize {
    stood_in(|s| s.columns).unwrap_or_else(kalino_engine::terminal::columns)
}

/// The terminal's height as Python's shutil.get_terminal_size has it: LINES, else the standard output's terminal's,
/// else 24.
pub fn rows() -> usize {
    stood_in(|s| if s.rows > 0 { s.rows } else { 24 }).unwrap_or_else(kalino_engine::terminal::rows)
}

/// All the input there is, as a key given on standard input is read (kalino login deepseek < key.txt).
pub fn read_all() -> String {
    if let Some(lines) = stood_in(|s| s.lines.drain(..).collect::<Vec<_>>()) {
        return lines.join("\n");
    }
    let mut all = String::new();
    let _ = io::Read::read_to_string(&mut io::stdin(), &mut all);
    all
}

thread_local! {
    static RAW: RefCell<bool> = const { RefCell::new(false) };
}

/// Written as it is, at once. While keys are read one at a time the terminal does not return to the line's start on a
/// new line by itself, so it is told to.
pub fn write(text: &str) {
    if stood_in(|s| s.out.push_str(text)).is_some() {
        return;
    }
    let raw = RAW.with(|r| *r.borrow());
    let text = if raw { text.replace("\r\n", "\n").replace('\n', "\r\n") } else { text.to_string() };
    let mut out = io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// A line written, and a new line.
pub fn print(text: &str) {
    write(&format!("{text}\n"));
}

// ---------------------------------------------------------------------------------------------- reading

/// A line typed, without its line break; None when the input has ended.
pub fn read_line() -> Option<String> {
    if let Some(got) = stood_in(|s| s.lines.pop_front()) {
        return got;
    }
    let mut line = String::new();
    match io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
    }
}

/// Ctrl-C: kalino ends as Python's ends on it, with 130 and nothing said, the terminal as it was.
fn interrupted() -> ! {
    leave_raw();
    write(SHOW_CURSOR);
    std::process::exit(130);
}

fn enter_raw() {
    if terminal::enable_raw_mode().is_ok() {
        RAW.with(|r| *r.borrow_mut() = true);
    }
}

fn leave_raw() {
    if RAW.with(|r| r.replace(false)) {
        let _ = terminal::disable_raw_mode();
    }
}

/// The terminal taking each key as it comes, the cursor hidden when `hidden`, for as long as this lives: put back as
/// it was when it goes, whether what reads the keys returns or a panic unwinds through it.
struct Raw {
    hidden: bool,
}

impl Raw {
    fn new(hidden: bool) -> Raw {
        enter_raw();
        if hidden {
            write(HIDE_CURSOR);
        }
        Raw { hidden }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if self.hidden {
            write(SHOW_CURSOR);
        }
        leave_raw();
    }
}

/// A key pressed, as the bytes a terminal in cbreak mode gives for it tell it (what Python's kalino reads): `ctrl`, the
/// letter of one pressed with Ctrl, in lower case whatever Caps Lock or Shift make it (Ctrl-C is 0x03 either way);
/// `plain`, whether it types its character (no Ctrl or Alt held, or Windows' AltGr, which is Ctrl and Alt both).
#[derive(Clone, Copy, Debug)]
struct Press {
    code: KeyCode,
    ctrl: Option<char>,
    plain: bool,
}

/// The key an event presses; None for one that presses none: a key's release (Windows' console, and terminals that
/// report releases, give one after each press), a resize, the mouse.
fn press(event: Event) -> Option<Press> {
    let Event::Key(KeyEvent { code, modifiers, kind, .. }) = event else { return None };
    if kind == KeyEventKind::Release {
        return None;
    }
    let (control, alt) = (modifiers.contains(KeyModifiers::CONTROL), modifiers.contains(KeyModifiers::ALT));
    let altgr = cfg!(windows) && control && alt;
    let ctrl = match code {
        KeyCode::Char(c) if control && !altgr => Some(c.to_ascii_lowercase()),
        _ => None,
    };
    Some(Press { code, ctrl, plain: altgr || !(control || alt) })
}

/// What a key pressed does in a pick; None for Ctrl-C, which ends kalino. Ctrl-J and Ctrl-M are Enter (a terminal's
/// line feed and carriage return); any other key with Ctrl or Alt held does nothing.
fn key_of(p: Press) -> Option<Key> {
    Some(match (p.code, p.ctrl) {
        (_, Some('c')) => return None,
        (_, Some('j' | 'm')) => Key::Enter,
        (_, Some(_)) => Key::Other,
        (KeyCode::Up, _) => Key::Up,
        (KeyCode::Down, _) => Key::Down,
        (KeyCode::Enter, _) => Key::Enter,
        (KeyCode::Esc, _) => Key::Esc,
        (KeyCode::Char(_), _) if !p.plain => Key::Other,
        (KeyCode::Char('k'), _) => Key::Up,
        (KeyCode::Char('j'), _) => Key::Down,
        (KeyCode::Char('q'), _) => Key::Esc,
        (KeyCode::Char(c), _) => Key::Char(c),
        _ => Key::Other,
    })
}

/// The next key pressed, by what it does; Ctrl-C ends kalino. A terminal that can no longer be read (hung up) is
/// left, as Esc leaves.
fn next_key() -> Key {
    loop {
        let Some(p) = (match event::read() {
            Ok(e) => press(e),
            Err(_) => return Key::Esc,
        }) else { continue };
        return key_of(p).unwrap_or_else(|| interrupted());
    }
}

/// `run` given the keys pressed, one at a time, with the terminal taking each as it comes (not shown, not waiting for
/// Enter) and the cursor hidden meanwhile; the terminal as it was afterwards.
pub fn with_keys<T>(run: impl FnOnce(&mut dyn FnMut() -> Key) -> T) -> T {
    if stood_in(|_| ()).is_some() {
        let mut read = || stood_in(|s| s.keys.pop_front()).flatten().unwrap_or(Key::Esc);
        return run(&mut read);
    }
    let _raw = Raw::new(true);
    run(&mut next_key)
}

/// What is typed after the prompt, shown nowhere: all of it when several lines are pasted at once (a key copied with
/// a line break in it), up to the Enter after which nothing more comes at once, or Ctrl-D. Backspace takes back the
/// last character.
pub fn secret(prompt: &str) -> String {
    if let Some(typed) = stood_in(|s| s.lines.pop_front()) {
        let typed = typed.unwrap_or_default();
        let _ = stood_in(|s| s.out.push_str(&format!("{prompt}\n")));
        return typed;
    }
    write(prompt);
    if !input_tty() {
        let typed = read_line().unwrap_or_default();
        write("\n");
        return typed;
    }
    let raw = Raw::new(false);
    let typed = hidden(event::read, event::poll);
    drop(raw);
    match typed {
        Some(typed) => {
            write("\n");
            typed
        }
        None => interrupted(),
    }
}

/// What the keys pressed type when what is typed is not shown (`read` the next event, `poll` whether one comes within
/// the time given); None for Ctrl-C. Enter, Ctrl-J and Ctrl-M are a line break, after which typing ends unless more
/// comes at once (a paste); Ctrl-D ends it; Tab is a tab. What is typed is edited as a terminal edits a line: Backspace
/// and Ctrl-H take back the last character, Ctrl-W the last word, Ctrl-U all of it (so a key typed wrong, taken back
/// and pasted is the key pasted). Any other key with Ctrl or Alt held types nothing, as an arrow does. A terminal that
/// can no longer be read ends it too.
fn hidden(mut read: impl FnMut() -> io::Result<Event>, mut poll: impl FnMut(Duration) -> io::Result<bool>)
          -> Option<String> {
    let mut typed = String::new();
    loop {
        // checked before each read, a release that comes after the Enter included, so typing ends once nothing more
        // comes at once whatever came last
        if typed.ends_with('\n') && !poll(Duration::from_secs_f64(PASTED)).unwrap_or(false) {
            break;
        }
        let Some(p) = (match read() {
            Ok(e) => press(e),
            Err(_) => break,
        }) else { continue };
        match (p.code, p.ctrl) {
            (_, Some('c')) => return None,
            (_, Some('d')) => break,
            (_, Some('j' | 'm')) | (KeyCode::Enter, _) => typed.push('\n'),
            (_, Some('h')) | (KeyCode::Backspace, _) => {
                typed.pop();
            }
            (_, Some('w')) => last_word_taken_back(&mut typed),
            (_, Some('u')) => typed.clear(),
            (KeyCode::Char(c), None) if p.plain => typed.push(c),
            (KeyCode::Tab, _) => typed.push('\t'),
            _ => {}
        }
    }
    Some(typed)
}
