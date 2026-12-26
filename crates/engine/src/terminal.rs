//! The run in the terminal. A line that stays (the user's finished words, a step taken, the assistant's words) goes on
//! a line of its own. A line that passes (words still being heard, how things stand) is the bottom line, rewritten in
//! place by the next one: one sentence of the user's is one line, however many times it was heard and planned from.
//! What is typed is drawn at the end of the bottom line. Written elsewhere than a terminal (a pipe, a file), only the
//! lines that stay are, with no control characters.
//!
//! Two views show a run there (the runtime's `view`). Timeline prints the trace as it is written, to develop with
//! (kalino live). Conversation shows what the user needs and no more (kalino): their words, each step done, what Kalino
//! says, and at the bottom how things stand now.
//!
//! What a line of kalino's looks like, how wide it is and where it is broken is said here for all of it, the start's
//! questions and lines too (the kalino crate's prompt). What differs between the systems is in one table (SYSTEM): the
//! terminal's width, Windows' console modes, and how keys are read one at a time.

use crate::chars;
use kalino_base::lang::tr;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

pub const INDENT: &str = " ";            // every line of kalino's, one column in, as Claude Code's are
pub const TICK: &str = "✓";              // before a step done,
pub const CROSS: &str = "✗";             // and one that did not work
pub const DIM: &str = "2";               // terminal styles: what only explains or passes,
pub const ACCENT: &str = "1;36";         // and what to look at
pub const HEAD: usize = 22;              // cells a line keeps from its start when cut: its time and who it is from
pub const TYPED: &str = "  › ";          // before what is being typed, after the bottom line's own words
pub const CLEAR: &str = "\r\x1b[2K";     // the bottom line gone, the cursor at its start

/// The handles of Windows' console.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Console {
    In,
    Out,
}

// ---------------------------------------------------------------------------------------------- what differs by system

/// What puts a terminal back as it was.
pub type Back = Box<dyn FnOnce() + Send>;

struct System {
    /// The width and height of the terminal the standard output is, if it is one.
    size: fn() -> Option<(usize, usize)>,
    /// A console handle's mode with these bits turned on and off; the mode it had, to put back.
    console_mode: fn(Console, u32, u32) -> Option<u32>,
    /// A console handle's mode put back.
    console_back: fn(Console, u32),
    /// The terminal at this descriptor made to give its keys as they come, and what puts it back; None where keys are
    /// not read so (Windows' console gives them a line at a time), or it is no terminal.
    cbreak: fn(i32) -> Option<Back>,
    /// What the terminal has, waited for this many milliseconds (0 bytes when nothing came); None once it has ended.
    read: fn(i32, i32, &mut [u8]) -> Option<usize>,
}

#[cfg(unix)]
const SYSTEM: System = System { size: || unix::size(libc::STDOUT_FILENO), console_mode: |_, _, _| None,
                                console_back: |_, _| {}, cbreak: unix::cbreak, read: unix::read };
#[cfg(windows)]
const SYSTEM: System = System { size: windows::size, console_mode: windows::console_mode,
                                console_back: windows::console_back, cbreak: |_| None, read: |_, _, _| None };

#[cfg(unix)]
mod unix {
    /// The width and height of the terminal this descriptor is, as Python's os.get_terminal_size has them.
    pub fn size(fd: i32) -> Option<(usize, usize)> {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: TIOCGWINSZ fills the winsize given
        let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0;
        ok.then_some((size.ws_col as usize, size.ws_row as usize))
    }

