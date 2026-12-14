//! Likely mistakes, each with its place so that the app can show it.

use std::collections::HashMap;

use bw_core::{Circuit, Component, ComponentId, ComponentKind, GridPos, MemoryType, NodeId, PinDir, PinRef, SegmentId};
use bw_sim::SimError;
use serde::Serialize;

use crate::look::{joined, rect};
use crate::names::Names;
use crate::sim::{explain_sim, start};
use crate::space::{Area, Space, body};
use crate::{Answer, count, listed};

/// Findings of one kind that are reported; there may be more.
const MAX_FINDINGS: usize = 200;
/// Findings of one kind in the text.
const MAX_TEXT: usize = 15;
/// Neighbours looked at in all. Enough for any sensible circuit; stops the
/// search when thousands of things lie on one spot.
const MAX_WORK: usize = 20_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// Two outputs fight over a net, or a signal never settles.
    Conflict,
    /// An input without a wire.
    Unconnected,
    /// Wires that lead nowhere: no output drives them, nothing reads them,
    /// or they form a loop.
    UselessWire,
    /// Two pins on one point, or a wire over a pin, without a connection.
    Touching,
    Overlap,
    /// A wire through the body of a component.
    WireOverComponent,
    Unlabelled,
}

impl FindingKind {
    /// Does it change what the circuit does (not only how it looks)?
    #[must_use]
    pub const fn is_problem(self) -> bool {
        matches!(self, Self::Conflict | Self::Unconnected | Self::UselessWire | Self::Touching)
    }
}

/// Something to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub text: String,
    /// What to highlight.
    pub components: Vec<ComponentId>,
    pub segments: Vec<SegmentId>,
    /// `[x, y, width, height]` in grid units, to zoom to.
    pub area: [i64; 4],
}

/// The result of [`check()`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Findings {
    /// At most 200 of each kind, the most important kinds first.
    pub findings: Vec<Finding>,
    /// Number found of each kind that occurs.
    pub counts: Vec<(FindingKind, usize)>,
    /// The search was cut short, so there may be more.
    pub incomplete: bool,
}

/// One net while checking.
#[derive(Default)]
struct Net {
    pins: Vec<PinRef>,
    nodes: usize,
    /// Twice the number of segments.
    ends: usize,
    area: Option<Area>,
    first: Option<NodeId>,
}

struct Checker<'a> {
    c: &'a Circuit,
    names: Names<'a>,
    out: Findings,
    counts: HashMap<FindingKind, usize>,
    work: usize,
}

/// Looks for likely mistakes: inputs without a wire, fights over a net,
/// wires without use, components and wires on top of each other, pins that
/// only touch, missing labels.
///
/// Cost: a few passes over components and wires. Only if several outputs
/// share a net, also one compilation, to see whether they are in conflict
/// with the switches as they are.
#[must_use]
pub fn check(circuit: &Circuit) -> Answer<Findings> {
    let mut k =
        Checker { c: circuit, names: Names::new(circuit), out: Findings::default(), counts: HashMap::new(), work: 0 };
    let nets = nets(circuit);
    k.conflicts(&nets);
    k.unconnected();
    k.useless(&nets);
    k.geometry(&Space::new(circuit));
    k.unlabelled();
    k.out.findings.sort_by_key(|f| f.kind);
    k.out.counts = k.counts.iter().map(|(&kind, &n)| (kind, n)).collect();
    k.out.counts.sort_unstable();
    Answer { text: text(&k.out), data: k.out }
}

/// Every net with its pins and size. O(nodes + segments).
fn nets(c: &Circuit) -> Vec<Net> {
    let mut seen = vec![false; c.node_id_bound()];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for (start, _) in c.nodes() {
        if seen.get(start.0 as usize).copied().unwrap_or(true) {
            continue;
        }
        let mut net = Net { first: Some(start), ..Net::default() };
        stack.push(start);
        while let Some(n) = stack.pop() {
            match seen.get_mut(n.0 as usize) {
                Some(s) if !*s => *s = true,
                _ => continue,
            }
            let Some(w) = c.node(n) else { continue };
            net.pins.extend(w.pin);
            net.nodes += 1;
            net.ends += w.degree();
            net.area = Some(joined(net.area, Area::of(w.pos, w.pos)));
            stack.extend(w.segments().iter().filter_map(|&s| c.segment(s)).map(|s| s.other(n)));
        }
        out.push(net);
    }
    out
}

