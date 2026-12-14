//! What can be placed: the words of `add`, their settings with ranges, pin
//! names and sizes. Macros of the project and parts of a library (passed in
//! by the caller) are placed the same way.

use std::collections::HashMap;

use bw_core::{
    Circuit, Component, ComponentId, ComponentKind, DATA_WIDTHS, FfTrigger, FlipFlopType, GateOp, GridPos,
    MAX_ADDR_BITS, MAX_CLOCK_HALF_PERIOD, MAX_GATE_INPUTS, MAX_NUMERIC_BITS, MAX_SEQ_LEN, MIN_ADDR_BITS,
    MIN_GATE_INPUTS, MIN_NUMERIC_BITS, MacroDef, MacroId, MacroTable, MemoryType, NumFormat, Rotation, SwitchMode,
    TagDir,
};
use bw_proto::{ErrorInfo, Param};
use serde::Serialize;

use crate::Answer;
use crate::error::{invalid, not_found, shown};
use crate::names::{Names, closest};

/// A library part the caller offers: a definition in its own table.
#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    /// Library key, such as `builtin/half-adder`.
    pub key: &'a str,
    pub table: &'a MacroTable,
    pub root: MacroId,
}

impl Part<'_> {
    fn def(&self) -> Option<&MacroDef> {
        self.table.def(self.root).map(AsRef::as_ref)
    }

    /// The word that places it: the end of its key.
    fn word(&self) -> &str {
        self.key.rsplit('/').next().unwrap_or(self.key)
    }
}

/// Every word of `add` for built-in components, in the order shown.
const WORDS: [(&str, &str); 23] = [
    ("and", "AND gate"),
    ("or", "OR gate"),
    ("nand", "NAND gate"),
    ("nor", "NOR gate"),
    ("xor", "XOR gate"),
    ("xnor", "XNOR gate"),
    ("not", "inverter"),
    ("switch", "input the user can click"),
    ("clock", "square wave; changes level every half_period ticks"),
    ("seq", "repeats a pattern of bits, one every half_period ticks"),
    ("vcc", "constant 1"),
    ("gnd", "constant 0"),
    ("led", "light; shows one level"),
    ("numeric", "shows its inputs as a number; D0 is the lowest bit"),
    ("sevenseg", "7-segment display; inputs a to g, one per segment"),
    ("tristate", "buffer; OUT follows IN while EN is 1, else floats (Z); outputs may share a net"),
    ("dff", "D flip-flop"),
    ("jkff", "JK flip-flop"),
    ("rsff", "RS flip-flop; S and R both 1 is not allowed"),
    ("ram", "memory; outputs are on while nCS is 0 and RW is 1, writes while nCS is 0 and RW is 0"),
    ("rom", "read-only memory; outputs are on while nCS is 0; set its contents with `mem`"),
    ("in-tag", "input pin of a macro; exists only inside macro definitions"),
    ("out-tag", "output pin of a macro; exists only inside macro definitions"),
];

/// The word of a built-in kind in `add` (`macro` for instances, see
/// [`Names::word`]).
#[must_use]
pub fn word(kind: &ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Gate { op, .. } => match op {
            GateOp::And => "and",
            GateOp::Or => "or",
            GateOp::Nand => "nand",
            GateOp::Nor => "nor",
            GateOp::Xor => "xor",
            GateOp::Xnor => "xnor",
        },
        ComponentKind::Not => "not",
        ComponentKind::Switch { .. } => "switch",
        ComponentKind::Clock { .. } => "clock",
        ComponentKind::Led => "led",
        ComponentKind::TriState => "tristate",
        ComponentKind::FlipFlop { ty, .. } => match ty {
            FlipFlopType::D => "dff",
            FlipFlopType::Rs => "rsff",
            FlipFlopType::Jk => "jkff",
        },
        ComponentKind::Memory { ty: MemoryType::Ram, .. } => "ram",
        ComponentKind::Memory { ty: MemoryType::Rom, .. } => "rom",
        ComponentKind::Tag { dir: TagDir::In, .. } => "in-tag",
        ComponentKind::Tag { dir: TagDir::Out, .. } => "out-tag",
        ComponentKind::Macro(_) => "macro",
        ComponentKind::Const { high: true } => "vcc",
        ComponentKind::Const { high: false } => "gnd",
        ComponentKind::SeqGen { .. } => "seq",
        ComponentKind::SevenSeg { .. } => "sevenseg",
        ComponentKind::Numeric { .. } => "numeric",
        ComponentKind::Text { .. } => "note",
    }
}

