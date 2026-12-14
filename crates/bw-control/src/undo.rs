//! Taking back the AI's changes when the user has also changed something.
//!
//! Three versions are compared: before the request, after it, and now. What
//! differs between the first two is undone in the last one, unless the user
//! has since changed the same things.

use std::collections::{BTreeMap, HashMap, HashSet};

use bw_core::{Circuit, ComponentId, ComponentKind, Edit, NodeId, PinRef};
use bw_proto::ErrorInfo;

use crate::diff::wires::{Line, Nets, differing_nodes, line_of};
use crate::diff::{ChangeSet, ComponentChange, Field, PinMap, What, compare, new_pin};
use crate::error::invalid;
use crate::names::Names;
use crate::plan::{Limits, Planner};
use crate::space::body;

/// A net with more pins is not drawn again as a whole: only the pins that
/// do not belong to it are taken off.
const MAX_REDRAWN: usize = 300;
/// Reasons given in an error.
const MAX_REASONS: usize = 5;

/// How to undo only the AI's changes.
#[derive(Debug, Clone)]
pub struct Undo {
    /// What to apply to the current circuit, in order.
    pub edits: Vec<Edit>,
    /// The circuit afterwards.
    pub circuit: Circuit,
    /// `Removed 2 components and 3 connections`.
    pub summary: String,
    /// What could not be restored exactly.
    pub notes: Vec<String>,
}

/// Fields of a [`ComponentChange`] that are not part of the kind.
fn is_kind_field(f: &Field) -> bool {
    !matches!(f.name, "at" | "rot" | "label" | "color" | "text" | "style" | "contents")
}

/// Fields that are set together.
fn group(f: &Field) -> &'static str {
    match f.name {
        "style" => "text",
        _ if is_kind_field(f) => "settings",
        name => name,
    }
}

/// A net that the AI changed, in one version.
struct Net {
    pins: Vec<PinRef>,
    lines: Vec<(Line, i32, i32)>,
}

/// The lines a net draws, joined where they continue each other.
fn lines(c: &Circuit, start: NodeId) -> Vec<(Line, i32, i32)> {
    let mut all = Vec::new();
    c.visit_net(start, |_, _| {}, |s| all.extend(c.segment_ends(s).map(|(a, b)| line_of(a, b)).filter(|l| l.1 < l.2)));
    all.sort_unstable();
    let mut out: Vec<(Line, i32, i32)> = Vec::with_capacity(all.len());
    for (line, lo, hi) in all {
        match out.last_mut() {
            Some(last) if last.0 == line && lo <= last.2 => last.2 = last.2.max(hi),
            _ => out.push((line, lo, hi)),
        }
    }
    out
}

/// The nets that differ between two versions, in each of them: other pins
/// or another path, or a pin with another number.
fn changed_nets(a: &Circuit, b: &Circuit, pins: &PinMap) -> (Vec<Net>, Vec<Net>) {
    let nodes = differing_nodes(a, b, pins, true);
    let with_lines = |c: &Circuit| -> Vec<Net> {
        let nets = Nets::with(c, &nodes).pins.into_iter();
        nets.filter_map(|pins| {
            let start = c.pin_node(*pins.first()?)?;
            Some(Net { lines: lines(c, start), pins })
        })
        .collect()
    };
    let (mut old, mut new) = (with_lines(a), with_lines(b));
    // Other ids, but the same content: not a change.
    let by_pin: HashMap<PinRef, usize> =
        new.iter().enumerate().filter_map(|(i, n)| Some((*n.pins.first()?, i))).collect();
    let mut same = HashSet::new();
    old.retain(|x| {
        if x.pins.iter().any(|p| pins.contains_key(&p.component)) {
            return true;
        }
        let found = x.pins.first().and_then(|p| by_pin.get(p)).copied();
        let equal = found.filter(|&i| new.get(i).is_some_and(|y| x.pins == y.pins && x.lines == y.lines));
        equal.is_none_or(|i| !same.insert(i))
    });
    let mut i = 0;
    new.retain(|_| {
        i += 1;
        !same.contains(&(i - 1))
    });
    (old, new)
}

struct Undoer<'a> {
    before: &'a Circuit,
    after: &'a Circuit,
    current: &'a Circuit,
    /// What the AI and then the user changed.
    ai: ChangeSet,
    user: HashMap<ComponentId, ComponentChange>,
    user_pins: PinMap,
    ai_pins: PinMap,
    /// Why it is not possible.
    reasons: Vec<String>,
}

