//! What changed between two versions of a circuit.
//!
//! Components are matched by id. Wires are not: their ids are reused, and
//! one edit can split or merge segments. They are compared by content, in
//! two ways: which pins are connected, and which lines are drawn.

#![allow(clippy::many_single_char_names, reason = "the two versions a and b, and x and y in them")]

pub(crate) mod wires;

use std::collections::HashMap;

use bw_core::{Circuit, Component, ComponentId, ComponentKind, GridPos, MacroId, PinRef, pin_remap};
use bw_proto::ErrorInfo;
use serde::Serialize;

use crate::look::rect;
use crate::names::Names;
use crate::space::{Area, body};
use crate::{Answer, count, kinds};

/// Changed words of a memory that are listed.
const MAX_WORDS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Added,
    Removed,
    Changed,
}

/// One property with its old and new value, as `set`, `label`, … take it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Field {
    /// `at`, `rot`, `type`, `label`, `color`, `text`, `style`, `contents`
    /// (of a memory), or the name of a setting.
    pub name: &'static str,
    pub before: String,
    pub after: String,
}

/// A component that was added, removed, or has different properties.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComponentChange {
    pub id: ComponentId,
    pub what: What,
    /// Name after the change (before it, if removed).
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// What is different; empty if added or removed.
    pub fields: Vec<Field>,
    /// `[x, y, width, height]` of the body before and after.
    pub old_area: Option<[i64; 4]>,
    pub new_area: Option<[i64; 4]>,
}

impl ComponentChange {
    /// Is it at another place or turned?
    #[must_use]
    pub fn is_moved(&self) -> bool {
        self.fields.iter().any(|f| matches!(f.name, "at" | "rot"))
    }

    /// Is anything but its place different?
    #[must_use]
    pub fn is_edited(&self) -> bool {
        self.fields.iter().any(|f| !matches!(f.name, "at" | "rot"))
    }
}

/// Two pins (and what hangs on them) that were connected or separated. A
/// net that gains three inputs gives three of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionChange {
    pub added: bool,
    /// The driver, if the net has one.
    pub from: String,
    pub to: String,
    /// The same pins as ids: of the new circuit if added, else of the old.
    pub pins: [PinRef; 2],
    /// `[x, y, width, height]` around both pins.
    pub area: [i64; 4],
}

/// A straight line of wire that is drawn in only one of the versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WireChange {
    /// New (else it is gone).
    pub added: bool,
    /// Its net connects the same pins as before: only the path is different.
    pub rerouted: bool,
    pub a: GridPos,
    pub b: GridPos,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MacroChange {
    pub id: MacroId,
    pub what: What,
    pub name: String,
}

/// Memory contents that are different.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryChange {
    pub id: ComponentId,
    pub name: String,
    /// Number of words that changed.
    pub words: usize,
    /// The first ones: address, old and new value.
    pub first: Vec<(usize, u16, u16)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
    pub moved: usize,
    /// Components with other settings, labels, colors or contents.
    pub changed: usize,
    pub connected: usize,
    pub disconnected: usize,
    /// Lines of nets that were only drawn differently.
    pub rerouted: usize,
    pub macros: usize,
}

/// The difference between two versions, for the canvas and the chat.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChangeSet {
    /// In id order.
    pub components: Vec<ComponentChange>,
    pub connections: Vec<ConnectionChange>,
    pub wires: Vec<WireChange>,
    pub macros: Vec<MacroChange>,
    pub memories: Vec<MemoryChange>,
    /// Old and new way to simulate, if that changed.
    pub simulation: Option<(&'static str, &'static str)>,
    /// `[x, y, width, height]` around everything that changed.
    pub area: Option<[i64; 4]>,
    pub counts: Counts,
    /// `Added 6 components and 6 connections`.
    pub summary: String,
}

