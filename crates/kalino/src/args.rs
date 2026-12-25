//! A command line read as Python's argparse reads it, and its help, usage and errors written as argparse writes them,
//! word for word.
//! Only what kalino's parsers use is here: options and positionals, one value, an optional one, any number or at least
//! one, a switch, an option given again (append), choices, a type, the help and the version, and commands, each a
//! parser of its own. The rules are argparse's own (Python 3.12), ported step by step: how a line is matched to its
//! arguments, an option named by the start of its name, the usage wrapped, the help's columns, and its text wrapped
//! as textwrap wraps it.

use kalino_base::py::repr_str as repr;

/// What an argument holds once read.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
}

impl Value {
    pub fn str(&self) -> &str {
        match self {
            Value::Str(s) => s,
            _ => "",
        }
    }

    pub fn flag(&self) -> bool {
        matches!(self, Value::Bool(true))
    }

    pub fn strings(&self) -> Vec<String> {
        match self {
            Value::List(v) => v.iter().map(|x| x.str().to_string()).collect(),
            Value::Str(s) => vec![s.clone()],
            _ => Vec::new(),
        }
    }
}

/// How many values an argument takes: argparse's nargs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Nargs {
    One,                    // None
    Maybe,                  // "?"
    Any,                    // "*"
    Some,                   // "+"
    Rest,                   // argparse.PARSER: a command and all after it
    No,                     // 0: a switch
}

/// Why a value was not taken: argparse's "invalid <type> value", or the words of the type itself
/// (argparse.ArgumentTypeError).
pub enum Refused {
    Invalid,
    Said(String),
}

/// A type: its name, as an error names it, and what makes a value of a string.
pub type Kind = (&'static str, fn(&str) -> Result<Value, Refused>);

pub const INT: Kind = ("int", |s| python_int(s).map(Value::Int).ok_or(Refused::Invalid));
pub const FLOAT: Kind = ("float", |s| python_float(s).map(Value::Float).ok_or(Refused::Invalid));

fn python_int(s: &str) -> Option<i64> {
    let t = s.trim();
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    t.replace('_', "").parse().ok()
}

/// Python's float() of a string, as a type reads it.
pub fn python_float(s: &str) -> Option<f64> {
    let t = s.trim();
    let named = t.strip_prefix(['+', '-']).unwrap_or(t).to_ascii_lowercase();
    if matches!(named.as_str(), "inf" | "infinity" | "nan") {
        return t.to_ascii_lowercase().parse().ok();
    }
    if t.contains("__") || t.starts_with('_') || t.ends_with('_') || !t.chars().all(|c| c.is_ascii_alphanumeric() || "+-._".contains(c)) {
        return None;
    }
    t.replace('_', "").parse().ok()
}

/// What an argument does when it is given.
pub enum Does {
    Store,
    StoreTrue,
    Append,
    Help,
    Version(String),
    Commands(Vec<(String, Parser)>),
}

pub struct Arg {
    pub flags: Vec<String>,          // its option strings; none for a positional
    pub dest: String,
    pub nargs: Nargs,
    pub does: Does,
    pub kind: Option<Kind>,
    pub choices: Option<Vec<String>>,
    pub metavar: Option<String>,
    pub help: Option<String>,
    pub default: Option<Value>,      // None: argparse.SUPPRESS, nothing set when it is not given
    pub required: bool,
    pub listed: Vec<(String, String)>,    // a command's: each command with help, as the help lists it
}

/// argparse.SUPPRESS as a help: the switch is read, and neither the usage nor the help names it.
pub const SUPPRESS: &str = "==SUPPRESS==";

impl Arg {
    /// Whether the usage and the help name it (argparse.SUPPRESS).
    fn shown(&self) -> bool {
        self.help.as_deref() != Some(SUPPRESS)
    }

    pub fn help(&mut self, text: &str) -> &mut Arg {
        self.help = Some(text.to_string());
        self
    }

    pub fn metavar(&mut self, name: &str) -> &mut Arg {
        self.metavar = Some(name.to_string());
        self
    }

    pub fn dest(&mut self, name: &str) -> &mut Arg {
        self.dest = name.to_string();
        self
    }

    pub fn nargs(&mut self, n: Nargs) -> &mut Arg {
        self.nargs = n;
        self
    }

    pub fn kind(&mut self, kind: Kind) -> &mut Arg {
        self.kind = Some(kind);
        self
    }

    pub fn choices(&mut self, names: &[&str]) -> &mut Arg {
        self.choices = Some(names.iter().map(|s| s.to_string()).collect());
        self
    }

    pub fn default(&mut self, value: Value) -> &mut Arg {
        self.default = Some(value);
        self
    }

    pub fn store_true(&mut self) -> &mut Arg {
        self.does = Does::StoreTrue;
        self.nargs = Nargs::No;
        if self.default == Some(Value::None) {
            self.default = Some(Value::Bool(false));
        }
        self
    }

    pub fn append(&mut self) -> &mut Arg {
        self.does = Does::Append;
        self
    }

    /// The names it is known by in an error: its option strings, else its metavar or dest.
    fn name(&self) -> String {
        if !self.flags.is_empty() {
            self.flags.join("/")
        } else {
            self.metavar.clone().unwrap_or_else(|| self.dest.clone())
        }
    }
}

/// The values a line was read as, by dest, in the order argparse sets them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Namespace(pub Vec<(String, Value)>);

impl Namespace {
    pub fn get(&self, dest: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == dest).map(|(_, v)| v)
    }

    pub fn set(&mut self, dest: &str, value: Value) {
        match self.0.iter_mut().find(|(k, _)| k == dest) {
            Some(slot) => slot.1 = value,
            None => self.0.push((dest.to_string(), value)),
        }
    }

    pub fn has(&self, dest: &str) -> bool {
        self.get(dest).is_some()
    }

    pub fn take(&mut self, dest: &str) -> Option<Value> {
        let i = self.0.iter().position(|(k, _)| k == dest)?;
        Some(self.0.remove(i).1)
    }
}