/// The built-in kind for a word, with default settings.
#[must_use]
pub fn default_kind(text: &str) -> Option<ComponentKind> {
    let gate = |op| ComponentKind::Gate { op, inputs: MIN_GATE_INPUTS };
    Some(match text.to_ascii_lowercase().replace('_', "-").as_str() {
        "and" => gate(GateOp::And),
        "or" => gate(GateOp::Or),
        "nand" => gate(GateOp::Nand),
        "nor" => gate(GateOp::Nor),
        "xor" => gate(GateOp::Xor),
        "xnor" => gate(GateOp::Xnor),
        "not" | "inverter" => ComponentKind::Not,
        "switch" | "input" => ComponentKind::Switch { on: false, mode: SwitchMode::Toggle },
        "button" | "push-button" => ComponentKind::Switch { on: false, mode: SwitchMode::Momentary },
        "clock" | "clk" => ComponentKind::Clock { half_period: bw_core::PULSE_HALF_PERIOD },
        "led" => ComponentKind::Led,
        "tristate" | "tri-state" => ComponentKind::TriState,
        "dff" | "d-ff" | "d-flip-flop" => ComponentKind::flip_flop(FlipFlopType::D),
        "jkff" | "jk-ff" | "jk-flip-flop" => ComponentKind::flip_flop(FlipFlopType::Jk),
        "rsff" | "rs-ff" | "srff" | "sr-ff" | "rs-flip-flop" | "sr-flip-flop" => {
            ComponentKind::flip_flop(FlipFlopType::Rs)
        }
        "ram" => ComponentKind::memory(MemoryType::Ram),
        "rom" => ComponentKind::memory(MemoryType::Rom),
        "vcc" | "high" => ComponentKind::Const { high: true },
        "gnd" | "ground" | "low" => ComponentKind::Const { high: false },
        "seq" | "seqgen" | "sequence" => {
            ComponentKind::SeqGen { pattern: 0b10, len: 2, half_period: bw_core::PULSE_HALF_PERIOD }
        }
        "sevenseg" | "seven-seg" | "7seg" | "7-seg" | "7-segment" | "seven-segment" => {
            ComponentKind::SevenSeg { common_anode: false }
        }
        "numeric" | "number" => ComponentKind::Numeric { bits: 4, format: NumFormat::Bin, signed: false },
        "in-tag" => ComponentKind::Tag { dir: TagDir::In, tristate: false },
        "out-tag" => ComponentKind::Tag { dir: TagDir::Out, tristate: false },
        _ => return None,
    })
}

// ---- settings ---------------------------------------------------------------

/// One setting of a kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Setting {
    pub key: &'static str,
    /// Accepted values: `2..8`, `rising|falling`.
    pub values: String,
    pub default: String,
}

fn trigger_word(t: FfTrigger) -> &'static str {
    match t {
        FfTrigger::Latch => "latch",
        FfTrigger::MasterSlave => "master-slave",
        FfTrigger::RisingEdge => "rising",
        FfTrigger::FallingEdge => "falling",
    }
}

fn mode_word(m: SwitchMode) -> &'static str {
    match m {
        SwitchMode::Toggle => "toggle",
        SwitchMode::Momentary => "push",
        SwitchMode::Pulse => "pulse",
    }
}

fn format_word(f: NumFormat) -> &'static str {
    match f {
        NumFormat::Bin => "bin",
        NumFormat::Hex => "hex",
        NumFormat::Dec => "dec",
    }
}

const BOOL: &str = "0|1";

fn bit(b: bool) -> String {
    u8::from(b).to_string()
}

/// Steps of a sequence generator as text, step 0 first.
fn steps(pattern: u64, len: u8) -> String {
    (0..len.min(MAX_SEQ_LEN)).map(|i| if pattern >> i & 1 == 1 { '1' } else { '0' }).collect()
}

