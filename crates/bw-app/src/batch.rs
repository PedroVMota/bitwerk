//! Batches of edits made on behalf of someone who is not at the canvas (an
//! AI session).
//!
//! [`BitwerkApp::apply_batch`] always changes the **root** circuit, whatever
//! is on the canvas, and needs no window: it is called from `App::logic`,
//! which also runs while the window is hidden. Afterwards everything the
//! interface remembers about the circuit (selection, a drag, a half-drawn
//! wire, the memory window, open macro levels) is checked: wire ids are
//! reused, so an old one may mean another wire now.

use std::sync::Arc;

use bw_core::{
    Circuit, CircuitError, ComponentId, ComponentKind, Edit, GridPos, NodeId, SegmentId, SwitchMode, WireEnd,
};
use bw_sim::Command;

use crate::app::BitwerkApp;
use crate::canvas::{DragState, WireDraft};
use crate::history::StateId;
use crate::journal::Origin;

/// Why a batch was not applied. Nothing has changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchError {
    /// There was nothing to apply, so there is no step to return.
    Empty,
    /// Edit number `index` (from 0) was refused.
    Refused { index: usize, error: CircuitError },
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("the batch has no edits"),
            Self::Refused { index, error } => write!(f, "edit {}: {error}", index + 1),
        }
    }
}

impl std::error::Error for BatchError {}

/// Where what the interface refers to was before a batch.
struct Before {
    circuit: Arc<Circuit>,
    selected_segment: Option<(GridPos, GridPos)>,
}

impl BitwerkApp {
    /// Is the user in the middle of something an edit would disturb:
    /// dragging, drawing a wire or a selection box? Callers of
    /// [`Self::apply_batch`] wait a moment for it to end.
    #[must_use]
    pub fn user_is_busy(&self) -> bool {
        self.drag.is_some() || self.wire_draft.is_some() || self.box_select.is_some()
    }

    /// Applies `edits` to the root circuit, in order, as exactly one history
    /// step called `label`. The caller has validated them on a clone of the
    /// circuit; the simulator recompiles once.
    ///
    /// # Errors
    /// The batch is empty or an edit was refused after all. The circuit,
    /// the simulation and the history are as before (what the user had just
    /// done is a step of its own by then).
    pub fn apply_batch(&mut self, edits: Vec<Edit>, label: &str, origin: &Origin) -> Result<StateId, BatchError> {
        if edits.is_empty() {
            return Err(BatchError::Empty);
        }
        self.history_commit();
        if origin.as_ai().is_some() {
            self.recovery_note_ai_edit();
        }
        self.remember_body_ids();
        let before = Before {
            circuit: Arc::clone(&self.circuit),
            selected_segment: self.selected_segment.and_then(|s| self.shown().segment_ends(s)),
        };
        let was_dirty = self.dirty;
        for (index, edit) in edits.iter().enumerate() {
            if let Err(error) = self.root_edit(edit) {
                tracing::error!("batch '{label}' refused at edit {}: {error}", index + 1);
                self.roll_back(before.circuit, was_dirty);
                return Err(BatchError::Refused { index, error });
            }
            self.history.note_edit(edit);
        }
        self.root_edits_done();
        // A refused batch never reaches the simulator: its flip-flops and
        // memories keep their state.
        self.sim.send(Command::EditBatch { edits, revision: self.revision });
        self.journal.record(origin, label);
        // `None` only without edits, which was ruled out above.
        let state = self.history_commit_named(label, origin.clone()).unwrap_or_else(|| self.history.current());
        if before.circuit.eval_mode() != self.circuit.eval_mode()
            && let Some(m) = &self.menu
        {
            m.sync_eval_mode(self.circuit.eval_mode());
        }
        self.drop_stale_references(&before);
        // Wakes the canvas, and `logic` for the recovery copy.
        self.egui_ctx.request_repaint();
        Ok(state)
    }

