//! Wires by content: connectivity and drawn lines.
//!
//! Ids help only to skip what is surely the same. Two circuits with equal
//! content and other ids give no difference, just more slowly.

#![allow(clippy::many_single_char_names, reason = "the two versions a and b, and x and y in them")]

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use bw_core::{Circuit, GridPos, NodeId, PinDir, PinRef};

use super::{ConnectionChange, PinMap, WireChange, new_pin};
use crate::look::rect;
use crate::names::Names;
use crate::space::Area;

/// The nets that may differ, in one of the circuits.
#[derive(Default)]
pub(crate) struct Nets {
    /// Pins of each net, sorted.
    pub pins: Vec<Vec<PinRef>>,
    /// Net of each node that was visited.
    of_node: HashMap<NodeId, usize>,
}

impl Nets {
    /// The nets that contain any of these nodes.
    pub(crate) fn with(c: &Circuit, nodes: &[NodeId]) -> Self {
        let mut out = Self::default();
        for &n in nodes {
            if c.node(n).is_none() || out.of_node.contains_key(&n) {
                continue;
            }
            let (index, mut pins, mut members) = (out.pins.len(), Vec::new(), Vec::new());
            c.visit_net(
                n,
                |id, w| {
                    members.push(id);
                    pins.extend(w.pin);
                },
                |_| {},
            );
            out.of_node.extend(members.into_iter().map(|m| (m, index)));
            pins.sort_unstable();
            out.pins.push(pins);
        }
        out
    }
}

/// Nodes whose pin, existence or segments differ, by id: every net outside
/// of these connects the same pins in both circuits. With `places`, also
/// nodes that moved: the other nets are then drawn the same, too.
pub(crate) fn differing_nodes(a: &Circuit, b: &Circuit, pins: &PinMap, places: bool) -> Vec<NodeId> {
    let mut out = HashSet::new();
    let id = |i: usize| u32::try_from(i).unwrap_or(u32::MAX);
    for i in 0..a.node_id_bound().max(b.node_id_bound()) {
        let n = NodeId(id(i));
        let (x, y) = (a.node(n), b.node(n));
        let pin = |w: Option<&bw_core::WireNode>| w.map(|w| (w.pin, places.then_some(w.pos)));
        let renumbered = || [x, y].into_iter().flatten().filter_map(|w| w.pin).any(|p| pins.contains_key(&p.component));
        if pin(x) != pin(y) || (!pins.is_empty() && renumbered()) {
            out.insert(n);
        }
    }
    for i in 0..a.segment_id_bound().max(b.segment_id_bound()) {
        let s = bw_core::SegmentId(id(i));
        let (x, y) = (a.segment(s), b.segment(s));
        let ends = |s: Option<&bw_core::Segment>| s.map(|s| (s.a.min(s.b), s.a.max(s.b)));
        if ends(x) != ends(y) {
            out.extend([x, y].into_iter().flatten().flat_map(|s| [s.a, s.b]));
        }
    }
    let mut v: Vec<NodeId> = out.into_iter().collect();
    v.sort_unstable();
    v
}

/// Compares the wires of two circuits.
pub(super) fn compare(old: &Names<'_>, new: &Names<'_>, pins: &PinMap) -> (Vec<ConnectionChange>, Vec<WireChange>) {
    let (a, b) = (old.circuit(), new.circuit());
    let nodes = differing_nodes(a, b, pins, false);
    let (before, after) = (Nets::with(a, &nodes), Nets::with(b, &nodes));
    // The net of every pin on the other side, in pins of this side.
    let mut net_after: HashMap<PinRef, usize> = HashMap::new();
    for (i, net) in after.pins.iter().enumerate() {
        net_after.extend(net.iter().map(|&p| (p, i)));
    }
    let mut net_before: HashMap<PinRef, usize> = HashMap::new();
    let mut lost = vec![false; before.pins.len()];
    let mut connections = Vec::new();
    for (i, net) in before.pins.iter().enumerate() {
        let groups = split(a, net, |p| {
            let q = new_pin(b, pins, p)?;
            net_before.insert(q, i);
            net_after.get(&q).copied()
        });
        lost[i] = groups.len() > 1;
        add_changes(old, false, &groups, &mut connections);
    }
    let mut gained = vec![false; after.pins.len()];
    for (i, net) in after.pins.iter().enumerate() {
        let groups = split(b, net, |p| net_before.get(&p).copied());
        gained[i] = groups.len() > 1;
        add_changes(new, true, &groups, &mut connections);
    }
    let changed = |nets: &Nets, flags: &[bool], n: NodeId| {
        nets.of_node.get(&n).and_then(|&i| flags.get(i)).copied().unwrap_or(false)
    };
    let wires = lines(a, b, &|n| changed(&before, &lost, n), &|n| changed(&after, &gained, n));
    (connections, wires)
}

