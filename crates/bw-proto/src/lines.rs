//! Text form of batches and of bench steps: one change per line.
//!
//! ```text
//! # comment
//! add nand U1 at 12,3 rot 90 inputs=3
//! connect A.out U1.in0 via 4,0 4,3
//! note N1 "say \"hi\"" at 0,-4
//! ```
//!
//! Words are separated by spaces. Double quotes keep spaces inside a word,
//! with `\"`, `\\`, `\n`, `\r` and `\t` as escapes. A `#` alone starts a
//! comment; `#42` is a component number. This module checks only the shape
//! of a line: which labels, pins and kinds exist is up to the circuit.

use std::fmt::{self, Write as _};

use thiserror::Error;

use crate::{BenchStep, ErrorCode, ErrorInfo, Line, MAX_OPS, Op, Param};

/// Most steps in one bench.
pub const MAX_STEPS: usize = 10_000;

/// What is wrong, and on which line (1-based).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("line {line}: {message}")]
pub struct LineError {
    pub line: u32,
    pub message: String,
}

impl From<LineError> for ErrorInfo {
    fn from(e: LineError) -> Self {
        Self { line: Some(e.line), ..Self::new(ErrorCode::BadRequest, e.message) }
    }
}

/// Reads a batch. Blank lines and comments give no operation.
///
/// # Errors
/// The first line that is not an operation, or one past [`MAX_OPS`].
pub fn parse(text: &str) -> Result<Vec<Line>, LineError> {
    let mut ops = Vec::new();
    each_line(text, |line, words| {
        let op = parse_words(words)?;
        if ops.len() == MAX_OPS {
            return Err(format!("too many operations, at most {MAX_OPS} fit in one batch"));
        }
        ops.push(Line { line, op });
        Ok(())
    })?;
    Ok(ops)
}

/// Reads the steps of a bench: `set A on`, `tick 3`, `expect Q0=1 Q1=0`.
///
/// # Errors
/// The first line that is not a step, or one past [`MAX_STEPS`].
pub fn parse_bench(text: &str) -> Result<Vec<BenchStep>, LineError> {
    let mut steps = Vec::new();
    each_line(text, |_, words| {
        let step = parse_step(words)?;
        if steps.len() == MAX_STEPS {
            return Err(format!("too many steps, at most {MAX_STEPS} fit in one bench"));
        }
        steps.push(step);
        Ok(())
    })?;
    Ok(steps)
}

/// The operations as text that [`parse`] reads back. Line numbers are lost.
#[must_use]
pub fn format(ops: &[Line]) -> String {
    ops.iter().fold(String::new(), |mut out, line| {
        let _ = writeln!(out, "{}", line.op);
        out
    })
}

fn each_line(text: &str, mut f: impl FnMut(u32, &[String]) -> Result<(), String>) -> Result<(), LineError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (line, source) in (1u32..).zip(text.lines()) {
        let at_line = |message| LineError { line, message };
        let words = split(source).map_err(at_line)?;
        if !words.is_empty() {
            f(line, &words).map_err(at_line)?;
        }
    }
    Ok(())
}

/// Splits a line into words, without quotes and comments.
fn split(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut rest = line.chars().peekable();
    loop {
        while rest.next_if(|c| c.is_whitespace()).is_some() {}
        match rest.peek() {
            None => return Ok(words),
            Some('\'') => return Err("expected double quotes (\") around text, not single quotes".into()),
            Some(_) => {}
        }
        let mut word = String::new();
        let mut quoted = false;
        while let Some(c) = rest.next_if(|c| !c.is_whitespace()) {
            if c == '"' {
                quoted = true;
                read_quoted(&mut rest, &mut word)?;
            } else {
                word.push(c);
            }
        }
        if word == "#" && !quoted {
            return Ok(words);
        }
        // `# text` is a comment anywhere; `#text` only at the start of a line.
        if words.is_empty() && !quoted && word.starts_with('#') {
            return Ok(words);
        }
        words.push(word);
    }
}

fn read_quoted(rest: &mut impl Iterator<Item = char>, word: &mut String) -> Result<(), String> {
    const OPEN: &str = "expected a closing double quote (\")";
    loop {
        match rest.next().ok_or(OPEN)? {
            '"' => return Ok(()),
            '\\' => match rest.next().ok_or(OPEN)? {
                c @ ('"' | '\\') => word.push(c),
                'n' => word.push('\n'),
                'r' => word.push('\r'),
                't' => word.push('\t'),
                other => word.extend(['\\', other]),
            },
            c => word.push(c),
        }
    }
}

