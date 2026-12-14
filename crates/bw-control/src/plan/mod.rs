//! Batches: every operation of the AI, all or nothing.
//!
//! [`plan`] works on a copy and returns the edits that led to the result.
//! Ids are allocated deterministically, so applying the same edits to the
//! real circuit (if it is still the one planned on) gives exactly the
//! planned one. Nothing is changed when an operation fails.

mod ops;
pub(crate) use ops::degrees;
mod redraw;
mod wires;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use bw_core::{Applied, Circuit, ComponentId, ComponentKind, Edit};
use bw_proto::{ErrorCode, ErrorInfo, Line};
use serde::Serialize;

use crate::error::{explain, invalid, too_large};
use crate::kinds::Part;
use crate::names::Names;
use crate::space::{Space, body};
use crate::{Answer, count};

/// What a batch may do at most. [`Circuit::apply`] itself checks only the
/// rules of the model; without these limits a batch could make a circuit
/// that cannot be saved and opened again, or be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Operations in one batch.
    pub ops: usize,
    /// Components in the circuit (as many as a project file may have).
    pub components: usize,
    /// Wire segments in the circuit.
    pub segments: usize,
    /// Memories in the circuit.
    pub memories: usize,
    /// Positions are within ± this many grid units.
    pub coordinate: i32,
    /// Time to plan; looked at between operations.
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            ops: bw_proto::MAX_OPS,
            components: 1_000_000,
            segments: 4_000_000,
            memories: 4096,
            coordinate: 1_000_000,
            time: Duration::from_secs(10),
        }
    }
}

/// A batch that worked.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Name of the History step: the given title, or the summary.
    pub title: String,
    /// What to replay on the real circuit, in order.
    pub edits: Vec<Edit>,
    /// The circuit after the batch.
    pub circuit: Circuit,
    /// `Added 2 components and 3 connections`.
    pub summary: String,
    /// Remarks that are not errors: overlaps, operations without effect.
    pub notes: Vec<String>,
}

/// A [`Plan`] in short, for the reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanInfo {
    pub summary: String,
    pub notes: Vec<String>,
    pub edits: usize,
}

impl Plan {
    /// The text of the reply and its data.
    #[must_use]
    pub fn answer(&self) -> Answer<PlanInfo> {
        let mut text = format!("{}.\n", self.summary);
        for n in &self.notes {
            put!(text, "Note: {n}.\n");
        }
        crate::kinds::finish(&mut text, "run `bwerk check`");
        let data = PlanInfo { summary: self.summary.clone(), notes: self.notes.clone(), edits: self.edits.len() };
        Answer { text, data }
    }
}

/// What the operations did, for the summary.
#[derive(Debug, Default)]
struct Tally {
    added: usize,
    connected: usize,
    removed: usize,
    disconnected: usize,
    moved: BTreeSet<ComponentId>,
    changed: BTreeSet<ComponentId>,
}

impl Tally {
    fn summary(&self) -> String {
        let pair = |verb: &str, a: usize, b: usize| {
            let mut v = Vec::new();
            if a > 0 {
                v.push(count(a, "component"));
            }
            if b > 0 {
                v.push(count(b, "connection"));
            }
            (!v.is_empty()).then(|| format!("{verb} {}", v.join(" and ")))
        };
        let one = |verb: &str, n: usize| (n > 0).then(|| format!("{verb} {}", count(n, "component")));
        let parts: Vec<String> = [
            pair("added", self.added, self.connected),
            pair("removed", self.removed, self.disconnected),
            one("moved", self.moved.len()),
            one("changed", self.changed.len()),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() { "Nothing changed".into() } else { capitalized(&parts.join(", ")) }
    }
}

pub(crate) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_ascii_uppercase()).into_iter().chain(chars).collect()
}

/// The copy being changed and the edits so far.
pub(crate) struct Planner<'p> {
    pub(crate) work: Circuit,
    pub(crate) edits: Vec<Edit>,
    pub(crate) notes: Vec<String>,
    limits: Limits,
    parts: &'p [Part<'p>],
    /// Built when first needed, then kept up to date.
    space: Option<Space>,
    tally: Tally,
    /// Components whose place or size changed (looked at for overlaps).
    placed: BTreeSet<ComponentId>,
    memories: Option<usize>,
}

