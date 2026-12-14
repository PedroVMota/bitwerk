//! Finds a path for a new wire: around components, not on top of other
//! wires, with few bends and crossings.
//!
//! An A* search over the grid points around the two ends. It may start and
//! end anywhere on the wires the two pins already have, so a fan-out
//! branches off at a junction. The window and the number of steps are
//! limited; beyond that the best of a few simple shapes is used.
//!
//! The path only decides how the wire looks. What it connects is decided by
//! its two [`WireEnd`]s, which always lie on the nets of the two pins:
//! crossing or touching another wire never connects to it.

#![allow(clippy::many_single_char_names, reason = "grid code: points, steps, the two nets a and b")]

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use bw_core::{Circuit, GridPos, NodeId, PinRef, PinSide, Rotation, SegmentId, WireEnd};

use crate::space::{Area, Space};

/// Largest window searched, in grid points (about 500 × 500).
const MAX_POINTS: i64 = 250_000;
/// Grid units around the two ends that are searched first, and if every way
/// there runs through a component.
const MARGIN: i32 = 12;
const WIDE_MARGIN: i32 = 60;
/// Most points looked at before giving up.
const MAX_STEPS: u32 = 400_000;

// Costs, per grid unit or event.
const BEND: u32 = 6;
const CROSS: u32 = 3;
const NEAR_BODY: u32 = 1;
const ON_WIRE: u32 = 30;
const ON_NODE: u32 = 30;
const IN_BODY: u32 = 200;

// What lies on a grid point.
const BODY: u8 = 1;
const ACROSS: u8 = 2;
const DOWN: u8 = 4;
const NODE: u8 = 8;
const FROM: u8 = 16;
const TO: u8 = 32;
const NEAR: u8 = 64;

/// Directions: right, left, down, up. `d ^ 1` is the opposite one.
const STEPS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

/// A wire ready for [`bw_core::Edit::AddWire`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Path {
    pub from: WireEnd,
    pub to: WireEnd,
    pub via: Vec<GridPos>,
}

/// A pin and the wires it already has.
struct Tree {
    pin: PinRef,
    at: GridPos,
    /// Direction that leads away from the component.
    out: usize,
    nodes: HashSet<NodeId>,
    segments: HashSet<SegmentId>,
}

impl Tree {
    fn new(c: &Circuit, pin: PinRef) -> Option<Self> {
        let comp = c.component(pin.component)?;
        let at = comp.pin_pos(pin.pin)?;
        let side = match comp.kind.pin_side(pin.pin)? {
            PinSide::Right => 0,
            PinSide::Bottom => 1,
            PinSide::Left => 2,
            PinSide::Top => 3,
        };
        let turns = match comp.rotation {
            Rotation::R0 => 0,
            Rotation::R90 => 1,
            Rotation::R180 => 2,
            Rotation::R270 => 3,
        };
        // Sides in clockwise order, as indexes into `STEPS`.
        let out = [0, 2, 1, 3][(side + turns) % 4];
        let mut t = Self { pin, at, out, nodes: HashSet::new(), segments: HashSet::new() };
        if let Some(n) = c.pin_node(pin) {
            c.visit_net(
                n,
                |id, _| {
                    t.nodes.insert(id);
                },
                |s| {
                    t.segments.insert(s);
                },
            );
        }
        Some(t)
    }

    /// The point of the pin's wires closest to `p`.
    fn nearest(&self, c: &Circuit, p: GridPos) -> GridPos {
        let mut best = (distance(self.at, p), self.at);
        for &s in &self.segments {
            if let Some((a, b)) = c.segment_ends(s) {
                let area = Area::of(a, b);
                let q = GridPos::new(p.x.clamp(area.lo.x, area.hi.x), p.y.clamp(area.lo.y, area.hi.y));
                best = best.min((distance(q, p), q));
            }
        }
        best.1
    }

    /// How a wire attaches to this net at `p`.
    fn end(&self, c: &Circuit, space: &Space, p: GridPos) -> Option<WireEnd> {
        if p == self.at {
            return Some(WireEnd::Pin(self.pin));
        }
        let mut on = None;
        for (s, a, b) in space.segments_in(&Area { lo: p, hi: p }) {
            if !self.segments.contains(&s) {
                continue;
            }
            let seg = c.segment(s)?;
            if a == p {
                return Some(WireEnd::Node(seg.a));
            }
            if b == p {
                return Some(WireEnd::Node(seg.b));
            }
            on = on.or(Some(WireEnd::OnSegment(s, p)));
        }
        on
    }
}

