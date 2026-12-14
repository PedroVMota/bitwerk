//! Values by name: a pin, an LED, a display or a numeric output, read from
//! any simulation (the user's, or a private copy).

use bw_core::{Circuit, ComponentId, ComponentKind, NumFormat, PinRef};
use bw_proto::ErrorInfo;
use bw_sim::logic::{L0, L1, Z};

use crate::error::not_found;
use crate::names::Names;

/// The level of output `k` (0-based among the outputs) of a component of
/// the main circuit: 0, 1, 2 (Z) or 3 (X); `None` if nothing drives it.
/// [`bw_sim::SimState::output`] and the net map of a
/// [`bw_sim::Snapshot`] both answer this.
pub type Level<'a> = &'a dyn Fn(ComponentId, u8) -> Option<u8>;

/// `0`, `1`, `Z` (floating) or `X` (unknown).
#[must_use]
pub const fn level_char(v: u8) -> char {
    match v {
        L0 => '0',
        L1 => '1',
        Z => 'Z',
        _ => 'X',
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Level,
    Number { format: NumFormat, signed: bool },
    Segments { common_anode: bool },
}

/// Something that can be read: one level, or the number or character a
/// display shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub name: String,
    shape: Shape,
    /// Pins read, lowest bit (or segment a) first.
    pins: Vec<PinRef>,
    /// The output that drives each pin's net.
    sources: Vec<Option<(ComponentId, u8)>>,
}

impl Probe {
    /// Finds what `text` means: a pin (`U1.out`), an LED, a display, or a
    /// component with one output (of a flip-flop: Q). Cost: the nets read.
    ///
    /// # Errors
    /// Unknown name, or a component with several outputs.
    pub fn find(names: &Names<'_>, text: &str) -> Result<Self, ErrorInfo> {
        let circuit = names.circuit();
        if text.contains('.') {
            let pin = names.resolve_pin(text)?;
            return Ok(Self::new(circuit, names.pin(pin), Shape::Level, vec![pin]));
        }
        let component = names.component(text)?;
        let name = names.of(component);
        let Some(c) = circuit.component(component) else {
            return Err(not_found(format!("there is no component {name}")));
        };
        let ins = c.kind.input_count();
        let pins = |n: u8| (0..n).map(|pin| PinRef { component, pin }).collect();
        let (shape, pins) = match c.kind {
            ComponentKind::Led => (Shape::Level, pins(1)),
            ComponentKind::Numeric { format, signed, .. } => (Shape::Number { format, signed }, pins(ins)),
            ComponentKind::SevenSeg { common_anode } => (Shape::Segments { common_anode }, pins(ins)),
            ComponentKind::FlipFlop { .. } => (Shape::Level, vec![PinRef { component, pin: ins }]),
            kind if kind.output_count() == 1 => (Shape::Level, vec![PinRef { component, pin: ins }]),
            kind => {
                return Err(not_found(format!("{name} is a {}; name one of its pins", names.word(&kind)))
                    .with_hint(format!("pins of {name}: {}", names.pin_list(&kind))));
            }
        };
        Ok(Self::new(circuit, name, shape, pins))
    }

    fn new(circuit: &Circuit, name: String, shape: Shape, pins: Vec<PinRef>) -> Self {
        let source = |p: &PinRef| {
            let d = *circuit.drivers_of(*p).first()?;
            Some((d.component, d.pin.checked_sub(circuit.component(d.component)?.kind.input_count())?))
        };
        let sources = pins.iter().map(source).collect();
        Self { name, shape, pins, sources }
    }

    /// One level (not a display)?
    #[must_use]
    pub fn is_level(&self) -> bool {
        self.shape == Shape::Level
    }

    #[must_use]
    pub fn pins(&self) -> &[PinRef] {
        &self.pins
    }

    /// The outputs it depends on directly.
    pub(crate) fn sources(&self) -> impl Iterator<Item = (ComponentId, u8)> {
        self.sources.iter().copied().flatten()
    }

