//! Two versions of a circuit compared, ready to be drawn: what to mark and
//! where, a spatial index so that only marks in view cost anything, outlines
//! that stand for many marks, and the changes in the order they are visited.
//!
//! Made once per pair of versions on the `bw-diff` thread.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::Arc;

use bw_control::ChangeSet;
use bw_control::diff::{ComponentChange, What};
use bw_core::{Circuit, ComponentId, ComponentKind, GridPos, GridRect, MacroId, PinRef};
use glam::Vec2;

/// Changes whose tops are in the same band of this many grid units are
/// visited from left to right.
const BAND: i32 = 12;
/// Smallest cell of the index and of the groups: 2^3 grid units.
const FIRST_LEVEL: u8 = 3;
/// Largest cell of the groups.
const LAST_LEVEL: u8 = 24;
/// Most new junction dots drawn for a proposal.
const MAX_DOTS: usize = 10_000;

/// What happened to a component or a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    Added,
    Removed,
    Moved,
    /// Other settings, label, color or contents.
    Changed,
}

impl Class {
    pub const ALL: [Self; 4] = [Self::Added, Self::Removed, Self::Moved, Self::Changed];

    /// For an accessible name and the list.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Removed => "Removed",
            Self::Moved => "Moved",
            Self::Changed => "Changed",
        }
    }
}

/// A component to mark.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Part {
    pub id: ComponentId,
    pub class: Class,
    /// Its body before and after.
    pub old: Option<GridRect>,
    pub new: Option<GridRect>,
    /// Moved and also changed.
    pub edited: bool,
    /// Other type or type settings: its symbol is another one.
    pub redrawn: bool,
    /// Index in [`Comparison::entries`].
    pub entry: u32,
}

/// A piece of wire to mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub a: GridPos,
    pub b: GridPos,
    pub added: bool,
    /// Only drawn differently: it connects the same pins.
    pub quiet: bool,
}

/// What an entry of the change list is about (indices into the
/// [`ChangeSet`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Component(u32),
    Connection(u32),
    Macro(u32),
    Simulation,
    /// All wires that were only drawn differently.
    Rerouted,
}

/// One change to look at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Entry {
    pub subject: Subject,
    /// World rectangle to bring into view; `None`: nothing on the canvas.
    pub area: Option<(Vec2, Vec2)>,
    /// Connections that came or went with this component.
    pub links: u32,
}

/// An outline that stands for the marks of one class in a region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Group {
    pub class: Class,
    pub lo: Vec2,
    pub hi: Vec2,
    pub parts: u32,
    /// Pieces of wire (counted where they are the only change).
    pub wires: u32,
}

/// A mark found by the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Part(u32),
    Line(u32),
}

/// See the module documentation.
pub struct Comparison {
    pub before: Arc<Circuit>,
    pub after: Arc<Circuit>,
    pub set: ChangeSet,
    pub parts: Vec<Part>,
    pub lines: Vec<Line>,
    /// In visiting order.
    pub entries: Vec<Entry>,
    /// Solder dots that only the new version has.
    pub dots: Vec<GridPos>,
    index: Index,
    /// Groups by cell size (level [`FIRST_LEVEL`] first).
    groups: Vec<Vec<Group>>,
}

#[allow(clippy::cast_precision_loss, reason = "grid coordinates are far below 2^24 in practice")]
pub fn world(p: GridPos) -> Vec2 {
    Vec2::new(p.x as f32, p.y as f32)
}

/// A grid rectangle as world corners.
pub fn corners(r: GridRect) -> (Vec2, Vec2) {
    (world(r.min), world(r.max))
}

fn union(a: GridRect, b: GridRect) -> GridRect {
    GridRect {
        min: GridPos::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
        max: GridPos::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
    }
}