    /// cbreak mode as Python's tty.setcbreak puts it: no echo, no waiting for Enter, Ctrl-C still an interruption, and
    /// a new line still a new line on the screen; what puts the terminal back as it was. What was typed before stays to
    /// be read (TCSANOW): the user types as soon as Ready shows, before this is set, and tty.setcbreak's TCSAFLUSH
    /// threw that away, the first letters of their words with it.
    pub fn cbreak(fd: i32) -> Option<super::Back> {
        let mut was: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: the terminal's settings read into `was`, and a copy of them written back changed
        if unsafe { libc::tcgetattr(fd, &mut was) } != 0 {
            return None;
        }
        let mut cbreak = was;
        cbreak.c_lflag &= !(libc::ECHO | libc::ICANON);
        cbreak.c_cc[libc::VMIN] = 1;
        cbreak.c_cc[libc::VTIME] = 0;
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &cbreak) };
        Some(Box::new(move || {
            unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &was) };
        }))
    }

    /// Nothing within the wait, or a signal while waiting (EINTR: the window resized), is 0 bytes: looked at again.
    pub fn read(fd: i32, wait_ms: i32, buf: &mut [u8]) -> Option<usize> {
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one descriptor watched for a while
        if unsafe { libc::poll(&mut poll, 1, wait_ms) } <= 0 {
            return Some(0);
        }
        read_now(fd, buf)
    }

    /// What the descriptor has, read again after a signal (EINTR), as Python's os.read is: a signal is no end of the
    /// keys. None once it has ended.
    pub(super) fn read_now(fd: i32, buf: &mut [u8]) -> Option<usize> {
        loop {
            // SAFETY: what the descriptor has read into buf
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return (n > 0).then_some(n as usize);
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::Console;
    use windows_sys::Win32::System::Console::{GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, SetConsoleMode,
                                              CONSOLE_SCREEN_BUFFER_INFO, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

    fn handle(c: Console) -> windows_sys::Win32::Foundation::HANDLE {
        // SAFETY: a standard handle of this process
        unsafe { GetStdHandle(if c == Console::In { STD_INPUT_HANDLE } else { STD_OUTPUT_HANDLE }) }
    }

    pub fn size() -> Option<(usize, usize)> {
        // SAFETY: the standard output's console buffer described into `info`
        unsafe {
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            (GetConsoleScreenBufferInfo(handle(Console::Out), &mut info) != 0).then(|| {
                ((info.srWindow.Right - info.srWindow.Left + 1) as usize, (info.srWindow.Bottom - info.srWindow.Top + 1) as usize)
            })
        }
    }

    pub fn console_mode(c: Console, on: u32, off: u32) -> Option<u32> {
        let mut mode = 0;
        // SAFETY: a console handle's mode read, and written back changed
        unsafe {
            if GetConsoleMode(handle(c), &mut mode) == 0 {
                return None;
            }
            SetConsoleMode(handle(c), mode & !off | on);
        }
        Some(mode)
    }

    pub fn console_back(c: Console, mode: u32) {
        // SAFETY: the mode the handle had, put back
        unsafe { SetConsoleMode(handle(c), mode) };
    }
}

/// These bits of a console handle's mode turned on and off, and what puts them back; nothing where there is no such
/// console (another system, a pipe).
pub fn console_mode(handle: Console, on: u32, off: u32) -> Back {
    match (SYSTEM.console_mode)(handle, on, off) {
        Some(was) => Box::new(move || (SYSTEM.console_back)(handle, was)),
        None => Box::new(|| {}),
    }
}

/// Windows' console told to act on escape sequences (colours, the cursor moved, a line cleared), as a Mac's and
/// Linux's terminals do; Windows Terminal does already, the older console window only when told.
pub fn console_escapes() {
    let _ = console_mode(Console::Out, 0x0004, 0);     // ENABLE_VIRTUAL_TERMINAL_PROCESSING
}

/// The width of the terminal the standard output is, if it is one.
pub fn stdout_columns() -> Option<usize> {
    (SYSTEM.size)().map(|(columns, _)| columns)
}

fn named(variable: &str) -> Option<usize> {
    std::env::var(variable).ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n > 0)
}

/// The terminal's width as Python's shutil.get_terminal_size has it: COLUMNS, else the standard output's terminal's,
/// else 80.
pub fn columns() -> usize {
    named("COLUMNS").or_else(|| stdout_columns().filter(|&n| n > 0)).unwrap_or(80)
}

/// The terminal's height as Python's shutil.get_terminal_size has it: LINES, else the standard output's terminal's,
/// else 24.
pub fn rows() -> usize {
    named("LINES").or_else(|| (SYSTEM.size)().map(|(_, rows)| rows).filter(|&n| n > 0)).unwrap_or(24)
}

// ---------------------------------------------------------------------------------------------- a line's look

/// How many terminal cells the text takes: two for a wide character (Chinese, Japanese, Korean), none for a combining
/// mark.
pub fn cells(text: &str) -> usize {
    text.chars().map(cell).sum()
}

fn cell(c: char) -> usize {
    if chars::combining(c) { 0 } else if chars::wide(c) { 2 } else { 1 }
}

/// The line on one terminal line `room` cells wide: as it is when it fits, else its start (HEAD, or half the room where
/// that is less) and as much of its end as fits after an ellipsis, the latest words of a sentence still being heard.
pub fn fitted(line: &str, room: i64) -> String {
    let line = line.split('\n').collect::<Vec<_>>().join(" ");
    if cells(&line) as i64 <= room {
        return line;
    }
    let (mut head, mut used) = (String::new(), 0usize);
    for c in line.chars() {
        if (used + cell(c)) as i64 > (HEAD as i64).min(room.div_euclid(2)) {
            break;
        }
        head.push(c);
        used += cell(c);
    }
    let rest: Vec<char> = line.chars().skip(head.chars().count()).collect();
    let (mut tail, mut tail_cells) = (String::new(), 0usize);
    for &c in rest.iter().rev() {
        if (used + 1 + cell(c) + tail_cells) as i64 > room {
            break;
        }
        tail.insert(0, c);
        tail_cells += cell(c);
    }
    format!("{head}…{tail}")
}

/// Text in a terminal style; plain where NO_COLOR is set (no-color.org) or the output is no terminal.
pub fn paint(style: &str, text: &str, tty: bool) -> String {
    let plain = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    if !text.is_empty() && tty && !plain { format!("\x1b[{style}m{text}\x1b[0m") } else { text.to_string() }
}

/// The text without the white space at its end, as Python's str.rstrip() has it.
pub fn rstrip(text: &str) -> &str {
    text.trim_end_matches(chars::space)
}

/// What a line may be broken between: its words, each with the spaces after it, and its Chinese characters, each with
/// the marks that close on it or open before it.
fn words(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut before = ' ';
    for c in line.chars() {
        let kept = chars::space(c) || chars::closes(c) || chars::mark(c) || chars::opens(before)
            || !chars::space(before) && cell(c) < 2 && cell(before) < 2;
        match out.last_mut() {
            Some(last) if kept => last.push(c),
            _ => out.push(c.to_string()),
        }
        before = c;
    }
    out
}

/// The line as rows of at most `room` cells, broken between words, which a terminal does not do by itself. A room
/// under a cell (a terminal too narrow for an indent) breaks the line at each word.
pub fn wrapped(line: &str, room: i64) -> Vec<String> {
    let (mut rows, mut row) = (Vec::new(), String::new());
    for piece in words(line) {
        if !row.is_empty() && cells(rstrip(&format!("{row}{piece}"))) as i64 > room {
            rows.push(rstrip(&row).to_string());
            row.clear();
        }
        row.push_str(&piece);
    }
    rows.push(rstrip(&row).to_string());
    rows
}

/// Control characters, a new line aside, each run of them one space: what reaches the terminal of words that come
/// from elsewhere (a model that reads other people's pages).
fn controls_out(text: &str) -> String {
    let control = |c: char| matches!(c as u32, 0x00..=0x09 | 0x0b..=0x1f | 0x7f..=0x9f);
    let mut out = String::with_capacity(text.len());
    let mut run = false;
    for c in text.chars() {
        if control(c) {
            if !run {
                out.push(' ');
            }
            run = true;
        } else {
            out.push(c);
            run = false;
        }
    }
    out
}

/// What an arrow or another key that is no letter sends, taken out of what is typed: Python's
/// \x1b(?:\[[0-?]*[ -/]*[@-~]|O.|.)?
fn without_sequences(text: &str) -> String {
    let s: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < s.len() {
        if s[i] != '\x1b' {
            out.push(s[i]);
            i += 1;
            continue;
        }
        i += 1;
        match s.get(i) {
            Some('[') => {
                let mut k = i + 1;
                while k < s.len() && ('0'..='?').contains(&s[k]) {
                    k += 1;
                }
                while k < s.len() && (' '..='/').contains(&s[k]) {
                    k += 1;
                }
                if k < s.len() && ('@'..='~').contains(&s[k]) {
                    i = k + 1;
                } else {
                    i += 1;              // \x1b and any one character (the [), as the last alternative takes it
                }
            }
            Some('O') if i + 1 < s.len() && s[i + 1] != '\n' => i += 2,
            Some(&c) if c != '\n' => i += 1,
            _ => {}
        }
    }
    out
}

/// A character Python's str.isprintable() takes: no control, and no space but " ".
fn printable(c: char) -> bool {
    !c.is_control() && (c == ' ' || !c.is_whitespace())
}

// ---------------------------------------------------------------------------------------------- the terminal

/// Where a terminal writes and how wide it is: the standard output, or (to test it) any writer that says whether it is
/// a terminal and how wide.
pub struct Output {
    pub out: Box<dyn Write + Send>,
    pub tty: bool,
    pub columns: Box<dyn Fn() -> usize + Send + Sync>,
}

impl Output {
    /// The standard output, as wide as its terminal (80 where that cannot be told, as Python's has it).
    pub fn stdout() -> Output {
        use std::io::IsTerminal;
        Output { out: Box::new(std::io::stdout()), tty: std::io::stdout().is_terminal(),
                 columns: Box::new(|| match stdout_columns() { Some(n) if n > 0 => n, Some(_) => 80, None => columns() }) }
    }
}

/// Where the keys typed come from: a terminal's descriptor, read a key at a time where the system can; or lines from
/// anything else, `echoed` when it is a terminal that shows them itself (Windows' console gives a line at a time).
pub enum Keys {
    Terminal(i32),
    Lines(Box<dyn std::io::BufRead + Send>, bool),
    None,
}

impl Keys {
    /// The standard input.
    pub fn stdin() -> Keys {
        use std::io::IsTerminal;
        let tty = std::io::stdin().is_terminal();
        if tty && cfg!(unix) {
            Keys::Terminal(0)
        } else {
            Keys::Lines(Box::new(std::io::BufReader::new(std::io::stdin())), tty)
        }
    }
}

/// What is typed with its last word taken back, as Ctrl-W takes it back in a line: the word and the spaces after it
/// (Python's re.sub(r"\S+\s*$", "", typed)); spaces alone stay.
pub fn last_word_taken_back(typed: &mut String) {
    let kept = typed.trim_end().len();
    if kept > 0 {
        let start = typed[..kept].rfind(char::is_whitespace)
            .map_or(0, |i| i + typed[i..].chars().next().map_or(1, char::len_utf8));
        typed.truncate(start);
    }
}

/// A terminal's descriptor read as a stream, as long as it gives anything.
struct Descriptor(i32);

impl std::io::Read for Descriptor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        Ok((SYSTEM.read)(self.0, -1, buf).unwrap_or(0))
    }
}