impl ChangeSet {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
            && self.connections.is_empty()
            && self.wires.is_empty()
            && self.macros.is_empty()
            && self.memories.is_empty()
            && self.simulation.is_none()
    }

    /// The summary and one line per change.
    #[must_use]
    pub fn answer(self) -> Answer<Self> {
        let mut text = format!("{}.\n", self.summary);
        for c in &self.components {
            let at = |a: Option<[i64; 4]>| a.map_or_else(String::new, |[x, y, ..]| format!(" at {x},{y}"));
            match c.what {
                What::Added => put!(text, "+ {} {}{}\n", c.kind, c.name, at(c.new_area)),
                What::Removed => put!(text, "- {} {}{}\n", c.kind, c.name, at(c.old_area)),
                What::Changed => {
                    let all: Vec<String> =
                        c.fields.iter().map(|f| format!("{} {} -> {}", f.name, f.before, f.after)).collect();
                    put!(text, "~ {}: {}\n", c.name, all.join(", "));
                }
            }
        }
        for c in &self.connections {
            put!(text, "{} connection {} {}\n", if c.added { '+' } else { '-' }, c.from, c.to);
        }
        for m in &self.macros {
            let sign = match m.what {
                What::Added => '+',
                What::Removed => '-',
                What::Changed => '~',
            };
            put!(text, "{sign} macro definition {}\n", kinds::shown_text(&m.name));
        }
        if let Some((a, b)) = self.simulation {
            put!(text, "~ simulation: {a} -> {b}\n");
        }
        kinds::finish(&mut text, "use `bwerk show --area`");
        Answer { text, data: self }
    }
}

/// How the pins of the components that changed their pins correspond:
/// old pin number → new pin number.
pub(crate) type PinMap = HashMap<ComponentId, Vec<Option<u8>>>;

/// The pin of the new version that an old pin became.
pub(crate) fn new_pin(new: &Circuit, map: &PinMap, p: PinRef) -> Option<PinRef> {
    let pin = match map.get(&p.component) {
        Some(pins) => pins.get(usize::from(p.pin)).copied().flatten()?,
        None => p.pin,
    };
    new.component(p.component).map(|_| PinRef { pin, ..p })
}

/// Pins are matched by name, those of a changed macro by their tag.
fn match_pins(old: &Names<'_>, new: &Names<'_>, a: &ComponentKind, b: &ComponentKind) -> Option<Vec<Option<u8>>> {
    if let (ComponentKind::Macro(s), ComponentKind::Macro(t)) = (a, b)
        && s.def == t.def
        && let (Some(d), Some(e)) = (old.table().get(s.def), new.table().get(t.def))
    {
        if d.hash == e.hash {
            return None;
        }
        let map = pin_remap(&d.def, &e.def);
        let same = map.iter().zip(0u8..).all(|(m, i)| *m == Some(i));
        return (!same || a != b).then_some(map);
    }
    if a == b
        || (a.input_count(), a.output_count()) == (b.input_count(), b.output_count())
            && kinds::word(a) == kinds::word(b)
    {
        return None;
    }
    let (before, after) = (old.pin_names(a), new.pin_names(b));
    let side = |pin: usize, k: &ComponentKind| pin < usize::from(k.input_count());
    let find = |(i, name): (usize, &String)| {
        let j = after.iter().position(|n| n == name).filter(|&j| side(i, a) == side(j, b))?;
        u8::try_from(j).ok()
    };
    Some(before.iter().enumerate().map(find).collect())
}

/// What changed from `before` to `after`.
///
/// Cost: one pass over both circuits; wires are only compared in detail
/// where they differ. `diff(x, x)` is empty.
#[must_use]
pub fn diff(before: &Circuit, after: &Circuit) -> ChangeSet {
    compare(&Names::new(before), &Names::new(after)).0
}

/// What changed inside a macro definition that both versions have.
///
/// # Errors
/// One of the versions does not have it.
pub fn diff_macro(before: &Circuit, after: &Circuit, id: MacroId) -> Result<ChangeSet, ErrorInfo> {
    let (Some(a), Some(b)) = (before.macros().def(id), after.macros().def(id)) else {
        return Err(crate::error::not_found("the macro definition is not in both versions"));
    };
    let (old, new) = (Names::inside(&a.body, before.macros()), Names::inside(&b.body, after.macros()));
    let mut set = compare(&old, &new).0;
    // The definitions themselves are compared at the top level only.
    set.macros.clear();
    set.counts.macros = 0;
    set.summary = summary(&set);
    Ok(set)
}

