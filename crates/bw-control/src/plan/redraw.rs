//! Taking whole nets off and drawing them again like in another version of
//! the circuit (for undoing one side's changes).

#![allow(clippy::many_single_char_names, reason = "graph code: nodes, segments, points")]

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use bw_core::{Circuit, Edit, GridPos, MAX_WIRE_VERTICES, NodeId, PinRef, SegmentId, WireEnd};
use bw_proto::ErrorInfo;

use super::Planner;
use crate::space::Area;

/// A net as a tree: every node with the one it was reached from.
struct Tree {
    /// In the order they were reached; the first is a pin.
    nodes: Vec<NodeId>,
    parent: HashMap<NodeId, NodeId>,
    /// Segments that close a loop.
    extra: Vec<SegmentId>,
}

impl Tree {
    fn new(c: &Circuit, start: NodeId) -> Self {
        let mut t = Self { nodes: vec![start], parent: HashMap::from([(start, start)]), extra: Vec::new() };
        let mut used: HashSet<SegmentId> = HashSet::new();
        let mut next = 0;
        while let Some(&n) = t.nodes.get(next) {
            next += 1;
            let Some(w) = c.node(n) else { continue };
            for &s in w.segments() {
                if !used.insert(s) {
                    continue;
                }
                let Some(o) = c.segment(s).map(|s| s.other(n)) else { continue };
                match t.parent.entry(o) {
                    Entry::Occupied(_) => t.extra.push(s),
                    Entry::Vacant(e) => {
                        e.insert(n);
                        t.nodes.push(o);
                    }
                }
            }
        }
        t
    }

    /// The nodes from `n` up to the first one in `drawn`, both included.
    fn up(&self, n: NodeId, drawn: &HashSet<NodeId>) -> Vec<NodeId> {
        let mut path = vec![n];
        let mut at = n;
        while !drawn.contains(&at)
            && let Some(&p) = self.parent.get(&at)
            && p != at
        {
            path.push(p);
            at = p;
        }
        path
    }
}

impl Planner<'_> {
    /// Removes every wire of the net of `pins` (all of its pins).
    pub(crate) fn erase_net(&mut self, pins: &[PinRef]) -> Result<(), ErrorInfo> {
        // Loops first: without pins nothing would lead to them any more.
        if let Some(&p) = pins.iter().find(|&&p| self.work.pin_node(p).is_some()) {
            while let Some(n) = self.work.pin_node(p)
                && let Some(&s) = Tree::new(&self.work, n).extra.first()
            {
                self.apply(Edit::RemoveSegment(s))?;
            }
        }
        for &p in pins {
            self.detach(p)?;
        }
        Ok(())
    }

    /// Draws a net of `model` (named by one of its pins) as it is there.
    /// `map` gives the pins here, which must be at the same places and
    /// without wires. Stops quietly if something does not fit:
    /// [`Planner::join`] completes the net.
    pub(crate) fn draw_like(&mut self, model: &Circuit, pin: PinRef, map: &dyn Fn(PinRef) -> Option<PinRef>) {
        let Some(start) = model.pin_node(pin) else { return };
        let Some(root) = map(pin) else { return };
        let tree = Tree::new(model, start);
        let mut drawn = HashSet::from([start]);
        let is_pin = |n: &NodeId| model.node(*n).is_some_and(|w| !w.is_free());
        for &n in tree.nodes.iter().filter(|n| is_pin(n)) {
            let path = tree.up(n, &drawn);
            if path.len() > 1 {
                self.draw_path(model, root, &path, map);
                drawn.extend(path);
            }
        }
        for &s in &tree.extra {
            let Some(seg) = model.segment(s) else { continue };
            let mut path = tree.up(seg.a, &drawn);
            path.reverse();
            drawn.extend(&path);
            let rest = tree.up(seg.b, &drawn);
            drawn.extend(&rest);
            path.extend(rest);
            self.draw_path(model, root, &path, map);
        }
    }

    /// One wire along nodes of `model`; both ends are already on the net of
    /// `root`, or a pin.
    fn draw_path(&mut self, model: &Circuit, root: PinRef, path: &[NodeId], map: &dyn Fn(PinRef) -> Option<PinRef>) {
        let points: Vec<GridPos> = path.iter().filter_map(|&n| model.node(n)).map(|w| w.pos).collect();
        let (Some((&first, rest)), Some(&from), Some(&to)) = (path.split_first(), points.first(), points.last()) else {
            return;
        };
        let Some(&last) = rest.last() else { return };
        let mut end = |n: NodeId, at: GridPos| match model.node(n).and_then(|w| w.pin) {
            Some(p) => map(p).map(WireEnd::Pin),
            None => self.end_on_net(root, at),
        };
        let (Some(a), Some(b)) = (end(first, from), end(last, to)) else { return };
        let via = points.get(1..points.len() - 1).unwrap_or_default().to_vec();
        if a != b && via.len() <= MAX_WIRE_VERTICES {
            // The pins were on one net before, so this is allowed.
            let _ = self.try_wire(Edit::AddWire { from: a, to: b, via });
        }
    }

    /// A point on the wires of the net of `pin`.
    fn end_on_net(&mut self, pin: PinRef, at: GridPos) -> Option<WireEnd> {
        let start = self.work.pin_node(pin)?;
        let mut segments = HashSet::new();
        self.work.visit_net(
            start,
            |_, _| {},
            |s| {
                segments.insert(s);
            },
        );
        let here = self.space().segments_in(&Area { lo: at, hi: at });
        here.into_iter().filter(|(s, ..)| segments.contains(s)).find_map(|(s, a, b)| {
            let seg = self.work.segment(s)?;
            Some(if a == at {
                WireEnd::Node(seg.a)
            } else if b == at {
                WireEnd::Node(seg.b)
            } else {
                WireEnd::OnSegment(s, at)
            })
        })
    }
}