fn distance(a: GridPos, b: GridPos) -> i64 {
    (i64::from(a.x) - i64::from(b.x)).abs() + (i64::from(a.y) - i64::from(b.y)).abs()
}

fn is_across(d: usize) -> bool {
    d < 2
}

/// Plans a wire between two pins that are not connected yet. Cost: the wires
/// the two pins already have, plus the window that is searched. `None` if a
/// pin does not exist.
pub(crate) fn find(c: &Circuit, space: &Space, from: PinRef, to: PinRef) -> Option<Path> {
    let (a, b) = (Tree::new(c, from)?, Tree::new(c, to)?);
    if a.at == b.at {
        return Some(Path { from: WireEnd::Pin(from), to: WireEnd::Pin(to), via: Vec::new() });
    }
    // Look between the closest points of the two nets first, then between
    // the pins themselves.
    let p = a.nearest(c, b.at);
    let q = b.nearest(c, p);
    let (close, pins) = (Area::of(p, q), Area::of(a.at, b.at));
    // A pin under another component cannot be reached around it.
    let covered = is_covered(space, &a) || is_covered(space, &b);
    let mut best: Option<(u32, Path)> = None;
    for (core, margin) in [(close, MARGIN), (close, WIDE_MARGIN), (pins, MARGIN)] {
        if let Some(found) = search(c, space, &a, &b, core, margin)
            && best.as_ref().is_none_or(|b| found.0 < b.0)
        {
            best = Some(found);
        }
        // Good enough unless it runs through a component: then look further
        // around.
        if best.as_ref().is_some_and(|b| b.0 < IN_BODY || covered) {
            break;
        }
    }
    Some(best.map_or_else(|| simple(space, &a, &b), |b| b.1))
}

/// Does another component lie on the pin or right in front of it?
fn is_covered(space: &Space, t: &Tree) -> bool {
    let (dx, dy) = STEPS[t.out];
    let front = t.at.offset(dx, dy);
    space.components_in(&Area::of(front, front)).iter().any(|(id, _)| *id != t.pin.component)
}

/// The grid points of a window and what lies on them.
struct Window {
    area: Area,
    width: usize,
    points: Vec<u8>,
}

impl Window {
    /// The window around `core`, as generous as the limit allows.
    fn new(core: Area, margin: i32) -> Option<Self> {
        let (w, h) = core.size();
        let more = i32::try_from((w + h) / 8).unwrap_or(0).min(28);
        [margin + more, margin, margin / 2].into_iter().find_map(|margin| {
            let area = core.grown(margin);
            let (w, h) = (area.size().0 + 1, area.size().1 + 1);
            let points = w.checked_mul(h).filter(|&n| n <= MAX_POINTS)?;
            Some(Self { area, width: usize::try_from(w).ok()?, points: vec![0; usize::try_from(points).ok()?] })
        })
    }

    fn index(&self, p: GridPos) -> Option<usize> {
        if !self.area.has(p) {
            return None;
        }
        let x = usize::try_from(i64::from(p.x) - i64::from(self.area.lo.x)).ok()?;
        let y = usize::try_from(i64::from(p.y) - i64::from(self.area.lo.y)).ok()?;
        Some(y * self.width + x)
    }

    fn at(&self, i: usize) -> GridPos {
        let part = |n: usize| i32::try_from(n).unwrap_or(0);
        self.area.lo.offset(part(i % self.width), part(i / self.width))
    }

    /// Marks every point of `area` inside the window.
    fn mark(&mut self, area: Area, bits: u8) {
        if !area.touches(&self.area) {
            return;
        }
        let lo = GridPos::new(area.lo.x.max(self.area.lo.x), area.lo.y.max(self.area.lo.y));
        let hi = GridPos::new(area.hi.x.min(self.area.hi.x), area.hi.y.min(self.area.hi.y));
        for y in lo.y..=hi.y {
            if let (Some(i), Some(j)) = (self.index(GridPos::new(lo.x, y)), self.index(GridPos::new(hi.x, y)))
                && let Some(row) = self.points.get_mut(i..=j)
            {
                for v in row {
                    *v |= bits;
                }
            }
        }
    }

    fn get(&self, i: usize) -> u8 {
        self.points.get(i).copied().unwrap_or(BODY)
    }
}