/// The settings of a kind and their current values, as `set` takes them.
#[must_use]
pub fn settings(kind: &ComponentKind) -> Vec<(&'static str, String)> {
    match *kind {
        ComponentKind::Gate { inputs, .. } => vec![("inputs", inputs.to_string())],
        ComponentKind::Switch { on, mode } => vec![("on", bit(on)), ("mode", mode_word(mode).into())],
        ComponentKind::Clock { half_period } => vec![("half_period", half_period.to_string())],
        ComponentKind::FlipFlop { trigger, preset_clear, .. } => {
            vec![("trigger", trigger_word(trigger).into()), ("preset_clear", bit(preset_clear))]
        }
        ComponentKind::Memory { addr_bits, data_bits, .. } => {
            vec![("addr", addr_bits.to_string()), ("data", data_bits.to_string())]
        }
        ComponentKind::SeqGen { pattern, len, half_period } => {
            vec![("steps", steps(pattern, len)), ("half_period", half_period.to_string())]
        }
        ComponentKind::SevenSeg { common_anode } => {
            vec![("common", if common_anode { "anode" } else { "cathode" }.into())]
        }
        ComponentKind::Numeric { bits, format, signed } => {
            vec![("bits", bits.to_string()), ("format", format_word(format).into()), ("signed", bit(signed))]
        }
        ComponentKind::Tag { dir: TagDir::Out, tristate } => vec![("tristate", bit(tristate))],
        ComponentKind::Not
        | ComponentKind::Led
        | ComponentKind::TriState
        | ComponentKind::Const { .. }
        | ComponentKind::Tag { .. }
        | ComponentKind::Macro(_)
        | ComponentKind::Text { .. } => Vec::new(),
    }
}

/// The settings that differ from the defaults, as ` key=value …` (with the
/// leading space), to follow the rest of an `add` line.
#[must_use]
pub fn settings_text(kind: &ComponentKind) -> String {
    let default = default_kind(word(kind)).map(|k| settings(&k)).unwrap_or_default();
    settings(kind)
        .into_iter()
        .filter(|s| !default.contains(s))
        .fold(String::new(), |out, (k, v)| out + " " + k + "=" + &v)
}

fn values(kind: &ComponentKind, key: &str) -> String {
    match (key, kind) {
        ("inputs", _) => format!("{MIN_GATE_INPUTS}..{MAX_GATE_INPUTS}"),
        ("mode", _) => "toggle|push|pulse".into(),
        ("half_period", _) => format!("1..{MAX_CLOCK_HALF_PERIOD}"),
        ("trigger", ComponentKind::FlipFlop { ty: FlipFlopType::Jk, .. }) => "master-slave|rising|falling".into(),
        ("trigger", _) => "latch|master-slave|rising|falling".into(),
        ("addr", _) => format!("{MIN_ADDR_BITS}..{MAX_ADDR_BITS}"),
        ("data", _) => DATA_WIDTHS.map(|w| w.to_string()).join("|"),
        ("steps", _) => format!("1 to {MAX_SEQ_LEN} times 0 or 1"),
        ("common", _) => "cathode|anode".into(),
        ("bits", _) => format!("{MIN_NUMERIC_BITS}..{MAX_NUMERIC_BITS}"),
        ("format", _) => "bin|hex|dec".into(),
        _ => BOOL.into(),
    }
}

/// The settings of a kind with their ranges and defaults.
#[must_use]
pub fn setting_ranges(kind: &ComponentKind) -> Vec<Setting> {
    let default = default_kind(word(kind)).unwrap_or(*kind);
    settings(&default).into_iter().map(|(key, default)| Setting { key, values: values(kind, key), default }).collect()
}

fn number<T: std::str::FromStr + PartialOrd + Copy>(text: &str, min: T, max: T) -> Option<T> {
    text.parse().ok().filter(|n| *n >= min && *n <= max)
}