/// How reading a line ended, when it did not end in its values: what to print where, and the exit code (0 after the
/// help or the version, 2 after an error).
#[derive(Debug, PartialEq)]
pub struct Exit {
    pub code: i32,
    pub out: String,
    pub err: String,
}

pub struct Parser {
    pub prog: String,
    pub description: Option<String>,
    pub args: Vec<Arg>,
    pub defaults: Vec<(String, Value)>,
    pub allow_abbrev: bool,
    pub columns: Option<usize>,      // the terminal's width the help is written for; asked for when not set
}

impl Parser {
    /// A parser with -h and --help, as argparse.ArgumentParser(prog) makes it.
    pub fn new(prog: &str) -> Parser {
        let mut p = Parser::bare(prog);
        p.arg(&["-h", "--help"]).help("show this help message and exit");
        let help = p.args.last_mut().unwrap();
        help.does = Does::Help;
        help.nargs = Nargs::No;
        help.default = None;
        help.dest = String::new();
        p
    }

    /// One without a help of its own (add_help=False).
    pub fn bare(prog: &str) -> Parser {
        Parser { prog: prog.to_string(), description: None, args: Vec::new(), defaults: Vec::new(), allow_abbrev: true,
                 columns: None }
    }

    pub fn description(&mut self, text: &str) -> &mut Parser {
        self.description = Some(text.to_string());
        self
    }

    /// set_defaults: what each dest holds when no argument sets it; an argument added after takes it as its default.
    pub fn set_defaults(&mut self, values: Vec<(String, Value)>) {
        for (k, v) in values {
            for a in self.args.iter_mut().filter(|a| a.dest == k) {
                a.default = Some(v.clone());
            }
            match self.defaults.iter_mut().find(|(d, _)| *d == k) {
                Some(slot) => slot.1 = v,
                None => self.defaults.push((k, v)),
            }
        }
    }

    /// add_argument: an option (its strings start with -) or a positional (its name).
    pub fn arg(&mut self, flags: &[&str]) -> &mut Arg {
        let positional = !flags[0].starts_with('-');
        let dest = if positional {
            flags[0].to_string()
        } else {
            let long = flags.iter().find(|f| f.starts_with("--")).unwrap_or(&flags[0]);
            long.trim_start_matches('-').replace('-', "_")
        };
        let default = self.defaults.iter().find(|(k, _)| *k == dest).map(|(_, v)| v.clone()).unwrap_or(Value::None);
        self.args.push(Arg {
            flags: if positional { Vec::new() } else { flags.iter().map(|s| s.to_string()).collect() },
            dest, nargs: Nargs::One, does: Does::Store, kind: None, choices: None, metavar: None, help: None,
            default: Some(default), required: positional, listed: Vec::new(),
        });
        self.args.last_mut().unwrap()
    }

    /// --version: the version printed, and nothing else done.
    pub fn version(&mut self, text: &str) {
        let a = self.arg(&["--version"]);
        a.help("show program's version number and exit");
        a.does = Does::Version(text.to_string());
        a.nargs = Nargs::No;
        a.default = None;
        a.dest = String::new();
    }

    /// add_subparsers(dest, required=True): commands, each with its parser, added with command().
    pub fn commands(&mut self, dest: &str) {
        let a = self.arg(&[dest]);
        a.does = Does::Commands(Vec::new());
        a.nargs = Nargs::Rest;
        a.required = true;
        a.default = Some(Value::None);
    }

    /// add_parser: a command, its help as the list of commands shows it, and its parser to fill.
    pub fn command(&mut self, name: &str, help: &str) -> &mut Parser {
        let prog = format!("{} {name}", self.prog);
        let a = self.args.iter_mut().find(|a| matches!(a.does, Does::Commands(_))).expect("no commands");
        a.listed.push((name.to_string(), help.to_string()));
        let mut names: Vec<String> = Vec::new();
        if let Does::Commands(all) = &mut a.does {
            all.push((name.to_string(), Parser::new(&prog)));
            names = all.iter().map(|(n, _)| n.clone()).collect();
        }
        a.choices = Some(names);
        match &mut a.does {
            Does::Commands(all) => &mut all.last_mut().unwrap().1,
            _ => unreachable!(),
        }
    }

    pub fn command_named(&self, name: &str) -> Option<&Parser> {
        self.args.iter().find_map(|a| match &a.does {
            Does::Commands(all) => all.iter().find(|(n, _)| n == name).map(|(_, p)| p),
            _ => None,
        })
    }

    // ------------------------------------------------------------------------------------------ reading a line