/// The edits that undo the changes from `before` to `after` in `current`,
/// keeping what was changed from `after` to `current`. Components that come
/// back get a new number, but their old label.
///
/// Cost: a few passes over the circuits, then the nets and components the AI
/// changed.
///
/// # Errors
/// The user has changed the same things; the message says which.
pub fn inverse_for(before: &Circuit, after: &Circuit, current: &Circuit) -> Result<Undo, ErrorInfo> {
    let (old, new, now) = (Names::new(before), Names::new(after), Names::new(current));
    let (ai, ai_pins) = compare(&old, &new);
    let (user_set, user_pins) = compare(&new, &now);
    let mut u = Undoer {
        before,
        after,
        current,
        ai,
        user: user_set.components.iter().map(|c| (c.id, c.clone())).collect(),
        user_pins,
        ai_pins,
        reasons: Vec::new(),
    };
    let (old_nets, new_nets) = changed_nets(before, after, &u.ai_pins);
    u.check_macros(&user_set);
    u.check_components();
    u.check_nets(&old_nets, &new_nets);
    if !u.reasons.is_empty() {
        return Err(refusal(&u.reasons));
    }
    let mut p = Planner::new(current, Limits { coordinate: i32::MAX, ..Limits::default() }, &[]);
    u.run(&mut p, &old_nets, &new_nets).map_err(|e| refusal(&[e.message]))?;
    let summary = crate::diff(current, &p.work).summary;
    Ok(Undo { edits: p.edits, circuit: p.work, summary, notes: p.notes })
}

fn refusal(reasons: &[String]) -> ErrorInfo {
    let more = reasons.len().saturating_sub(MAX_REASONS);
    let mut all = reasons.iter().take(MAX_REASONS).cloned().collect::<Vec<_>>().join("; ");
    if more > 0 {
        put!(all, "; and {more} more");
    }
    invalid(format!("the AI's changes cannot be undone on their own: {all}"))
        .with_hint("return to the state before the request instead; the later changes stay in the History")
}