fn number(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

impl Comparison {
    /// Cost: that of [`bw_control::diff()`], plus n·log n of the changes.
    pub fn build(before: &Arc<Circuit>, after: &Arc<Circuit>) -> Self {
        let set = bw_control::diff(before, after);
        let (entries, entry_of) = entries(before, after, &set);
        let mut parts = parts(before, after, &set, &entry_of);
        macro_parts(after, &set, &entry_of, &mut parts);
        let lines: Vec<Line> =
            set.wires.iter().map(|w| Line { a: w.a, b: w.b, added: w.added, quiet: w.rerouted }).collect();
        let mut index = Index::default();
        for (i, p) in parts.iter().enumerate() {
            if let Some(r) = p.old.into_iter().chain(p.new).reduce(union) {
                index.insert(r, Mark::Part(number(i)));
            }
        }
        for (i, l) in lines.iter().enumerate() {
            index.insert(GridRect::from_points(l.a, l.b), Mark::Line(number(i)));
        }
        let groups = groups(&parts, &lines);
        let dots = if lines.is_empty() { Vec::new() } else { new_dots(before, after) };
        Self { before: Arc::clone(before), after: Arc::clone(after), set, parts, lines, entries, dots, index, groups }
    }

    /// Calls `f` for every mark whose rectangle touches the world rectangle,
    /// until it breaks.
    pub fn visit(&self, lo: Vec2, hi: Vec2, f: impl FnMut(Mark) -> ControlFlow<()>) {
        self.index.visit(lo, hi, f);
    }

    /// The outlines at a zoom: each stands for a region of at least
    /// `size` points on the screen.
    pub fn groups_at(&self, zoom: f32, size: f32) -> &[Group] {
        let cell = (size / zoom.max(1e-6)).max(1.0).log2().ceil();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the levels there are")]
        let level = (cell as i32 - i32::from(FIRST_LEVEL)).max(0) as usize;
        self.groups.get(level).or(self.groups.last()).map_or(&[], Vec::as_slice)
    }

    /// The component mark at a world point: the smallest body there.
    pub fn part_at(&self, p: Vec2) -> Option<u32> {
        let mut best: Option<(f32, u32)> = None;
        self.visit(p, p, |m| {
            if let Mark::Part(i) = m
                && let Some(part) = self.parts.get(i as usize)
            {
                for r in part.new.into_iter().chain(part.old) {
                    let (lo, hi) = corners(r);
                    let size = (hi - lo).element_product();
                    if p.cmpge(lo).all() && p.cmple(hi).all() && best.is_none_or(|b| size < b.0) {
                        best = Some((size, i));
                    }
                }
            }
            ControlFlow::Continue(())
        });
        best.map(|b| b.1)
    }

    /// The wire mark within `reach` of a world point; a change of
    /// connections wins over a wire that was only drawn differently.
    pub fn line_at(&self, p: Vec2, reach: f32) -> Option<u32> {
        let mut best: Option<((bool, f32), u32)> = None;
        self.visit(p - Vec2::splat(reach), p + Vec2::splat(reach), |m| {
            if let Mark::Line(i) = m
                && let Some(l) = self.lines.get(i as usize)
            {
                let (lo, hi) = corners(GridRect::from_points(l.a, l.b));
                let key = (l.quiet, (p - p.clamp(lo, hi)).length());
                if key.1 <= reach && best.is_none_or(|b| key < b.0) {
                    best = Some((key, i));
                }
            }
            ControlFlow::Continue(())
        });
        best.map(|b| b.1)
    }

    /// Where to find an entry again in another comparison.
    pub fn key(&self, entry: usize) -> Option<EntryKey> {
        Some(match self.entries.get(entry)?.subject {
            Subject::Component(i) => EntryKey::Component(self.set.components.get(i as usize)?.id),
            Subject::Connection(i) => EntryKey::Connection(self.set.connections.get(i as usize)?.pins),
            Subject::Macro(i) => EntryKey::Macro(self.set.macros.get(i as usize)?.id),
            Subject::Simulation => EntryKey::Simulation,
            Subject::Rerouted => EntryKey::Rerouted,
        })
    }

    /// Where the pins of a connection are: a ring is drawn around them.
    pub fn connection_ends(&self, entry: usize) -> Option<[Vec2; 2]> {
        let Subject::Connection(i) = self.entries.get(entry)?.subject else { return None };
        let c = self.set.connections.get(i as usize)?;
        let circuit = if c.added { &self.after } else { &self.before };
        let at = |p: PinRef| circuit.component(p.component).and_then(|k| k.pin_pos(p.pin)).map(world);
        Some([at(c.pins[0])?, at(c.pins[1])?])
    }

    /// A line for the list, e.g. `AND #4`, and what is different about it.
    pub fn describe(&self, entry: usize) -> (Class, String, String) {
        let none = (Class::Changed, String::new(), String::new());
        let Some(e) = self.entries.get(entry) else { return none };
        match e.subject {
            Subject::Component(i) => {
                let Some(c) = self.set.components.get(i as usize) else { return none };
                let links = match e.links {
                    0 => String::new(),
                    1 => "1 connection".into(),
                    n => format!("{n} connections"),
                };
                (class_of(c), title(c), if c.what == What::Changed { fields(c) } else { links })
            }
            Subject::Connection(i) => {
                let Some(c) = self.set.connections.get(i as usize) else { return none };
                let class = if c.added { Class::Added } else { Class::Removed };
                (class, format!("{} \u{2013} {}", c.from, c.to), "connection".into())
            }
            Subject::Macro(i) => {
                let Some(m) = self.set.macros.get(i as usize) else { return none };
                let class = match m.what {
                    What::Added => Class::Added,
                    What::Removed => Class::Removed,
                    What::Changed => Class::Changed,
                };
                (class, m.name.clone(), "macro definition".into())
            }
            Subject::Simulation => {
                let (a, b) = self.set.simulation.unwrap_or_default();
                (Class::Changed, "Simulation mode".into(), format!("{a} → {b}"))
            }
            Subject::Rerouted => {
                let n = self.set.counts.rerouted;
                (Class::Moved, "Wires drawn differently".into(), format!("{n} piece{}", if n == 1 { "" } else { "s" }))
            }
        }
    }

    /// The change behind a component mark, unless it is an instance of a
    /// changed macro definition.
    pub fn component_change(&self, part: &Part) -> Option<&ComponentChange> {
        match self.entries.get(part.entry as usize)?.subject {
            Subject::Component(i) => self.set.components.get(i as usize),
            _ => None,
        }
    }
}

/// Identifies an entry across comparisons of the same change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKey {
    Component(ComponentId),
    Connection([PinRef; 2]),
    Macro(MacroId),
    Simulation,
    Rerouted,
}