    /// parse_args: the values, or how it ended (the help, the version, an error with the arguments left over too).
    pub fn parse(&self, line: &[String]) -> Result<Namespace, Exit> {
        let (ns, extras) = self.parse_known(line, Namespace::default())?;
        if !extras.is_empty() {
            return Err(self.error(&format!("unrecognized arguments: {}", extras.join(" "))));
        }
        Ok(ns)
    }

    /// parse_known_args: the values, and the arguments that are none of this parser's, in their order.
    pub fn parse_known(&self, line: &[String], mut ns: Namespace) -> Result<(Namespace, Vec<String>), Exit> {
        for a in &self.args {
            if !a.dest.is_empty() && !ns.has(&a.dest) {
                if let Some(d) = &a.default {
                    ns.set(&a.dest, d.clone());
                }
            }
        }
        for (k, v) in &self.defaults {
            if !ns.has(k) {
                ns.set(k, v.clone());
            }
        }
        match self.read(line, ns) {
            Ok(done) => Ok(done),
            Err(Stop::Wrong(said)) => Err(self.error(&said)),
            Err(Stop::Exit(e)) => Err(e),
        }
    }

    fn error(&self, message: &str) -> Exit {
        Exit { code: 2, out: String::new(), err: format!("{}{}: error: {message}\n", self.usage(), self.prog) }
    }

    fn option(&self, s: &str) -> Option<usize> {
        self.args.iter().position(|a| a.flags.iter().any(|f| f == s))
    }

    /// What an argument string is: None for a positional, else the option it names (None when it names none of
    /// ours), the option string, the value given with it (after = or a short option's name), and whether that came
    /// after =. An error for an abbreviation more than one option starts with.
    fn optional(&self, s: &str) -> Result<Option<Named>, Stop> {
        if s.is_empty() || !s.starts_with('-') {
            return Ok(None);
        }
        if let Some(i) = self.option(s) {
            return Ok(Some(Named { which: Some(i), name: s.to_string(), given: None, equals: false }));
        }
        if s.chars().count() == 1 {
            return Ok(None);
        }
        if let Some((name, value)) = s.split_once('=') {
            if let Some(i) = self.option(name) {
                return Ok(Some(Named { which: Some(i), name: name.to_string(), given: Some(value.to_string()), equals: true }));
            }
        }
        let found = self.option_tuples(s);
        if found.len() > 1 {
            let names: Vec<&str> = found.iter().map(|n| n.name.as_str()).collect();
            return Err(Stop::Wrong(format!("ambiguous option: {s} could match {}", names.join(", "))));
        }
        if let Some(one) = found.into_iter().next() {
            return Ok(Some(one));
        }
        if negative_number(s) {
            return Ok(None);         // none of kalino's options looks like a negative number
        }
        if s.contains(' ') {
            return Ok(None);
        }
        Ok(Some(Named { which: None, name: s.to_string(), given: None, equals: false }))
    }

    fn option_tuples(&self, s: &str) -> Vec<Named> {
        let mut out = Vec::new();
        let second = s.chars().nth(1).unwrap_or(' ');
        if second == '-' {
            if self.allow_abbrev {
                let (prefix, value) = match s.split_once('=') {
                    Some((p, v)) => (p, Some(v.to_string())),
                    None => (s, None),
                };
                for (i, a) in self.args.iter().enumerate() {
                    for f in a.flags.iter().filter(|f| f.starts_with(prefix)) {
                        out.push(Named { which: Some(i), name: f.clone(), given: value.clone(), equals: value.is_some() });
                    }
                }
            }
        } else {
            let short: String = s.chars().take(2).collect();
            let rest: String = s.chars().skip(2).collect();
            for (i, a) in self.args.iter().enumerate() {
                for f in &a.flags {
                    if *f == short {
                        out.push(Named { which: Some(i), name: f.clone(), given: Some(rest.clone()), equals: false });
                    } else if f.starts_with(s) {
                        out.push(Named { which: Some(i), name: f.clone(), given: None, equals: false });
                    }
                }
            }
        }
        out
    }