/// Reads words left to right and says what was expected when one is missing.
struct Words<'a> {
    words: &'a [String],
    usage: &'static str,
}

impl<'a> Words<'a> {
    fn fail<T>(&self, expected: &str) -> Result<T, String> {
        let found = self.words.first().map_or_else(|| "the end of the line".into(), |w| shown(w));
        Err(format!("expected {expected}, found {found} (write: {})", self.usage))
    }

    fn peek(&self) -> Option<&'a str> {
        self.words.first().map(String::as_str)
    }

    fn next(&mut self) -> Option<&'a str> {
        let (first, rest) = self.words.split_first()?;
        self.words = rest;
        Some(first)
    }

    fn word(&mut self, expected: &str) -> Result<String, String> {
        match self.peek() {
            Some(w) if !w.is_empty() => {
                self.next();
                Ok(w.to_owned())
            }
            _ => self.fail(expected),
        }
    }

    /// Skips `word` if it comes next.
    fn skip(&mut self, word: &str) -> bool {
        let found = self.peek() == Some(word);
        if found {
            self.next();
        }
        found
    }

    fn end(&self) -> Result<(), String> {
        if self.words.is_empty() { Ok(()) } else { self.fail("the end of the line") }
    }

    /// `12,3` or `12, 3`.
    fn point(&mut self) -> Result<[i32; 2], String> {
        const EXPECTED: &str = "a position such as 12,-3 (whole grid units)";
        let start = self.words;
        let mut text = self.word(EXPECTED)?;
        if text.ends_with(',') {
            text.push_str(self.next().unwrap_or_default());
        }
        let point = text.split_once(',').and_then(|(x, y)| Some([x.trim().parse().ok()?, y.trim().parse().ok()?]));
        point.ok_or(()).or_else(|()| {
            self.words = start;
            self.fail(EXPECTED)
        })
    }

    fn rotation(&mut self) -> Result<u16, String> {
        match self.peek().and_then(|w| w.parse().ok()) {
            Some(rot @ (0 | 90 | 180 | 270)) => {
                self.next();
                Ok(rot)
            }
            _ => self.fail("a rotation of 0, 90, 180 or 270"),
        }
    }

    fn param(&mut self) -> Result<Param, String> {
        match self.peek().and_then(|w| w.split_once('=')) {
            Some((key, value)) if !key.is_empty() => {
                self.next();
                Ok(Param { key: key.into(), value: value.into() })
            }
            _ => self.fail("a setting such as inputs=3"),
        }
    }

    fn params(&mut self) -> Result<Vec<Param>, String> {
        let mut params = vec![self.param()?];
        while !self.words.is_empty() {
            params.push(self.param()?);
        }
        Ok(params)
    }

    /// The label of a new component; catches a forgotten one.
    fn label(&mut self) -> Result<String, String> {
        if self.peek() == Some("at") { self.fail("a label such as U1") } else { self.word("a label such as U1") }
    }

    fn component(&mut self) -> Result<String, String> {
        self.word("a component such as U1 or #42")
    }
}

/// A word as shown in an error, cut when it is long.
fn shown(word: &str) -> String {
    let cut: String = word.chars().take(40).flat_map(char::escape_debug).collect();
    if word.chars().nth(40).is_some() { format!("`{cut}…`") } else { format!("`{cut}`") }
}