fn class_of(c: &ComponentChange) -> Class {
    match c.what {
        What::Added => Class::Added,
        What::Removed => Class::Removed,
        What::Changed if c.is_moved() => Class::Moved,
        What::Changed => Class::Changed,
    }
}

/// `U1 (nand)`, or `nand #4` without a label.
fn title(c: &ComponentChange) -> String {
    if c.name.starts_with('#') { format!("{} {}", c.kind, c.name) } else { format!("{} ({})", c.name, c.kind) }
}

/// `inputs 2 → 3, label none → U1`.
fn fields(c: &ComponentChange) -> String {
    let all: Vec<String> = c.fields.iter().map(|f| format!("{} {} → {}", f.name, f.before, f.after)).collect();
    all.join(", ")
}

/// The changes in visiting order, and the entry of each component and macro
/// definition.
fn entries(before: &Circuit, after: &Circuit, set: &ChangeSet) -> (Vec<Entry>, HashMap<EntryKey, u32>) {
    let bounds = |c: &Circuit, id| c.component(id).map(bw_core::Component::bounds);
    // Where each is first looked for, its area, the entry.
    let mut found: Vec<(Option<GridPos>, EntryKey, Entry)> = Vec::new();
    // Components that came or went take their connections with them.
    let whole: HashMap<ComponentId, usize> =
        set.components.iter().enumerate().filter(|(_, c)| c.what != What::Changed).map(|(i, c)| (c.id, i)).collect();
    let mut links = vec![0u32; set.components.len()];
    let mut lone = Vec::new();
    for (i, c) in set.connections.iter().enumerate() {
        match c.pins.iter().rev().find_map(|p| whole.get(&p.component)) {
            Some(&k) => links[k] += 1,
            None => lone.push((i, c)),
        }
    }
    for ((i, c), links) in set.components.iter().enumerate().zip(links) {
        let (old, new) = (bounds(before, c.id), bounds(after, c.id));
        let area = old.into_iter().chain(new).reduce(union);
        let entry = Entry { subject: Subject::Component(number(i)), area: area.map(corners), links };
        found.push((new.or(old).map(|r| r.min), EntryKey::Component(c.id), entry));
    }
    for (i, c) in lone {
        let circuit = if c.added { after } else { before };
        let at = |p: PinRef| circuit.component(p.component).and_then(|k| k.pin_pos(p.pin));
        let area = at(c.pins[0]).zip(at(c.pins[1])).map(|(a, b)| GridRect::from_points(a, b));
        let entry = Entry { subject: Subject::Connection(number(i)), area: area.map(corners), links: 0 };
        found.push((area.map(|r| r.min), EntryKey::Connection(c.pins), entry));
    }
    let first_instance = |id| {
        let is = |c: &&bw_core::Component| matches!(c.kind, ComponentKind::Macro(s) if s.def == id);
        after.components().find(is).map(bw_core::Component::bounds)
    };
    for (i, m) in set.macros.iter().enumerate() {
        let area = (m.what == What::Changed).then(|| first_instance(m.id)).flatten();
        let entry = Entry { subject: Subject::Macro(number(i)), area: area.map(corners), links: 0 };
        found.push((area.map(|r| r.min), EntryKey::Macro(m.id), entry));
    }
    // In reading order; what is not on the canvas comes last.
    found.sort_by_key(|(at, ..)| at.map_or((true, 0, 0, 0), |p| (false, p.y.div_euclid(BAND), p.x, p.y)));
    let mut out: Vec<Entry> = Vec::with_capacity(found.len() + 2);
    let mut of = HashMap::with_capacity(found.len());
    for (_, key, entry) in found {
        of.insert(key, number(out.len()));
        out.push(entry);
    }
    if set.simulation.is_some() {
        out.push(Entry { subject: Subject::Simulation, area: None, links: 0 });
    }
    let quiet = set.wires.iter().filter(|w| w.rerouted).map(|w| GridRect::from_points(w.a, w.b)).reduce(union);
    if let Some(area) = quiet {
        out.push(Entry { subject: Subject::Rerouted, area: Some(corners(area)), links: 0 });
    }
    (out, of)
}