pub(crate) fn compare(old: &Names<'_>, new: &Names<'_>) -> (ChangeSet, PinMap) {
    let (a, b) = (old.circuit(), new.circuit());
    let mut set = ChangeSet::default();
    let pins = components(old, new, &mut set);
    (set.connections, set.wires) = wires::compare(old, new, &pins);
    if old.table().revision() != new.table().revision() {
        macros(old, new, &mut set);
    }
    if a.eval_mode() != b.eval_mode() {
        set.simulation = Some((a.eval_mode().name(), b.eval_mode().name()));
    }
    let mut area = None;
    for c in &set.components {
        for r in [c.old_area, c.new_area].into_iter().flatten() {
            area = Some(around(area, r));
        }
    }
    for w in &set.wires {
        area = Some(around(area, rect(&Area::of(w.a, w.b))));
    }
    for c in &set.connections {
        area = Some(around(area, c.area));
    }
    set.area = area;
    let n = |f: &dyn Fn(&ComponentChange) -> bool| set.components.iter().filter(|c| f(c)).count();
    set.counts = Counts {
        added: n(&|c| c.what == What::Added),
        removed: n(&|c| c.what == What::Removed),
        moved: n(&ComponentChange::is_moved),
        changed: n(&ComponentChange::is_edited),
        connected: set.connections.iter().filter(|c| c.added).count(),
        disconnected: set.connections.iter().filter(|c| !c.added).count(),
        rerouted: set.wires.iter().filter(|w| w.rerouted).count(),
        macros: set.macros.len(),
    };
    set.summary = summary(&set);
    (set, pins)
}

/// The smallest rectangle around both.
fn around(a: Option<[i64; 4]>, b: [i64; 4]) -> [i64; 4] {
    let Some(a) = a else { return b };
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    let far = |i: usize| (a[i] + a[i + 2]).max(b[i] + b[i + 2]);
    [x, y, far(0) - x, far(1) - y]
}

fn summary(set: &ChangeSet) -> String {
    let n = &set.counts;
    let list = |verb: &str, items: &[(usize, &str)]| {
        let v: Vec<String> = items.iter().filter(|(n, _)| *n > 0).map(|&(n, what)| count(n, what)).collect();
        (!v.is_empty()).then(|| format!("{verb} {}", crate::listed(&v, 9)))
    };
    let mut parts: Vec<String> = [
        list("added", &[(n.added, "component"), (n.connected, "connection")]),
        list("removed", &[(n.removed, "component"), (n.disconnected, "connection")]),
        list("moved", &[(n.moved, "component")]),
        list("changed", &[(n.changed, "component"), (n.macros, "macro definition")]),
    ]
    .into_iter()
    .flatten()
    .collect();
    if set.simulation.is_some() {
        parts.push("changed the simulation mode".into());
    }
    if parts.is_empty() && !set.wires.is_empty() {
        parts.push("rerouted wires".into());
    }
    if parts.is_empty() { "Nothing changed".into() } else { crate::plan::capitalized(&parts.join(", ")) }
}

/// Compares components and memories; returns how pins correspond.
fn components(old: &Names<'_>, new: &Names<'_>, set: &mut ChangeSet) -> PinMap {
    let (a, b) = (old.circuit(), new.circuit());
    let labels = !a.labels().eq(b.labels());
    let mut pins = PinMap::new();
    let whole = |names: &Names<'_>, c: &Component, what: What| ComponentChange {
        id: c.id,
        what,
        name: names.of(c.id),
        kind: names.word(&c.kind),
        fields: Vec::new(),
        old_area: (what == What::Removed).then(|| rect(&body(c))),
        new_area: (what == What::Added).then(|| rect(&body(c))),
    };
    let (mut xs, mut ys) = (a.components().peekable(), b.components().peekable());
    loop {
        match (xs.peek(), ys.peek()) {
            (Some(x), y) if y.is_none_or(|y| x.id < y.id) => {
                set.components.push(whole(old, x, What::Removed));
                xs.next();
            }
            (Some(x), Some(y)) if x.id == y.id => {
                if let Some(map) = match_pins(old, new, &x.kind, &y.kind) {
                    pins.insert(x.id, map);
                }
                let fields = fields(old, new, x, y, labels, set);
                if !fields.is_empty() {
                    set.components.push(ComponentChange {
                        id: y.id,
                        what: What::Changed,
                        name: new.of(y.id),
                        kind: new.word(&y.kind),
                        fields,
                        old_area: Some(rect(&body(x))),
                        new_area: Some(rect(&body(y))),
                    });
                }
                xs.next();
                ys.next();
            }
            (_, Some(y)) => {
                set.components.push(whole(new, y, What::Added));
                ys.next();
            }
            // Both at their end (`x` without `y` was removed, above).
            (_, None) => break,
        }
    }
    pins
}