    /// The value as text: `0`, `1`, `Z`, `X`; what a numeric output shows;
    /// the character of a 7-segment display, or its lit segments. A display
    /// with an unknown or floating input is `X`.
    #[must_use]
    pub fn value(&self, level: Level<'_>) -> String {
        let levels: Vec<u8> = self.sources.iter().map(|s| s.and_then(|(id, k)| level(id, k)).unwrap_or(Z)).collect();
        let bits = levels.iter().enumerate().fold(0u32, |v, (i, &l)| if l == L1 { v | 1 << (i % 32) } else { v });
        match self.shape {
            Shape::Level => levels.first().map_or('Z', |&l| level_char(l)).into(),
            _ if levels.iter().any(|&l| l > L1) => "X".into(),
            Shape::Number { format, signed } => number_text(bits, levels.len(), format, signed),
            Shape::Segments { common_anode } => segments_text(if common_anode { !bits & 0x7f } else { bits }),
        }
    }

    /// Does a value mean the same as what a test expects? A numeric output
    /// can be given as shown, or with `0x` or `0b`; `-` accepts anything.
    #[must_use]
    pub fn matches(&self, expected: &str, got: &str) -> bool {
        if expected == "-" || expected.eq_ignore_ascii_case(got) {
            return true;
        }
        let Shape::Number { format, .. } = self.shape else { return false };
        let parse = |text: &str, format: NumFormat| {
            let lower = text.to_ascii_lowercase();
            if let Some(h) = lower.strip_prefix("0x") {
                return i64::from_str_radix(h, 16).ok();
            }
            if let Some(b) = lower.strip_prefix("0b") {
                return i64::from_str_radix(b, 2).ok();
            }
            let radix = match format {
                NumFormat::Bin => 2,
                NumFormat::Hex => 16,
                NumFormat::Dec => 10,
            };
            i64::from_str_radix(&lower, radix).ok()
        };
        parse(expected, format).is_some_and(|e| parse(got, format) == Some(e))
    }
}

fn number_text(bits: u32, width: usize, format: NumFormat, signed: bool) -> String {
    match format {
        NumFormat::Bin => format!("{bits:0width$b}"),
        NumFormat::Hex => format!("{bits:0digits$X}", digits = width.div_ceil(4)),
        NumFormat::Dec => {
            let negative = signed && (1..=32).contains(&width) && bits >> (width - 1) & 1 == 1;
            let value = i64::from(bits) - if negative { 1i64 << width } else { 0 };
            value.to_string()
        }
    }
}

/// The character of a segment pattern (bit 0 = a … bit 6 = g).
fn segments_text(lit: u32) -> String {
    let c = match lit {
        0x3f => '0',
        0x06 => '1',
        0x5b => '2',
        0x4f => '3',
        0x66 => '4',
        0x6d => '5',
        0x7d => '6',
        0x07 | 0x27 => '7',
        0x7f => '8',
        0x6f | 0x67 => '9',
        0x77 => 'A',
        0x7c => 'b',
        0x39 => 'C',
        0x5e => 'd',
        0x79 => 'E',
        0x71 => 'F',
        0 => return "blank".into(),
        _ => {
            let on = "abcdefg".chars().enumerate().filter(|(i, _)| lit >> i & 1 == 1);
            return format!("segments:{}", on.map(|(_, c)| c).collect::<String>());
        }
    };
    c.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_segments() {
        assert_eq!(number_text(0b1010, 4, NumFormat::Bin, false), "1010");
        assert_eq!(number_text(0x2a, 6, NumFormat::Hex, false), "2A");
        assert_eq!(number_text(0b1111, 4, NumFormat::Dec, true), "-1");
        assert_eq!(number_text(0b1111, 4, NumFormat::Dec, false), "15");
        assert_eq!(number_text(0xffff, 16, NumFormat::Dec, true), "-1");
        assert_eq!((segments_text(0x3f), segments_text(0x40)), ("0".into(), "segments:g".into()));
    }

    #[test]
    fn expected_values() {
        let p = |format| Probe {
            name: "N".into(),
            shape: Shape::Number { format, signed: true },
            pins: vec![],
            sources: vec![],
        };
        assert!(p(NumFormat::Dec).matches("0xA", "10") && p(NumFormat::Dec).matches("010", "10"));
        assert!(p(NumFormat::Hex).matches("a", "0A") && !p(NumFormat::Hex).matches("10", "0A"));
        assert!(p(NumFormat::Bin).matches("101", "0101") && p(NumFormat::Bin).matches("0x5", "0101"));
        assert!(p(NumFormat::Dec).matches("-", "X") && !p(NumFormat::Dec).matches("0", "X"));
    }
}
