//! What a change did to the truth table.

use std::collections::BTreeSet;

use bw_core::{Circuit, ComponentId, ComponentKind};
use bw_proto::{ErrorCode, ErrorInfo};
use serde::Serialize;

use crate::names::Names;
use crate::probe::Probe;
use crate::sim::{Deadline, TestLimits, cone};
use crate::table::{row_bits, run};
use crate::{Answer, count};

/// Rows printed.
const MAX_ROWS: usize = 64;

/// The rows in which two circuits differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BehaviourDiff {
    /// Switches both circuits depend on; the first is the highest bit.
    pub inputs: Vec<String>,
    /// LEDs and displays both circuits have.
    pub outputs: Vec<String>,
    /// Rows compared.
    pub rows: usize,
    pub changed: Vec<ChangedRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedRow {
    /// Level of each input: `01`.
    pub inputs: String,
    /// Value of each output.
    pub before: Vec<String>,
    pub after: Vec<String>,
}

fn is_display(kind: &ComponentKind) -> bool {
    matches!(kind, ComponentKind::Led | ComponentKind::Numeric { .. } | ComponentKind::SevenSeg { .. })
}

fn refuse(message: String) -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Unsupported, message)
}

/// Compares the truth tables of two versions of a circuit: every LED and
/// display both have, for every combination of the switches they depend on.
/// Cost: two compilations, then like [`crate::table()`].
///
/// # Errors
/// No common output, different inputs, too many rows, or a circuit that is
/// not combinational.
pub fn behaviour_diff(
    before: &Circuit,
    after: &Circuit,
    limits: &TestLimits,
) -> Result<Answer<BehaviourDiff>, ErrorInfo> {
    let deadline = Deadline::new(limits);
    let (old, new) = (Names::new(before), Names::new(after));
    let outputs: Vec<ComponentId> = after
        .components()
        .filter(|c| is_display(&c.kind) && before.component(c.id).is_some_and(|b| is_display(&b.kind)))
        .map(|c| c.id)
        .take(limits.outputs + 1)
        .collect();
    if outputs.is_empty() {
        return Err(refuse("the two versions have no LED or display in common to compare".into()));
    }
    if outputs.len() > limits.outputs {
        return Err(refuse(format!(
            "more than {} LEDs and displays; the comparison is for small circuits",
            limits.outputs
        )));
    }
    let probes = |names: &Names<'_>| {
        outputs.iter().map(|&id| Probe::find(names, &format!("#{}", id.0))).collect::<Result<Vec<_>, _>>()
    };
    let (old_probes, new_probes) = (probes(&old)?, probes(&new)?);
    let cones = |names, probes: &[Probe]| {
        let sources: Vec<_> = probes.iter().flat_map(Probe::sources).collect();
        cone(names, &sources).and_then(|c| c.check_combinational().map(|()| c))
    };
    let (old_cone, new_cone) = (cones(&old, &old_probes)?, cones(&new, &new_probes)?);
    let switches: BTreeSet<ComponentId> = old_cone.switches.union(&new_cone.switches).copied().collect();
    for &id in &switches {
        for (c, names, other, when) in [(before, &old, &new, "before"), (after, &new, &old, "after")] {
            if !matches!(c.component(id).map(|k| k.kind), Some(ComponentKind::Switch { .. })) {
                let name = if names.circuit().component(id).is_some() { names.of(id) } else { other.of(id) };
                return Err(refuse(format!("the inputs are not the same: {name} is not a switch {when} the change")));
            }
        }
    }
    // Like on the canvas: from top to bottom, then left to right.
    let mut inputs: Vec<ComponentId> = switches.into_iter().collect();
    inputs.sort_by_key(|&id| after.component(id).map(|c| (c.pos.y, c.pos.x, id)));
    let a = run(&old, &old_cone, &inputs, &old_probes, limits, &deadline)?;
    let b = run(&new, &new_cone, &inputs, &new_probes, limits, &deadline)?;
    let rows = a.first().map_or(0, Vec::len);
    let cells = |v: &[Vec<String>], row: usize| v.iter().filter_map(|c| c.get(row).cloned()).collect::<Vec<_>>();
    let changed = (0..rows)
        .map(|row| ChangedRow { inputs: row_bits(row, inputs.len()), before: cells(&a, row), after: cells(&b, row) })
        .filter(|r| r.before != r.after)
        .collect();
    let data = BehaviourDiff {
        inputs: inputs.iter().map(|&id| new.of(id)).collect(),
        outputs: new_probes.into_iter().map(|p| p.name).collect(),
        rows,
        changed,
    };
    Ok(Answer { text: text(&data), data })
}

fn text(d: &BehaviourDiff) -> String {
    let mut text = String::new();
    if d.changed.is_empty() {
        put!(text, "Same behaviour: all {} are equal.\n", count(d.rows, "row"));
        return text;
    }
    put!(text, "{} of {} changed.\n", d.changed.len(), count(d.rows, "row"));
    put!(text, "{} | {} (before -> after)\n", d.inputs.join(" "), d.outputs.join(" "));
    for r in d.changed.iter().take(MAX_ROWS) {
        put!(text, "{} | {} -> {}\n", r.inputs, r.before.join(" "), r.after.join(" "));
    }
    if d.changed.len() > MAX_ROWS {
        put!(text, "... and {} more\n", d.changed.len() - MAX_ROWS);
    }
    crate::kinds::finish(&mut text, "compare a smaller circuit");
    text
}