/// Reads one operation that is already split into words, as a shell does.
///
/// # Errors
/// What was expected instead of the first wrong word.
pub fn parse_words(words: &[String]) -> Result<Op, String> {
    let usage = match words.first().map(String::as_str) {
        Some("add") => "add nand U1 at 12,3 [rot 90] [inputs=3]",
        Some("connect") => "connect A.out U1.in0 [via 4,0 4,3]",
        Some("disconnect") => "disconnect U1.in0",
        Some("delete") => "delete U1 U2",
        Some("move") => "move U1 to 20,3",
        Some("rotate") => "rotate U1 90",
        Some("set") => "set U1 inputs=3",
        Some("label") => "label #42 U7",
        Some("color") => "color Y green",
        Some("note") => "note N1 \"text\" at 0,-4",
        Some("mem") => "mem RAM1 0x00 1F 2A",
        _ => {
            return Words { words, usage: "add nand U1 at 12,3" }
                .fail("add, connect, disconnect, delete, move, rotate, set, label, color, note or mem");
        }
    };
    let mut w = Words { words, usage };
    let op = match w.next().unwrap_or_default() {
        "add" => parse_add(&mut w)?,
        "connect" => {
            let from = w.word("a pin such as A.out")?;
            let to = w.word("a second pin such as U1.in0")?;
            let mut via = Vec::new();
            if w.skip("via") {
                via.push(w.point()?);
                while !w.words.is_empty() {
                    via.push(w.point()?);
                }
            }
            Op::Connect { from, to, via }
        }
        "disconnect" => Op::Disconnect { pin: w.word("a pin such as U1.in0")? },
        "delete" => {
            let mut targets = Vec::new();
            while let Some(word) = w.peek() {
                // `delete U1, U2` means the same as `delete U1 U2`.
                targets.extend(word.split(',').filter(|t| !t.is_empty()).map(str::to_owned));
                w.next();
            }
            if targets.is_empty() {
                return w.fail("a component such as U1 or #42");
            }
            Op::Delete { targets }
        }
        "move" => {
            let target = w.component()?;
            w.skip("to");
            Op::Move { target, to: w.point()? }
        }
        "rotate" => Op::Rotate { target: w.component()?, rot: w.rotation()? },
        "set" => Op::Set { target: w.component()?, params: w.params()? },
        "label" => Op::Label { target: w.component()?, label: w.label()? },
        "color" => Op::Color { target: w.component()?, color: w.word("a color such as green, or default")? },
        "note" => {
            let label = w.label()?;
            let Some(text) = w.next().map(str::to_owned) else { return w.fail("a text in double quotes") };
            if !w.skip("at") {
                return w.fail("`at` and a position, after a text in double quotes");
            }
            Op::Note { label, text, at: w.point()? }
        }
        _ => parse_mem(&mut w)?,
    };
    w.end()?;
    Ok(op)
}

fn parse_add(w: &mut Words<'_>) -> Result<Op, String> {
    let kind = w.word("a component type such as nand")?;
    let label = w.label()?;
    let (mut at, mut rot, mut params) = (None, None, Vec::new());
    while let Some(word) = w.peek() {
        match word {
            "at" if at.is_none() => {
                w.next();
                at = Some(w.point()?);
            }
            "rot" if rot.is_none() => {
                w.next();
                rot = Some(w.rotation()?);
            }
            _ if at.is_none() => return w.fail("`at` and a position"),
            _ => params.push(w.param()?),
        }
    }
    let Some(at) = at else { return w.fail("`at` and a position") };
    Ok(Op::Add { kind, label, at, rot: rot.unwrap_or(0), params })
}

fn parse_mem(w: &mut Words<'_>) -> Result<Op, String> {
    let address = |word: &str| word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")).map(str::to_owned);
    // The single command is `bwerk mem write RAM1 0x00 …`.
    if w.words.get(1).is_some_and(|second| address(second).is_none()) {
        w.skip("write");
    }
    let target = w.component()?;
    let Some(addr) = w.peek().and_then(address).and_then(|digits| hex(&digits)) else {
        return w.fail("an address such as 0x1F");
    };
    w.next();
    let mut words = Vec::new();
    while let Some(word) = w.peek() {
        let value = hex(&address(word).unwrap_or_else(|| word.to_owned())).and_then(|v| u16::try_from(v).ok());
        let Some(value) = value else { return w.fail("a hexadecimal word from 0 to FFFF") };
        words.push(value);
        w.next();
    }
    if words.is_empty() {
        return w.fail("at least one hexadecimal word such as 1F");
    }
    Ok(Op::Mem { target, addr, words })
}

/// Like `from_str_radix`, but without accepting a sign.
fn hex(digits: &str) -> Option<u32> {
    if digits.starts_with('+') { None } else { u32::from_str_radix(digits, 16).ok() }
}

