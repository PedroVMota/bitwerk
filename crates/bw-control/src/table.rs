//! Truth tables on a private copy.

use bw_core::{Circuit, ComponentId, ComponentKind, SwitchMode};
use bw_proto::{ErrorCode, ErrorInfo};
use bw_sim::{SimError, SimState};
use serde::Serialize;

use crate::error::{invalid, shown, too_large};
use crate::names::Names;
use crate::probe::Probe;
use crate::sim::{Cone, Deadline, TestLimits, cone, explain_sim, only, preset_switch, start};
use crate::{Answer, count};

/// Rows printed one by one; longer tables print one string per output.
const FULL_ROWS: usize = 64;
/// Wrong rows listed.
const MAX_WRONG: usize = 20;

/// A truth table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Table {
    /// Inputs; the first is the highest bit of the row number.
    pub inputs: Vec<String>,
    pub outputs: Vec<Column>,
    /// Number of rows: row 0 has every input at 0, the last one at 1.
    pub rows: usize,
    /// Switches the outputs also depend on, left at their present level.
    pub held: Vec<(String, bool)>,
    /// `None` if nothing was expected.
    pub passed: Option<bool>,
    /// The first wrong values.
    pub wrong: Vec<Wrong>,
    pub wrong_count: usize,
}

/// The values of one output, row by row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Column {
    pub name: String,
    /// One character per row (`0110`), or separated by commas for a display.
    pub values: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Wrong {
    /// Level of each input, in order: `01`.
    pub inputs: String,
    pub output: String,
    pub expected: String,
    pub got: String,
}

/// A switch, named itself or by its output pin.
pub(crate) fn find_switch(names: &Names<'_>, text: &str) -> Result<ComponentId, ErrorInfo> {
    let id = if text.contains('.') { names.resolve_pin(text)?.component } else { names.component(text)? };
    let kind = names.circuit().component(id).map(|c| c.kind);
    match kind {
        Some(ComponentKind::Switch { .. }) => Ok(id),
        Some(k) => {
            let switches: Vec<String> = names
                .circuit()
                .components()
                .filter(|c| matches!(c.kind, ComponentKind::Switch { .. }))
                .map(|c| names.of(c.id))
                .take(21)
                .collect();
            let hint = if switches.is_empty() {
                "the circuit has no switches; add one per input".into()
            } else {
                format!("switches: {}", crate::listed(&switches, 20))
            };
            Err(invalid(format!("{} is a {}; an input must be a switch", names.of(id), names.word(&k))).with_hint(hint))
        }
        None => Err(invalid(format!("there is no component `{}`", shown(text)))),
    }
}

/// Level of each input in a row, first input first.
pub(crate) fn row_bits(row: usize, inputs: usize) -> String {
    (0..inputs).rev().map(|b| if row >> b & 1 == 1 { '1' } else { '0' }).collect()
}

/// Every row of `outputs` (values by output, then by row). The cone must be
/// combinational. Cost: one compilation, then per row only what changes.
pub(crate) fn run(
    names: &Names<'_>,
    cone: &Cone,
    inputs: &[ComponentId],
    outputs: &[Probe],
    limits: &TestLimits,
    deadline: &Deadline,
) -> Result<Vec<Vec<String>>, ErrorInfo> {
    let n = inputs.len();
    let rows = u32::try_from(n).ok().and_then(|n| 1usize.checked_shl(n)).filter(|&r| r <= limits.rows);
    let Some(rows) = rows else {
        let max = limits.rows.max(1).ilog2();
        return Err(too_large(format!(
            "{} give too many rows; at most {} are possible",
            count(n, "input"),
            limits.rows
        ))
        .with_hint(format!("use at most {max} inputs; other switches keep their present level")));
    };
    let mut private = names.circuit().clone();
    for &id in inputs {
        preset_switch(&mut private, id, false);
    }
    match every_row(names, &private, inputs, outputs, rows, deadline) {
        // A fault in another part of the circuit must not matter: try again
        // with only what the outputs depend on.
        Err(e) if e.code == ErrorCode::Invalid && cone.components.len() < private.component_count() => {
            let mut keep = cone.components.clone();
            keep.extend(outputs.iter().flat_map(Probe::pins).map(|p| p.component));
            keep.extend(outputs.iter().flat_map(Probe::sources).map(|s| s.0));
            keep.extend(inputs);
            every_row(names, &only(&private, &keep), inputs, outputs, rows, deadline)
        }
        result => result,
    }
}

