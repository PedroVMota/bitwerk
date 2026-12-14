//! Names of components and pins: `U1`, `#42`, `U1.in0`.
//!
//! A component is named by its label, or by its number when it has none.
//! Pins have plain ASCII names (`nQ`, `nCS`, `RW`, `DI0`, `DO0`); the pins
//! of a macro use the names of its tags where those are valid and unique.
//! Every pin also answers to its position: `in0`, `in1`, …, `out0`, ….

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use bw_core::{Circuit, ComponentId, ComponentKind, MacroDef, MacroId, MacroTable, MemoryType, PinRef, TagDir};
use bw_proto::ErrorInfo;

use crate::error::{not_found, shown};
use crate::kinds;

/// Looks names up in one circuit. Cheap to make: the pin names of macros
/// are worked out when first needed and then kept.
#[derive(Debug)]
pub struct Names<'a> {
    circuit: &'a Circuit,
    table: &'a MacroTable,
    macro_pins: RefCell<HashMap<MacroId, Rc<[String]>>>,
    macro_words: OnceCell<HashMap<MacroId, String>>,
}

impl<'a> Names<'a> {
    /// Names of the main circuit.
    #[must_use]
    pub fn new(circuit: &'a Circuit) -> Self {
        Self::inside(circuit, circuit.macros())
    }

    /// Names inside a macro definition: its body, and the project's table.
    #[must_use]
    pub fn inside(body: &'a Circuit, table: &'a MacroTable) -> Self {
        Self { circuit: body, table, macro_pins: RefCell::default(), macro_words: OnceCell::new() }
    }