fn parse_step(words: &[String]) -> Result<BenchStep, String> {
    let usage = match words.first().map(String::as_str) {
        Some("set") => "set A on",
        Some("tick") => "tick 3",
        Some("expect") => "expect Q0=1 Q1=0",
        _ => return Words { words, usage: "set A on" }.fail("set, tick or expect"),
    };
    let mut w = Words { words, usage };
    let step = match w.next().unwrap_or_default() {
        "set" => {
            let target = w.component()?;
            let Some(on) = w.peek().and_then(parse_on) else { return w.fail("on or off") };
            w.next();
            BenchStep::Set { target, on }
        }
        "tick" => {
            let count = match w.peek() {
                None => 1,
                Some(word) => match word.parse() {
                    Ok(count) if count > 0 => count,
                    _ => return w.fail("a number of ticks, at least 1"),
                },
            };
            w.next();
            BenchStep::Tick { count }
        }
        _ => {
            let mut values = Vec::new();
            while values.is_empty() || !w.words.is_empty() {
                let before = w.words;
                let Param { key, value } = w.param()?;
                let value = value.to_ascii_uppercase();
                if !matches!(value.as_str(), "0" | "1" | "Z" | "X") {
                    w.words = before;
                    return w.fail("a value of 0, 1, Z or X");
                }
                values.push(Param { key, value });
            }
            BenchStep::Expect { values }
        }
    };
    w.end()?;
    Ok(step)
}

/// `on` or `off`, also written `1` or `0`.
#[must_use]
pub fn parse_on(word: &str) -> Option<bool> {
    match word {
        "on" | "1" => Some(true),
        "off" | "0" => Some(false),
        _ => None,
    }
}

/// A word, in quotes when it needs them.
struct Quoted<'a>(&'a str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plain = !self.0.is_empty()
            && self.0 != "#"
            && !self.0.starts_with('\'')
            && !self.0.contains(|c: char| c == '"' || c.is_whitespace());
        if plain { f.write_str(self.0) } else { write_quoted(f, self.0) }
    }
}

fn write_quoted(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('"')?;
    for c in text.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c => f.write_char(c)?,
        }
    }
    f.write_char('"')
}

impl fmt::Display for Param {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}=", Quoted(&self.key))?;
        if self.value.is_empty() { Ok(()) } else { write!(f, "{}", Quoted(&self.value)) }
    }
}

/// The line that [`parse`] reads back as the same operation.
impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Add { kind, label, at: [x, y], rot, params } => {
                write!(f, "add {} {} at {x},{y}", Quoted(kind), Quoted(label))?;
                if *rot != 0 {
                    write!(f, " rot {rot}")?;
                }
                params.iter().try_for_each(|p| write!(f, " {p}"))
            }
            Self::Connect { from, to, via } => {
                write!(f, "connect {} {}", Quoted(from), Quoted(to))?;
                if !via.is_empty() {
                    f.write_str(" via")?;
                }
                via.iter().try_for_each(|[x, y]| write!(f, " {x},{y}"))
            }
            Self::Disconnect { pin } => write!(f, "disconnect {}", Quoted(pin)),
            Self::Delete { targets } => {
                f.write_str("delete")?;
                targets.iter().try_for_each(|t| write!(f, " {}", Quoted(t)))
            }
            Self::Move { target, to: [x, y] } => write!(f, "move {} to {x},{y}", Quoted(target)),
            Self::Rotate { target, rot } => write!(f, "rotate {} {rot}", Quoted(target)),
            Self::Set { target, params } => {
                write!(f, "set {}", Quoted(target))?;
                params.iter().try_for_each(|p| write!(f, " {p}"))
            }
            Self::Label { target, label } => write!(f, "label {} {}", Quoted(target), Quoted(label)),
            Self::Color { target, color } => write!(f, "color {} {}", Quoted(target), Quoted(color)),
            Self::Note { label, text, at: [x, y] } => {
                write!(f, "note {} ", Quoted(label))?;
                write_quoted(f, text)?;
                write!(f, " at {x},{y}")
            }
            Self::Mem { target, addr, words } => {
                write!(f, "mem {} 0x{addr:02X}", Quoted(target))?;
                words.iter().try_for_each(|w| write!(f, " {w:02X}"))
            }
        }
    }
}

/// The line that [`parse_bench`] reads back as the same step.
impl fmt::Display for BenchStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set { target, on } => write!(f, "set {} {}", Quoted(target), if *on { "on" } else { "off" }),
            Self::Tick { count } => write!(f, "tick {count}"),
            Self::Expect { values } => {
                f.write_str("expect")?;
                values.iter().try_for_each(|p| write!(f, " {p}"))
            }
        }
    }
}

#[cfg(test)]
mod tests;