/// The best path within `margin` of `core`, and its cost.
fn search(c: &Circuit, space: &Space, a: &Tree, b: &Tree, core: Area, margin: i32) -> Option<(u32, Path)> {
    let mut w = Window::new(core, margin)?;
    for (_, body) in space.components_in(&w.area.grown(1)) {
        w.mark(body.grown(1), NEAR);
        w.mark(body, BODY);
    }
    // Where the target can be reached: its pin, or its wires.
    let mut goal: Option<Area> = w.index(b.at).map(|_| Area::of(b.at, b.at));
    for (s, p, q) in space.segments_in(&w.area) {
        let mut bits = if p.y == q.y { ACROSS } else { DOWN };
        if a.segments.contains(&s) {
            bits |= FROM;
        }
        if b.segments.contains(&s) {
            bits |= TO;
            let part = Area::of(p, q);
            goal = Some(goal.map_or(part, |g| Area {
                lo: GridPos::new(g.lo.x.min(part.lo.x), g.lo.y.min(part.lo.y)),
                hi: GridPos::new(g.hi.x.max(part.hi.x), g.hi.y.max(part.hi.y)),
            }));
        }
        w.mark(Area::of(p, q), bits);
        w.mark(Area::of(p, p), NODE);
        w.mark(Area::of(q, q), NODE);
    }
    let goal = goal?;
    // Two wires that already cross only need a junction there.
    if let Some(i) = w.points.iter().position(|v| v & (FROM | TO) == FROM | TO && v & BODY == 0) {
        let p = w.at(i);
        return Some((0, Path { from: a.end(c, space, p)?, to: b.end(c, space, p)?, via: Vec::new() }));
    }
    let (cost, points) = walk(&w, a, b, &goal)?;
    let (first, last) = (*points.first()?, *points.last()?);
    let via: Vec<GridPos> = points.get(1..points.len() - 1)?.to_vec();
    if via.len() >= bw_core::MAX_WIRE_VERTICES {
        return None;
    }
    Some((cost, Path { from: a.end(c, space, first)?, to: b.end(c, space, last)?, via }))
}

/// The search itself: the cost, and the two ends with the corners between
/// them. A state is
/// a point and the direction it was entered in.
fn walk(w: &Window, a: &Tree, b: &Tree, goal: &Area) -> Option<(u32, Vec<GridPos>)> {
    const START: u8 = 4;
    let goal_pin = w.index(b.at);
    let estimate = |p: GridPos| {
        let x = (i64::from(goal.lo.x) - i64::from(p.x)).max(i64::from(p.x) - i64::from(goal.hi.x)).max(0);
        let y = (i64::from(goal.lo.y) - i64::from(p.y)).max(i64::from(p.y) - i64::from(goal.hi.y)).max(0);
        u32::try_from(x + y).unwrap_or(u32::MAX / 4)
    };
    let reached = |i: usize, d: usize| {
        if goal_pin == Some(i) { d == b.out ^ 1 } else { w.get(i) & (TO | BODY) == TO }
    };
    // Cost of entering point `i` in direction `d`.
    let enter = |i: usize, d: usize| {
        if reached(i, d) {
            return 1;
        }
        let v = w.get(i);
        let (along, crossing) = if is_across(d) { (ACROSS, DOWN) } else { (DOWN, ACROSS) };
        let mut cost = 1;
        for (bit, extra) in [(BODY, IN_BODY), (NEAR, NEAR_BODY), (along, ON_WIRE), (NODE, ON_NODE), (crossing, CROSS)] {
            if v & bit != 0 {
                cost += extra;
            }
        }
        cost
    };
    let mut cost = vec![u32::MAX; w.points.len() * 4];
    let mut back = vec![START; w.points.len() * 4];
    let mut heap = BinaryHeap::new();
    let mut start = |i: usize, d: usize, heap: &mut BinaryHeap<_>| {
        let (dx, dy) = STEPS[d];
        let Some(j) = w.index(w.at(i).offset(dx, dy)).filter(|&j| j != i && w.get(j) & FROM == 0) else { return };
        let g = enter(j, d);
        if let Some(slot) = cost.get_mut(j * 4 + d)
            && g < *slot
        {
            *slot = g;
            heap.push(Reverse((g.saturating_add(estimate(w.at(j))), g, j, d)));
        }
    };
    if let Some(i) = w.index(a.at) {
        start(i, a.out, &mut heap);
    }
    for (i, v) in w.points.iter().enumerate() {
        if v & (FROM | BODY) == FROM {
            (0..4).for_each(|d| start(i, d, &mut heap));
        }
    }
    let mut steps = 0;
    while let Some(Reverse((_, g, i, d))) = heap.pop() {
        if cost.get(i * 4 + d).is_none_or(|&best| best < g) {
            continue;
        }
        if reached(i, d) {
            return Some((g, corners(w, &back, i, d)));
        }
        steps += 1;
        if steps > MAX_STEPS {
            return None;
        }
        let here = w.get(i);
        for (turn, &(dx, dy)) in STEPS.iter().enumerate() {
            if turn == d ^ 1 {
                continue;
            }
            let Some(j) = w.index(w.at(i).offset(dx, dy)).filter(|&j| j != i) else { continue };
            let mut next = g + enter(j, turn);
            if turn != d {
                // A corner on another wire would look like a connection.
                next += BEND + if here & (ACROSS | DOWN) != 0 { ON_NODE } else { 0 };
            }
            let state = j * 4 + turn;
            if let (Some(slot), Some(from)) = (cost.get_mut(state), back.get_mut(state))
                && next < *slot
            {
                *slot = next;
                *from = u8::try_from(d).unwrap_or(START);
                heap.push(Reverse((next.saturating_add(estimate(w.at(j))), next, j, turn)));
            }
        }
    }
    None
}