    fn read(&self, line: &[String], mut ns: Namespace) -> Result<(Namespace, Vec<String>), Stop> {
        // what each string is: an option (O), an argument (A), or -- (-), all after it arguments
        let mut pattern = String::new();
        let mut options: Vec<(usize, Named)> = Vec::new();
        let mut dashes = false;
        for (i, s) in line.iter().enumerate() {
            if dashes {
                pattern.push('A');
            } else if s == "--" {
                pattern.push('-');
                dashes = true;
            } else if let Some(o) = self.optional(s)? {
                options.push((i, o));
                pattern.push('O');
            } else {
                pattern.push('A');
            }
        }
        let mut seen: Vec<usize> = Vec::new();
        let mut extras: Vec<String> = Vec::new();
        let mut positionals: Vec<usize> = (0..self.args.len()).filter(|&i| self.args[i].flags.is_empty()).collect();
        let max_option = options.iter().map(|(i, _)| *i as i64).max().unwrap_or(-1);
        let mut start = 0usize;
        while (start as i64) <= max_option {
            let next = options.iter().map(|(i, _)| *i).filter(|&i| i >= start).min().unwrap();
            if start != next {
                let end = self.positionals(line, &pattern, start, &mut positionals, &mut ns, &mut seen)?;
                if end > start {
                    start = end;
                    continue;
                }
                start = end;
            }
            if !options.iter().any(|(i, _)| *i == start) {
                extras.extend(line[start..next].iter().cloned());
                start = next;
            }
            let named = options.iter().find(|(i, _)| *i == start).unwrap().1.clone();
            start = self.optional_at(line, &pattern, start, named, &mut ns, &mut seen, &mut extras)?;
        }
        let stop = self.positionals(line, &pattern, start, &mut positionals, &mut ns, &mut seen)?;
        extras.extend(line[stop..].iter().cloned());
        let required: Vec<String> = (0..self.args.len()).filter(|i| !seen.contains(i) && self.args[*i].required)
            .map(|i| self.args[i].name()).collect();
        if !required.is_empty() {
            return Err(Stop::Wrong(format!("the following arguments are required: {}", required.join(", "))));
        }
        for (i, a) in self.args.iter().enumerate() {        // a default written as a string, made a value as given
            if seen.contains(&i) || a.dest.is_empty() {
                continue;
            }
            if let (Some(Value::Str(d)), Some(_)) = (&a.default, a.kind) {
                if ns.get(&a.dest) == Some(&Value::Str(d.clone())) {
                    let v = self.value(a, d)?;
                    ns.set(&a.dest, v);
                }
            }
        }
        if let Some(Value::List(left)) = ns.take(UNRECOGNIZED) {
            extras.extend(left.iter().map(|v| v.str().to_string()));
        }
        Ok((ns, extras))
    }

    #[allow(clippy::too_many_arguments)]
    fn optional_at(&self, line: &[String], pattern: &str, at: usize, named: Named, ns: &mut Namespace,
                   seen: &mut Vec<usize>, extras: &mut Vec<String>) -> Result<usize, Stop> {
        let Some(i) = named.which else {
            extras.push(line[at].clone());
            return Ok(at + 1);
        };
        let a = &self.args[i];
        let ignored = |given: &str| Stop::Wrong(format!("argument {}: ignored explicit argument {}", a.name(), repr(given)));
        let (values, stop) = match named.given {
            Some(given) => {
                let n = self.matched(a, "A")?;
                if n == 1 {
                    (vec![given], at + 1)
                } else if n == 0 && !named.name.starts_with("--") && !given.is_empty() {
                    // -xy as -x -y: kalino's only short option is -h, a switch, which ends the reading anyway
                    if named.equals || given.starts_with('-') {
                        return Err(ignored(&given));
                    }
                    self.take(i, Vec::new(), ns, seen)?;
                    extras.push(format!("-{given}"));
                    return Ok(at + 1);
                } else {
                    return Err(ignored(&given));
                }
            }
            None => {
                let n = self.matched(a, &pattern[at + 1..])?;
                (line[at + 1..at + 1 + n].to_vec(), at + 1 + n)
            }
        };
        self.take(i, values, ns, seen)?;
        Ok(stop)
    }

    /// How many of the strings (by their pattern) an option takes; an error when it cannot take them.
    fn matched(&self, a: &Arg, pattern: &str) -> Result<usize, Stop> {
        let starts_a = |p: &str| p.chars().take_while(|&c| c == 'A').count();
        let got = match a.nargs {
            Nargs::One => (starts_a(pattern) >= 1).then_some(1),
            Nargs::Maybe => Some(starts_a(pattern).min(1)),
            Nargs::Any => Some(starts_a(pattern)),
            Nargs::Some => (starts_a(pattern) >= 1).then(|| starts_a(pattern)),
            Nargs::Rest => (starts_a(pattern) >= 1).then(|| pattern.chars().take_while(|c| "AO-".contains(*c)).count()),
            Nargs::No => Some(0),
        };
        got.ok_or_else(|| Stop::Wrong(format!("argument {}: {}", a.name(), match a.nargs {
            Nargs::Maybe => "expected at most one argument",
            Nargs::Some => "expected at least one argument",
            _ => "expected one argument",
        })))
    }

    /// As many positionals as the strings from `start` on can fill, in their order; where they stopped.
    fn positionals(&self, line: &[String], pattern: &str, start: usize, left: &mut Vec<usize>, ns: &mut Namespace,
                   seen: &mut Vec<usize>) -> Result<usize, Stop> {
        let counts = partial(&left.iter().map(|&i| self.args[i].nargs).collect::<Vec<_>>(), &pattern[start..]);
        let mut at = start;
        for (k, n) in counts.iter().enumerate() {
            let i = left[k];
            let mut values: Vec<String> = line[at..at + n].to_vec();
            if self.args[i].nargs != Nargs::Rest {          // the first -- only, as argparse takes it out
                if let Some(d) = values.iter().position(|s| s == "--") {
                    values.remove(d);
                }
            }
            at += n;
            self.take(i, values, ns, seen)?;
        }
        left.drain(..counts.len());
        Ok(at)
    }

    fn value(&self, a: &Arg, s: &str) -> Result<Value, Stop> {
        match a.kind {
            None => Ok(Value::Str(s.to_string())),
            Some((name, make)) => make(s).map_err(|r| Stop::Wrong(format!("argument {}: {}", a.name(), match r {
                Refused::Invalid => format!("invalid {name} value: {}", repr(s)),
                Refused::Said(words) => words,
            }))),
        }
    }

