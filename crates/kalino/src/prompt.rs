//! kalino in a terminal, before a session begins: the lines it says, one column in as Claude Code's are; a step under
//! way, with its turning mark, and one done, with its ✓; a question and its typed answer; one picked from a list with
//! the arrow keys; and a list of things to come, each ticked as it does. Written through the terminal of screen.

use crate::screen::{self, Key};
use kalino_base::lang::tr;
use kalino_engine::chars;
use kalino_engine::terminal::{cells, paint, rstrip, wrapped, ACCENT, DIM, INDENT, TICK};
use std::time::{Duration, Instant};

/// A question's style; an option's explanation is DIM, the one at hand ACCENT.
pub const BOLD: &str = "1";

/// The mark of a step under way, one a tenth of a second.
pub const TURNING: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// Seconds between two of its shapes.
pub const TURN: f64 = 0.1;

/// An option of a pick: its name, and what it is (drawn dim after it), which may be empty.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub name: String,
    pub about: String,
}

impl From<&str> for Choice {
    fn from(name: &str) -> Choice {
        Choice { name: name.to_string(), about: String::new() }
    }
}

impl From<String> for Choice {
    fn from(name: String) -> Choice {
        Choice { name, about: String::new() }
    }
}

impl From<(String, String)> for Choice {
    fn from((name, about): (String, String)) -> Choice {
        Choice { name, about }
    }
}

// ---------------------------------------------------------------------------------------------- lines

/// Text cut to fit in `room` cells, … where it was cut: one row of the terminal each, so a drawing can be drawn over.
pub fn cut(text: &str, room: i64) -> String {
    if cells(text) as i64 <= room {
        return text.to_string();
    }
    let (mut out, mut used) = (String::new(), 0);
    for c in text.chars() {
        let c_cells = cells(&c.to_string());
        if (used + c_cells) as i64 > room - 1 {
            break;
        }
        out.push(c);
        used += c_cells;
    }
    out + "…"
}

fn painted(style: &str, text: &str) -> String {
    paint(style, text, screen::tty())
}

/// The cells a row has left after its indent and `taken` more.
fn room(taken: i64) -> i64 {
    screen::columns() as i64 - INDENT.len() as i64 - 1 - taken
}

/// Text as rows that begin at `indent`, a long line of it broken. Off a terminal a line stays whole.
fn rows_of(text: &str, indent: &str) -> String {
    let room = room(indent.len() as i64 - INDENT.len() as i64);
    let tty = screen::tty();
    let rows: Vec<String> = text.split('\n')
        .flat_map(|line| if tty { wrapped(line, room) } else { vec![rstrip(line).to_string()] }).collect();
    rows.iter().map(|row| if row.is_empty() { String::new() } else { format!("{indent}{row}") }).collect::<Vec<_>>().join("\n")
}

/// Lines of the start, indented as its questions are.
pub fn say(text: &str) {
    say_in("", text)
}

/// Lines of the start in a style.
pub fn say_in(style: &str, text: &str) {
    let rows: Vec<String> = rows_of(text, INDENT).split('\n').map(|row| {
        if !style.is_empty() && !row.is_empty() {
            format!("{INDENT}{}", painted(style, &row[INDENT.len()..]))
        } else {
            row.to_string()
        }
    }).collect();
    screen::print(&rows.join("\n"));
}

/// Lines under the one before them, further in: what goes with it.
pub fn note(text: &str) {
    screen::print(&rows_of(text, &INDENT.repeat(3)));
}

/// The seconds a step took, as done shows them.
pub fn took(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        format!("{:.0} min {:02.0} s", (seconds / 60.0).floor(), seconds.rem_euclid(60.0))
    }
}

/// A step done: ✓, what it gave, and the seconds it took, dim.
pub fn done(text: &str, seconds: Option<f64>) {
    let rows = rows_of(text, &INDENT.repeat(3));
    let rows = rows.trim_start_matches(chars::space);      // under the ✓, further rows begin where the first does
    let after = seconds.map(|s| painted(DIM, &format!(" · {}", took(s)))).unwrap_or_default();
    screen::print(&format!("{INDENT}{} {rows}{after}", painted(ACCENT, TICK)));
}