impl Undoer<'_> {
    /// A pin after the request, as it is now.
    fn now(&self, p: PinRef) -> Option<PinRef> {
        new_pin(self.current, &self.user_pins, p)
    }

    fn check_macros(&mut self, user: &ChangeSet) {
        for m in &self.ai.macros {
            if m.what != What::Added {
                self.reasons.push(format!("the macro definition {} was changed", m.name));
            } else if user.macros.iter().any(|u| u.id == m.id && u.what == What::Changed) {
                self.reasons.push(format!("you changed the new macro definition {}", m.name));
            }
        }
        if self.ai.simulation.is_some() && user.simulation.is_some() {
            self.reasons.push("you also changed the simulation mode".into());
        }
    }

    fn check_components(&mut self) {
        let mut reasons = Vec::new();
        let names = Names::new(self.current);
        // Labels that become free when the AI's work is undone.
        let freed: HashSet<ComponentId> = self
            .ai
            .components
            .iter()
            .filter(|c| c.what == What::Added || c.fields.iter().any(|f| f.name == "label"))
            .map(|c| c.id)
            .collect();
        let label_taken = |id: ComponentId| {
            let label = self.before.label(id)?;
            let owner = self.current.find_label(label).filter(|o| *o != id && !freed.contains(o))?;
            Some(format!("the label {label} is now used by #{}", owner.0))
        };
        for c in &self.ai.components {
            let user = self.user.get(&c.id);
            match c.what {
                What::Added => {
                    if user.is_some_and(|u| u.what == What::Changed) {
                        reasons.push(format!("you changed {}, which the AI added", c.name));
                    }
                    let pins = self.current.component(c.id).map_or(0, |k| k.kind.pin_count());
                    for pin in (0..pins).map(|pin| PinRef { component: c.id, pin }) {
                        if self.current.pin_node(pin).is_some() && self.after.pin_node(pin).is_none() {
                            reasons.push(format!("you connected {}, which the AI added", names.pin(pin)));
                        }
                    }
                }
                What::Removed => {
                    reasons.extend(label_taken(c.id));
                    let Some(area) = self.before.component(c.id).map(body) else { continue };
                    let in_the_way = self
                        .user
                        .values()
                        .filter(|u| u.what == What::Added || u.is_moved())
                        .filter_map(|u| self.current.component(u.id))
                        .find(|k| body(k).overlaps(&area));
                    if let Some(k) = in_the_way {
                        reasons.push(format!("{} is now where {} was", names.of(k.id), c.name));
                    }
                }
                What::Changed => {
                    let Some(user) = user.filter(|u| u.what == What::Changed) else { continue };
                    let both = c.fields.iter().find(|f| user.fields.iter().any(|g| group(f) == group(g)));
                    if let Some(f) = both {
                        let what = if group(f) == "at" { "position" } else { group(f) };
                        reasons.push(format!("you also changed the {what} of {}", names.of(c.id)));
                    }
                }
            }
            if c.what == What::Changed
                && c.fields.iter().any(|f| f.name == "label")
                && self.current.component(c.id).is_some()
            {
                reasons.extend(label_taken(c.id));
            }
        }
        reasons.sort_unstable();
        reasons.dedup();
        self.reasons.append(&mut reasons);
    }

    /// Nets the AI changed must still connect the same pins.
    fn check_nets(&mut self, old: &[Net], new: &[Net]) {
        let names = Names::new(self.current);
        let mut reasons = Vec::new();
        for net in new {
            let now: Vec<PinRef> = net.pins.iter().filter_map(|&p| self.now(p)).collect();
            let all_there = now.len() == net.pins.len();
            let expected: HashSet<PinRef> = now.iter().copied().collect();
            let mut seen: HashSet<PinRef> = HashSet::new();
            let mut parts = 0;
            for &p in &now {
                if seen.contains(&p) {
                    continue;
                }
                parts += 1;
                let here = self.current.net_pins(p);
                if let Some(&extra) = here.iter().find(|q| !expected.contains(q)) {
                    reasons.push(format!("you connected {} to a net the AI changed", names.pin(extra)));
                }
                seen.extend(here);
            }
            // A deleted component may leave the rest in parts.
            if parts > 1 && all_there {
                let first = now.first().map_or_else(String::new, |&p| names.pin(p));
                reasons.push(format!("you disconnected part of the net of {first}, which the AI changed"));
            }
        }
        // Pins the AI disconnected must still be free.
        for &p in old.iter().flat_map(|n| &n.pins) {
            let Some(q) = new_pin(self.after, &self.ai_pins, p) else { continue };
            if self.after.pin_node(q).is_none()
                && let Some(now) = self.now(q)
                && self.current.pin_node(now).is_some()
            {
                reasons.push(format!("you connected {}, which the AI had disconnected", names.pin(now)));
            }
        }
        reasons.sort_unstable();
        reasons.dedup();
        self.reasons.append(&mut reasons);
    }

    fn run(&self, p: &mut Planner<'_>, old: &[Net], new: &[Net]) -> Result<(), ErrorInfo> {
        self.take_off(p, old, new)?;
        for c in self.ai.components.iter().filter(|c| c.what == What::Added) {
            if p.work.component(c.id).is_some() {
                p.apply(Edit::RemoveComponent(c.id))?;
            }
        }
        let again = self.restore_components(p)?;
        // Pins of the old version in the restored circuit.
        let restored: HashSet<ComponentId> = self
            .ai
            .components
            .iter()
            .filter(|c| c.what == What::Changed && c.fields.iter().any(is_kind_field))
            .map(|c| c.id)
            .collect();
        let map = |q: PinRef| -> Option<PinRef> {
            if let Some(&id) = again.get(&q.component) {
                return Some(PinRef { component: id, ..q });
            }
            if restored.contains(&q.component) {
                return self.current.component(q.component).map(|_| q);
            }
            self.now(q)
        };
        for net in old {
            let pins: Vec<PinRef> = net.pins.iter().filter_map(|&q| map(q)).collect();
            let place = |c: &Circuit, q: PinRef| c.component(q.component).and_then(|k| k.pin_pos(q.pin));
            let as_before = pins.len() == net.pins.len()
                && pins
                    .iter()
                    .zip(&net.pins)
                    .all(|(&n, &o)| p.work.pin_node(n).is_none() && place(&p.work, n) == place(self.before, o));
            if as_before && let Some(&first) = net.pins.first() {
                p.draw_like(self.before, first, &map);
            }
            p.join(&pins)?;
        }
        if let Some((before, _)) = self.ai.simulation
            && before != p.work.eval_mode().name()
        {
            p.apply(Edit::SetEvalMode(self.before.eval_mode()))?;
        }
        self.remove_macros(p)?;
        // Trust, but verify: these nets must now connect what they did.
        for net in old {
            let mut pins: Vec<PinRef> = net.pins.iter().filter_map(|&q| map(q)).collect();
            pins.sort_unstable();
            if let Some(&first) = pins.first()
                && pins.len() > 1
                && p.work.net_pins(first) != pins
            {
                return Err(invalid(format!("the net of {} could not be restored", p.names().pin(first))));
            }
        }
        Ok(())
    }

    /// Takes the wires off the nets the AI changed.
    fn take_off(&self, p: &mut Planner<'_>, old: &[Net], new: &[Net]) -> Result<(), ErrorInfo> {
        let mut old_net: HashMap<PinRef, usize> = HashMap::new();
        for (i, net) in old.iter().enumerate() {
            old_net.extend(net.pins.iter().filter_map(|&q| Some((new_pin(self.after, &self.ai_pins, q)?, i))));
        }
        for net in new {
            let pins: Vec<PinRef> = net.pins.iter().filter_map(|&q| self.now(q)).collect();
            if pins.len() <= MAX_REDRAWN {
                if pins.first().and_then(|&q| p.work.pin_node(q)).is_some_and(|n| lines(&p.work, n) != net.lines) {
                    let name = p.names().pin(pins[0]);
                    p.notes.push(format!("the wires of the net of {name} are drawn again"));
                }
                p.erase_net(&pins)?;
                continue;
            }
            // Keep the largest part that was one net before.
            let mut sizes: BTreeMap<usize, usize> = BTreeMap::new();
            for i in net.pins.iter().filter_map(|q| old_net.get(q)) {
                *sizes.entry(*i).or_default() += 1;
            }
            let main = sizes.iter().max_by_key(|(_, n)| **n).map(|(i, _)| *i);
            for &q in &net.pins {
                let keep = old_net.get(&q).copied() == main && !self.ai_pins.contains_key(&q.component);
                if let (false, Some(q)) = (keep, self.now(q)) {
                    p.detach(q)?;
                }
            }
        }
        Ok(())
    }

    /// Brings back removed components (their new ids are returned) and the
    /// old properties of changed ones.
    fn restore_components(&self, p: &mut Planner<'_>) -> Result<HashMap<ComponentId, ComponentId>, ErrorInfo> {
        // Labels first become free, in case they went round.
        for c in &self.ai.components {
            if c.fields.iter().any(|f| f.name == "label") && p.work.label(c.id).is_some() {
                p.apply(Edit::SetLabel(c.id, None))?;
            }
        }
        let mut again = HashMap::new();
        for c in &self.ai.components {
            let Some(old) = self.before.component(c.id) else { continue };
            let id = match c.what {
                What::Added => continue,
                What::Removed => {
                    let add = Edit::AddComponent { kind: old.kind, pos: old.pos, rotation: old.rotation };
                    let Some(id) = p.apply(add)?.component() else { continue };
                    again.insert(c.id, id);
                    id
                }
                What::Changed if p.work.component(c.id).is_none() => continue,
                What::Changed => c.id,
            };
            let new = c.what == What::Removed;
            let has = |name: &str| new || c.fields.iter().any(|f| f.name == name);
            if !new && !matches!(old.kind, ComponentKind::Text { .. }) && c.fields.iter().any(is_kind_field) {
                p.apply(Edit::SetKind(id, old.kind))?;
            }
            if !new && has("rot") {
                p.apply(Edit::SetRotation(id, old.rotation))?;
            }
            if !new && has("at") {
                p.apply(Edit::MoveComponent(id, old.pos))?;
            }
            if has("label")
                && let Some(label) = self.before.label(c.id)
            {
                p.apply(Edit::SetLabel(id, Some(label.into())))?;
            }
            if has("color") && (!new || old.color.is_some()) {
                p.apply(Edit::SetColor(id, old.color))?;
            }
            if (has("text") || has("style"))
                && let Some(note) = self.before.note(c.id)
            {
                p.apply(Edit::SetNote { id, note: note.clone() })?;
            }
            if has("contents")
                && let Some(words) = self.before.memory(c.id)
                && p.work.memory(id).is_some_and(|w| w != words)
            {
                p.apply(Edit::SetMemory { id, words: words.as_slice().into() })?;
            }
        }
        Ok(again)
    }

    /// Removes the definitions the AI added, unless they are used now.
    fn remove_macros(&self, p: &mut Planner<'_>) -> Result<(), ErrorInfo> {
        let mut left: Vec<_> = self.ai.macros.iter().filter(|m| m.what == What::Added).collect();
        // One that is used by another can go after it.
        while let Some(i) = left.iter().position(|m| {
            p.work.macros().get(m.id).is_none()
                || (p.work.instances_of(m.id).is_empty() && p.work.macros().users(m.id).is_empty())
        }) {
            let m = left.remove(i);
            if p.work.macros().get(m.id).is_some() {
                p.apply(Edit::RemoveMacro(m.id))?;
            }
        }
        for m in left {
            p.notes.push(format!("the macro definition {} stays, because it is in use", m.name));
        }
        Ok(())
    }
}