/// Simulates `private`, in which the inputs are at 0, for every row.
fn every_row(
    names: &Names<'_>,
    private: &Circuit,
    inputs: &[ComponentId],
    outputs: &[Probe],
    rows: usize,
    deadline: &Deadline,
) -> Result<Vec<Vec<String>>, ErrorInfo> {
    let n = inputs.len();
    let failed = |row: usize, e: &SimError| {
        let e = explain_sim(names, e);
        let at: Vec<String> =
            inputs.iter().zip(row_bits(row, n).chars()).map(|(&id, b)| format!("{}={b}", names.of(id))).collect();
        ErrorInfo { message: format!("with {}: {}", at.join(" "), e.message), ..e }
    };
    let mut sim = start(private).map_err(|e| failed(0, &e))?;
    deadline.check(|| "while compiling".into())?;
    let mut values = vec![vec![String::new(); rows]; outputs.len()];
    let mut read = |sim: &SimState, row: usize| {
        for (column, p) in values.iter_mut().zip(outputs) {
            if let Some(cell) = column.get_mut(row) {
                *cell = p.value(&|id, k| sim.output(id, k));
            }
        }
    };
    read(&sim, 0);
    // Gray code: one input changes at a time, so no row passes through a
    // state that is not itself a row (it could be a bus conflict).
    let mut row = 0usize;
    for i in 1..rows {
        let bit = i.trailing_zeros() as usize;
        row ^= 1 << bit;
        let Some(&id) = n.checked_sub(bit + 1).and_then(|k| inputs.get(k)) else { continue };
        sim.set_switch(id, row >> bit & 1 == 1).map_err(|e| failed(row, &e))?;
        read(&sim, row);
        deadline.check(|| format!("after {i} of {rows} rows"))?;
    }
    Ok(values)
}

/// The values of one output as given in `expect`: one per row.
fn parse_expected(probe: &Probe, text: &str, rows: usize) -> Result<Vec<String>, ErrorInfo> {
    let separated = text.contains([',', ' ']) && !probe.is_level();
    let values: Vec<String> = if separated {
        text.split([',', ' ']).filter(|v| !v.is_empty()).map(str::to_owned).collect()
    } else {
        text.chars().filter(|c| !matches!(c, ' ' | ',' | '_')).map(String::from).collect()
    };
    if probe.is_level()
        && let Some(bad) = values.iter().find(|v| !matches!(v.as_str(), "0" | "1" | "Z" | "X" | "z" | "x" | "-"))
    {
        return Err(invalid(format!("`{}` is not a value for {}", shown(bad), probe.name))
            .with_hint("write one character per row: 0, 1, Z, X, or - for any value"));
    }
    if values.len() != rows {
        let how = if probe.is_level() { "one character per row" } else { "one value per row, separated by commas" };
        return Err(invalid(format!(
            "{} expected for {}, but the table has {}",
            count(values.len(), "value"),
            probe.name,
            count(rows, "row")
        ))
        .with_hint(format!("give {how}; the first input is the highest bit, so rows count up from all 0")));
    }
    Ok(values)
}