    #[must_use]
    pub fn circuit(&self) -> &'a Circuit {
        self.circuit
    }

    #[must_use]
    pub fn table(&self) -> &'a MacroTable {
        self.table
    }

    /// `U1`, or `#42` without a label (also for a number not in use).
    #[must_use]
    pub fn of(&self, id: ComponentId) -> String {
        self.circuit.label(id).map_or_else(|| format!("#{}", id.0), str::to_owned)
    }

    /// `U1.in0`.
    #[must_use]
    pub fn pin(&self, p: PinRef) -> String {
        let pin = self.circuit.component(p.component).map(|c| self.pin_name(&c.kind, p.pin));
        format!("{}.{}", self.of(p.component), pin.unwrap_or_else(|| p.pin.to_string()))
    }

    /// Plain name of a pin of a kind (`?` if it has no such pin).
    #[must_use]
    pub fn pin_name(&self, kind: &ComponentKind, pin: u8) -> String {
        match kind {
            ComponentKind::Macro(s) => {
                self.macro_pins(s.def).get(usize::from(pin)).cloned().unwrap_or_else(|| position_name(kind, pin))
            }
            _ => plain_pin(kind, pin),
        }
    }

    /// Plain names of all pins of a kind, inputs first.
    #[must_use]
    pub fn pin_names(&self, kind: &ComponentKind) -> Vec<String> {
        (0..kind.pin_count()).map(|p| self.pin_name(kind, p)).collect()
    }

    fn macro_pins(&self, def: MacroId) -> Rc<[String]> {
        if let Some(v) = self.macro_pins.borrow().get(&def) {
            return Rc::clone(v);
        }
        let v: Rc<[String]> = self.table.def(def).map(|d| macro_pin_names(d)).unwrap_or_default().into();
        self.macro_pins.borrow_mut().insert(def, Rc::clone(&v));
        v
    }

    /// The word for a kind in `add`: `nand`, or the name of a macro.
    #[must_use]
    pub fn word(&self, kind: &ComponentKind) -> String {
        match kind {
            ComponentKind::Macro(s) => self
                .macro_words
                .get_or_init(|| kinds::macro_words(self.table))
                .get(&s.def)
                .cloned()
                .unwrap_or_else(|| format!("macro#{}", s.def.0)),
            _ => kinds::word(kind).into(),
        }
    }

    /// The component called `text` (`U1` or `#42`). O(log n); an unknown
    /// name costs one pass over the labels to suggest others.
    ///
    /// # Errors
    /// Unknown name, with the closest ones.
    pub fn component(&self, text: &str) -> Result<ComponentId, ErrorInfo> {
        if let Some(id) = self.circuit.find_label(text) {
            return Ok(id);
        }
        if let Some(number) = text.strip_prefix('#') {
            let id = number.parse().ok().map(ComponentId).filter(|&id| self.circuit.component(id).is_some());
            return id.ok_or_else(|| {
                not_found(format!("there is no component {}", shown(text)))
                    .with_hint("`bwerk show` lists the components; numbers of deleted ones are not used again")
            });
        }
        if let Some((c, _)) = text.split_once('.')
            && self.component(c).is_ok()
        {
            return Err(not_found(format!("`{}` is a pin; a component is expected here", shown(text)))
                .with_hint(format!("write `{c}`")));
        }
        let e = not_found(format!("there is no component `{}`", shown(text)));
        if text.parse::<u32>().is_ok_and(|n| self.circuit.component(ComponentId(n)).is_some()) {
            return Err(e.with_hint(format!("numbers start with #: `#{text}`")));
        }
        Err(e.with_hint(self.suggest_components(text)))
    }

    fn suggest_components(&self, text: &str) -> String {
        let labels = self.circuit.labels();
        let total = labels.len();
        if self.circuit.component_count() == 0 {
            return "the circuit is empty".into();
        }
        if total == 0 {
            return "no component has a label yet; use numbers such as #42, or `label #42 U1`".into();
        }
        if total <= 20 {
            let all: Vec<&str> = labels.map(|(_, l)| l).collect();
            return format!("labels: {}", all.join(", "));
        }
        let near = closest(text, labels.map(|(_, l)| l), 5);
        if near.is_empty() {
            "`bwerk show` lists the components".into()
        } else {
            format!("did you mean {}?", near.join(", "))
        }
    }

    /// The pin called `text`: `U1.in0`, `#42.out`, or only `A` for a
    /// component with a single pin.
    ///
    /// # Errors
    /// Unknown component or pin, with the valid names.
    pub fn resolve_pin(&self, text: &str) -> Result<PinRef, ErrorInfo> {
        let (component, pin) = match text.split_once('.') {
            Some((c, p)) => (self.component(c)?, Some(p)),
            None => (self.component(text)?, None),
        };
        let Some(comp) = self.circuit.component(component) else {
            return Err(not_found(format!("there is no component `{}`", shown(text))));
        };
        let name = self.of(component);
        let Some(pin) = pin else {
            return match comp.kind.pin_count() {
                1 => Ok(PinRef { component, pin: 0 }),
                0 => Err(no_pins(&name)),
                _ => Err(not_found(format!("`{}` has several pins; name one", shown(text))).with_hint(format!(
                    "for example {name}.{} (pins: {})",
                    self.pin_name(&comp.kind, 0),
                    self.pin_list(&comp.kind)
                ))),
            };
        };
        if let Some(pin) = self.find_pin(&comp.kind, pin) {
            return Ok(PinRef { component, pin });
        }
        if comp.kind.pin_count() == 0 {
            return Err(no_pins(&name));
        }
        Err(not_found(format!("{name} has no pin {} (pins: {})", shown(pin), self.pin_list(&comp.kind))))
    }

    /// `in0, in1, out`, with long runs shortened: `A0..A7, nCS`.
    #[must_use]
    pub fn pin_list(&self, kind: &ComponentKind) -> String {
        compact(&self.pin_names(kind))
    }

    /// Pin of a kind by name: the plain name, the position (`in0`, `out1`),
    /// other common spellings, then the plain name in another case.
    #[must_use]
    pub fn find_pin(&self, kind: &ComponentKind, text: &str) -> Option<u8> {
        let (ins, outs) = (kind.input_count(), kind.output_count());
        let names = self.pin_names(kind);
        let index = |i: usize| u8::try_from(i).ok();
        if let Some(i) = names.iter().position(|n| n == text) {
            return index(i);
        }
        let lower = text.to_ascii_lowercase();
        if let Some(i) = position(&lower, "in").filter(|&i| i < ins) {
            return Some(i);
        }
        if let Some(i) = position(&lower, "out").filter(|&i| i < outs) {
            return ins.checked_add(i);
        }
        let mut same = names.iter().enumerate().filter(|(_, n)| n.eq_ignore_ascii_case(text)).map(|(i, _)| i);
        if let (Some(i), None) = (same.next(), same.next()) {
            return index(i);
        }
        match (lower.as_str(), kind) {
            ("in", _) if ins == 1 => Some(0),
            ("out", _) if outs == 1 => Some(ins),
            ("clk" | "ck" | "clock", ComponentKind::FlipFlop { .. }) => Some(bw_core::FlipFlopType::CLOCK_INPUT),
            ("cs", ComponentKind::Memory { .. }) => ins.checked_sub(1),
            (_, ComponentKind::Memory { ty: MemoryType::Rom, data_bits, .. }) => {
                position(&lower, "d").filter(|k| k < data_bits).and_then(|k| ins.checked_add(k))
            }
            _ => None,
        }
    }

    /// The macro definition called `text`: its name, its word in `add`, or
    /// `macro#3`.
    ///
    /// # Errors
    /// Unknown, with the macros of the project.
    pub fn find_macro(&self, text: &str) -> Result<MacroId, ErrorInfo> {
        if let Some(id) = kinds::find_macro(self.table, text) {
            return Ok(id);
        }
        let e = not_found(format!("this project has no macro `{}`", shown(text)));
        let words = self.macro_words.get_or_init(|| kinds::macro_words(self.table));
        let mut all: Vec<String> = words.values().cloned().collect();
        all.sort_unstable();
        Err(e.with_hint(if all.is_empty() {
            "the project has no macros".into()
        } else {
            format!("macros: {}", crate::listed(&all, 30))
        }))
    }
}