/// The properties in which two versions of a component differ.
fn fields(
    old: &Names<'_>,
    new: &Names<'_>,
    x: &Component,
    y: &Component,
    labels: bool,
    set: &mut ChangeSet,
) -> Vec<Field> {
    let (a, b) = (old.circuit(), new.circuit());
    let mut out = Vec::new();
    let mut add = |name, before: String, after: String| {
        if before != after {
            out.push(Field { name, before, after });
        }
    };
    if labels {
        let label = |c: &Circuit| c.label(x.id).unwrap_or("none").to_owned();
        add("label", label(a), label(b));
    }
    if x.kind != y.kind {
        add("type", old.word(&x.kind), new.word(&y.kind));
        let (s, t) = (kinds::settings(&x.kind), kinds::settings(&y.kind));
        if kinds::word(&x.kind) == kinds::word(&y.kind) {
            for ((key, before), (_, after)) in s.into_iter().zip(t) {
                add(key, before, after);
            }
        } else {
            for (key, before) in &s {
                let after = t.iter().find(|(k, _)| k == key).map_or("none", |(_, v)| v);
                add(key, before.clone(), after.into());
            }
            for (key, after) in t.iter().filter(|(k, _)| !s.iter().any(|(o, _)| o == k)) {
                add(key, "none".into(), after.clone());
            }
        }
    }
    if x.pos != y.pos {
        let at = |p: GridPos| format!("{},{}", p.x, p.y);
        add("at", at(x.pos), at(y.pos));
    }
    if x.rotation != y.rotation {
        let rot = |c: &Component| crate::plan::degrees(c.rotation).to_string();
        add("rot", rot(x), rot(y));
    }
    if x.color != y.color {
        let color = |c: &Component| c.color.map_or("default".into(), |c| c.name().to_ascii_lowercase());
        add("color", color(x), color(y));
    }
    let (m, n) = (a.note(x.id), b.note(x.id));
    if m != n {
        let text = |n: Option<&bw_core::Note>| n.map(|n| format!("{:?}", n.text)).unwrap_or_default();
        let style = |n: Option<&bw_core::Note>| {
            n.map(|n| {
                let flags = [(n.bold, " bold"), (n.italic, " italic"), (n.overbar, " overbar")];
                flags.iter().filter(|f| f.0).fold(format!("height={}", n.height), |s, f| s + f.1)
            })
            .unwrap_or_default()
        };
        add("text", text(m), text(n));
        add("style", style(m), style(n));
    }
    if matches!(x.kind, ComponentKind::Memory { .. })
        && matches!(y.kind, ComponentKind::Memory { .. })
        && let (Some(m), Some(n)) = (a.memory(x.id), b.memory(y.id))
        && m != n
    {
        // Words only one of them has count as 0.
        let word = |v: &[u16], i: usize| v.get(i).copied().unwrap_or(0);
        let changed: Vec<(usize, u16, u16)> =
            (0..m.len().max(n.len())).map(|i| (i, word(&m, i), word(&n, i))).filter(|(_, p, q)| p != q).collect();
        if !changed.is_empty() {
            add("contents", "old".into(), format!("{} changed", count(changed.len(), "word")));
            set.memories.push(MemoryChange {
                id: y.id,
                name: new.of(y.id),
                words: changed.len(),
                first: changed.into_iter().take(MAX_WORDS).collect(),
            });
        }
    }
    out
}

fn macros(old: &Names<'_>, new: &Names<'_>, set: &mut ChangeSet) {
    let (a, b) = (old.table(), new.table());
    for (id, e) in a.iter() {
        let what = match b.get(id) {
            None => What::Removed,
            Some(f) if f.hash != e.hash => What::Changed,
            Some(_) => continue,
        };
        let name = b.get(id).map_or(&e.def.name, |f| &f.def.name).clone();
        set.macros.push(MacroChange { id, what, name });
    }
    for (id, e) in b.iter().filter(|(id, _)| a.get(*id).is_none()) {
        set.macros.push(MacroChange { id, what: What::Added, name: e.def.name.clone() });
    }
    set.macros.sort_by_key(|m| m.id);
}