fn parts(before: &Circuit, after: &Circuit, set: &ChangeSet, entry_of: &HashMap<EntryKey, u32>) -> Vec<Part> {
    let component = |c: &ComponentChange| {
        let (x, y) = (before.component(c.id), after.component(c.id));
        Part {
            id: c.id,
            class: class_of(c),
            old: x.map(bw_core::Component::bounds),
            new: y.map(bw_core::Component::bounds),
            edited: c.is_moved() && c.is_edited(),
            redrawn: x.zip(y).is_some_and(|(x, y)| x.kind != y.kind || x.color != y.color),
            entry: entry_of.get(&EntryKey::Component(c.id)).copied().unwrap_or(u32::MAX),
        }
    };
    set.components.iter().map(component).collect()
}

/// Instances of changed definitions look the same but are not.
fn macro_parts(after: &Circuit, set: &ChangeSet, entry_of: &HashMap<EntryKey, u32>, parts: &mut Vec<Part>) {
    let changed: HashSet<MacroId> = set.macros.iter().filter(|m| m.what == What::Changed).map(|m| m.id).collect();
    if changed.is_empty() {
        return;
    }
    let marked: HashSet<ComponentId> = parts.iter().map(|p| p.id).collect();
    for c in after.components().filter(|c| !marked.contains(&c.id)) {
        if let ComponentKind::Macro(s) = c.kind
            && changed.contains(&s.def)
        {
            let at = Some(c.bounds());
            let entry = entry_of.get(&EntryKey::Macro(s.def)).copied().unwrap_or(u32::MAX);
            parts.push(Part {
                id: c.id,
                class: Class::Changed,
                old: at,
                new: at,
                edited: false,
                redrawn: false,
                entry,
            });
        }
    }
}

fn new_dots(before: &Circuit, after: &Circuit) -> Vec<GridPos> {
    let dots =
        |c: &Circuit| -> HashSet<GridPos> { c.nodes().filter(|(_, n)| n.is_junction()).map(|(_, n)| n.pos).collect() };
    let old = dots(before);
    dots(after).into_iter().filter(|p| !old.contains(p)).take(MAX_DOTS).collect()
}

// ---- index -----------------------------------------------------------------

/// A cell of some size: column and row.
type Cell = (i64, i64);

/// Marks by where they are: each is stored once, in the cell of its top
/// left corner, among cells at least as large as itself. It can therefore
/// reach only into the next cell to the right and below.
#[derive(Default)]
struct Index {
    levels: BTreeMap<u8, HashMap<Cell, Vec<Mark>>>,
}