fn flag(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

fn parse_steps(text: &str) -> Option<(u64, u8)> {
    let len = u8::try_from(text.len()).ok().filter(|l| (1..=MAX_SEQ_LEN).contains(l))?;
    let mut pattern = 0u64;
    for (i, c) in text.bytes().enumerate() {
        match c {
            b'1' => pattern |= 1 << i,
            b'0' => {}
            _ => return None,
        }
    }
    Some((pattern, len))
}

/// Changes one setting; `None` if the value is not accepted.
fn set_one(kind: &mut ComponentKind, key: &str, value: &str) -> Option<()> {
    let lower = value.to_ascii_lowercase();
    match (key, kind) {
        ("inputs", ComponentKind::Gate { inputs, .. }) => *inputs = number(value, MIN_GATE_INPUTS, MAX_GATE_INPUTS)?,
        ("on", ComponentKind::Switch { on, .. }) => *on = flag(value)?,
        ("mode", ComponentKind::Switch { mode, .. }) => {
            *mode = SwitchMode::ALL.into_iter().find(|&m| mode_word(m) == lower)?;
        }
        ("half_period", ComponentKind::Clock { half_period } | ComponentKind::SeqGen { half_period, .. }) => {
            *half_period = number(value, 1, MAX_CLOCK_HALF_PERIOD)?;
        }
        ("trigger", ComponentKind::FlipFlop { trigger, ty, .. }) => {
            *trigger = FfTrigger::ALL.into_iter().find(|&t| trigger_word(t) == lower)?;
            if *ty == FlipFlopType::Jk && *trigger == FfTrigger::Latch {
                return None;
            }
        }
        ("preset_clear", ComponentKind::FlipFlop { preset_clear, .. }) => *preset_clear = flag(value)?,
        ("addr", ComponentKind::Memory { addr_bits, .. }) => *addr_bits = number(value, MIN_ADDR_BITS, MAX_ADDR_BITS)?,
        ("data", ComponentKind::Memory { data_bits, .. }) => {
            *data_bits = value.parse().ok().filter(|w| DATA_WIDTHS.contains(w))?;
        }
        ("steps", ComponentKind::SeqGen { pattern, len, .. }) => (*pattern, *len) = parse_steps(value)?,
        ("common", ComponentKind::SevenSeg { common_anode }) => {
            *common_anode = match lower.as_str() {
                "anode" => true,
                "cathode" => false,
                _ => return None,
            }
        }
        ("bits", ComponentKind::Numeric { bits, .. }) => *bits = number(value, MIN_NUMERIC_BITS, MAX_NUMERIC_BITS)?,
        ("format", ComponentKind::Numeric { format, .. }) => {
            *format = NumFormat::ALL.into_iter().find(|&f| format_word(f) == lower)?;
        }
        ("signed", ComponentKind::Numeric { signed, .. }) => *signed = flag(value)?,
        ("tristate", ComponentKind::Tag { dir: TagDir::Out, tristate }) => *tristate = flag(value)?,
        _ => return None,
    }
    Some(())
}

/// Applies settings to a built-in kind.
///
/// # Errors
/// Unknown setting (listing the valid ones) or a value out of range.
pub fn with_settings(mut kind: ComponentKind, params: &[Param]) -> Result<ComponentKind, ErrorInfo> {
    let word = word(&kind);
    for p in params {
        let ranges = setting_ranges(&kind);
        let Some(s) = ranges.iter().find(|s| s.key.eq_ignore_ascii_case(&p.key)) else {
            let e = invalid(format!("{word} has no setting `{}`", shown(&p.key)));
            return Err(e.with_hint(if ranges.is_empty() {
                format!("{word} has no settings")
            } else {
                let all: Vec<String> = ranges.iter().map(|s| format!("{}={}", s.key, s.values)).collect();
                format!("settings: {}", all.join(", "))
            }));
        };
        set_one(&mut kind, s.key, &p.value).ok_or_else(|| {
            invalid(format!("{word} cannot have {}={}", s.key, shown(&p.value)))
                .with_hint(format!("{}={}", s.key, s.values))
        })?;
    }
    if kind.is_valid() { Ok(kind) } else { Err(invalid(format!("{word} cannot have these settings together"))) }
}

// ---- macros -------------------------------------------------------------------

/// Lower case, with a dash for everything that is not a letter or digit.
pub(crate) fn slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(out.trim_end_matches('-').len());
    out
}