struct State {
    out: Box<dyn Write + Send>,
    bottom: String,                     // the passing line on the bottom line now
    dim: bool,                          // it is drawn dim
    typed: String,                      // what is typed so far, Enter not pressed yet
    drawn: bool,                        // something is on the bottom line
    closed: bool,
    held: bool,                         // what is written waits (see still)
    waits: String,
    back: Option<Back>,                 // puts back the terminal's own way with keys
}

/// Writes a run's lines and reads what is typed under them (see the module): line() with a line that stays,
/// passing() with one that passes, lines() for what is typed.
pub struct Terminal {
    pub tty: bool,
    columns: Box<dyn Fn() -> usize + Send + Sync>,
    keys: Mutex<Keys>,
    state: Mutex<State>,
}

impl Terminal {
    pub fn new(output: Output, keys: Keys) -> Terminal {
        Terminal { tty: output.tty, columns: output.columns, keys: Mutex::new(keys),
                   state: Mutex::new(State { out: output.out, bottom: String::new(), dim: false, typed: String::new(),
                                             drawn: false, closed: false, held: false, waits: String::new(),
                                             back: None }) }
    }

    /// The standard output and input.
    pub fn stdio() -> Terminal {
        Terminal::new(Output::stdout(), Keys::stdin())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn columns(&self) -> usize {
        (self.columns)()
    }

    /// Something is on the bottom line.
    pub fn drawn(&self) -> bool {
        self.state().drawn
    }

    pub fn closed(&self) -> bool {
        self.state().closed
    }

    /// A line that stays.
    pub fn line(&self, line: &str) {
        let mut s = self.state();
        let clear = if s.drawn { CLEAR } else { "" };
        self.write(&mut s, &format!("{clear}{line}\n"));
        s.bottom.clear();
        s.drawn = false;
        if !s.typed.is_empty() && !s.closed {      // a line that stays goes above what is being typed
            self.draw(&mut s);
        }
    }

    /// While `on`, what is written waits: the screen is being watched for what a step changes on it, and this terminal
    /// may be on that screen.
    pub fn still(&self, on: bool) {
        let mut s = self.state();
        s.held = on && self.tty && !s.closed;
        self.write(&mut s, "");
    }

    fn write(&self, s: &mut State, text: &str) {
        let text = format!("{}{text}", s.waits);
        s.waits = if s.held { text.clone() } else { String::new() };
        if s.held || text.is_empty() {
            return;
        }
        let _ = s.out.write_all(text.as_bytes());
        let _ = s.out.flush();
    }

    /// A line that passes, on the bottom line, dim if `dim`.
    pub fn passing(&self, line: &str, dim: bool) {
        if !self.tty || self.closed() {
            return;
        }
        let mut s = self.state();
        s.bottom = line.to_string();
        s.dim = dim;
        self.draw(&mut s);
    }

    fn draw(&self, s: &mut State) {
        let room = self.columns() as i64 - 1;
        let typed = if s.typed.is_empty() { String::new() } else { format!("{TYPED}{}", s.typed) };
        let plain = format!("{}{typed}", s.bottom);
        let styled = s.dim && !plain.contains('\n') && cells(&plain) as i64 <= room;
        let shown = if styled { format!("{}{typed}", paint(DIM, &s.bottom, self.tty)) } else { fitted(&plain, room) };
        self.write(s, &format!("{CLEAR}{shown}"));
        s.drawn = true;
    }

    /// What is typed, a line at a time ("" for Enter alone), each given to `each`, until the input or the run ends. On
    /// a terminal the keys are read as they come and drawn here: the terminal's own echo would be wiped each time the
    /// bottom line is rewritten. Where keys cannot be read so, it is that echo, and the line it leaves behind at Enter
    /// is taken away. Not the keys that come while own_keys(): Kalino may type into the very terminal it runs in, and
    /// what it types there is nobody's words to it.
    pub fn lines(&self, own_keys: &dyn Fn() -> bool, each: &mut dyn FnMut(String)) {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        let cbreak = match &*keys {
            Keys::Terminal(fd) if self.tty => match self.changed_until_the_end(|| (SYSTEM.cbreak)(*fd)) {
                Some(cbreak) => cbreak,
                None => return,
            },
            _ => false,
        };
        match (&mut *keys, cbreak) {
            (Keys::Terminal(fd), true) => {
                let fd = *fd;
                let mut pending: Vec<u8> = Vec::new();      // a character cut in two: the rest is on its way
                let mut buf = [0u8; 4096];
                while !self.closed() {
                    let n = match (SYSTEM.read)(fd, 200, &mut buf) {
                        None => return,
                        Some(0) => continue,
                        Some(n) => n,
                    };
                    pending.extend_from_slice(&buf[..n]);
                    let whole = match std::str::from_utf8(&pending) {
                        Ok(t) => t.len(),
                        Err(e) if e.error_len().is_none() => e.valid_up_to(),
                        Err(_) => pending.len(),
                    };
                    let text = String::from_utf8_lossy(&pending[..whole]).replace('\u{fffd}', "");
                    pending.drain(..whole);
                    let typed = without_sequences(&text).replace("\r\n", "\n").replace('\t', " ");
                    if !own_keys() {
                        self.take(&typed, each);
                    }
                }
            }
            (Keys::Terminal(0), false) => {
                let stdin = std::io::stdin();
                self.lines_of(&mut stdin.lock(), true, own_keys, each);
            }
            (Keys::Terminal(fd), false) => {
                let fd = *fd;
                self.lines_of(&mut std::io::BufReader::new(Descriptor(fd)), true, own_keys, each);
            }
            (Keys::Lines(read, echoed), _) => {
                let echoed = *echoed;
                self.lines_of(read.as_mut(), echoed, own_keys, each);
            }
            (Keys::None, _) => {}
        }
    }

    /// Lines as they come, where keys are not read one at a time: on a terminal it is its own echo that shows them,
    /// and the line it leaves behind at Enter is taken away.
    fn lines_of(&self, read: &mut dyn std::io::BufRead, echoed: bool, own_keys: &dyn Fn() -> bool,
                each: &mut dyn FnMut(String)) {
        // A click in Windows' older console window selects text, and until a key is pressed there whatever writes to
        // it stands still, the run with it: not while it runs (ENABLE_EXTENDED_FLAGS on, ENABLE_QUICK_EDIT_MODE off).
        self.changed_until_the_end(|| Some(console_mode(Console::In, 0x0080, 0x0040)));
        let mut line = String::new();
        while matches!(read.read_line(&mut line), Ok(n) if n > 0) {
            if self.tty && echoed && !self.closed() {
                let mut s = self.state();
                self.write(&mut s, "\x1b[A");
                self.draw(&mut s);
            }
            if !own_keys() {
                each(line.trim_end_matches(['\r', '\n']).to_string());
            }
            line.clear();
        }
    }

    /// The keys added to what is typed; each line they finish. Whoever types sees it at once.
    fn take(&self, keys: &str, each: &mut dyn FnMut(String)) {
        self.still(false);
        for c in keys.chars() {
            let mut line = None;
            {
                let mut s = self.state();
                match c {
                    '\r' | '\n' => line = Some(std::mem::take(&mut s.typed)),
                    '\x7f' | '\x08' => {
                        s.typed.pop();
                    }
                    '\x15' => s.typed.clear(),                   // Ctrl-U: all of it
                    '\x17' => last_word_taken_back(&mut s.typed), // Ctrl-W: its last word
                    c if printable(c) => s.typed.push(c),
                    _ => {}
                }
                if !s.closed {
                    self.draw(&mut s);
                }
            }
            if let Some(line) = line {
                each(line);
            }
        }
    }

    /// The terminal changed (`change`, which gives what puts it back) for as long as the run goes on: whether the run
    /// is over, the change and what puts it back, all under the lock, as Python does them under its own. A close() in
    /// between would find nothing to put back, and the terminal would not show what is typed after kalino has ended.
    /// None when the run is over (nothing changed); else whether it changed.
    fn changed_until_the_end(&self, change: impl FnOnce() -> Option<Back>) -> Option<bool> {
        let mut s = self.state();
        if s.closed {
            return None;
        }
        match change() {
            Some(back) => {
                s.back = Some(back);
                Some(true)
            }
            None => Some(false),
        }
    }

    /// The terminal's own way with keys put back, if this changed it; for a process that ends before close().
    pub fn restore(&self) {
        let back = self.state().back.take();
        if let Some(back) = back {
            back();
        }
    }

    /// The run is over: the bottom line goes, so what is written next starts on a clean line, and the terminal takes
    /// its keys as before.
    pub fn close(&self) {
        self.still(false);
        let mut s = self.state();
        s.closed = true;
        if s.drawn {
            self.write(&mut s, CLEAR);
            s.drawn = false;
        }
        drop(s);
        self.restore();
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::Terminal;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    #[test]
    fn closing_restores_once_and_rejects_late_changes() {
        let terminal = Terminal::stdio();
        let count = Arc::new(AtomicUsize::new(0));
        let restored = count.clone();
        assert_eq!(terminal.changed_until_the_end(|| {
            assert!(terminal.state.try_lock().is_err());
            Some(Box::new(move || { restored.fetch_add(1, Ordering::SeqCst); }))
        }), Some(true));
        terminal.close();
        assert_eq!(terminal.changed_until_the_end(|| panic!("already closed")), None);
        drop(terminal);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}

// ---------------------------------------------------------------------------------------------- the views

/// What a run shows as it goes, and what is typed back to it. Each view shows its own part of this; the default,
/// nothing.
pub trait View: Send + Sync {
    /// A line of the trace.
    fn traced(&self, _line: &str, _passing: bool) {}
    /// The user's words so far, then as they finished them ("" when there turned out to be none).
    fn heard(&self, _text: &str, _final: bool) {}
    /// A step Kalino took, or tried.
    fn step(&self, _text: &str, _done: bool) {}
    /// Words of Kalino's to the user.
    fn said(&self, _text: &str) {}
    /// Something the user should know that is nobody's words (the microphone broke).
    fn note(&self, _text: &str) {}
    /// How things stand now; `unsaid`: Kalino has stopped, and none of its words said so.
    fn state(&self, _text: &str, _unsaid: bool) {}
    /// Whether the screen is being watched for what a step changes on it: a view that is on the screen keeps as it is
    /// meanwhile, else each step would look as if the screen had moved on by itself, and be planned from again.
    fn still(&self, _on: bool) {}
    /// What is typed, a line at a time; not the keys that come while own_keys(): Kalino presses those itself.
    fn lines(&self, _own_keys: &dyn Fn() -> bool, _each: &mut dyn FnMut(String)) {}
    /// The run is over.
    fn close(&self) {}
}

/// A view that shows nothing.
pub struct Quiet;

impl View for Quiet {}

/// Where Timeline's lines go: a terminal, or anything that takes a line.
pub enum Echo {
    Terminal(Arc<Terminal>),
    Line(Box<dyn Fn(&str) + Send + Sync>),
}

/// The trace as it is written, every line of it, to develop with. A line goes to `echo`; a Terminal also takes those
/// that pass, and gives what is typed.
pub struct Timeline {
    pub echo: Echo,
}

impl Timeline {
    pub fn new(echo: Option<Echo>) -> Timeline {
        Timeline { echo: echo.unwrap_or_else(|| Echo::Terminal(Arc::new(Terminal::stdio()))) }
    }
}

impl View for Timeline {
    fn traced(&self, line: &str, passing: bool) {
        match (&self.echo, passing) {
            (Echo::Terminal(t), false) => t.line(line),
            (Echo::Line(f), false) => f(line),
            (Echo::Terminal(t), true) => t.passing(line, false),
            (Echo::Line(_), true) => {}
        }
    }

    fn still(&self, on: bool) {
        if let Echo::Terminal(t) = &self.echo {
            t.still(on);
        }
    }

    fn lines(&self, own_keys: &dyn Fn() -> bool, each: &mut dyn FnMut(String)) {
        if let Echo::Terminal(t) = &self.echo {
            t.lines(own_keys, each);
        }
    }

    fn close(&self) {
        if let Echo::Terminal(t) = &self.echo {
            t.close();
        }
    }
}

struct Talk {
    words: String,                      // the user's words while they are being heard
    now: String,                        // how things stand
    unsaid: bool,                       // that is a stop nobody has said in words
}

/// What the user needs and no more. The bottom line is always there: the words being heard, else how things stand.
/// Where there is no bottom line (a pipe, a file), a stop that was not said in words is a line of its own. The words of
/// a model that reads other people's pages come through here: a control character in them reaches no terminal.
pub struct Conversation {
    pub terminal: Arc<Terminal>,
    talk: Mutex<Talk>,
}

impl Conversation {
    pub fn new(terminal: Option<Arc<Terminal>>) -> Conversation {
        Conversation { terminal: terminal.unwrap_or_else(|| Arc::new(Terminal::stdio())),
                       talk: Mutex::new(Talk { words: String::new(), now: String::new(), unsaid: false }) }
    }

    fn talk(&self) -> MutexGuard<'_, Talk> {
        self.talk.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A line that stays, `mark` in this style before it and its further rows under where it begins. How things stood
    /// is over with it: the bottom line waits for how they stand now.
    fn stays(&self, t: &mut Talk, text: &str, mark: &str, style: &str) {
        if self.terminal.closed() {            // a step that ends once the run is over is shown to nobody
            return;
        }
        let tty = self.terminal.tty;
        let under = format!("{INDENT}{}", " ".repeat(if mark.is_empty() { 0 } else { mark.chars().count() + 1 }));
        let mut lines: Vec<String> = controls_out(text).split('\n').map(str::to_string).collect();
        if tty {
            let room = self.terminal.columns() as i64 - under.chars().count() as i64 - 1;
            lines = lines.iter().flat_map(|line| wrapped(line, room)).collect();
        }
        let first = if mark.is_empty() { INDENT.to_string() }
                    else { format!("{INDENT}{} ", if style.is_empty() { mark.to_string() } else { paint(style, mark, tty) }) };
        let shown: Vec<String> = lines.iter().enumerate()
            .map(|(i, line)| format!("{}{line}", if i > 0 { &under } else { &first })).collect();
        self.terminal.line(&shown.join("\n"));
        t.now.clear();
        self.bottom(t);
    }

    fn bottom(&self, t: &Talk) {
        let shown = if t.words.is_empty() { t.now.clone() } else { tr("You: {text}", &[("text", &t.words)]) };
        if !shown.is_empty() || self.terminal.drawn() {
            let line = if shown.is_empty() { String::new() } else { format!("{INDENT}{}", controls_out(&shown)) };
            self.terminal.passing(&line, t.words.is_empty());
        }
    }
}

impl View for Conversation {
    fn heard(&self, text: &str, final_: bool) {
        self.still(false);                     // new words void what is being watched
        let mut t = self.talk();
        t.words = if final_ { String::new() } else { text.to_string() };
        if final_ && !text.is_empty() {
            self.stays(&mut t, &tr("You: {text}", &[("text", text)]), "", "");
        } else {
            self.bottom(&t);
        }
    }

    fn step(&self, text: &str, done: bool) {
        let mut t = self.talk();
        if done {
            self.stays(&mut t, text, TICK, ACCENT);
        } else {
            self.stays(&mut t, &tr("{step}: it did not work", &[("step", text)]), CROSS, "");
        }
    }

    fn said(&self, text: &str) {
        let mut t = self.talk();
        self.stays(&mut t, &tr("SkyVox: {line}", &[("line", text)]), "", "");
    }

    fn note(&self, text: &str) {
        let mut t = self.talk();
        self.stays(&mut t, text, "", "");
    }

    fn state(&self, text: &str, unsaid: bool) {
        let mut t = self.talk();
        if text == t.now {
            return;
        }
        let told = t.unsaid;
        t.unsaid = unsaid;
        t.now = text.to_string();
        if !self.terminal.tty {
            if unsaid && !told {
                self.stays(&mut t, text, "", "");
                t.now = text.to_string();
            }
        } else if t.words.is_empty() {
            self.bottom(&t);
        }
    }

    fn still(&self, on: bool) {
        self.terminal.still(on);
    }

    fn lines(&self, own_keys: &dyn Fn() -> bool, each: &mut dyn FnMut(String)) {
        self.terminal.lines(own_keys, each);
    }

    fn close(&self) {
        self.terminal.close();
    }
}