impl Index {
    fn insert(&mut self, r: GridRect, mark: Mark) {
        let extent = |a: i32, b: i32| (i64::from(b) - i64::from(a)).unsigned_abs();
        let size = extent(r.min.x, r.max.x).max(extent(r.min.y, r.max.y)).max(1);
        let level = u8::try_from(size.next_power_of_two().trailing_zeros()).unwrap_or(63).max(FIRST_LEVEL);
        let cell = (i64::from(r.min.x) >> level, i64::from(r.min.y) >> level);
        self.levels.entry(level).or_default().entry(cell).or_default().push(mark);
    }

    #[allow(clippy::cast_possible_truncation, reason = "a cell number; casts of huge values saturate")]
    fn visit(&self, lo: Vec2, hi: Vec2, mut f: impl FnMut(Mark) -> ControlFlow<()>) {
        for (&level, cells) in &self.levels {
            let at = |v: f32| (v.floor() as i64) >> level;
            let (x0, y0, x1, y1) = (at(lo.x) - 1, at(lo.y) - 1, at(hi.x), at(hi.y));
            let wanted = (x1 - x0 + 1).saturating_mul(y1 - y0 + 1);
            // Far out there are more cells in view than cells in use.
            if usize::try_from(wanted).is_ok_and(|n| n <= cells.len()) {
                for marks in (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| (x, y))).filter_map(|c| cells.get(&c)) {
                    for &m in marks {
                        if f(m).is_break() {
                            return;
                        }
                    }
                }
            } else {
                let inside = |c: &Cell| c.0 >= x0 && c.0 <= x1 && c.1 >= y0 && c.1 <= y1;
                for m in cells.iter().filter(|(c, _)| inside(c)).flat_map(|(_, marks)| marks) {
                    if f(*m).is_break() {
                        return;
                    }
                }
            }
        }
    }
}

// ---- groups ----------------------------------------------------------------

type Cells = HashMap<(Cell, Class), Group>;

fn join(a: &mut Group, b: &Group) {
    (a.lo, a.hi) = (a.lo.min(b.lo), a.hi.max(b.hi));
    a.parts = a.parts.saturating_add(b.parts);
    a.wires = a.wires.saturating_add(b.wires);
}

/// The groups of every level, from small cells to one that holds all.
fn groups(parts: &[Part], lines: &[Line]) -> Vec<Vec<Group>> {
    let mut cells = Cells::new();
    let mut add = |at: GridPos, g: Group| {
        let cell = (i64::from(at.x) >> FIRST_LEVEL, i64::from(at.y) >> FIRST_LEVEL);
        cells.entry((cell, g.class)).and_modify(|o| join(o, &g)).or_insert(g);
    };
    for p in parts {
        if let Some(r) = p.new.or(p.old) {
            let (lo, hi) = corners(r);
            add(r.min, Group { class: p.class, lo, hi, parts: 1, wires: 0 });
        }
    }
    for l in lines.iter().filter(|l| !l.quiet) {
        // Where its middle is: a long wire would stretch the outline.
        let mid = |a: i32, b: i32| i32::midpoint(a, b);
        let at = GridPos::new(mid(l.a.x, l.b.x), mid(l.a.y, l.b.y));
        let class = if l.added { Class::Added } else { Class::Removed };
        add(at, Group { class, lo: world(at), hi: world(at), parts: 0, wires: 1 });
    }
    let mut out = Vec::new();
    for _ in FIRST_LEVEL..=LAST_LEVEL {
        out.push(outlines(&cells));
        if cells.len() <= Class::ALL.len() {
            break;
        }
        let mut larger = Cells::new();
        for (((x, y), class), g) in cells {
            larger.entry(((x >> 1, y >> 1), class)).and_modify(|o| join(o, &g)).or_insert(g);
        }
        cells = larger;
    }
    out
}