/// Waits until finished(), saying meanwhile what is under way: a turning mark, `label` (as it is by then), then how
/// `far` it is, or `…` and the seconds since `began` when that cannot be told (an empty `far`); redrawn in place on a
/// terminal, elsewhere each label once. Nothing when it is finished already. The lines `news` gives (each once, as it
/// comes) are said above it, the last of them once it is finished too.
pub fn under_way(label: &dyn Fn() -> String, finished: &dyn Fn() -> bool, began: Instant, far: &dyn Fn() -> String,
                 news: &dyn Fn() -> Vec<String>) {
    let (mut turn, mut said) = (0usize, String::new());
    while !finished() {
        let lines = news();
        if !lines.is_empty() && turn > 0 && screen::tty() {
            screen::write("\r\x1b[K");           // the turning row, given to them
        }
        for line in lines {
            say(&line);
        }
        let now = label();
        if screen::tty() {
            let how = far();
            let line = if how.is_empty() { cut(&format!("{now}…"), room(9)) } else { cut(&format!("{now} {how}"), room(2)) };
            let seconds = if how.is_empty() { painted(DIM, &format!(" {:.0} s", began.elapsed().as_secs_f64())) }
                          else { String::new() };
            screen::write(&format!("\r\x1b[K{INDENT}{} {line}{seconds}",
                                   painted(ACCENT, &TURNING[turn % TURNING.len()].to_string())));
        } else if now != said {
            screen::print(&format!("{INDENT}{now}…"));
        }
        turn += 1;
        said = now;
        std::thread::sleep(Duration::from_secs_f64(TURN));
    }
    if turn > 0 && screen::tty() {
        screen::write("\r\x1b[K");
    }
    for line in news() {
        say(&line);
    }
}

/// Things that come one by one, each on a row with a turning mark until it is there, then a ✓: `things` says which
/// there are and whether each is, asked again `every` seconds until all of them are, with a `hint` dim under them
/// meanwhile. On a terminal the rows are drawn over; elsewhere each one is said once, when it is there.
pub fn ticking(things: &mut dyn FnMut() -> Vec<(String, bool)>, hint: &dyn Fn() -> String, every: f64) {
    let (mut turn, mut drawn) = (0usize, 0usize);
    let mut told: Vec<String> = Vec::new();
    loop {
        let now = things();
        if !screen::tty() {
            let came: Vec<String> = now.iter().filter(|(n, here)| *here && !told.contains(n)).map(|(n, _)| n.clone()).collect();
            for name in came {
                done(&name, None);
                told.push(name);
            }
        }
        let (looked, over) = (Instant::now(), now.iter().all(|(_, here)| *here));
        loop {
            if screen::tty() {
                let mut rows: Vec<String> = now.iter().map(|(name, here)| {
                    let mark = if *here { TICK.to_string() } else { TURNING[turn % TURNING.len()].to_string() };
                    format!("{}{} {}", INDENT.repeat(3), painted(ACCENT, &mark), cut(name, room(4)))
                }).collect();
                let below = if over { String::new() } else { hint() };
                if !below.is_empty() {
                    rows.push(String::new());
                    rows.push(format!("{}{}", INDENT.repeat(3), painted(DIM, &cut(&below, room(2)))));
                }
                drawn = draw(&rows, drawn);
            }
            if over {
                return;
            }
            turn += 1;
            std::thread::sleep(Duration::from_secs_f64(TURN));
            if looked.elapsed().as_secs_f64() >= every {
                break;
            }
        }
    }
}

/// A long shell command as lines to copy and run: broken before its options (a quoted part kept whole), each line
/// but the last ending in a backslash.
pub fn shell_lines(command: &str, room: usize) -> Vec<String> {
    let mut groups: Vec<Vec<String>> = Vec::new();     // the program and its words, each option with its value, the words after
    for w in shell_words(command) {
        match groups.last_mut() {
            Some(last) if !w.starts_with('-') && (!last[0].starts_with('-') || last.len() == 1) => last.push(w),
            _ => groups.push(vec![w]),
        }
    }
    let mut lines = vec![String::new()];
    for g in groups.iter().map(|g| g.join(" ")) {
        let last = lines.last_mut().unwrap();
        if !last.is_empty() && (last.chars().count() + 1 + g.chars().count()) as i64 > room as i64 - 2 {
            lines.push(g);
        } else {
            *last = format!("{last} {g}").trim().to_string();
        }
    }
    let n = lines.len();
    lines.into_iter().enumerate().map(|(i, l)| if i + 1 < n { format!("{l} \\") } else { l }).collect()
}