/// Follows the search back to its start: first point, corners, last point.
fn corners(w: &Window, back: &[u8], end: usize, dir: usize) -> Vec<GridPos> {
    let mut out = vec![w.at(end)];
    let (mut p, mut d) = (w.at(end), dir);
    // Each state is visited at most once, so this ends.
    for _ in 0..back.len() {
        let before = w.index(p).and_then(|i| back.get(i * 4 + d)).map_or(4, |&b| usize::from(b));
        let (dx, dy) = STEPS[d];
        p = p.offset(-dx, -dy);
        if before >= 4 {
            break;
        }
        if before != d {
            out.push(p);
        }
        d = before;
    }
    out.push(p);
    out.reverse();
    out
}

/// The best of a few simple shapes from pin to pin: an L either way, or a Z
/// through the middle, each leaving both components by two units.
fn simple(space: &Space, a: &Tree, b: &Tree) -> Path {
    let stub = |t: &Tree| {
        let (dx, dy) = STEPS[t.out];
        t.at.offset(2 * dx, 2 * dy)
    };
    let (p, q) = (stub(a), stub(b));
    let middle = |m: i32, n: i32| i32::try_from(i64::midpoint(i64::from(m), i64::from(n))).unwrap_or(m);
    let (mx, my) = (middle(p.x, q.x), middle(p.y, q.y));
    let shapes = [
        vec![p, GridPos::new(q.x, p.y), q],
        vec![p, GridPos::new(p.x, q.y), q],
        vec![p, GridPos::new(mx, p.y), GridPos::new(mx, q.y), q],
        vec![p, GridPos::new(p.x, my), GridPos::new(q.x, my), q],
    ];
    let cost = |via: &Vec<GridPos>| {
        let mut points = vec![a.at];
        points.extend(via);
        points.push(b.at);
        let mut sum = 0u64;
        for (i, leg) in points.windows(2).enumerate() {
            let &[u, v] = leg else { continue };
            let area = Area::of(u, v);
            sum += u64::from(u != v) * u64::from(BEND) + distance(u, v).unsigned_abs();
            // The stubs always touch their own component.
            if i > 0 && i + 2 < points.len() {
                sum += u64::from(IN_BODY) * space.components_in(&area).len() as u64;
            }
            for (_, s, t) in space.segments_in(&area) {
                let same = (s.y == t.y) == (u.y == v.y);
                sum += u64::from(if same { ON_WIRE * 4 } else { CROSS });
            }
        }
        sum
    };
    let via = shapes.into_iter().min_by_key(cost).unwrap_or_default();
    Path { from: WireEnd::Pin(a.pin), to: WireEnd::Pin(b.pin), via }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_core::{ComponentId, ComponentKind, Edit, GateOp};

    const AND: ComponentKind = ComponentKind::Gate { op: GateOp::And, inputs: 2 };

    fn add(c: &mut Circuit, kind: ComponentKind, x: i32, y: i32, r: Rotation) -> ComponentId {
        c.add_component(kind, GridPos::new(x, y), r).unwrap()
    }

    fn pin(component: ComponentId, pin: u8) -> PinRef {
        PinRef { component, pin }
    }

    fn wire(c: &mut Circuit, from: PinRef, to: PinRef) -> Path {
        let path = find(c, &Space::new(c), from, to).unwrap();
        c.apply(&Edit::AddWire { from: path.from, to: path.to, via: path.via.clone() }).unwrap();
        c.check().unwrap();
        assert!(c.net_pins(from).contains(&to));
        path
    }

    /// Does any wire run through the inside of a component?
    fn crosses_a_body(c: &Circuit) -> bool {
        let space = Space::new(c);
        c.segments().any(|(s, _)| {
            let (a, b) = c.segment_ends(s).unwrap();
            let line = Area::of(a, b);
            space.components_in(&line).iter().any(|(_, body)| {
                line.grown(1).overlaps(body) && line.overlaps(&body.grown(0)) || {
                    let inner = Area { lo: body.lo.offset(1, 1), hi: body.hi.offset(-1, -1) };
                    inner.touches(&line)
                }
            })
        })
    }

    #[test]
    fn goes_around_components() {
        let mut c = Circuit::new();
        let a = add(&mut c, AND, 0, 0, Rotation::R0);
        let b = add(&mut c, AND, 40, 0, Rotation::R0);
        for y in -3..4 {
            add(&mut c, AND, 20, 5 * y, Rotation::R0);
        }
        let path = wire(&mut c, pin(a, 2), pin(b, 0));
        assert!(!path.via.is_empty() && !crosses_a_body(&c), "{path:?}");
    }

    #[test]
    fn leaves_and_enters_pins_from_outside_in_every_rotation() {
        for ra in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            for rb in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
                let mut c = Circuit::new();
                let a = add(&mut c, AND, 0, 0, ra);
                let b = add(&mut c, ComponentKind::TriState, 15, 9, rb);
                for (p, q) in [(pin(a, 2), pin(b, 0)), (pin(b, 1), pin(a, 0)), (pin(b, 2), pin(a, 1))] {
                    wire(&mut c, p, q);
                }
                assert!(!crosses_a_body(&c), "{ra:?} {rb:?}");
            }
        }
    }

    #[test]
    fn a_fan_out_branches_off_and_existing_wires_are_not_covered() {
        let mut c = Circuit::new();
        let a = add(&mut c, AND, 0, 0, Rotation::R0);
        let sinks: Vec<_> = (0..4).map(|i| add(&mut c, AND, 20, 8 * i, Rotation::R0)).collect();
        let other = add(&mut c, AND, 0, 20, Rotation::R0);
        for &s in &sinks {
            wire(&mut c, pin(a, 2), pin(s, 0));
            wire(&mut c, pin(other, 2), pin(s, 1));
        }
        assert_eq!(c.nets().len(), 2);
        assert!(c.junction_count() >= 4);
        assert!(!crosses_a_body(&c));
        // No two segments lie on top of each other.
        let segs: Vec<Area> =
            c.segments().map(|(s, _)| c.segment_ends(s).unwrap()).map(|(p, q)| Area::of(p, q)).collect();
        for (i, p) in segs.iter().enumerate() {
            for q in &segs[..i] {
                let flat = |s: &Area| s.lo.y == s.hi.y;
                let overlap = (p.hi.x.min(q.hi.x) - p.lo.x.max(q.lo.x)) + (p.hi.y.min(q.hi.y) - p.lo.y.max(q.lo.y));
                assert!(flat(p) != flat(q) || !p.touches(q) || overlap <= 0, "{p:?} covers {q:?}");
            }
        }
    }

    #[test]
    fn very_distant_pins_get_a_simple_shape() {
        let mut c = Circuit::new();
        let a = add(&mut c, AND, 0, 0, Rotation::R0);
        let b = add(&mut c, AND, 900_000, 800_000, Rotation::R0);
        let path = wire(&mut c, pin(a, 2), pin(b, 0));
        assert!(path.via.len() >= 2);
        let e = add(&mut c, AND, 900_030, 800_000, Rotation::R0);
        let branch = wire(&mut c, pin(a, 2), pin(e, 0));
        assert!(!matches!(branch.from, WireEnd::Pin(_)), "branches off near the target: {branch:?}");
    }

    #[test]
    fn enclosed_and_touching_pins_still_connect() {
        let mut c = Circuit::new();
        let a = add(&mut c, AND, 0, 0, Rotation::R0);
        let b = add(&mut c, AND, 4, 0, Rotation::R0); // touches a's output side
        let on_top = add(&mut c, AND, 1, 1, Rotation::R0);
        wire(&mut c, pin(a, 2), pin(b, 0));
        wire(&mut c, pin(b, 2), pin(on_top, 1));
        wire(&mut c, pin(on_top, 2), pin(a, 1));
        assert_eq!(c.nets().len(), 3);
    }
}