fn no_pins(name: &str) -> ErrorInfo {
    not_found(format!("{name} is a note and has no pins"))
}

/// `in3` → 3 for prefix `in`; without sign or leading zeros.
fn position(text: &str, prefix: &str) -> Option<u8> {
    let digits = text.strip_prefix(prefix)?;
    let plain = digits.bytes().all(|b| b.is_ascii_digit()) && (digits.len() == 1 || !digits.starts_with('0'));
    if plain { digits.parse().ok() } else { None }
}

/// `in0` / `out0`: the position of a pin, valid for every kind.
pub(crate) fn position_name(kind: &ComponentKind, pin: u8) -> String {
    let ins = kind.input_count();
    if pin < ins { format!("in{pin}") } else { format!("out{}", pin - ins) }
}

/// Plain ASCII name of a pin (macros: by position).
fn plain_pin(kind: &ComponentKind, pin: u8) -> String {
    let ins = kind.input_count();
    if pin >= kind.pin_count() {
        return "?".into();
    }
    match *kind {
        ComponentKind::FlipFlop { .. } if pin > ins => "nQ".into(),
        ComponentKind::Memory { ty, addr_bits, data_bits } => {
            if pin < addr_bits {
                format!("A{pin}")
            } else if pin >= ins {
                format!("DO{}", pin - ins)
            } else if ty == MemoryType::Ram && pin < addr_bits + data_bits {
                format!("DI{}", pin - addr_bits)
            } else if ty == MemoryType::Ram && pin == addr_bits + data_bits {
                "RW".into()
            } else {
                "nCS".into()
            }
        }
        ComponentKind::Tag { dir: TagDir::Out, .. } => "in0".into(),
        ComponentKind::Macro(_) => position_name(kind, pin),
        _ => kind.pin_name(pin),
    }
}

/// Pin names of the instances of a definition: the tag's name if it is
/// plain, unique and not the position of another pin, else the position.
fn macro_pin_names(def: &MacroDef) -> Vec<String> {
    let iface = def.interface();
    let ins = iface.iter().filter(|p| p.dir == TagDir::In).count();
    let plain: Vec<Option<String>> =
        iface.iter().map(|p| def.pins.get(p.index).and_then(|pin| plain_name(&pin.name))).collect();
    let mut uses: HashMap<String, u32> = HashMap::new();
    for n in plain.iter().flatten() {
        *uses.entry(n.to_ascii_lowercase()).or_default() += 1;
    }
    plain
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let own = if i < ins { format!("in{i}") } else { format!("out{}", i - ins) };
            name.filter(|n| {
                let lower = n.to_ascii_lowercase();
                let positional = position(&lower, "in").is_some() || position(&lower, "out").is_some();
                uses.get(&lower) == Some(&1) && (!positional || lower == own)
            })
            .unwrap_or(own)
        })
        .collect()
}