/// Neighbouring cells become one outline if together they fill most of it;
/// otherwise each keeps its own, so that an outline does not claim a region
/// where nothing changed.
fn outlines(cells: &Cells) -> Vec<Group> {
    /// Least share of an outline's cells that must be in use.
    const FILLED: f64 = 0.6;
    let mut order: Vec<(Cell, Class)> = cells.keys().copied().collect();
    order.sort_unstable();
    let mut seen: HashSet<(Cell, Class)> = HashSet::with_capacity(cells.len());
    let mut out = Vec::new();
    for start in order {
        if !seen.insert(start) {
            continue;
        }
        let class = start.1;
        let (mut found, mut next) = (vec![start], 0);
        let (mut lo, mut hi) = (start.0, start.0);
        while let Some(&((x, y), _)) = found.get(next) {
            next += 1;
            (lo, hi) = ((lo.0.min(x), lo.1.min(y)), (hi.0.max(x), hi.1.max(y)));
            for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let near = ((x + dx, y + dy), class);
                if cells.contains_key(&near) && seen.insert(near) {
                    found.push(near);
                }
            }
        }
        #[allow(clippy::cast_precision_loss, reason = "a ratio")]
        let filled = found.len() as f64 / ((hi.0 - lo.0 + 1) as f64 * (hi.1 - lo.1 + 1) as f64);
        let groups = found.iter().filter_map(|c| cells.get(c)).copied();
        if filled >= FILLED {
            out.extend(groups.reduce(|mut a, b| {
                join(&mut a, &b);
                a
            }));
        } else {
            out.extend(groups);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::many_single_char_names, reason = "short test fixtures")]
    use super::*;
    use bw_core::{Edit, GateOp, Rotation, SwitchMode};

    const AND: ComponentKind = ComponentKind::Gate { op: GateOp::And, inputs: 2 };

    fn gate(c: &mut Circuit, x: i32, y: i32) -> ComponentId {
        c.add_component(AND, GridPos::new(x, y), Rotation::R0).expect("room")
    }

    fn pin(component: ComponentId, pin: u8) -> PinRef {
        PinRef { component, pin }
    }

    fn compare(a: &Circuit, b: &Circuit) -> Comparison {
        Comparison::build(&Arc::new(a.clone()), &Arc::new(b.clone()))
    }

    #[test]
    fn changes_are_visited_in_reading_order() {
        let mut a = Circuit::new();
        let (far, near) = (gate(&mut a, 100, 2), gate(&mut a, 10, 0));
        let below = gate(&mut a, 0, 60);
        let mut b = a.clone();
        let added = gate(&mut b, 50, 5);
        b.move_component(below, GridPos::new(3, 60)).expect("room");
        b.remove_component(near).expect("there");
        b.set_label(far, Some("U9".into())).expect("free");
        b.set_eval_mode(bw_core::EvalMode::Sequential);
        let c = compare(&a, &b);
        let keys: Vec<_> = (0..c.entries.len()).filter_map(|i| c.key(i)).collect();
        let part = EntryKey::Component;
        assert_eq!(keys, [part(near), part(added), part(far), part(below), EntryKey::Simulation]);
        assert_eq!(c.describe(2).1, "U9 (and)");
        assert_eq!(c.describe(2).2, "label none → U9");
        assert_eq!(c.parts.iter().map(|p| p.class).collect::<Vec<_>>().len(), 4);
        for p in &c.parts {
            let Subject::Component(i) = c.entries[p.entry as usize].subject else { panic!("a component") };
            assert_eq!(c.set.components[i as usize].id, p.id);
        }
    }

    #[test]
    fn connections_of_a_new_part_belong_to_it() {
        let mut a = Circuit::new();
        let on = ComponentKind::Switch { on: false, mode: SwitchMode::Toggle };
        let s = a.add_component(on, GridPos::new(0, 0), Rotation::R0).expect("room");
        let (g, h) = (gate(&mut a, 10, 0), gate(&mut a, 10, 20));
        let mut b = a.clone();
        let new = gate(&mut b, 10, 10);
        let out = pin(s, 0);
        for to in [pin(new, 0), pin(new, 1), pin(g, 0)] {
            b.connect(out, to, vec![]).expect("free");
        }
        let c = compare(&a, &b);
        let i = (0..c.entries.len()).find(|&i| c.key(i) == Some(EntryKey::Component(new))).expect("listed");
        assert_eq!(c.entries[i].links, 2);
        assert_eq!(c.entries.len(), 2, "the part and the connection between old parts");
        let lone = c.entries.iter().position(|e| matches!(e.subject, Subject::Connection(_))).expect("listed");
        assert!(c.connection_ends(lone).is_some());
        assert!(b.component(h).is_some());
    }

    #[test]
    fn marks_are_found_where_they_are() {
        let mut a = Circuit::new();
        let moved = gate(&mut a, 0, 0);
        for i in 0..50 {
            gate(&mut a, i * 10, 100);
        }
        let mut b = a.clone();
        b.move_component(moved, GridPos::new(1000, -500)).expect("room");
        let c = compare(&a, &b);
        let at = |x: f32, y: f32| c.part_at(Vec2::new(x, y)).map(|i| c.parts[i as usize].id);
        assert_eq!(at(1.0, 1.0), Some(moved), "old place");
        assert_eq!(at(1001.0, -499.0), Some(moved), "new place");
        assert_eq!(at(500.0, -250.0), None, "between them");
        assert_eq!(at(1.0, 101.0), None, "unchanged");
    }

    #[test]
    fn wires_are_hit_within_reach_and_real_changes_win() {
        let mut a = Circuit::new();
        let (g, h) = (gate(&mut a, 0, 0), gate(&mut a, 20, 0));
        let mut b = a.clone();
        b.connect(pin(g, 2), pin(h, 0), vec![]).expect("free");
        let c = compare(&a, &b);
        let l = c.lines.iter().find(|l| l.a.y == l.b.y).expect("a horizontal piece");
        let mid = (world(l.a) + world(l.b)) * 0.5;
        assert!(c.line_at(mid + Vec2::new(0.0, 0.3), 0.4).is_some());
        assert!(c.line_at(mid + Vec2::new(0.0, 30.0), 0.4).is_none());
    }

    #[test]
    fn many_marks_become_few_outlines_that_count_them() {
        let a = Circuit::new();
        let mut b = Circuit::new();
        for i in 0..400 {
            gate(&mut b, (i % 20) * 8, (i / 20) * 8);
        }
        // A second, lonely place.
        gate(&mut b, 4000, 4000);
        let c = compare(&a, &b);
        let far = c.groups_at(0.1, 48.0);
        let mut counts: Vec<u32> = far.iter().map(|g| g.parts).collect();
        counts.sort_unstable();
        assert_eq!(counts, [1, 400]);
        let block = far.iter().find(|g| g.parts == 400).expect("the block");
        assert_eq!(block.lo, Vec2::ZERO);
        // Every level counts each mark exactly once.
        for level in &c.groups {
            assert_eq!(level.iter().map(|g| g.parts).sum::<u32>(), 401);
        }
        assert_eq!(c.groups_at(1e-9, 48.0).iter().map(|g| g.parts).sum::<u32>(), 401);
        assert!(compare(&a, &a).groups_at(1.0, 48.0).is_empty());
    }

    /// Two marks far apart diagonally are not one outline around nothing.
    #[test]
    fn an_outline_does_not_claim_what_did_not_change() {
        let a = Circuit::new();
        let mut b = Circuit::new();
        for i in 0..30 {
            gate(&mut b, i * 8, i * 8);
        }
        let c = compare(&a, &b);
        assert!(c.groups[0].len() > 10, "{}", c.groups[0].len());
    }

    #[test]
    fn instances_of_a_changed_macro_are_marked() {
        let def = |x| {
            let mut d = bw_core::MacroDef::new("Box");
            gate(&mut d.body, x, 0);
            Arc::new(d)
        };
        let mut a = Circuit::new();
        let id = a.macros().free_id().expect("room");
        a.apply(&Edit::DefineMacro { id, def: def(0) }).expect("valid");
        let shape = a.macros().get(id).expect("defined").shape;
        let inst = a.add_component(ComponentKind::Macro(shape), GridPos::new(0, 0), Rotation::R0).expect("room");
        let mut b = a.clone();
        b.apply(&Edit::DefineMacro { id, def: def(6) }).expect("valid");
        let c = compare(&a, &b);
        assert_eq!(c.parts.iter().map(|p| (p.id, p.class)).collect::<Vec<_>>(), [(inst, Class::Changed)]);
        assert!(c.component_change(&c.parts[0]).is_none());
        assert_eq!(c.describe(c.parts[0].entry as usize).2, "macro definition");
        assert!(c.entries[0].area.is_some());
    }
}