/// The words of a shell command, a quoted part of one kept whole: Python's (?:[^\s'"]+|'[^']*'|"[^"]*")+ found in it.
fn shell_words(command: &str) -> Vec<String> {
    let s: Vec<char> = command.chars().collect();
    let piece = |i: usize| -> Option<usize> {       // where a piece starting at i ends
        match s[i] {
            q @ ('\'' | '"') => s[i + 1..].iter().position(|&c| c == q).map(|k| i + 1 + k + 1),
            c if c.is_whitespace() => None,
            _ => Some(i + s[i..].iter().take_while(|c| !c.is_whitespace() && **c != '\'' && **c != '"').count()),
        }
    };
    let (mut out, mut i) = (Vec::new(), 0);
    while i < s.len() {
        let start = i;
        while i < s.len() {
            match piece(i) {
                Some(end) => i = end,
                None => break,
            }
        }
        if i == start {
            i += 1;
        } else {
            out.push(s[start..i].iter().collect());
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------- a typed answer

/// A blank line, then what a typed answer is, dim, above its prompt.
fn about(text: &str) {
    screen::print("");
    if !text.is_empty() {
        say_in(DIM, text);
    }
}

/// What the user types after this short prompt, with what it is above it; empty when the input has ended.
pub fn ask(prompt: &str, about_it: &str) -> String {
    about(about_it);
    screen::write(&format!("{INDENT}{}", painted(BOLD, prompt)));
    screen::read_line().unwrap_or_default().trim().to_string()
}

/// A secret the user types after this short prompt, not shown, with what it is above it.
pub fn ask_hidden(prompt: &str, about_it: &str) -> String {
    about(about_it);
    screen::secret(&format!("{INDENT}{}", painted(BOLD, prompt))).trim().to_string()
}

// ---------------------------------------------------------------------------------------------- picking from a list

/// A question as drawn, as Claude Code draws its own: a blank row, the question, a blank row, each option numbered on
/// its row (the one `at` marked ❯ and in the accent colour, what it is after a dim ·), then a blank row and the keys,
/// dim. Each fits in one row.
pub fn rows(title: &str, options: &[Choice], at: Option<usize>, hint: &str) -> Vec<String> {
    let room = room(0);
    let digits = options.len().to_string().len();
    let mut out = vec![String::new(), format!("{INDENT}{}", painted(BOLD, &cut(title, room))), String::new()];
    for (i, o) in options.iter().enumerate() {
        let mark = if Some(i) == at { '❯' } else { ' ' };
        let about = if o.about.is_empty() { String::new() } else { format!(" · {}", o.about) };
        let line = cut(&format!("{mark} {:>digits$}. {}{about}", i + 1, o.name), room);
        let (head, rest) = match line.split_once(" · ") {
            Some((h, r)) => (h.to_string(), r.to_string()),
            None => (line.clone(), String::new()),
        };
        let head = if Some(i) == at { painted(ACCENT, &head) } else { head };
        let rest = if rest.is_empty() { String::new() } else { painted(DIM, &format!(" · {rest}")) };
        out.push(format!("{INDENT}{head}{rest}"));
    }
    if !hint.is_empty() {
        out.push(String::new());
        out.push(format!("{INDENT}{}", painted(DIM, &cut(hint, room))));
    }
    out
}

/// These rows, drawn over the `over` rows drawn last, each cleared only once it is written, so nothing blinks; how
/// many were drawn.
pub fn draw(rows: &[String], over: usize) -> usize {
    let up = if over > 0 { format!("\x1b[{over}A") } else { String::new() };
    let body: String = rows.iter().map(|r| format!("{r}\x1b[K\n")).collect();
    screen::write(&format!("{up}\r{body}\x1b[J"));
    rows.len()
}

/// The option the user picks: ↑ ↓ (or j k) move, Enter picks, a digit picks that one, Esc (or q) leaves (None). Once
/// picked, the question folds into one line with the answer. Input that is no terminal (a pipe, a file) takes the
/// option's number and Enter.
pub fn pick(title: &str, options: &[Choice], at: usize) -> Option<usize> {
    if !screen::input_tty() {
        return typed(title, options);
    }
    screen::with_keys(|keys| pick_with(title, options, at, keys))
}

/// pick, with the keys read by `keys`.
pub fn pick_with(title: &str, options: &[Choice], mut at: usize, keys: &mut dyn FnMut() -> Key) -> Option<usize> {
    let hint = tr("↑↓ to select · Enter to confirm · Esc to exit", &[]);
    let mut drawn = draw(&rows(title, options, Some(at), &hint), 0);
    loop {
        let k = keys();
        let chosen = match k {
            Key::Up | Key::Down => {
                let step = if k == Key::Down { 1 } else { -1 };
                at = (at as i64 + step).rem_euclid(options.len() as i64) as usize;
                drawn = draw(&rows(title, options, Some(at), &hint), drawn);
                continue;
            }
            Key::Esc => None,
            Key::Enter => Some(at),
            Key::Char(c) => match c.to_digit(10) {
                Some(n) if n >= 1 && (n as usize) <= options.len() => Some(n as usize - 1),
                _ => continue,
            },
            Key::Other => continue,
        };
        let name = chosen.map(|i| options[i].name.clone()).unwrap_or_default();
        let gap = if title.chars().last().is_some_and(|c| cells(&c.to_string()) == 2) { "" } else { " " };   // a wide colon has its own space after it
        let folded = if name.is_empty() { Vec::new() }
                     else { vec![String::new(), format!("{INDENT}{}{gap}{}", painted(BOLD, title), painted(ACCENT, &name))] };
        draw(&folded, drawn);
        return chosen;
    }
}

fn typed(title: &str, options: &[Choice]) -> Option<usize> {
    for row in rows(title, options, None, "") {
        screen::print(&row);
    }
    let got = ask(&tr("Enter a number: ", &[]), "");
    let n: usize = got.parse().ok().filter(|_| !got.is_empty() && got.chars().all(|c| c.is_ascii_digit()))?;
    (1..=options.len()).contains(&n).then(|| n - 1)
}