impl<'p> Planner<'p> {
    pub(crate) fn new(circuit: &Circuit, limits: Limits, parts: &'p [Part<'p>]) -> Self {
        Self {
            work: circuit.clone(),
            edits: Vec::new(),
            notes: Vec::new(),
            limits,
            parts,
            space: None,
            tally: Tally::default(),
            placed: BTreeSet::new(),
            memories: None,
        }
    }

    pub(crate) fn names(&self) -> Names<'_> {
        Names::new(&self.work)
    }

    /// Applies an edit to the copy and records it.
    pub(crate) fn apply(&mut self, edit: Edit) -> Result<Applied, ErrorInfo> {
        let applied = self.work.apply(&edit).map_err(|e| explain(&self.names(), &e))?;
        if let Some(space) = &mut self.space {
            space.update(&self.work, &applied);
        }
        self.edits.push(edit);
        Ok(applied)
    }

    fn space(&mut self) -> &Space {
        self.space.get_or_insert_with(|| Space::new(&self.work))
    }

    fn note(&mut self, text: String) {
        self.notes.push(text);
    }

    /// One more memory: is there room?
    fn count_memory(&mut self) -> Result<(), ErrorInfo> {
        let have = self.memories.unwrap_or_else(|| {
            self.work.components().filter(|c| matches!(c.kind, ComponentKind::Memory { .. })).count()
        });
        if have >= self.limits.memories {
            return Err(too_large(format!("a circuit has at most {} memories", self.limits.memories)));
        }
        self.memories = Some(have + 1);
        Ok(())
    }

    /// Remarks about components that now lie on top of others.
    fn note_overlaps(&mut self) {
        const MAX: usize = 10;
        let placed = std::mem::take(&mut self.placed);
        let mut found = Vec::new();
        for &id in &placed {
            let Some(area) = self.work.component(id).map(body) else { continue };
            for (other, b) in self.space().components_in(&area) {
                // Each pair once.
                if other != id && b.overlaps(&area) && !(placed.contains(&other) && other < id) {
                    found.push((id, other));
                }
            }
            if found.len() > MAX {
                break;
            }
        }
        let names = self.names();
        let mut notes: Vec<String> =
            found.iter().take(MAX).map(|&(a, b)| format!("{} overlaps {}", names.of(a), names.of(b))).collect();
        if found.len() > MAX {
            notes.push("more components overlap; `bwerk check` lists them".into());
        }
        self.notes.append(&mut notes);
    }
}

/// Plans a batch on a copy of `circuit`: either every operation works, or
/// the first error is returned with its line and nothing has happened.
///
/// `parts` are the library parts `add` may place besides the macros of the
/// project; placing one first adds its definition to the project.
///
/// Cost: one copy of the circuit, one pass over it if wires are routed or
/// components placed, and then only what each operation touches (its nets,
/// and the neighbourhood of a new wire).
///
/// # Errors
/// Anything wrong with an operation, or a limit.
pub fn plan(
    circuit: &Circuit,
    title: &str,
    ops: &[Line],
    limits: &Limits,
    parts: &[Part<'_>],
) -> Result<Plan, ErrorInfo> {
    if circuit.is_body() {
        return Err(crate::error::unsupported("macro definitions cannot be changed yet"));
    }
    if ops.is_empty() {
        return Err(invalid("the batch has no operations").with_hint("write one change per line"));
    }
    if ops.len() > limits.ops {
        return Err(too_large(format!("{} operations; at most {} fit in one batch", ops.len(), limits.ops))
            .with_hint("split it into several batches"));
    }
    let start = Instant::now();
    let mut p = Planner::new(circuit, *limits, parts);
    for line in ops {
        let at_line = |e: ErrorInfo| ErrorInfo { line: Some(line.line), ..e };
        if start.elapsed() > limits.time {
            return Err(at_line(
                ErrorInfo::new(ErrorCode::Timeout, "the batch took too long and was stopped; nothing changed")
                    .with_hint("split it into smaller batches"),
            ));
        }
        p.run(&line.op).map_err(at_line)?;
        if p.work.segment_count() > limits.segments {
            return Err(at_line(too_large(format!("a circuit has at most {} wire segments", limits.segments))));
        }
    }
    p.note_overlaps();
    let summary = p.tally.summary();
    let title: String = title.chars().filter(|c| !c.is_control()).take(120).collect();
    let title = if title.trim().is_empty() { summary.clone() } else { title.trim().to_owned() };
    Ok(Plan { title, edits: p.edits, circuit: p.work, summary, notes: p.notes })
}