/// ASCII form of a pin name: an overbar over all of it (`Q̄`) or a leading
/// `/`, `~` or `!` becomes a leading `n`. `None` if other characters than
/// letters, digits and `_` remain.
fn plain_name(name: &str) -> Option<String> {
    let bar = |c: char| matches!(c, '\u{304}' | '\u{305}');
    let letters = name.chars().filter(|&c| !bar(c)).count();
    let bars = name.chars().filter(|&c| bar(c)).count();
    let rest = name.trim_start_matches(['/', '~', '!']);
    let low = rest.len() < name.len() || (bars > 0 && bars == letters);
    let plain: String = rest.chars().filter(|&c| !bar(c) && c != '/').collect();
    let valid = !plain.is_empty() && plain.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then(|| if low { format!("n{plain}") } else { plain })
}

/// Joins names with commas; three or more consecutive numbers with the same
/// prefix become `A0..A7`.
pub(crate) fn compact(names: &[String]) -> String {
    let split = |n: &str| -> Option<(usize, u32)> {
        let at = n.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        Some((at, n.get(at..)?.parse().ok()?))
    };
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(first) = names.get(i) {
        let mut end = i;
        if let Some((at, n)) = split(first) {
            let prefix = first.get(..at);
            let mut next = n.checked_add(1);
            while let Some((name, want)) = names.get(end + 1).zip(next)
                && split(name) == Some((at, want))
                && name.get(..at) == prefix
            {
                end += 1;
                next = want.checked_add(1);
            }
        }
        if end >= i + 2 {
            out.push(format!("{first}..{}", names[end]));
            i = end + 1;
        } else {
            out.push(first.clone());
            i += 1;
        }
    }
    out.join(", ")
}

/// Up to `max` candidates that look like `word`, best first. O(candidates).
pub(crate) fn closest<'b>(word: &str, candidates: impl Iterator<Item = &'b str>, max: usize) -> Vec<String> {
    let word: Vec<char> = word.chars().take(64).flat_map(char::to_lowercase).collect();
    let limit = 1 + word.len() / 3;
    let mut near: Vec<(usize, &str)> = candidates
        .filter_map(|c| {
            let other: Vec<char> = c.chars().take(64).flat_map(char::to_lowercase).collect();
            if other.len().abs_diff(word.len()) > limit {
                return None;
            }
            Some((distance(&word, &other), c)).filter(|&(d, _)| d <= limit)
        })
        .collect();
    near.sort_unstable();
    near.into_iter().take(max).map(|(_, c)| c.to_owned()).collect()
}

/// Edit distance between two short words.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = i;
        let mut left = i + 1;
        for (cell, y) in row.iter_mut().skip(1).zip(b) {
            let cost = (diagonal + usize::from(x != y)).min(left + 1).min(*cell + 1);
            diagonal = *cell;
            *cell = cost;
            left = cost;
        }
        if let Some(first) = row.first_mut() {
            *first = i + 1;
        }
    }
    row.last().copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names() {
        for (name, plain) in [
            ("Q\u{304}", Some("nQ")),
            ("C\u{304}S\u{304}", Some("nCS")),
            ("R/W\u{304}", Some("RW")),
            ("/OE", Some("nOE")),
            ("D0", Some("D0")),
            ("A B", None),
            ("\u{e7}", None),
            ("", None),
        ] {
            assert_eq!(plain_name(name).as_deref(), plain, "{name}");
        }
    }

    #[test]
    fn runs_are_shortened() {
        let v = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(compact(&v("in0 in1 out")), "in0, in1, out");
        assert_eq!(compact(&v("A0 A1 A2 A3 DI0 DI1 RW nCS")), "A0..A3, DI0, DI1, RW, nCS");
        assert_eq!(compact(&v("A0 A2 A4")), "A0, A2, A4");
        assert_eq!(compact(&[]), "");
    }

    #[test]
    fn edit_distance() {
        let d = |a: &str, b: &str| distance(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>());
        assert_eq!((d("nand", "nand"), d("nand", "and"), d("", "abc"), d("kitten", "sitting")), (0, 1, 3, 3));
        assert_eq!(closest("U12", ["U1", "CLOCK", "u12", "U13"].into_iter(), 2), ["u12", "U1"]);
    }
}