    /// Back to `circuit` after a batch failed halfway. Only the UI's side
    /// had changed.
    fn roll_back(&mut self, circuit: Arc<Circuit>, was_dirty: bool) {
        self.circuit = circuit;
        self.history.forget_pending();
        self.dirty = was_dirty;
        self.revision += 1;
        self.scene_worker.request(Arc::clone(&self.circuit), self.revision);
        self.full_build_pending = true;
        self.build_small_scene();
        if !self.levels.is_empty() {
            self.scene.set_revision(self.revision);
        }
    }

    /// Clears what refers to something that is gone or is another thing
    /// now, after the root circuit changed behind the user's back. What
    /// still means the same stays: the user may be working with it.
    fn drop_stale_references(&mut self, before: &Before) {
        self.hover_net = None;
        crate::memwin::root_changed(self);
        if !self.levels.is_empty() {
            // The canvas shows a definition: the rest refers to its body.
            if self.leave_missing_levels() || self.refresh_levels() {
                self.clear_selection();
                (self.wire_draft, self.drag, self.pressed, self.ctx_target) = (None, None, None, None);
            }
            // A level whose instance is gone goes on as a plain definition.
            for i in 0..self.levels.len() {
                let above = if i == 0 { &self.circuit } else { &self.levels[i - 1].body };
                let (def, inst) = (self.levels[i].def, self.levels[i].inst);
                if inst.is_some_and(|id| !is_instance(above, id, def)) {
                    self.levels[i].inst = None;
                    self.send_view();
                }
            }
            return;
        }
        let c = Arc::clone(&self.circuit);
        let old = &*before.circuit;
        let gone = |id: &ComponentId| c.component(*id).is_none();
        self.selection = self.selection.filter(|id| !gone(id));
        self.ctx_target = self.ctx_target.filter(|id| !gone(id));
        self.multi.retain(|id| !gone(id));
        self.selected_segment = self
            .selected_segment
            .filter(|s| before.selected_segment.is_some() && c.segment_ends(*s) == before.selected_segment);
        self.drag = self.drag.filter(|d| drag_holds(*d, old, &c));
        if self.wire_draft.as_ref().is_some_and(|d| !draft_holds(d, old, &c)) {
            self.wire_draft = None;
            self.status = "The wire being drawn was dropped: its start has changed".into();
        }
        self.pressed = self.pressed.filter(|p| {
            matches!(c.component(p.id).map(|c| c.kind), Some(ComponentKind::Switch { mode: SwitchMode::Momentary, .. }))
        });
    }
}

/// Is `id` still an instance of `def` in `c`?
fn is_instance(c: &Circuit, id: ComponentId, def: bw_core::MacroId) -> bool {
    matches!(c.component(id).map(|c| c.kind), Some(ComponentKind::Macro(s)) if s.def == def)
}

fn same_segment(id: SegmentId, old: &Circuit, new: &Circuit) -> bool {
    let ends = new.segment_ends(id);
    ends.is_some() && ends == old.segment_ends(id)
}

fn same_node(id: NodeId, old: &Circuit, new: &Circuit) -> bool {
    match (old.node(id), new.node(id)) {
        (Some(a), Some(b)) => a.pos == b.pos && a.is_free() == b.is_free(),
        _ => false,
    }
}

/// Does a drag still hold what the user grabbed, where they grabbed it?
fn drag_holds(d: DragState, old: &Circuit, new: &Circuit) -> bool {
    match d {
        DragState::Component { id, .. } => {
            let pos = new.component(id).map(|c| c.pos);
            pos.is_some() && pos == old.component(id).map(|c| c.pos)
        }
        DragState::Node { id, .. } => same_node(id, old, new),
        DragState::Segment { id, .. } => same_segment(id, old, new),
    }
}