/// Splits a net into the groups that are together in the other circuit; a
/// pin without a net there is a group of its own. The main group comes
/// first: one with a driver, the largest. The first pin of each group is a
/// driver if it has one.
fn split(c: &Circuit, net: &[PinRef], mut other: impl FnMut(PinRef) -> Option<usize>) -> Vec<Vec<PinRef>> {
    let mut groups: BTreeMap<(Option<usize>, Option<PinRef>), Vec<PinRef>> = BTreeMap::new();
    for &p in net {
        let n = other(p);
        groups.entry((n, n.is_none().then_some(p))).or_default().push(p);
    }
    let is_output = |p: &PinRef| c.component(p.component).and_then(|k| k.pin_dir(p.pin)) == Some(PinDir::Output);
    let mut out: Vec<Vec<PinRef>> = groups.into_values().collect();
    if out.len() < 2 {
        return out;
    }
    for g in &mut out {
        g.sort_unstable_by_key(|p| (!is_output(p), *p));
    }
    out.sort_by_cached_key(|g| (!g.first().is_some_and(is_output), Reverse(g.len()), g.first().copied()));
    out
}

fn add_changes(names: &Names<'_>, added: bool, groups: &[Vec<PinRef>], out: &mut Vec<ConnectionChange>) {
    let mut firsts = groups.iter().filter_map(|g| g.first().copied());
    let Some(from) = firsts.next() else { return };
    let at = |p: PinRef| names.circuit().component(p.component).and_then(|c| c.pin_pos(p.pin)).unwrap_or_default();
    for to in firsts {
        out.push(ConnectionChange {
            added,
            from: names.pin(from),
            to: names.pin(to),
            pins: [from, to],
            area: rect(&Area::of(at(from), at(to))),
        });
    }
}

/// A row or column of the grid: horizontal?, its coordinate.
pub(crate) type Line = (bool, i32);

pub(crate) fn line_of(a: GridPos, b: GridPos) -> (Line, i32, i32) {
    if a.y == b.y { ((true, a.y), a.x.min(b.x), a.x.max(b.x)) } else { ((false, a.x), a.y.min(b.y), a.y.max(b.y)) }
}

/// A piece of wire on a line: from, to, whether it is in the new circuit,
/// whether its net connects other pins now.
type Piece = (Line, i32, i32, bool, bool);

/// Lines drawn in only one of the circuits, joined to the longest straight
/// pieces. Only rows and columns with a segment that differs are compared.
fn lines(
    a: &Circuit,
    b: &Circuit,
    changed_before: &dyn Fn(NodeId) -> bool,
    changed_after: &dyn Fn(NodeId) -> bool,
) -> Vec<WireChange> {
    let mut touched: HashSet<Line> = HashSet::new();
    for i in 0..a.segment_id_bound().max(b.segment_id_bound()) {
        let s = bw_core::SegmentId(u32::try_from(i).unwrap_or(u32::MAX));
        let ends = |c: &Circuit| c.segment_ends(s).map(|(p, q)| line_of(p, q));
        let (x, y) = (ends(a), ends(b));
        if x != y {
            touched.extend([x, y].into_iter().flatten().map(|l| l.0));
        }
    }
    if touched.is_empty() {
        return Vec::new();
    }
    let mut pieces: Vec<Piece> = Vec::new();
    for (c, new, changed) in [(a, false, changed_before), (b, true, changed_after)] {
        for (s, seg) in c.segments() {
            let Some((p, q)) = c.segment_ends(s) else { continue };
            let (line, lo, hi) = line_of(p, q);
            if lo < hi && touched.contains(&line) {
                pieces.push((line, lo, hi, new, changed(seg.a)));
            }
        }
    }
    pieces.sort_unstable();
    let mut out = Vec::new();
    for on_line in pieces.chunk_by(|x, y| x.0 == y.0) {
        compare_line(on_line, &mut out);
    }
    out
}

/// Walks along one line, counting the pieces of each circuit.
fn compare_line(pieces: &[Piece], out: &mut Vec<WireChange>) {
    let Some(&(line, ..)) = pieces.first() else { return };
    // Position, start or end (+1 / −1), new?, changed?
    let mut events: Vec<(i32, i64, bool, bool)> = Vec::with_capacity(pieces.len() * 2);
    for &(_, lo, hi, new, changed) in pieces {
        events.push((lo, 1, new, changed));
        events.push((hi, -1, new, changed));
    }
    events.sort_unstable_by_key(|e| e.0);
    // Pieces here, and how many of them are on changed nets: old, new.
    let mut here = [(0i64, 0i64); 2];
    // Open piece: start, new?, changed?
    let mut open: Option<(i32, bool, bool)> = None;
    for group in events.chunk_by(|x, y| x.0 == y.0) {
        let Some(&(at, ..)) = group.first() else { continue };
        for &(_, step, new, changed) in group {
            let side = &mut here[usize::from(new)];
            side.0 += step;
            side.1 += step * i64::from(changed);
        }
        let [old, new] = here;
        let now = match (old.0 > 0, new.0 > 0) {
            (true, false) => Some((false, old.1 > 0)),
            (false, true) => Some((true, new.1 > 0)),
            _ => None,
        };
        if open.map(|o| (o.1, o.2)) == now {
            continue;
        }
        if let Some((from, added, changed)) = open {
            let point = |v: i32| if line.0 { GridPos::new(v, line.1) } else { GridPos::new(line.1, v) };
            out.push(WireChange { added, rerouted: !changed, a: point(from), b: point(at) });
        }
        open = now.map(|(added, changed)| (at, added, changed));
    }
}