/// The word that places each macro of a project: its name in lower case
/// with dashes; `macro:and` if that is a built-in word, `macro#3` if two
/// macros share it.
pub(crate) fn macro_words(table: &MacroTable) -> HashMap<MacroId, String> {
    let mut uses: HashMap<String, u32> = HashMap::new();
    let slugs: Vec<(MacroId, String)> = table.iter().map(|(id, e)| (id, slug(&e.def.name))).collect();
    for (_, s) in &slugs {
        *uses.entry(s.clone()).or_default() += 1;
    }
    slugs
        .into_iter()
        .map(|(id, s)| {
            let word = if s.is_empty() || uses.get(&s).is_some_and(|&n| n > 1) {
                format!("macro#{}", id.0)
            } else if default_kind(&s).is_some() || s == "note" || s == "text" {
                format!("macro:{s}")
            } else {
                s
            };
            (id, word)
        })
        .collect()
}

/// A macro of the project by name, word or `macro#3`.
pub(crate) fn find_macro(table: &MacroTable, text: &str) -> Option<MacroId> {
    if let Some(n) = text.strip_prefix("macro#") {
        return n.parse().ok().map(MacroId).filter(|&id| table.get(id).is_some());
    }
    let name = text.strip_prefix("macro:").unwrap_or(text);
    let only = |test: &dyn Fn(&MacroDef) -> bool| {
        let mut found = table.iter().filter(|(_, e)| test(&e.def)).map(|(id, _)| id);
        found.next().filter(|_| found.next().is_none())
    };
    let wanted = slug(name);
    only(&|d| d.name == name).or_else(|| only(&|d| !wanted.is_empty() && slug(&d.name) == wanted))
}

/// A library part by key, end of its key or name.
pub(crate) fn find_part<'p, 'a>(parts: &'p [Part<'a>], text: &str) -> Option<&'p Part<'a>> {
    let name = text.strip_prefix("macro:").unwrap_or(text);
    let wanted = slug(name);
    parts
        .iter()
        .find(|p| p.key == name)
        .or_else(|| parts.iter().find(|p| p.word().eq_ignore_ascii_case(name)))
        .or_else(|| parts.iter().find(|p| !wanted.is_empty() && p.def().is_some_and(|d| slug(&d.name) == wanted)))
}

/// Says that nothing is called `text`, with similar words.
pub(crate) fn unknown_kind(text: &str, circuit: &Circuit, parts: &[Part<'_>]) -> ErrorInfo {
    let e = not_found(format!("there is no component type `{}`", shown(text)));
    let macros = macro_words(circuit.macros());
    let words =
        WORDS.iter().map(|w| w.0).chain(macros.values().map(String::as_str)).chain(parts.iter().map(Part::word));
    let mut near = closest(text, words, 6);
    near.dedup();
    e.with_hint(if near.is_empty() {
        "`bwerk kinds` lists the component types, `bwerk parts` the library".into()
    } else {
        format!("did you mean {}? `bwerk kinds` lists all types", near.join(", "))
    })
}

// ---- answers --------------------------------------------------------------------

/// One pin of a kind: name, direction and place on an unrotated body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinInfo {
    pub name: String,
    pub output: bool,
    /// Offset from the component's position.
    pub at: [i32; 2],
}

/// A component type, as `kinds` describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindInfo {
    /// The word to use in `add`.
    pub word: String,
    pub about: String,
    pub settings: Vec<Setting>,
    /// Width and height in grid units with default settings, not rotated.
    pub size: [i32; 2],
    pub pins: Vec<PinInfo>,
}

/// How the size depends on the settings.
fn size_note(kind: &ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Gate { .. } => " (2 higher per extra input)",
        ComponentKind::Memory { .. } => " (height: 2 per pin of the fuller side)",
        ComponentKind::Numeric { .. } => " (height 2 per bit; width follows the digits)",
        _ => "",
    }
}

fn kind_info(names: &Names<'_>, kind: &ComponentKind, word: &str, about: &str) -> KindInfo {
    let sample =
        Component { id: ComponentId(0), kind: *kind, pos: GridPos::default(), rotation: Rotation::R0, color: None };
    let (w, h) = kind.size();
    let pins = names
        .pin_names(kind)
        .into_iter()
        .zip(0u8..)
        .map(|(name, pin)| {
            let at = sample.pin_pos(pin).unwrap_or_default();
            PinInfo { name, output: pin >= kind.input_count(), at: [at.x, at.y] }
        })
        .collect();
    KindInfo { word: word.into(), about: about.into(), settings: setting_ranges(kind), size: [w, h], pins }
}