/// Does a wire being drawn still start at the same pin, node or wire?
fn draft_holds(d: &WireDraft, old: &Circuit, new: &Circuit) -> bool {
    match d.start {
        WireEnd::Pin(p) => new.component(p.component).and_then(|c| c.pin_pos(p.pin)) == Some(d.start_pos),
        WireEnd::Node(n) => same_node(n, old, new),
        WireEnd::OnSegment(s, _) => same_segment(s, old, new),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::{Headless, led, switch};
    use bw_core::{MemoryType, PinRef, Rotation};

    fn ai() -> Origin {
        Origin::ai("s1", "Assistant", Some("r1"))
    }

    fn add(kind: ComponentKind, x: i32, y: i32) -> Edit {
        Edit::AddComponent { kind, pos: GridPos::new(x, y), rotation: Rotation::R0 }
    }

    fn pin(component: u32, pin: u8) -> WireEnd {
        WireEnd::Pin(PinRef { component: ComponentId(component), pin })
    }

    /// A switch, an LED and the wire between them, from number `n` on.
    fn lamp(n: u32, y: i32) -> Vec<Edit> {
        vec![
            add(ComponentKind::Switch { on: true, mode: SwitchMode::Toggle }, 0, y),
            add(ComponentKind::Led, 8, y),
            Edit::AddWire { from: pin(n, 0), to: pin(n + 1, 0), via: vec![] },
            Edit::SetLabel(ComponentId(n), Some(format!("A{n}").into())),
        ]
    }

    #[test]
    fn a_batch_is_one_step_and_reaches_scene_and_simulator() {
        let mut h = Headless::new();
        // An edit of the user in the same pass is a step of its own.
        h.app.edit_place(ComponentKind::Led, GridPos::new(30, 0)).expect("room");
        let rev = h.app.journal.rev();
        let state = h.app.apply_batch(lamp(1, 0), "Add a lamp", &ai()).expect("valid");
        assert_eq!((h.app.history.current(), h.app.journal.rev()), (state, rev + 1));
        assert_eq!(h.app.history.origin_of(state), Some(&ai()));
        let before = h.app.history.parent_of(state).and_then(|p| h.app.history.circuit_of(p)).expect("kept");
        assert_eq!((before.component_count(), h.app.circuit.component_count()), (1, 3));
        assert!(h.app.dirty);
        h.app.scene.validate(&h.app.circuit).expect("the scene was patched");
        // Only `logic` runs while the window is hidden; the lamp lights up.
        let start = std::time::Instant::now();
        while !h.app.sim.snapshot().net_map.pins.contains(&(ComponentId(1), 0)) {
            h.hidden_pass();
            assert!(start.elapsed().as_secs() < 20, "the simulator never got the batch");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(h.app.sim.snapshot().revision, h.app.revision);
        assert_eq!(h.app.sim.snapshot().level(0), 1);
        h.app.undo();
        assert_eq!(h.app.circuit.component_count(), 1, "one undo takes back the batch only");
        assert_eq!(h.app.apply_batch(vec![], "Nothing", &ai()), Err(BatchError::Empty));
    }

    #[test]
    fn a_refused_batch_changes_nothing() {
        let mut h = Headless::new();
        let a = switch(&mut h.app, 0);
        h.app.toggle_root_switch(a, true, SwitchMode::Toggle).expect("a switch");
        h.app.dirty = false;
        let (circuit, rev, step) = (Arc::clone(&h.app.circuit), h.app.journal.rev(), h.app.history.current());
        let mut edits = lamp(1, 5);
        edits.push(Edit::RemoveComponent(ComponentId(99)));
        let e = h.app.apply_batch(edits, "Broken", &ai()).expect_err("refused");
        assert_eq!(e.to_string(), "edit 5: ".to_string() + &CircuitError::NoSuchComponent(ComponentId(99)).to_string());
        assert!(Arc::ptr_eq(&circuit, &h.app.circuit));
        assert_eq!((h.app.journal.rev(), h.app.history.current(), h.app.dirty), (rev, step, false));
        h.settle();
        assert_eq!(h.app.history.current(), step, "no step appears later");
        h.app.scene.validate(&h.app.circuit).expect("the scene was rebuilt");
        // The next edit still agrees with the simulator.
        let state = h.app.apply_batch(lamp(1, 5), "Add a lamp", &ai()).expect("valid");
        h.until("the simulator", |app| app.sim.snapshot().net_map.pins.contains(&(ComponentId(1), 0)));
        // Undoing it keeps the switch the user had turned on.
        let before = h.app.history.parent_of(state).and_then(|p| h.app.history.circuit_of(p)).expect("kept");
        assert!(before.content_eq(&circuit));
    }

    #[test]
    fn a_batch_changes_the_root_while_the_user_is_inside_a_macro() {
        let mut h = Headless::new();
        let a = led(&mut h.app, 0);
        h.app.selection = Some(a);
        h.app.create_macro_from_selection("M");
        let inst = h.app.selection.expect("the instance");
        h.app.enter_instance(inst);
        h.settle();
        let inner = h.app.shown().components().next().expect("the LED").id;
        h.app.selection = Some(inner);
        let n = h.app.circuit.next_id().0;
        h.app.apply_batch(lamp(n, 20), "Add a lamp", &ai()).expect("valid");
        assert_eq!((h.app.circuit.component_count(), h.app.shown().component_count()), (3, 1));
        assert_eq!((h.app.selection, h.app.view_path()), (Some(inner), Some(vec![inst])));
        // The instance goes: its definition stays open, without live state.
        h.app.apply_batch(vec![Edit::RemoveComponent(inst)], "Remove M", &ai()).expect("valid");
        assert_eq!((h.app.levels.len(), h.app.view_path(), h.app.selection), (1, None, Some(inner)));
        // The definition goes: back to the root.
        let def = h.app.current_def().expect("open");
        h.app.apply_batch(vec![Edit::RemoveMacro(def)], "Remove the definition", &ai()).expect("unused");
        assert!(h.app.levels.is_empty() && h.app.selection.is_none());
        h.settle();
        h.app.scene.validate(&h.app.circuit).expect("the root scene was patched meanwhile");
    }

    #[test]
    fn a_batch_updates_an_open_definition() {
        let mut h = Headless::new();
        h.app.new_macro();
        led(&mut h.app, 0);
        let def = h.app.current_def().expect("open");
        let mut new = (**h.app.circuit.macros().def(def).expect("defined")).clone();
        new.body.apply(&add(ComponentKind::Not, 10, 0)).expect("room");
        h.app.selection = Some(ComponentId(0));
        h.app.apply_batch(vec![Edit::DefineMacro { id: def, def: Arc::new(new) }], "Edit", &ai()).expect("valid");
        assert_eq!((h.app.shown().component_count(), h.app.selection), (2, None));
        // The next edit of the user builds on it instead of overwriting it.
        led(&mut h.app, 20);
        assert_eq!(h.app.circuit.macros().def(def).map(|d| d.body.component_count()), Some(3));
    }

    #[test]
    fn stale_references_are_dropped_and_valid_ones_kept() {
        let mut h = Headless::new();
        h.app.apply_batch(lamp(0, 0), "One", &ai()).expect("valid");
        h.app.apply_batch(lamp(2, 10), "Two", &ai()).expect("valid");
        let kind = ComponentKind::memory(MemoryType::Ram);
        h.app.apply_batch(vec![add(kind, 30, 0)], "Memory", &ai()).expect("valid");
        let segment = |h: &Headless, y: i32| {
            let c = &h.app.circuit;
            c.segments().map(|(id, _)| id).find(|s| c.segment_ends(*s).is_some_and(|(a, _)| (a.y - y).abs() < 5))
        };
        let (first, second) = (segment(&h, 0).expect("wire"), segment(&h, 10).expect("wire"));
        let grab = |id| Some(DragState::Component { id, grab: glam::Vec2::ZERO, to: GridPos::new(50, 50) });
        let draft = |id: u32, h: &Headless| WireDraft {
            start: pin(id, 0),
            start_pos: h.app.circuit.component(ComponentId(id)).and_then(|c| c.pin_pos(0)).expect("a pin"),
            bends: vec![],
            vertical_first: false,
        };
        h.app.selection = Some(ComponentId(0));
        h.app.multi = [ComponentId(0), ComponentId(2)].into();
        h.app.selected_segment = Some(second);
        h.app.drag = grab(ComponentId(2));
        h.app.wire_draft = Some(draft(2, &h));
        assert!(h.app.user_is_busy());
        crate::memwin::open(&mut h.app, ComponentId(4));
        // Removing the first lamp leaves everything about the second alone.
        let first_lamp = vec![Edit::RemoveComponent(ComponentId(0)), Edit::RemoveComponent(ComponentId(1))];
        h.app.apply_batch(first_lamp, "Remove one", &ai()).expect("valid");
        assert_eq!((h.app.selection, h.app.multi.len()), (None, 1));
        assert!(h.app.drag.is_some() && h.app.wire_draft.is_some() && h.app.memory_window.is_some());
        assert_eq!(h.app.selected_segment, Some(second));
        // A new wire under an old number is not the wire that was selected.
        h.app.selected_segment = Some(second);
        let mut redraw = vec![Edit::RemoveComponent(ComponentId(2)), Edit::RemoveComponent(ComponentId(3))];
        redraw.extend(lamp(5, 40));
        redraw.extend(lamp(7, 60));
        redraw.push(Edit::RemoveComponent(ComponentId(4)));
        h.app.apply_batch(redraw, "Redraw", &ai()).expect("valid");
        assert!(
            h.app.circuit.segment(second).is_some() || h.app.circuit.segment(first).is_some(),
            "a number was reused"
        );
        assert_eq!(h.app.selected_segment, None);
        assert!(h.app.multi.is_empty() && h.app.drag.is_none() && h.app.wire_draft.is_none());
        assert!(h.app.memory_window.is_none() && !h.app.user_is_busy());
        h.pass(vec![]);
    }

    #[test]
    fn the_user_is_busy_while_dragging() {
        let mut h = Headless::new();
        let a = led(&mut h.app, 0);
        h.settle();
        let center = h.app.circuit.component(a).map(bw_core::Component::bounds).expect("placed");
        let at = GridPos::new(i32::midpoint(center.min.x, center.max.x), i32::midpoint(center.min.y, center.max.y));
        h.button(at, true);
        // The drag starts where the pointer first moves to.
        h.drag_to(at.offset(1, 0));
        h.drag_to(at.offset(7, 4));
        assert!(h.app.user_is_busy(), "{:?}", h.app.drag);
        h.button(at.offset(7, 4), false);
        assert!(!h.app.user_is_busy());
        assert_eq!(h.app.circuit.component(a).map(|c| c.pos), Some(GridPos::new(6, 4)));
        assert_eq!(h.app.journal.since(0).last().map(|c| c.text.as_str()), Some("moved LED #0"));
    }

    /// What a batch costs the UI thread on a huge circuit (the benchmark of
    /// the "never stutters" rule): `cargo test --release -p bw-app
    /// batch_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; run manually"]
    fn batch_cost() {
        let mut h = Headless::new();
        let circuit = crate::stress::generate(100_000).expect("valid");
        h.app.replace_circuit(circuit, "stress".into(), None);
        h.settle();
        let parts = h.app.circuit.component_count();
        let time = |what: &str, f: &mut dyn FnMut()| {
            let t = std::time::Instant::now();
            f();
            println!("{what}: {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
        };
        for round in 0..3 {
            let n = h.app.circuit.next_id().0;
            let edits: Vec<Edit> = (0..125).flat_map(|i| lamp(n + 2 * i, -10 - 4 * i.cast_signed())).collect();
            time("500 edits", &mut || {
                h.app.apply_batch(edits.clone(), "Lamps", &ai()).expect("valid");
            });
            time("undo", &mut || h.app.undo());
            assert_eq!(h.app.circuit.component_count(), parts, "round {round}");
        }
    }
}