    fn check(&self, a: &Arg, v: &Value) -> Result<(), Stop> {
        let Some(choices) = &a.choices else { return Ok(()) };
        let given = v.str();
        if choices.iter().any(|c| c == given) {
            return Ok(());
        }
        let all: Vec<String> = choices.iter().map(|c| repr(c)).collect();
        Err(Stop::Wrong(format!("argument {}: invalid choice: {} (choose from {})", a.name(), repr(given), all.join(", "))))
    }

    /// An argument given with these strings: its values made, checked and kept as it keeps them.
    fn take(&self, i: usize, strings: Vec<String>, ns: &mut Namespace, seen: &mut Vec<usize>) -> Result<(), Stop> {
        seen.push(i);
        let a = &self.args[i];
        let value = if strings.is_empty() && a.nargs == Nargs::Maybe {
            a.default.clone().unwrap_or(Value::None)
        } else if strings.is_empty() && a.nargs == Nargs::Any && a.flags.is_empty() {
            match &a.default {
                Some(d) if *d != Value::None => d.clone(),
                _ => Value::List(Vec::new()),
            }
        } else if strings.len() == 1 && matches!(a.nargs, Nargs::One | Nargs::Maybe) {
            let v = self.value(a, &strings[0])?;
            self.check(a, &v)?;
            v
        } else if a.nargs == Nargs::Rest {
            let v: Vec<Value> = strings.iter().map(|s| Value::Str(s.clone())).collect();
            self.check(a, &v[0])?;
            Value::List(v)
        } else {
            let mut v = Vec::new();
            for s in &strings {
                let x = self.value(a, s)?;
                self.check(a, &x)?;
                v.push(x);
            }
            Value::List(v)
        };
        match &a.does {
            Does::Store => ns.set(&a.dest, value),
            Does::StoreTrue => ns.set(&a.dest, Value::Bool(true)),
            Does::Append => {
                let mut items = match ns.get(&a.dest) {
                    Some(Value::List(v)) => v.clone(),
                    _ => Vec::new(),
                };
                items.push(value);
                ns.set(&a.dest, Value::List(items));
            }
            Does::Help => return Err(Stop::Exit(Exit { code: 0, out: self.help(), err: String::new() })),
            Does::Version(v) => {
                return Err(Stop::Exit(Exit { code: 0, out: format!("{}\n", fill(v, self.width().max(11), "")),
                                             err: String::new() }));
            }
            Does::Commands(all) => {
                let Value::List(given) = value else { unreachable!() };
                let name = given[0].str().to_string();
                ns.set(&a.dest, Value::Str(name.clone()));
                let parser = &all.iter().find(|(n, _)| *n == name).unwrap().1;
                let rest: Vec<String> = given[1..].iter().map(|v| v.str().to_string()).collect();
                let (sub, left) = parser.parse_known(&rest, Namespace::default()).map_err(Stop::Exit)?;
                for (k, v) in sub.0 {
                    ns.set(&k, v);
                }
                if !left.is_empty() {
                    let mut was = ns.take(UNRECOGNIZED).map(|v| match v { Value::List(l) => l, _ => Vec::new() })
                        .unwrap_or_default();
                    was.extend(left.into_iter().map(Value::Str));
                    ns.set(UNRECOGNIZED, Value::List(was));
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------------------------------ the help

    fn width(&self) -> usize {
        self.columns.unwrap_or_else(crate::screen::columns).saturating_sub(2)
    }

    /// format_usage: "usage: " and the line, wrapped.
    pub fn usage(&self) -> String {
        let f = Formatter::new(self.width());
        format!("{}\n", f.usage(self).trim_end_matches('\n'))
    }

    /// format_help: the usage, the description, then the positionals and the options, each with its help.
    pub fn help(&self) -> String {
        let mut f = Formatter::new(self.width());
        let positionals: Vec<&Arg> = self.args.iter().filter(|a| a.flags.is_empty() && a.shown()).collect();
        let options: Vec<&Arg> = self.args.iter().filter(|a| !a.flags.is_empty() && a.shown()).collect();
        for a in positionals.iter().chain(options.iter()) {
            f.measure(a, 2);
        }
        let mut out = f.usage(self);
        if let Some(d) = &self.description {
            out += &format!("{}\n\n", fill(d, f.width.max(11), ""));
        }
        for (title, group) in [("positional arguments", &positionals), ("options", &options)] {
            let items: String = group.iter().map(|a| f.action(a, 2)).collect();
            if !items.is_empty() {
                out += &format!("\n{title}:\n{items}\n");
            }
        }
        let mut out = collapse_breaks(&out);
        out = out.trim_matches('\n').to_string();
        out + "\n"
    }
}

const UNRECOGNIZED: &str = "_unrecognized_args";

/// An argument string that is an option: the option, its string, and the value given with it.
#[derive(Clone)]
struct Named {
    which: Option<usize>,
    name: String,
    given: Option<String>,
    equals: bool,
}

enum Stop {
    Wrong(String),
    Exit(Exit),
}

fn negative_number(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('-') else { return false };
    let (whole, part) = rest.split_once('.').map_or((rest, None), |(a, b)| (a, Some(b)));
    match part {
        None => !whole.is_empty() && whole.chars().all(|c| c.is_ascii_digit()),
        Some(p) => whole.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()),
    }
}

/// _match_arguments_partial: how many strings each of the first positionals takes, as many positionals as can be
/// matched together.
fn partial(nargs: &[Nargs], pattern: &str) -> Vec<usize> {
    for k in (1..=nargs.len()).rev() {
        if let Some(counts) = fit(&nargs[..k], pattern) {
            return counts;
        }
    }
    Vec::new()
}

/// The pattern's start matched by these positionals in turn (argparse's regular expressions, greedy, with
/// backtracking), or None.
fn fit(nargs: &[Nargs], pattern: &str) -> Option<Vec<usize>> {
    let Some((first, rest)) = nargs.split_first() else { return Some(Vec::new()) };
    let p: Vec<char> = pattern.chars().collect();
    let dashes = p.iter().take_while(|&&c| c == '-').count();
    let mut takes: Vec<usize> = Vec::new();      // the lengths it may take, the greediest first
    let after_a = |from: usize| p[from..].iter().take_while(|&&c| c == 'A' || c == '-').count();
    match first {
        Nargs::One => {
            if p.get(dashes) == Some(&'A') {
                let trail = p[dashes + 1..].iter().take_while(|&&c| c == '-').count();
                takes.extend((0..=trail).rev().map(|t| dashes + 1 + t));
            }
        }
        Nargs::Maybe => {
            let with_a = p.get(dashes) == Some(&'A');
            let trail = |from: usize| p[from..].iter().take_while(|&&c| c == '-').count();
            if with_a {
                takes.extend((0..=trail(dashes + 1)).rev().map(|t| dashes + 1 + t));
            }
            takes.extend((0..=dashes).rev());
        }
        Nargs::Any => takes.extend((0..=after_a(0)).rev()),
        Nargs::Some => {
            if p.get(dashes) == Some(&'A') {
                takes.extend((0..=after_a(dashes + 1)).rev().map(|t| dashes + 1 + t));
            }
        }
        Nargs::Rest => {
            if p.get(dashes) == Some(&'A') {
                let all = p[dashes + 1..].iter().take_while(|&&c| "AO-".contains(c)).count();
                takes.extend((0..=all).rev().map(|t| dashes + 1 + t));
            }
        }
        Nargs::No => takes.push(0),
    }
    takes.dedup();
    for n in takes {
        let left: String = p[n..].iter().collect();
        if let Some(mut more) = fit(rest, &left) {
            more.insert(0, n);
            return Some(more);
        }
    }
    None
}

fn collapse_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for c in text.chars() {
        if c == '\n' {
            run += 1;
            if run <= 2 {
                out.push(c);
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------- argparse's HelpFormatter

struct Formatter {
    width: usize,
    max_help_position: usize,
    action_max_length: usize,
}

impl Formatter {
    fn new(width: usize) -> Formatter {
        Formatter { width, max_help_position: 24.min((width as i64 - 20).max(4) as usize), action_max_length: 0 }
    }

    /// add_argument's measure: the longest way to invoke an argument (or one of its commands), from the indent.
    fn measure(&mut self, a: &Arg, indent: usize) {
        let mut longest = len(&invocation(a));
        for (name, _) in &a.listed {
            longest = longest.max(len(name));
        }
        self.action_max_length = self.action_max_length.max(longest + indent);
    }

    fn usage(&self, p: &Parser) -> String {
        let prefix = "usage: ";
        let optionals: Vec<&Arg> = p.args.iter().filter(|a| !a.flags.is_empty() && a.shown()).collect();
        let positionals: Vec<&Arg> = p.args.iter().filter(|a| a.flags.is_empty() && a.shown()).collect();
        let all: Vec<&Arg> = optionals.iter().chain(positionals.iter()).copied().collect();
        let action_usage = actions_usage(&all);
        let mut usage = [p.prog.as_str(), action_usage.as_str()].iter().filter(|s| !s.is_empty()).copied()
            .collect::<Vec<_>>().join(" ");
        let text_width = self.width;
        if len(prefix) + len(&usage) > text_width {
            let opt_parts = usage_parts(&actions_usage(&optionals));
            let pos_parts = usage_parts(&actions_usage(&positionals));
            let get_lines = |parts: &[String], indent: &str, prefix: Option<&str>| -> Vec<String> {
                let mut lines: Vec<String> = Vec::new();
                let mut line: Vec<&str> = Vec::new();
                let indent_length = len(indent) as i64;
                let mut line_len = match prefix { Some(pf) => len(pf) as i64 - 1, None => indent_length - 1 };
                for part in parts {
                    if line_len + 1 + len(part) as i64 > text_width as i64 && !line.is_empty() {
                        lines.push(format!("{indent}{}", line.join(" ")));
                        line.clear();
                        line_len = indent_length - 1;
                    }
                    line.push(part);
                    line_len += len(part) as i64 + 1;
                }
                if !line.is_empty() {
                    lines.push(format!("{indent}{}", line.join(" ")));
                }
                if prefix.is_some() {
                    lines[0] = lines[0].chars().skip(indent_length as usize).collect();
                }
                lines
            };
            let prog = p.prog.clone();
            let lines: Vec<String> = if (len(prefix) + len(&prog)) as f64 <= 0.75 * text_width as f64 {
                let indent = " ".repeat(len(prefix) + len(&prog) + 1);
                if !opt_parts.is_empty() {
                    let mut l = get_lines(&[vec![prog.clone()], opt_parts].concat(), &indent, Some(prefix));
                    l.extend(get_lines(&pos_parts, &indent, None));
                    l
                } else if !pos_parts.is_empty() {
                    get_lines(&[vec![prog.clone()], pos_parts].concat(), &indent, Some(prefix))
                } else {
                    vec![prog.clone()]
                }
            } else {
                let indent = " ".repeat(len(prefix));
                let parts = [opt_parts.clone(), pos_parts.clone()].concat();
                let mut l = get_lines(&parts, &indent, None);
                if l.len() > 1 {
                    l = get_lines(&opt_parts, &indent, None);
                    l.extend(get_lines(&pos_parts, &indent, None));
                }
                [vec![prog.clone()], l].concat()
            };
            usage = lines.join("\n");
        }
        format!("{prefix}{usage}\n\n")
    }

    /// _format_action: an argument's invocation, then its help in a column; a command's list under it.
    fn action(&self, a: &Arg, indent: usize) -> String {
        self.item(&invocation(a), a.help.as_deref(), indent)
            + &a.listed.iter().map(|(name, help)| self.item(name, Some(help), indent + 2)).collect::<String>()
    }

    fn item(&self, header: &str, help: Option<&str>, indent: usize) -> String {
        let help_position = (self.action_max_length + 2).min(self.max_help_position);
        let help_width = (self.width as i64 - help_position as i64).max(11) as usize;
        let action_width = help_position as i64 - indent as i64 - 2;
        let pad = " ".repeat(indent);
        let mut out;
        let mut indent_first = 0;
        match help {
            None | Some("") => out = format!("{pad}{header}\n"),
            Some(_) if len(header) as i64 <= action_width => {
                out = format!("{pad}{header}{}  ", " ".repeat((action_width - len(header) as i64) as usize));
            }
            Some(_) => {
                out = format!("{pad}{header}\n");
                indent_first = help_position;
            }
        }
        match help {
            Some(h) if !h.trim().is_empty() => {
                let lines = wrap(&collapse(h), help_width);
                out += &format!("{}{}\n", " ".repeat(indent_first), lines[0]);
                for line in &lines[1..] {
                    out += &format!("{}{line}\n", " ".repeat(help_position));
                }
            }
            _ if !out.ends_with('\n') => out.push('\n'),
            _ => {}
        }
        out
    }
}

fn len(s: &str) -> usize {
    s.chars().count()
}

/// The metavar an argument is shown with: its own, its choices, or its dest (upper case for an option).
fn metavar(a: &Arg) -> String {
    if let Some(m) = &a.metavar {
        return m.clone();
    }
    if let Some(c) = &a.choices {
        return format!("{{{}}}", c.join(","));
    }
    if a.flags.is_empty() { a.dest.clone() } else { a.dest.to_uppercase() }
}

fn format_args(a: &Arg) -> String {
    let m = metavar(a);
    match a.nargs {
        Nargs::One => m,
        Nargs::Maybe => format!("[{m}]"),
        Nargs::Any => format!("[{m} ...]"),
        Nargs::Some => format!("{m} [{m} ...]"),
        Nargs::Rest => format!("{m} ..."),
        Nargs::No => String::new(),
    }
}

fn invocation(a: &Arg) -> String {
    if a.flags.is_empty() {
        return metavar(a);
    }
    if a.nargs == Nargs::No {
        return a.flags.join(", ");
    }
    let args = format_args(a);
    a.flags.iter().map(|f| format!("{f} {args}")).collect::<Vec<_>>().join(", ")
}

/// _format_actions_usage, for parsers with no groups: each argument as the usage shows it, an option in brackets.
fn actions_usage(actions: &[&Arg]) -> String {
    let parts: Vec<String> = actions.iter().map(|a| {
        if a.flags.is_empty() {
            format_args(a)
        } else {
            let part = if a.nargs == Nargs::No { a.flags[0].clone() } else { format!("{} {}", a.flags[0], format_args(a)) };
            if a.required { part } else { format!("[{part}]") }
        }
    }).collect();
    let text = parts.join(" ");
    // argparse's clean-up of its group separators: a space after an opening bracket or before a closing one, and
    // brackets with nothing in them
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if (c == '[' || c == '(') && chars.get(i + 1) == Some(&' ') {
            out.push(c);
            i += 2;
            continue;
        }
        if c == ' ' && matches!(chars.get(i + 1), Some(']') | Some(')')) {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.trim().to_string()
}

/// The usage cut into the parts it may be wrapped between: argparse's r'\(.*?\)+(?=\s|$)|\[.*?\]+(?=\s|$)|\S+'.
fn usage_parts(text: &str) -> Vec<String> {
    let s: Vec<char> = text.chars().collect();
    let space = |c: char| c.is_whitespace();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if space(s[i]) {
            i += 1;
            continue;
        }
        let mut end = None;
        if s[i] == '(' || s[i] == '[' {
            let close = if s[i] == '(' { ')' } else { ']' };
            let mut k = i + 1;
            while k < s.len() {
                if s[k] == close {
                    let mut m = k;
                    while m < s.len() && s[m] == close {
                        m += 1;
                    }
                    if m == s.len() || space(s[m]) {
                        end = Some(m);
                        break;
                    }
                }
                k += 1;
            }
        }
        let end = end.unwrap_or_else(|| {
            let mut m = i;
            while m < s.len() && !space(s[m]) {
                m += 1;
            }
            m
        });
        out.push(s[i..end].iter().collect());
        i = end;
    }
    out
}

// ---------------------------------------------------------------------------------------------- Python's textwrap

/// argparse's whitespace collapsed: each run of ASCII white space one space, none at the ends.
fn collapse(text: &str) -> String {
    text.split(|c: char| c.is_ascii_whitespace()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

fn fill(text: &str, width: usize, indent: &str) -> String {
    wrap_indented(&collapse(text), width, indent).join("\n")
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_indented(text, width, "")
}

fn tw_space(c: char) -> bool {
    "\t\n\x0b\x0c\r ".contains(c)
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_punct(c: char) -> bool {
    word(c) || "!\"'&.,?".contains(c)
}

fn letter(c: char) -> bool {
    word(c) && !c.is_numeric()
}

/// textwrap's chunks (its wordsep_re with break_on_hyphens): runs of white space, em-dashes between words, and words,
/// a hyphenated one in pieces after each hyphen between letters.
fn chunks(text: &str) -> Vec<String> {
    let s: Vec<char> = text.chars().collect();
    let at = |i: i64| -> Option<char> { if i < 0 { None } else { s.get(i as usize).copied() } };
    let is = |i: i64, f: &dyn Fn(char) -> bool| at(i).is_some_and(f);
    let hyphens_then_word = |k: usize| -> bool {
        let mut m = k;
        while m < s.len() && s[m] == '-' {
            m += 1;
        }
        m - k >= 2 && m < s.len() && word(s[m])
    };
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < s.len() {
        let start = i;
        if tw_space(s[i]) {
            while i < s.len() && tw_space(s[i]) {
                i += 1;
            }
        } else if s[i] == '-' && is(i as i64 - 1, &word_punct) && hyphens_then_word(i) {
            while i < s.len() && s[i] == '-' {
                i += 1;
            }
        } else {
            let mut k = i + 1;          // the word is s[i..k] so far, at least one character
            loop {
                let k64 = k as i64;
                // a hyphenated word, broken after the hyphen
                if at(k64) == Some('-')
                    && ((is(k64 - 2, &letter) && is(k64 - 1, &letter))
                        || (is(k64 - 3, &letter) && at(k64 - 2) == Some('-') && is(k64 - 1, &letter)))
                    && is(k64 + 1, &letter)
                    && (is(k64 + 2, &letter) || (at(k64 + 2) == Some('-') && is(k64 + 3, &letter))) {
                    k += 1;
                    break;
                }
                if k == s.len() || tw_space(s[k]) {              // the end of a word
                    break;
                }
                if word_punct(s[k - 1]) && hyphens_then_word(k) {     // an em-dash after it
                    break;
                }
                k += 1;
            }
            i = k;
        }
        out.push(s[start..i].iter().collect());
    }
    out
}

/// textwrap.wrap with argparse's settings: lines of at most `width` characters, the white space between them dropped,
/// a word longer than a line broken (after its last hyphen that fits, when it has one).
fn wrap_indented(text: &str, width: usize, indent: &str) -> Vec<String> {
    let blank = |c: &str| c.chars().all(kalino_engine::chars::space);
    let mut chunks: Vec<String> = chunks(text);
    chunks.reverse();
    let mut lines: Vec<String> = Vec::new();
    while !chunks.is_empty() {
        let mut cur: Vec<String> = Vec::new();
        let mut cur_len = 0usize;
        let room = width as i64 - len(indent) as i64;
        if blank(chunks.last().unwrap()) && !lines.is_empty() {
            chunks.pop();
        }
        while let Some(c) = chunks.last() {
            let l = len(c);
            if (cur_len + l) as i64 <= room {
                cur_len += l;
                cur.push(chunks.pop().unwrap());
            } else {
                break;
            }
        }
        if chunks.last().is_some_and(|c| len(c) as i64 > room) {
            let space_left = if room < 1 { 1 } else { (room - cur_len as i64) as usize };
            let chunk: Vec<char> = chunks.last().unwrap().chars().collect();
            let mut end = space_left;
            if chunk.len() > space_left {
                if let Some(h) = chunk[..space_left.min(chunk.len())].iter().rposition(|&c| c == '-') {
                    if h > 0 && chunk[..h].iter().any(|&c| c != '-') {
                        end = h + 1;
                    }
                }
            }
            let end = end.min(chunk.len());
            cur.push(chunk[..end].iter().collect());
            *chunks.last_mut().unwrap() = chunk[end..].iter().collect();
            if chunks.last().is_some_and(|c| c.is_empty()) {
                chunks.pop();
            }
            cur_len = cur.iter().map(|c| len(c)).sum();
        }
        if cur.last().is_some_and(|c| blank(c)) {
            cur_len -= len(cur.last().unwrap());
            cur.pop();
        }
        let _ = cur_len;
        if !cur.is_empty() {
            lines.push(format!("{indent}{}", cur.concat()));
        }
    }
    lines
}