/// Inputs that work without a wire (they have a sensible default).
fn is_optional(c: &Circuit, k: &Component, pin: u8) -> bool {
    let wired = |pin| c.pin_node(PinRef { component: k.id, pin }).is_some();
    match k.kind {
        ComponentKind::FlipFlop { ty, .. } => pin >= ty.sync_inputs(),
        ComponentKind::Memory { ty: MemoryType::Ram, addr_bits, data_bits } => {
            let rw = addr_bits + data_bits;
            // Never written: the data inputs do not matter.
            pin >= rw || (pin >= addr_bits && !wired(rw))
        }
        ComponentKind::Memory { ty: MemoryType::Rom, addr_bits, .. } => pin >= addr_bits,
        _ => false,
    }
}

impl Checker<'_> {
    /// Counts a finding; keeps the first ones.
    fn add(
        &mut self,
        kind: FindingKind,
        area: Area,
        components: Vec<ComponentId>,
        segments: Vec<SegmentId>,
        text: impl FnOnce(&Names<'_>) -> String,
    ) {
        let n = self.counts.entry(kind).or_default();
        *n += 1;
        if *n <= MAX_FINDINGS {
            let text = text(&self.names);
            self.out.findings.push(Finding { kind, text, components, segments, area: rect(&area) });
        }
    }

    fn full(&self, kind: FindingKind) -> bool {
        self.counts.get(&kind).is_some_and(|&n| n > MAX_FINDINGS)
    }

    fn is_output(&self, p: PinRef) -> bool {
        self.c.component(p.component).and_then(|k| k.pin_dir(p.pin)) == Some(PinDir::Output)
    }

    fn body(&self, id: ComponentId) -> Area {
        self.c.component(id).map_or(Area::of(GridPos::default(), GridPos::default()), body)
    }

    fn bodies(&self, ids: &[ComponentId]) -> Area {
        let area = ids.iter().fold(None, |a, &id| Some(joined(a, self.body(id))));
        area.unwrap_or_else(|| Area::of(GridPos::default(), GridPos::default()))
    }

    /// Buses: buffers enabled by one signal, then a trial run.
    fn conflicts(&mut self, nets: &[Net]) {
        let shared: Vec<&Net> =
            nets.iter().filter(|n| n.pins.iter().filter(|&&p| self.is_output(p)).nth(1).is_some()).collect();
        if shared.is_empty() {
            return;
        }
        // The driver of each net with an enable pin on it.
        let mut source: HashMap<PinRef, PinRef> = HashMap::new();
        for n in nets {
            let Some(&driver) = n.pins.iter().filter(|&&p| self.is_output(p)).min() else { continue };
            for &p in &n.pins {
                if p.pin == 1 && matches!(self.c.component(p.component).map(|k| k.kind), Some(ComponentKind::TriState))
                {
                    source.insert(p, driver);
                }
            }
        }
        let is_vcc = |p: PinRef| {
            matches!(self.c.component(p.component).map(|k| k.kind), Some(ComponentKind::Const { high: true }))
        };
        let mut found = Vec::new();
        for n in shared {
            let mut by_enable: HashMap<Option<PinRef>, ComponentId> = HashMap::new();
            for &p in n.pins.iter().filter(|&&p| self.is_output(p)) {
                let Some(&enable) = source.get(&PinRef { component: p.component, pin: 1 }) else { continue };
                // Two different constants are the same signal.
                let key = if is_vcc(enable) { None } else { Some(enable) };
                if let Some(&other) = by_enable.get(&key) {
                    found.push((other, p.component));
                } else {
                    by_enable.insert(key, p.component);
                }
            }
        }
        for &(a, b) in &found {
            let area = self.bodies(&[a, b]);
            self.add(FindingKind::Conflict, area, vec![a, b], Vec::new(), |names| {
                format!("{} and {} drive the same net and are enabled by the same signal", names.of(a), names.of(b))
            });
        }
        if let Err(e) = start(self.c) {
            let paths: Vec<&Vec<ComponentId>> = match &e {
                SimError::RaceCondition { path, .. } => vec![path],
                SimError::BusContention { drivers, .. } => drivers.iter().collect(),
                SimError::TooLarge => return,
            };
            let mut ids: Vec<ComponentId> = paths.iter().filter_map(|p| p.first().copied()).collect();
            ids.sort_unstable();
            ids.dedup();
            // Already reported, with a better reason.
            if found.iter().any(|&(a, b)| ids == [a.min(b), a.max(b)]) {
                return;
            }
            let area = self.bodies(&ids);
            self.add(FindingKind::Conflict, area, ids, Vec::new(), |names| {
                format!("with the switches as they are, {}", explain_sim(names, &e).message)
            });
        }
    }

    fn unconnected(&mut self) {
        for k in self.c.components() {
            let missing: Vec<u8> = (0..k.kind.input_count())
                .filter(|&pin| self.c.pin_node(PinRef { component: k.id, pin }).is_none())
                .filter(|&pin| !is_optional(self.c, k, pin))
                .collect();
            if missing.is_empty() {
                continue;
            }
            self.add(FindingKind::Unconnected, body(k), vec![k.id], Vec::new(), |names| {
                let pins: Vec<String> = missing.iter().map(|&p| names.pin_name(&k.kind, p)).collect();
                let verb = if pins.len() == 1 { "is" } else { "are" };
                format!("{} of {} {verb} not connected", crate::names::compact(&pins), names.of(k.id))
            });
        }
    }

    fn useless(&mut self, nets: &[Net]) {
        for n in nets {
            let outputs = n.pins.iter().filter(|&&p| self.is_output(p)).count();
            let loops = (n.ends / 2 + 1).saturating_sub(n.nodes);
            let why = if n.pins.len() < 2 {
                "lead nowhere"
            } else if outputs == 0 {
                "have no output that drives them"
            } else if outputs == n.pins.len() {
                "connect outputs to no input"
            } else if loops > 0 {
                "form a loop; one of them is not needed"
            } else {
                continue;
            };
            let Some(area) = n.area else { continue };
            let mut segments = Vec::new();
            if let Some(first) = n.first
                && !self.full(FindingKind::UselessWire)
            {
                self.c.visit_net(first, |_, _| {}, |s| segments.push(s));
            }
            segments.sort_unstable();
            segments.truncate(MAX_FINDINGS);
            let mut pins = n.pins.clone();
            pins.sort_unstable();
            self.add(FindingKind::UselessWire, area, Vec::new(), segments, |names| {
                let all: Vec<String> = pins.iter().take(9).map(|&p| names.pin(p)).collect();
                if pins.is_empty() {
                    format!("the wires at {},{} {why}", area.lo.x, area.lo.y)
                } else {
                    format!("the wires at {} {why}", listed(&all, 8))
                }
            });
        }
    }

    /// Everything that lies on something else.
    fn geometry(&mut self, space: &Space) {
        use FindingKind::{Overlap, Touching, WireOverComponent};
        for k in self.c.components() {
            if self.work > MAX_WORK || [Overlap, Touching, WireOverComponent].iter().all(|&f| self.full(f)) {
                self.out.incomplete = true;
                return;
            }
            let area = body(k);
            let is_text =
                |id: ComponentId| matches!(self.c.component(id).map(|k| k.kind), Some(ComponentKind::Text { .. }));
            let pins: Vec<(PinRef, GridPos)> = (0..k.kind.pin_count())
                .filter_map(|pin| Some((PinRef { component: k.id, pin }, k.pin_pos(pin)?)))
                .collect();
            let others = space.components_in(&area);
            let segments = if is_text(k.id) { Vec::new() } else { space.segments_in(&area) };
            self.work += others.len() + segments.len();
            for (other, b) in others.into_iter().filter(|(o, _)| *o > k.id) {
                if area.overlaps(&b) {
                    let both = joined(Some(area), b);
                    self.add(Overlap, both, vec![k.id, other], Vec::new(), |names| {
                        format!("{} overlaps {}", names.of(k.id), names.of(other))
                    });
                }
                let Some(o) = self.c.component(other) else { continue };
                for pin in 0..o.kind.pin_count() {
                    let q = PinRef { component: other, pin };
                    let Some(&(p, at)) = pins.iter().find(|(_, at)| Some(*at) == o.pin_pos(pin)) else { continue };
                    if !self.connected(p, q) {
                        self.add(Touching, Area::of(at, at), vec![k.id, other], Vec::new(), |names| {
                            format!("{} and {} touch, but are not connected", names.pin(p), names.pin(q))
                        });
                    }
                }
                if self.full(Overlap) {
                    self.out.incomplete = true;
                    break;
                }
            }
            // The inside: without the edge, where the pins are.
            let inner = Area { lo: area.lo.offset(1, 1), hi: area.hi.offset(-1, -1) };
            // One finding per pin, also at the corner of a wire.
            let mut reported = Vec::new();
            for (s, a, b) in segments {
                let line = Area::of(a, b);
                if line.touches(&inner) {
                    self.add(WireOverComponent, line, vec![k.id], vec![s], |names| {
                        format!("the wire{} crosses {}", of_net(names, s), names.of(k.id))
                    });
                }
                for &(p, at) in pins.iter().filter(|(_, at)| line.has(*at)) {
                    let Some(seg) = self.c.segment(s) else { continue };
                    let node = self.c.pin_node(p);
                    if node == Some(seg.a) || node == Some(seg.b) || self.full(Touching) || reported.contains(&p) {
                        continue;
                    }
                    let mut same = false;
                    self.c.visit_net(seg.a, |n, _| same |= Some(n) == node, |_| {});
                    if !same && a != b {
                        reported.push(p);
                        self.add(Touching, Area::of(at, at), vec![k.id], vec![s], |names| {
                            format!(
                                "the wire{} runs over {} without being connected to it",
                                of_net(names, s),
                                names.pin(p)
                            )
                        });
                    }
                }
                if self.full(WireOverComponent) && self.full(Touching) {
                    self.out.incomplete = true;
                    break;
                }
            }
        }
    }

    fn connected(&self, p: PinRef, q: PinRef) -> bool {
        let Some(target) = self.c.pin_node(q) else { return false };
        let Some(start) = self.c.pin_node(p) else { return false };
        let mut same = false;
        self.c.visit_net(start, |n, _| same |= n == target, |_| {});
        same
    }

    fn unlabelled(&mut self) {
        let all: Vec<ComponentId> = self
            .c
            .components()
            .filter(|k| self.c.label(k.id).is_none() && !matches!(k.kind, ComponentKind::Text { .. }))
            .map(|k| k.id)
            .collect();
        if all.is_empty() {
            return;
        }
        let (n, area) = (all.len(), self.bodies(&all));
        let first: Vec<ComponentId> = all.into_iter().take(MAX_FINDINGS).collect();
        let ids = first.clone();
        self.add(FindingKind::Unlabelled, area, first, Vec::new(), |names| {
            let mut some: Vec<String> = ids.iter().take(8).map(|&id| names.of(id)).collect();
            if n > some.len() {
                some.push(format!("{} more", n - some.len()));
            }
            format!("{} without a label: {}", count(n, "component"), listed(&some, 9))
        });
    }
}

/// ` from A.out`: the net of a segment, if something drives it.
fn of_net(names: &Names<'_>, s: SegmentId) -> String {
    let Some(seg) = names.circuit().segment(s) else { return String::new() };
    match names.circuit().net_drivers(seg.a).first() {
        Some(&d) => format!(" from {}", names.pin(d)),
        None => String::new(),
    }
}

fn text(f: &Findings) -> String {
    if f.findings.is_empty() {
        return "No problems found.\n".into();
    }
    let sum = |problem: bool| f.counts.iter().filter(|(k, _)| k.is_problem() == problem).map(|(_, n)| n).sum::<usize>();
    let mut text = format!("{}, {}.\n", count(sum(true), "problem"), count(sum(false), "remark"));
    for &(kind, n) in &f.counts {
        let word = if kind.is_problem() { "problem" } else { "remark" };
        for x in f.findings.iter().filter(|x| x.kind == kind).take(MAX_TEXT) {
            put!(text, "{word}: {} (at {},{})\n", x.text, x.area[0], x.area[1]);
        }
        if n > MAX_TEXT {
            put!(text, "  and {} more like this\n", n - MAX_TEXT);
        }
    }
    if f.incomplete {
        text += "The search was cut short: there may be more.\n";
    }
    text
}