/// The truth table of `outputs` (pins, LEDs, displays) for every
/// combination of `inputs` (switches), compared with `expect` if given: one
/// string per output, one value per row.
///
/// The user's simulation is not involved. Cost: one compilation of the whole
/// circuit, then per row only what the inputs change; stopped at
/// [`TestLimits::time`].
///
/// # Errors
/// Unknown names, too many rows, an output that depends on a flip-flop,
/// clock, RAM or feedback loop (see [`crate::bench()`]), a bus conflict or
/// race, or a wrong number of expected values. Wrong values are not an
/// error: see [`Table::passed`].
pub fn table(
    circuit: &Circuit,
    inputs: &[String],
    outputs: &[String],
    expect: Option<&[String]>,
    limits: &TestLimits,
) -> Result<Answer<Table>, ErrorInfo> {
    let deadline = Deadline::new(limits);
    let names = Names::new(circuit);
    if inputs.is_empty() || outputs.is_empty() {
        return Err(invalid("a truth table needs inputs and outputs").with_hint("bwerk table --in A,B --out Y"));
    }
    if outputs.len() > limits.outputs {
        return Err(too_large(format!("at most {} outputs are possible", limits.outputs)));
    }
    let mut ids: Vec<ComponentId> = Vec::new();
    for text in inputs {
        let id = find_switch(&names, text)?;
        if matches!(circuit.component(id).map(|c| c.kind), Some(ComponentKind::Switch { mode: SwitchMode::Pulse, .. }))
        {
            return Err(invalid(format!("{} is a pulse input and changes by itself", names.of(id)))
                .with_hint("set its mode to toggle, or use `bwerk bench`"));
        }
        if ids.contains(&id) {
            return Err(invalid(format!("{} is given twice as an input", names.of(id))));
        }
        ids.push(id);
    }
    let probes = outputs.iter().map(|o| Probe::find(&names, o)).collect::<Result<Vec<_>, _>>()?;
    if let Some(e) = expect
        && e.len() != probes.len()
    {
        return Err(invalid(format!("{} for {}", count(e.len(), "expected column"), count(probes.len(), "output")))
            .with_hint("give one string per output, in the same order"));
    }
    let sources: Vec<_> = probes.iter().flat_map(Probe::sources).collect();
    let cone = cone(&names, &sources)?;
    cone.check_combinational()?;
    let rows = u32::try_from(ids.len()).ok().and_then(|n| 1usize.checked_shl(n)).unwrap_or(usize::MAX);
    let expected = if rows <= limits.rows {
        let parsed: Option<Result<Vec<_>, _>> =
            expect.map(|e| probes.iter().zip(e).map(|(p, t)| parse_expected(p, t, rows)).collect());
        parsed.transpose()?
    } else {
        None // refused below
    };
    let values = run(&names, &cone, &ids, &probes, limits, &deadline)?;

    let mut wrong = Vec::new();
    let mut wrong_count = 0;
    if let Some(expected) = &expected {
        for row in 0..rows {
            for ((p, e), v) in probes.iter().zip(expected).zip(&values) {
                let (Some(e), Some(v)) = (e.get(row), v.get(row)) else { continue };
                if !p.matches(e, v) {
                    wrong_count += 1;
                    if wrong.len() < MAX_WRONG {
                        wrong.push(Wrong {
                            inputs: row_bits(row, ids.len()),
                            output: p.name.clone(),
                            expected: e.clone(),
                            got: v.clone(),
                        });
                    }
                }
            }
        }
    }
    let held = cone
        .switches
        .iter()
        .filter(|id| !ids.contains(id))
        .filter_map(|&id| match circuit.component(id)?.kind {
            ComponentKind::Switch { on, .. } => Some((names.of(id), on)),
            _ => None,
        })
        .collect();
    let outputs = probes
        .iter()
        .zip(&values)
        .map(|(p, v)| Column { name: p.name.clone(), values: v.join(if p.is_level() { "" } else { "," }) })
        .collect();
    let data = Table {
        inputs: ids.iter().map(|&id| names.of(id)).collect(),
        outputs,
        rows,
        held,
        passed: expected.is_some().then_some(wrong_count == 0),
        wrong,
        wrong_count,
    };
    let text = table_text(&data, &values);
    Ok(Answer { text, data })
}

fn table_text(t: &Table, values: &[Vec<String>]) -> String {
    let mut text = String::new();
    if !t.held.is_empty() {
        let held: Vec<String> = t.held.iter().map(|(n, on)| format!("{n}={}", u8::from(*on))).collect();
        put!(text, "Other switches stay as they are: {}.\n", crate::listed(&held, 20));
    }
    match t.passed {
        Some(true) => {
            put!(text, "Passed: all {} as expected.\n", count(t.rows, "row"));
            return text;
        }
        Some(false) => {
            put!(text, "Failed: {} wrong.\n", count(t.wrong_count, "value"));
            for w in &t.wrong {
                put!(text, "{}={}: {} is {}, expected {}\n", t.inputs.join(" "), w.inputs, w.output, w.got, w.expected);
            }
            if t.wrong_count > t.wrong.len() {
                put!(text, "... and {} more\n", t.wrong_count - t.wrong.len());
            }
        }
        None => {}
    }
    if t.rows > FULL_ROWS {
        put!(
            text,
            "{} rows; the inputs {} count up from all 0 (the first is the highest bit).\n",
            t.rows,
            t.inputs.join(" ")
        );
        for c in &t.outputs {
            put!(text, "{}: {}\n", c.name, c.values);
        }
    } else {
        let names: Vec<&str> = t.outputs.iter().map(|c| c.name.as_str()).collect();
        put!(text, "{} | {}\n", t.inputs.join(" "), names.join(" "));
        for row in 0..t.rows {
            let bits = row_bits(row, t.inputs.len());
            let ins: Vec<String> =
                t.inputs.iter().zip(bits.chars()).map(|(n, b)| format!("{b:<w$}", w = n.len())).collect();
            let outs: Vec<String> = names
                .iter()
                .zip(values)
                .map(|(n, v)| format!("{:<w$}", v.get(row).map_or("", String::as_str), w = n.len()))
                .collect();
            put!(text, "{} | {}\n", ins.join(" "), outs.join(" ").trim_end());
        }
    }
    crate::kinds::finish(&mut text, "ask for fewer outputs");
    text
}