/// First line of a datasheet, or the name.
fn macro_about(def: &MacroDef) -> String {
    let line =
        def.datasheet.lines().map(|l| l.trim_matches(|c: char| c == '#' || c.is_whitespace())).find(|l| !l.is_empty());
    let about: String = line.unwrap_or(&def.name).chars().take(80).collect();
    format!("macro: {}", shown_text(&about))
}

/// Free text of the circuit on one line.
pub(crate) fn shown_text(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn details(info: &KindInfo, kind: &ComponentKind) -> String {
    let [w, h] = info.size;
    let mut out = format!("{}: {}\n  size {w}x{h}{}\n", info.word, info.about, size_note(kind));
    for s in &info.settings {
        put!(out, "  {}={} (default {})\n", s.key, s.values, s.default);
    }
    for (title, output) in [("inputs", false), ("outputs", true)] {
        let pins: Vec<&PinInfo> = info.pins.iter().filter(|p| p.output == output).collect();
        if pins.is_empty() {
            continue;
        }
        let shown: Vec<String> = pins.iter().take(40).map(|p| format!("{} {},{}", p.name, p.at[0], p.at[1])).collect();
        let more = if pins.len() > 40 { format!("; and {} more", pins.len() - 40) } else { String::new() };
        put!(out, "  {title} (offset): {}{more}\n", shown.join("; "));
    }
    out
}

/// Component types: all of them in short (`names` empty), or the named ones
/// with settings, pins and where the pins are. Cost: the project's macros
/// and the library, not the circuit.
///
/// # Errors
/// An unknown name, with similar ones.
pub fn kinds(circuit: &Circuit, parts: &[Part<'_>], names: &[String]) -> Result<Answer<Vec<KindInfo>>, ErrorInfo> {
    let table = circuit.macros();
    let here = Names::new(circuit);
    let mut data = Vec::new();
    if names.is_empty() {
        let mut text =
            String::from("# word: size, pins, settings. `bwerk kinds nand dff` gives details. Sizes in grid units.\n");
        for (word, about) in WORDS.iter().filter(|w| !w.0.ends_with("-tag")) {
            let Some(kind) = default_kind(word) else { continue };
            let info = kind_info(&here, &kind, word, about);
            let set: Vec<String> = info.settings.iter().map(|s| format!(" {}={}", s.key, s.values)).collect();
            put!(
                text,
                "{word}: {}x{}; {};{} {about}\n",
                info.size[0],
                info.size[1],
                here.pin_list(&kind),
                set.concat() + if set.is_empty() { "" } else { ";" }
            );
            data.push(info);
        }
        text += "note: text on the canvas; placed with `note N1 \"text\" at 0,-4`\n";
        let words = macro_words(table);
        for (id, e) in table.iter() {
            let kind = ComponentKind::Macro(e.shape);
            let info = kind_info(&here, &kind, words.get(&id).map_or("macro", String::as_str), &macro_about(&e.def));
            put!(text, "{}: {}x{}; {}; {}\n", info.word, info.size[0], info.size[1], here.pin_list(&kind), info.about);
            data.push(info);
        }
        if !parts.is_empty() {
            put!(text, "The library has {} more parts: `bwerk parts`.\n", parts.len());
        }
        finish(&mut text, "name the types you need");
        return Ok(Answer { text, data });
    }
    let mut text = String::new();
    for name in names {
        let (info, kind) = if let Some(kind) = default_kind(name) {
            let word = word(&kind);
            let about = WORDS.iter().find(|w| w.0 == word).map_or("", |w| w.1);
            (kind_info(&here, &kind, word, about), kind)
        } else if let Some(e) = find_macro(table, name).and_then(|id| table.get(id)) {
            let kind = ComponentKind::Macro(e.shape);
            (kind_info(&here, &kind, &here.word(&kind), &macro_about(&e.def)), kind)
        } else if let Some((part, e)) = find_part(parts, name).and_then(|p| Some((p, p.table.get(p.root)?))) {
            let kind = ComponentKind::Macro(e.shape);
            let empty = Circuit::new();
            (kind_info(&Names::inside(&empty, part.table), &kind, part.word(), &macro_about(&e.def)), kind)
        } else if matches!(name.as_str(), "note" | "text") {
            text += "note: text on the canvas, placed with `note N1 \"text\" at 0,-4`\n  settings: text, height=4..120 (tenths of a grid unit), bold=0|1, italic=0|1, overbar=0|1\n";
            continue;
        } else {
            return Err(unknown_kind(name, circuit, parts));
        };
        text += &details(&info, &kind);
        data.push(info);
    }
    if let Some(info) = data.first() {
        put!(
            text,
            "Place: add {} U1 at 12,3 [rot 90] [key=value ...]; the position is the top-left corner.\n",
            info.word
        );
    }
    finish(&mut text, "ask for fewer types at once");
    Ok(Answer { text, data })
}

/// The parts library, optionally only what matches `search` (in the key,
/// name or datasheet). Cost: the size of the library's texts.
#[must_use]
pub fn parts(parts: &[Part<'_>], search: Option<&str>) -> Answer<Vec<KindInfo>> {
    let wanted: Vec<String> = search.unwrap_or_default().split_whitespace().map(str::to_lowercase).collect();
    let empty = Circuit::new();
    let mut text = String::new();
    let mut data = Vec::new();
    for p in parts {
        let Some(e) = p.table.get(p.root) else { continue };
        let all = format!("{} {} {}", p.key, e.def.name, e.def.datasheet).to_lowercase();
        if !wanted.iter().all(|w| all.contains(w)) {
            continue;
        }
        let names = Names::inside(&empty, p.table);
        let kind = ComponentKind::Macro(e.shape);
        let info = kind_info(&names, &kind, p.word(), &macro_about(&e.def));
        put!(text, "{}: {}x{}; {}; {}\n", info.word, info.size[0], info.size[1], names.pin_list(&kind), info.about);
        data.push(info);
    }
    if data.is_empty() {
        text = match search {
            Some(s) => format!("No part matches `{}`. `bwerk parts` lists all of them.\n", shown(s)),
            None => "The parts library is empty.\n".into(),
        };
    } else {
        text += "Place one like any component: `add half-adder U1 at 12,3`.\n";
    }
    finish(&mut text, "search for a word");
    Answer { text, data }
}

/// Keeps a listing within the size of a reply.
pub(crate) fn finish(text: &mut String, advice: &str) {
    let left = crate::cut_lines(text, bw_proto::MAX_REPLY_TEXT.saturating_sub(200));
    if left > 0 {
        put!(*text, "# {left} more lines; {advice}\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(key: &str, value: &str) -> Param {
        Param { key: key.into(), value: value.into() }
    }

    #[test]
    fn words_settings_and_ranges_agree() {
        for (w, about) in WORDS {
            let kind = default_kind(w).unwrap();
            assert_eq!(word(&kind), w);
            assert!(kind.is_valid() && !about.is_empty());
            assert_eq!(settings_text(&kind), "");
            // Every setting can be written back as it is read.
            let params: Vec<Param> = settings(&kind).iter().map(|(k, v)| p(k, v)).collect();
            assert_eq!(with_settings(kind, &params).unwrap(), kind);
            for s in setting_ranges(&kind) {
                assert!(with_settings(kind, &[p(s.key, "nonsense")]).is_err(), "{w} {}", s.key);
            }
        }
    }

    #[test]
    fn settings_are_checked() {
        let k = |w: &str, params: &[Param]| with_settings(default_kind(w).unwrap(), params);
        assert_eq!(k("nand", &[p("inputs", "3")]).unwrap(), ComponentKind::Gate { op: GateOp::Nand, inputs: 3 });
        assert_eq!(k("nand", &[p("inputs", "9")]).unwrap_err().hint.unwrap(), "inputs=2..8");
        assert!(k("jkff", &[p("trigger", "latch")]).is_err());
        assert!(k("dff", &[p("trigger", "latch")]).is_ok());
        assert!(k("led", &[p("size", "2")]).unwrap_err().hint.unwrap().contains("no settings"));
        assert_eq!(
            k("seq", &[p("steps", "0110")]).unwrap(),
            ComponentKind::SeqGen { pattern: 0b0110, len: 4, half_period: 10 }
        );
        assert!(k("seq", &[p("steps", &"1".repeat(65))]).is_err());
        assert!(k("rom", &[p("data", "3")]).is_err());
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Half adder"), "half-adder");
        assert_eq!(slug("  74LS00 (quad)  "), "74ls00-quad");
        assert_eq!(slug("\u{e7}\u{e3}"), "");
    }
}
