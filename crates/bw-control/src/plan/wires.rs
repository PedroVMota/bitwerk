//! Operations on wires, and settings that change the pins of a wired
//! component.

use std::collections::{HashMap, HashSet};

use bw_core::{
    CircuitError, ComponentId, ComponentKind, Edit, GridPos, MAX_WIRE_VERTICES, NodeId, PinDir, PinRef, WireEnd,
};
use bw_proto::ErrorInfo;

use super::Planner;
use crate::error::{explain, invalid, too_large};
use crate::route;
use crate::space::Area;

/// The far end of a piece of wire.
enum Far {
    Pin(PinRef),
    /// A junction, now somewhere on the net's remaining wires.
    Point(GridPos),
}

/// The wire from a pin to the next pin or junction.
struct Piece {
    /// Pin number before and after the change.
    old: u8,
    new: u8,
    at: GridPos,
    via: Vec<GridPos>,
    far: Far,
}

impl Planner<'_> {
    pub(crate) fn is_output(&self, p: PinRef) -> bool {
        self.work.component(p.component).and_then(|c| c.pin_dir(p.pin)) == Some(PinDir::Output)
    }

    pub(super) fn connect(&mut self, from: &str, to: &str, via: &[[i32; 2]]) -> Result<(), ErrorInfo> {
        let names = self.names();
        let (a, b) = (names.resolve_pin(from)?, names.resolve_pin(to)?);
        if a == b {
            return Err(invalid(format!("{} cannot be connected to itself", names.pin(a))));
        }
        if via.len() > MAX_WIRE_VERTICES {
            return Err(too_large(format!("a wire has at most {MAX_WIRE_VERTICES} points")));
        }
        let points = via.iter().map(|&p| self.point(p)).collect::<Result<Vec<_>, _>>()?;
        let pins = self.work.net_pins(a);
        if pins.binary_search(&b).is_ok() {
            let note = format!("{} and {} were already connected", names.pin(a), names.pin(b));
            self.note(note);
            return Ok(());
        }
        let added = if points.is_empty() {
            self.wire(a, b)
        } else {
            self.try_wire(Edit::AddWire { from: WireEnd::Pin(a), to: WireEnd::Pin(b), via: points })
        };
        added.map_err(|e| self.explain_wire(a, b, &e))?;
        self.tally.connected += 1;
        Ok(())
    }

    /// Adds a wire edit; errors stay those of the model.
    pub(super) fn try_wire(&mut self, edit: Edit) -> Result<(), CircuitError> {
        let applied = self.work.apply(&edit)?;
        if let Some(space) = &mut self.space {
            space.update(&self.work, &applied);
        }
        self.edits.push(edit);
        Ok(())
    }

    /// Finds a path between two pins and draws it.
    pub(crate) fn wire(&mut self, a: PinRef, b: PinRef) -> Result<(), CircuitError> {
        self.space();
        let path = self.space.as_ref().and_then(|s| route::find(&self.work, s, a, b));
        let edit = match path {
            Some(p) => Edit::AddWire { from: p.from, to: p.to, via: p.via },
            None => Edit::AddWire { from: WireEnd::Pin(a), to: WireEnd::Pin(b), via: Vec::new() },
        };
        self.try_wire(edit)
    }

    /// Two outputs on one net: says which pins, and how to go on.
    fn explain_wire(&self, a: PinRef, b: PinRef, error: &CircuitError) -> ErrorInfo {
        let names = self.names();
        let info = explain(&names, error);
        if !matches!(error, CircuitError::TwoDrivers(..)) {
            return info;
        }
        // An input that already has a driver is the usual case.
        for (p, other) in [(a, b), (b, a)] {
            if !self.is_output(p)
                && let Some(&d) = self.work.drivers_of(p).first()
                && !self.work.drivers_of(other).is_empty()
            {
                let (input, driver, other) = (names.pin(p), names.pin(d), names.pin(other));
                return info.with_hint(format!(
                    "{input} is already driven by {driver}; to drive it from {other}, `disconnect {input}` first"
                ));
            }
        }
        info.with_hint("an input has one source; combine the two outputs with a gate, or use tristate buffers")
    }

    pub(super) fn disconnect(&mut self, pin: &str) -> Result<(), ErrorInfo> {
        let names = self.names();
        let p = names.resolve_pin(pin)?;
        if self.work.pin_node(p).is_none() {
            return Err(invalid(format!("{} is not connected", names.pin(p))));
        }
        let rest = self.nets_to_keep(&[p]);
        self.detach(p)?;
        for pins in rest {
            self.join(&pins)?;
        }
        self.tally.disconnected += 1;
        Ok(())
    }

    /// Removes every wire at a pin.
    pub(crate) fn detach(&mut self, p: PinRef) -> Result<(), ErrorInfo> {
        while let Some(s) =
            self.work.pin_node(p).and_then(|n| self.work.node(n)).and_then(|n| n.segments().first().copied())
        {
            self.apply(Edit::RemoveSegment(s))?;
        }
        Ok(())
    }

    /// Nets that would fall apart without `pins`, because wires run through
    /// one of them: the other pins of each, to join again afterwards. Not
    /// for a net that loses its only driver. Cost: these nets.
    pub(super) fn nets_to_keep(&self, pins: &[PinRef]) -> Vec<Vec<PinRef>> {
        let gone: HashSet<PinRef> = pins.iter().copied().collect();
        let mut seen: HashSet<PinRef> = HashSet::new();
        let mut out = Vec::new();
        for &p in pins {
            let through = self.work.pin_node(p).and_then(|n| self.work.node(n)).is_some_and(|n| n.degree() >= 2);
            if !through || seen.contains(&p) {
                continue;
            }
            let net = self.work.net_pins(p);
            seen.extend(net.iter().filter(|q| gone.contains(q)));
            let lost_driver = net.iter().any(|q| gone.contains(q) && self.is_output(*q));
            let rest: Vec<PinRef> = net.into_iter().filter(|q| !gone.contains(q)).collect();
            if rest.len() >= 2 && (!lost_driver || rest.iter().any(|&q| self.is_output(q))) {
                out.push(rest);
            }
        }
        out
    }

    /// Makes sure these pins are all on one net, adding the wires missing.
    /// Cost: the nets involved.
    pub(crate) fn join(&mut self, pins: &[PinRef]) -> Result<(), ErrorInfo> {
        // One pin of every group that already hangs together, a driver first.
        let mut group: HashSet<PinRef> = HashSet::new();
        let mut first: Vec<PinRef> = Vec::new();
        let mut sorted = pins.to_vec();
        sorted.sort_unstable_by_key(|&p| (!self.is_output(p), p));
        for p in sorted {
            if group.insert(p) {
                group.extend(self.work.net_pins(p));
                first.push(p);
            }
        }
        let Some((&root, others)) = first.split_first() else { return Ok(()) };
        for &p in others {
            self.wire(root, p).map_err(|e| self.explain_wire(root, p, &e))?;
        }
        Ok(())
    }

    /// The pieces of wire at a pin, each up to the next pin or junction.
    fn pieces(&self, p: PinRef, new: u8) -> Vec<Piece> {
        let Some((start, node)) = self.work.pin_node(p).and_then(|n| Some((n, self.work.node(n)?))) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &first in node.segments() {
            let mut via = Vec::new();
            let (mut at, mut seg): (NodeId, _) = (start, first);
            while let Some(n) = self.work.segment(seg).map(|s| s.other(at))
                && let Some(w) = self.work.node(n)
            {
                let next = w.segments().iter().copied().find(|&s| s != seg);
                if let (None, 2, Some(next)) = (w.pin, w.degree(), next) {
                    via.push(w.pos);
                    (at, seg) = (n, next);
                    if via.len() <= MAX_WIRE_VERTICES {
                        continue;
                    }
                } else {
                    let far = w.pin.map_or(Far::Point(w.pos), Far::Pin);
                    out.push(Piece { old: p.pin, new, at: node.pos, via, far });
                }
                break;
            }
        }
        out
    }

    /// Changes a kind. If that changes the pins of a wired component, its
    /// wires are taken off and put back on the pins with the same names.
    pub(super) fn change_kind(
        &mut self,
        id: ComponentId,
        old: &ComponentKind,
        new: ComponentKind,
    ) -> Result<(), ErrorInfo> {
        let wired: Vec<u8> =
            (0..old.pin_count()).filter(|&pin| self.work.pin_node(PinRef { component: id, pin }).is_some()).collect();
        let same = old.input_count() == new.input_count()
            && old.output_count() == new.output_count()
            && old.tristate_mask() == new.tristate_mask();
        if wired.is_empty() || same {
            return self.apply(Edit::SetKind(id, new)).map(|_| ());
        }
        let names = self.names();
        let (before, after) = (names.pin_names(old), names.pin_names(&new));
        let mut map: HashMap<u8, u8> = HashMap::new();
        for &pin in &wired {
            let is_input = pin < old.input_count();
            let found = before
                .get(usize::from(pin))
                .and_then(|n| after.iter().position(|m| m == n))
                .and_then(|i| u8::try_from(i).ok())
                .filter(|&i| (i < new.input_count()) == is_input);
            let Some(found) = found else {
                let p = names.pin(PinRef { component: id, pin });
                return Err(invalid(format!("{p} is connected, but would no longer exist with these settings"))
                    .with_hint(format!("`disconnect {p}` first")));
            };
            map.insert(pin, found);
        }
        // Remember the nets and the wires, take them off, put them back.
        let mut pieces = Vec::new();
        let mut nets: Vec<Vec<PinRef>> = Vec::new();
        let renamed = |p: PinRef| {
            if p.component == id { PinRef { pin: map.get(&p.pin).copied().unwrap_or(p.pin), ..p } } else { p }
        };
        let mut seen = HashSet::new();
        for &pin in &wired {
            let p = PinRef { component: id, pin };
            pieces.extend(self.pieces(p, renamed(p).pin));
            if seen.contains(&pin) {
                continue;
            }
            let net = self.work.net_pins(p);
            seen.extend(net.iter().filter(|q| q.component == id).map(|q| q.pin));
            nets.push(net.into_iter().map(renamed).collect());
        }
        for &pin in &wired {
            self.detach(PinRef { component: id, pin })?;
        }
        self.apply(Edit::SetKind(id, new))?;
        for piece in pieces {
            self.put_back(id, piece, &nets, &renamed);
        }
        for net in nets {
            self.join(&net)?;
        }
        Ok(())
    }

    /// Draws a piece of wire exactly as it was, if its pin did not move and
    /// its other end is still there. Otherwise [`Self::join`] finds a path.
    fn put_back(&mut self, id: ComponentId, piece: Piece, nets: &[Vec<PinRef>], renamed: &impl Fn(PinRef) -> PinRef) {
        let p = PinRef { component: id, pin: piece.new };
        if self.work.component(id).and_then(|c| c.pin_pos(piece.new)) != Some(piece.at) {
            return;
        }
        let Some(net) = nets.iter().find(|n| n.contains(&p)) else { return };
        let to = match piece.far {
            Far::Pin(q) => {
                // A wire between two of its own pins is listed twice.
                if q.component == id && q.pin <= piece.old {
                    return;
                }
                let q = renamed(q);
                if self.work.net_pins(p).contains(&q) {
                    return;
                }
                WireEnd::Pin(q)
            }
            Far::Point(at) => match self.net_point(net, p, at) {
                Some(end) => end,
                None => return,
            },
        };
        // Cannot put two drivers together: both were on this net before.
        let _ = self.try_wire(Edit::AddWire { from: WireEnd::Pin(p), to, via: piece.via });
    }

    /// A point on the wires of `net` (any of its pins), not yet joined with
    /// `p`.
    fn net_point(&mut self, net: &[PinRef], p: PinRef, at: GridPos) -> Option<WireEnd> {
        let found = self.space().segments_in(&Area { lo: at, hi: at });
        found.into_iter().find_map(|(s, a, b)| {
            let seg = *self.work.segment(s)?;
            let mut pins = Vec::new();
            self.work.visit_net(seg.a, |_, n| pins.extend(n.pin), |_| {});
            if pins.contains(&p) || !pins.iter().any(|q| net.contains(q)) {
                return None;
            }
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
