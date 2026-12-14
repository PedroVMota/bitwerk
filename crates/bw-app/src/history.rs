//! Undo / redo and the History panel.
//!
//! The history is a **tree** of states. The root is how the project looked
//! when it was opened (or created); every other node is the whole root
//! circuit right after one user action, child of the state the action was
//! made from. The cursor marks the state on the canvas: Undo goes to its
//! parent, Redo to the child last visited, and clicking a node in the panel
//! jumps straight to it. Going back and making a *different* change does not
//! discard what was there: it starts a new branch, and the old one stays in
//! the tree.
//!
//! States are `Arc<Circuit>` snapshots. The root circuit holds the macro
//! definitions too, so an edit made inside a macro is covered like any other,
//! and restoring a state needs no inverse operations: the circuit is swapped
//! in, the simulator reloads it and the scene is rebuilt (see
//! [`BitwerkApp::history_goto`]).
//!
//! What counts as one action: every model edit made within one UI pass
//! (a drag, "Delete" on a multi-selection, creating a macro, …) is merged
//! into one node, committed at the end of the pass. Typing into a memory or
//! a note is merged further: consecutive edits of the same kind within
//! [`COALESCE`] replace the last node (while it has no children) instead of
//! adding one.
//!
//! Every node records who made it ([`Origin`]). A step with a name of its own
//! ([`History::commit_named`]: multi-step actions, the batches of an AI
//! session) is always a node of its own and never merges with its
//! neighbours. Switches toggled on the canvas are not steps: they belong to
//! the state they were toggled in, and are folded into its snapshot before
//! that state is left ([`History::note_switch`]), so undoing a step never
//! flips a switch the user had set before it.
//!
//! Component numbers are never given out twice in a session, although a
//! snapshot remembers an older counter: restoring one raises it (see
//! [`BitwerkApp::history_goto`]).
//!
//! Memory is bounded: at most [`MAX_STATES`] nodes and about [`MAX_WEIGHT`]
//! components + wire segments in total. The oldest node goes first among the
//! branch tips (leaves other than the current state) and the root when it has
//! a single child, so the current state and the path to it are never dropped.
//!
//! The panel draws the tree like a commit graph: one row per node in
//! creation order, branches in lanes to the right of the trunk. Thumbnails
//! live in [`crate::thumb`].

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_core::{Circuit, ComponentId, ComponentKind, Edit, MacroId};
use egui::{Color32, Pos2, Sense, Stroke, Vec2};

use crate::app::BitwerkApp;
use crate::journal::Origin;
use crate::thumb::Thumb;

/// Most nodes kept (including the root).
const MAX_STATES: usize = 200;
/// Budget of retained (components + wire segments) summed over all nodes.
const MAX_WEIGHT: usize = 1_500_000;
/// Typing-like edits closer together than this share one node.
const COALESCE: Duration = Duration::from_secs(2);
/// Size of the thumbnail in the hover tooltip.
const PREVIEW_SIZE: Vec2 = Vec2::new(420.0, 280.0);
/// The mark beside the steps of an AI session.
const AI_COLOR: Color32 = Color32::from_rgb(170, 140, 250);
/// Colours of the branch lanes.
const LANE_COLORS: [Color32; 6] = [
    Color32::from_rgb(110, 170, 255),
    Color32::from_rgb(240, 170, 80),
    Color32::from_rgb(120, 210, 140),
    Color32::from_rgb(230, 120, 170),
    Color32::from_rgb(180, 140, 240),
    Color32::from_rgb(90, 200, 210),
];

/// Stable identifier of a history node (shown as `#id`; ids grow with time
/// and are not reused, so dropping old nodes leaves gaps).
pub type StateId = u32;

struct State {
    parent: Option<StateId>,
    /// Oldest first.
    children: Vec<StateId>,
    /// Child last visited (the Redo target).
    resume: Option<StateId>,
    label: String,
    origin: Origin,
    circuit: Arc<Circuit>,
    /// Retained size, for the memory budget.
    weight: usize,
    /// Edit kind that produced it, for merging typing-like edits.
    merge_key: Option<&'static str>,
    thumb: OnceCell<Thumb>,
}

impl State {
    fn new(parent: Option<StateId>, label: String, circuit: Arc<Circuit>, merge_key: Option<&'static str>) -> Self {
        let weight = circuit.component_count() + circuit.segment_count() + 1;
        Self {
            parent,
            children: Vec::new(),
            resume: None,
            label,
            origin: Origin::User,
            circuit,
            weight,
            merge_key,
            thumb: OnceCell::new(),
        }
    }
}

/// Edit made in the current UI pass, committed at its end.
struct Pending {
    label: String,
    count: u32,
    merge_key: Option<&'static str>,
}

/// The undo / redo tree.
pub struct History {
    nodes: BTreeMap<StateId, State>,
    cursor: StateId,
    next_id: StateId,
    pending: Option<Pending>,
    committed_at: Instant,
    /// Switches were toggled since the current state was recorded.
    switched: bool,
    /// The panel is shown.
    pub open: bool,
    /// Scroll the panel to the current node on the next frame.
    scroll_to_cursor: bool,
}

/// Wording and merge behaviour of an edit in the entry list.
fn describe(edit: &Edit) -> (&'static str, Option<&'static str>) {
    match edit {
        Edit::AddComponent { .. } => ("Add component", None),
        Edit::RemoveComponent(_) => ("Delete component", None),
        Edit::MoveComponent(..) => ("Move component", None),
        Edit::SetRotation(..) => ("Rotate component", None),
        Edit::SetKind(..) => ("Change component", None),
        Edit::AddWire { .. } => ("Draw wire", None),
        Edit::RemoveSegment(_) => ("Delete wire", None),
        Edit::MoveNode(..) => ("Move wire junction", None),
        Edit::DragSegment(..) => ("Drag wire", None),
        Edit::SetMemoryWord { .. } | Edit::SetMemory { .. } => ("Edit memory contents", Some("memory")),
        Edit::DefineMacro { .. } => ("Edit macro definition", None),
        Edit::RemoveMacro(_) => ("Remove macro definition", None),
        Edit::SetColor(..) => ("Change colour", Some("colour")),
        Edit::SetNote { .. } => ("Edit note", Some("note")),
        Edit::SetEvalMode(_) => ("Change simulation mode", None),
        // Applied when the typing is done: every one is a step.
        Edit::SetLabel(..) => ("Change label", None),
    }
}

impl History {
    /// A history whose only state is `circuit`.
    #[must_use]
    pub fn new(circuit: Arc<Circuit>) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(0, State::new(None, "Initial state".into(), circuit, None));
        Self {
            nodes,
            cursor: 0,
            next_id: 1,
            pending: None,
            committed_at: Instant::now(),
            switched: false,
            open: false,
            scroll_to_cursor: false,
        }
    }

    /// Starts over from `circuit` (a project was opened, created or
    /// imported).
    pub fn reset(&mut self, circuit: Arc<Circuit>, label: &str) {
        self.nodes.clear();
        self.nodes.insert(0, State::new(None, label.into(), circuit, None));
        self.cursor = 0;
        self.next_id = 1;
        self.pending = None;
        self.switched = false;
        self.scroll_to_cursor = true;
    }

    fn node(&self, id: StateId) -> &State {
        // Every id held by `cursor`, `parent` and `children` is in the map.
        &self.nodes[&id]
    }

    /// State Undo goes to.
    #[must_use]
    fn undo_target(&self) -> Option<StateId> {
        self.node(self.cursor).parent
    }

    /// State Redo goes to: the child last visited, else the newest.
    #[must_use]
    fn redo_target(&self) -> Option<StateId> {
        let n = self.node(self.cursor);
        n.resume.filter(|r| n.children.contains(r)).or_else(|| n.children.last().copied())
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.undo_target().is_some() || self.pending.is_some()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.pending.is_none() && self.redo_target().is_some()
    }

    /// An edit was applied. `edit` is the one to describe: for an edit inside
    /// a macro the edit of its body, so that the step reads "Move component"
    /// rather than "Edit macro definition".
    pub(crate) fn note_edit(&mut self, edit: &Edit) {
        let (label, key) = describe(edit);
        match &mut self.pending {
            Some(p) => {
                p.count += 1;
                if p.merge_key != key {
                    p.merge_key = None;
                }
            }
            None => self.pending = Some(Pending { label: label.to_string(), count: 1, merge_key: key }),
        }
    }

    /// A switch was toggled on the canvas: part of the current state, not a
    /// step.
    pub(crate) fn note_switch(&mut self) {
        self.switched = true;
    }

    /// Folds toggled switches into the snapshot of the current state.
    /// `circuit` must not have any other change: call it right before an edit
    /// is applied or another state is restored.
    pub(crate) fn absorb_switches(&mut self, circuit: &Arc<Circuit>) {
        if self.pending.is_none()
            && std::mem::take(&mut self.switched)
            && let Some(n) = self.nodes.get_mut(&self.cursor)
        {
            n.circuit = Arc::clone(circuit);
            n.thumb = OnceCell::new();
        }
    }

    /// The edits noted since the last commit were taken back.
    pub(crate) fn forget_pending(&mut self) {
        self.pending = None;
    }

    /// Closes the current action: the circuit as it is now becomes a new
    /// child of the current state (a new branch if that state already has
    /// children). Called at the end of every UI pass.
    pub fn commit(&mut self, circuit: &Arc<Circuit>) {
        let Some(p) = self.pending.take() else { return };
        let label = if p.count > 1 { format!("{} (×{})", p.label, p.count) } else { p.label };
        let merge = p.merge_key.is_some_and(|k| {
            let n = self.node(self.cursor);
            n.parent.is_some()
                && n.children.is_empty()
                && n.merge_key == Some(k)
                && self.committed_at.elapsed() < COALESCE
        });
        if merge {
            let parent = self.node(self.cursor).parent;
            self.nodes.insert(self.cursor, State::new(parent, label, Arc::clone(circuit), p.merge_key));
            self.committed();
        } else {
            self.push(label, Origin::User, circuit, p.merge_key);
        }
    }

    /// Closes the current action as one step called `label`, made by
    /// `origin`, and returns its state. The name is used for exactly that
    /// step: without edits to close there is no step (`None`) and the name is
    /// forgotten. The step never merges with the one before or after it; to
    /// keep earlier edits out of it, [`Self::commit`] them first.
    pub fn commit_named(&mut self, circuit: &Arc<Circuit>, label: &str, origin: Origin) -> Option<StateId> {
        self.pending.take()?;
        Some(self.push(label.to_string(), origin, circuit, None))
    }

    /// Adds a child of the current state and goes there.
    fn push(
        &mut self,
        label: String,
        origin: Origin,
        circuit: &Arc<Circuit>,
        merge_key: Option<&'static str>,
    ) -> StateId {
        let (id, cur) = (self.next_id, self.cursor);
        self.next_id += 1;
        self.nodes.insert(id, State { origin, ..State::new(Some(cur), label, Arc::clone(circuit), merge_key) });
        if let Some(parent) = self.nodes.get_mut(&cur) {
            parent.children.push(id);
            parent.resume = Some(id);
        }
        self.cursor = id;
        self.committed();
        id
    }

    fn committed(&mut self) {
        // Any switch toggled meanwhile is in the snapshot just taken.
        self.switched = false;
        self.committed_at = Instant::now();
        self.scroll_to_cursor = true;
        self.trim();
    }

    /// Makes `id` the current state and remembers the path to it, so Redo
    /// from any ancestor follows it. Returns its circuit (`None`: unknown or
    /// already current).
    fn go(&mut self, id: StateId) -> Option<Arc<Circuit>> {
        if id == self.cursor || !self.nodes.contains_key(&id) {
            return None;
        }
        self.cursor = id;
        self.scroll_to_cursor = true;
        let mut c = id;
        while let Some(p) = self.node(c).parent {
            if let Some(n) = self.nodes.get_mut(&p) {
                n.resume = Some(c);
            }
            c = p;
        }
        Some(Arc::clone(&self.node(id).circuit))
    }

    /// Drops nodes while over the node or memory budget (see the module
    /// docs for the order).
    fn trim(&mut self) {
        let mut gone = Vec::new();
        loop {
            let weight: usize = self.nodes.values().map(|n| n.weight).sum();
            if self.nodes.len() <= MAX_STATES && weight <= MAX_WEIGHT {
                break;
            }
            let victim = self
                .nodes
                .iter()
                .filter(|(id, n)| {
                    **id != self.cursor && (n.children.is_empty() || (n.parent.is_none() && n.children.len() == 1))
                })
                .map(|(id, _)| *id)
                .next();
            let Some(id) = victim else { break };
            if let Some(n) = self.remove(id) {
                gone.push(n);
            }
        }
        // Freeing big circuits can take a while: not on the UI thread.
        if gone.iter().map(|s| s.weight).sum::<usize>() > 20_000 {
            let _ = std::thread::Builder::new().name("bw-history-drop".into()).spawn(move || drop(gone));
        }
    }

    /// Removes a leaf or a root with one child (which becomes the root).
    fn remove(&mut self, id: StateId) -> Option<State> {
        let node = self.nodes.remove(&id)?;
        match node.parent {
            Some(p) => {
                if let Some(parent) = self.nodes.get_mut(&p) {
                    parent.children.retain(|c| *c != id);
                    if parent.resume == Some(id) {
                        parent.resume = None;
                    }
                }
            }
            None => {
                for c in &node.children {
                    if let Some(child) = self.nodes.get_mut(c) {
                        child.parent = None;
                    }
                }
            }
        }
        Some(node)
    }

    /// Ancestors of the current state and the state itself.
    fn active_path(&self) -> HashSet<StateId> {
        let mut set = HashSet::new();
        let mut c = Some(self.cursor);
        while let Some(id) = c {
            set.insert(id);
            c = self.node(id).parent;
        }
        set
    }

    /// Rows (one per node, oldest first) and the number of lanes. The oldest
    /// child continues its parent's lane; later children start new lanes
    /// to the right, in the lowest lane that is free from the parent's row to
    /// the end of the new chain.
    fn layout(&self) -> (Vec<Row>, usize) {
        let ids: Vec<StateId> = self.nodes.keys().copied().collect();
        let row_of: HashMap<StateId, usize> = ids.iter().enumerate().map(|(r, id)| (*id, r)).collect();
        // Last row of the chain that starts at each row (oldest children).
        let mut chain_end = vec![0; ids.len()];
        for r in (0..ids.len()).rev() {
            chain_end[r] = self.node(ids[r]).children.first().map_or(r, |c| chain_end[row_of[c]]);
        }
        let mut busy_until: Vec<usize> = Vec::new();
        let mut rows: Vec<Row> = Vec::with_capacity(ids.len());
        for (r, id) in ids.iter().enumerate() {
            let n = self.node(*id);
            let parent = n.parent.map(|p| row_of[&p]);
            let inherits = n.parent.is_some_and(|p| self.node(p).children.first() == Some(id));
            let lane = if let (true, Some(pr)) = (inherits, parent) {
                rows[pr].lane
            } else {
                let from = parent.unwrap_or(r);
                let free = busy_until.iter().position(|b| *b < from);
                let lane = free.unwrap_or(busy_until.len());
                if lane == busy_until.len() {
                    busy_until.push(0);
                }
                busy_until[lane] = chain_end[r];
                lane
            };
            rows.push(Row { id: *id, lane, parent });
        }
        (rows, busy_until.len().max(1))
    }
}

impl History {
    /// State on the canvas.
    #[must_use]
    pub fn current(&self) -> StateId {
        self.cursor
    }

    /// The circuit of a state (`None`: dropped to save memory, or never
    /// existed). State numbers start again when another project is opened.
    #[must_use]
    pub fn circuit_of(&self, id: StateId) -> Option<Arc<Circuit>> {
        self.nodes.get(&id).map(|n| Arc::clone(&n.circuit))
    }

    /// Name of the step that led to a state.
    #[must_use]
    pub fn label_of(&self, id: StateId) -> Option<&str> {
        self.nodes.get(&id).map(|n| n.label.as_str())
    }

    /// Who made a state.
    #[must_use]
    pub fn origin_of(&self, id: StateId) -> Option<&Origin> {
        self.nodes.get(&id).map(|n| &n.origin)
    }

    /// The state a step was made from.
    #[must_use]
    pub fn parent_of(&self, id: StateId) -> Option<StateId> {
        self.nodes.get(&id).and_then(|n| n.parent)
    }
}

/// One row of the history graph.
struct Row {
    id: StateId,
    lane: usize,
    parent: Option<usize>,
}

impl BitwerkApp {
    /// Undo the last action.
    pub fn undo(&mut self) {
        self.undo_as(&Origin::User);
    }

    /// Undo the last action on behalf of `origin` (only the change log tells
    /// the difference). Returns whether there was one.
    pub fn undo_as(&mut self, origin: &Origin) -> bool {
        self.history_commit();
        let Some(to) = self.history.undo_target() else {
            self.status = "Nothing to undo".into();
            return false;
        };
        let what = self.history.node(self.history.cursor).label.clone();
        self.restore(to, origin, &format!("undid '{what}'"));
        self.status = format!("Undid: {what}");
        true
    }

    /// Redo the action that was undone.
    pub fn redo(&mut self) {
        self.history_commit();
        if let Some(to) = self.history.redo_target() {
            let what = self.history.node(to).label.clone();
            self.restore(to, &Origin::User, &format!("redid '{what}'"));
            self.status = format!("Redid: {what}");
        } else {
            self.status = "Nothing to redo".into();
        }
    }

    /// Commits the edits of this UI pass as one history entry.
    pub fn history_commit(&mut self) {
        self.journal.close();
        self.history.commit(&self.circuit);
    }

    /// Commits the edits made since the last commit as one step called
    /// `label` (see [`History::commit_named`]).
    pub fn history_commit_named(&mut self, label: &str, origin: Origin) -> Option<StateId> {
        self.journal.close();
        self.history.commit_named(&self.circuit, label, origin)
    }

    /// Makes state `id` the current circuit, on behalf of `origin`. Returns
    /// `false` if it is the current one already, or is gone.
    pub fn history_goto(&mut self, id: StateId, origin: &Origin) -> bool {
        self.history_commit();
        let Some(what) = self.history.nodes.get(&id).map(|n| n.label.clone()) else { return false };
        self.restore(id, origin, &format!("went to step #{id} '{what}'"))
    }

    /// Makes state `id` the current circuit; `log` is the entry in the
    /// change log.
    ///
    /// The state replaces the root circuit wholesale: the simulator reloads
    /// it (run state is kept, flip-flop state restarts) and the scene is
    /// rebuilt. Macro levels that were open are re-entered as far as their
    /// definitions and instances still exist. Component numbers given out
    /// since the state was recorded stay used, in the root and in every macro
    /// body.
    fn restore(&mut self, id: StateId, origin: &Origin, log: &str) -> bool {
        self.history.absorb_switches(&self.circuit);
        let Some(target) = self.history.go(id) else { return false };
        let next = self.circuit.next_id();
        self.remember_body_ids();
        let was_inside: Vec<(MacroId, Option<ComponentId>)> = self.levels.iter().map(|l| (l.def, l.inst)).collect();
        let level_camera = self.camera;

        self.drop_levels();
        self.circuit = target;
        // Before the simulator is given the circuit: both copies must number
        // new components alike.
        if self.circuit.next_id() < next {
            self.circuit_mut().reserve_ids(next);
        }
        self.multi.clear();
        self.clear_selection();
        self.macro_draft = None;
        self.pressed = None;
        self.wire_draft = None;
        self.drag = None;
        self.hover_net = None;
        crate::memwin::close(self);
        if let Some(m) = &self.menu {
            m.sync_eval_mode(self.circuit.eval_mode());
        }
        self.dirty = true;
        self.journal.record(origin, log);
        self.commit_full();
        self.build_small_scene();

        let mut reentered = false;
        for (def, inst) in was_inside {
            let as_instance = inst.filter(
                |i| matches!(self.shown().component(*i).map(|c| c.kind), Some(ComponentKind::Macro(s)) if s.def == def),
            );
            if let Some(i) = as_instance {
                self.enter_instance(i);
            } else if self.circuit.macros().def(def).is_some() && self.levels.is_empty() {
                self.enter_def(def);
            } else {
                break;
            }
            reentered = true;
        }
        if reentered {
            self.camera = level_camera;
            self.fit_pending = false;
        }
        true
    }

    /// The History panel: the tree of states drawn like a commit graph, one
    /// row per state (`#3  Move component`). Hovering a row previews the
    /// circuit as it was then; clicking it goes there.
    #[allow(clippy::too_many_lines, reason = "one egui panel: header, graph edges, rows")]
    pub fn history_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("History");
        ui.horizontal(|ui| {
            if ui.add_enabled(self.history.can_undo(), egui::Button::new("Undo")).clicked() {
                self.undo();
            }
            if ui.add_enabled(self.history.can_redo(), egui::Button::new("Redo")).clicked() {
                self.redo();
            }
        });
        let n = self.history.nodes.len();
        let branches = self.history.nodes.values().filter(|s| s.children.is_empty()).count();
        ui.label(format!(
            "{} step{} · {branches} branch{} · at #{}",
            n - 1,
            if n == 2 { "" } else { "s" },
            if branches == 1 { "" } else { "es" },
            self.history.cursor
        ));
        ui.separator();

        let (rows, lanes) = self.history.layout();
        let active = self.history.active_path();
        let cursor = self.history.cursor;
        let (dark, style) = (ui.visuals().dark_mode, self.style);
        let row_h = ui.spacing().interact_size.y;
        ui.spacing_mut().item_spacing.y = 0.0;
        let pad = 8.0;
        #[allow(clippy::cast_precision_loss, reason = "a handful of lanes")]
        let lane_w = ((ui.available_width() * 0.5 - 2.0 * pad) / lanes as f32).clamp(6.0, 14.0);
        #[allow(clippy::cast_precision_loss, reason = "a handful of lanes")]
        let graph_w = lanes as f32 * lane_w + 2.0 * pad;

        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if std::mem::take(&mut self.history.scroll_to_cursor) {
            // Rows outside the viewport are not built, so scroll by offset.
            let at = rows.iter().position(|r| r.id == cursor).unwrap_or(0);
            #[allow(clippy::cast_precision_loss, reason = "a few hundred rows at most")]
            let y = at as f32 * row_h - ui.available_height() * 0.5;
            area = area.vertical_scroll_offset(y.max(0.0));
        }
        let mut jump = None;
        area.show_rows(ui, row_h, rows.len(), |ui, visible| {
            let top = ui.cursor().top();
            let left = ui.cursor().left();
            let width = ui.available_width();
            #[allow(clippy::cast_precision_loss, reason = "a few hundred rows at most")]
            let y_of = |r: usize| top + (r as f32 - visible.start as f32 + 0.5) * row_h;
            #[allow(clippy::cast_precision_loss, reason = "a handful of lanes")]
            let x_of = |lane: usize| left + pad + (lane as f32 + 0.5) * lane_w;
            let lane_color = |lane: usize| LANE_COLORS[lane % LANE_COLORS.len()];
            let painter = ui.painter().clone();
            // Edges first (dots go on top): from each node up to its parent.
            for (r, row) in rows.iter().enumerate() {
                let Some(pr) = row.parent else { continue };
                if r < visible.start || pr >= visible.end {
                    continue;
                }
                let on_path = active.contains(&row.id);
                let color = if on_path { lane_color(row.lane) } else { lane_color(row.lane).gamma_multiply(0.45) };
                let stroke = Stroke::new(if on_path { 2.0 } else { 1.3 }, color);
                let (xp, xc) = (x_of(rows[pr].lane), x_of(row.lane));
                painter.line_segment([Pos2::new(xp, y_of(pr)), Pos2::new(xc, y_of(pr))], stroke);
                painter.line_segment([Pos2::new(xc, y_of(pr)), Pos2::new(xc, y_of(r))], stroke);
            }
            for r in visible {
                let row = &rows[r];
                let state = self.history.node(row.id);
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
                let on_path = active.contains(&row.id);
                if row.id == cursor {
                    painter.rect_filled(rect, 3.0, ui.visuals().selection.bg_fill);
                } else if resp.hovered() {
                    painter.rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                let center = Pos2::new(x_of(row.lane), rect.center().y);
                let dot = lane_color(row.lane);
                if row.id == cursor {
                    painter.circle_filled(center, 5.5, ui.visuals().strong_text_color());
                    painter.circle_stroke(center, 5.5, Stroke::new(2.0, dot));
                } else {
                    painter.circle_filled(center, 4.0, if on_path { dot } else { dot.gamma_multiply(0.5) });
                }
                let text_color = if on_path { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
                let galley = painter.layout_no_wrap(
                    format!("#{}  {}", row.id, state.label),
                    egui::FontId::proportional(13.0),
                    text_color,
                );
                let clipped = painter.with_clip_rect(rect);
                let mut x = left + graph_w + 4.0;
                if state.origin.as_ai().is_some() {
                    x += ai_mark(&clipped, Pos2::new(x, rect.center().y), on_path) + 5.0;
                }
                clipped.galley(Pos2::new(x, rect.center().y - galley.size().y * 0.5), galley, text_color);
                resp.clone().on_hover_ui(|ui| {
                    ui.label(format!("#{}  {}", row.id, state.label));
                    if let Some(ai) = state.origin.as_ai() {
                        ui.colored_label(AI_COLOR, format!("Made by {}", ai.name));
                    }
                    let (rect, _) = ui.allocate_exact_size(PREVIEW_SIZE, Sense::hover());
                    let thumb = state.thumb.get_or_init(|| Thumb::build(&state.circuit));
                    thumb.paint(ui.painter(), rect, style, dark);
                });
                if resp.clicked() {
                    jump = Some(row.id);
                }
            }
        });
        if let Some(id) = jump
            && self.history_goto(id, &Origin::User)
        {
            self.status = format!("Went to #{id}: {}", self.history.node(id).label);
        }
    }
}

/// Draws the small "AI" badge with its left edge at `at`; returns its width.
fn ai_mark(painter: &egui::Painter, at: Pos2, strong: bool) -> f32 {
    let color = if strong { AI_COLOR } else { AI_COLOR.gamma_multiply(0.5) };
    let galley = painter.layout_no_wrap("AI".into(), egui::FontId::proportional(9.0), color);
    let size = galley.size() + Vec2::new(6.0, 2.0);
    let rect = egui::Rect::from_min_size(Pos2::new(at.x, at.y - size.y * 0.5), size);
    painter.rect_stroke(rect, 3.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    painter.galley(rect.center() - galley.size() * 0.5, galley, color);
    size.x
}

#[cfg(test)]
mod tests {
    #![allow(clippy::many_single_char_names, reason = "short test fixtures")]
    use super::*;
    use crate::headless::{Headless, led, switch};
    use bw_core::{GridPos, Rotation};

    fn add(c: &mut Arc<Circuit>, h: &mut History, x: i32) {
        let e = Edit::AddComponent {
            kind: ComponentKind::Switch { on: false, mode: bw_core::SwitchMode::Toggle },
            pos: GridPos::new(x, 0),
            rotation: Rotation::R0,
        };
        Arc::make_mut(c).apply(&e).expect("edit applies");
        h.note_edit(&e);
    }

    /// One committed action adding a component at `x`.
    fn step(c: &mut Arc<Circuit>, h: &mut History, x: i32) -> StateId {
        add(c, h, x);
        h.commit(c);
        h.cursor
    }

    fn undo(c: &mut Arc<Circuit>, h: &mut History) {
        let to = h.undo_target().expect("can undo");
        *c = h.go(to).expect("moves");
    }

    #[test]
    fn undo_redo_walk_the_chain() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        assert!(!h.can_undo() && !h.can_redo());
        let a = step(&mut c, &mut h, 0);
        let b = step(&mut c, &mut h, 10);
        assert_eq!((a, b, h.nodes.len()), (1, 2, 3));
        assert!(h.can_undo() && !h.can_redo());
        undo(&mut c, &mut h);
        assert_eq!(c.component_count(), 1);
        assert_eq!(h.redo_target(), Some(b));
        undo(&mut c, &mut h);
        assert_eq!((c.component_count(), h.cursor, h.undo_target()), (0, 0, None));
    }

    #[test]
    fn a_change_after_going_back_starts_a_branch_and_keeps_the_old_one() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        let a = step(&mut c, &mut h, 0);
        let b = step(&mut c, &mut h, 10);
        undo(&mut c, &mut h);
        let d = step(&mut c, &mut h, 20);
        // Both branches hang off `a`; nothing was discarded.
        assert_eq!(h.node(a).children, vec![b, d]);
        assert_eq!(h.nodes.len(), 4);
        assert_eq!(h.node(b).circuit.component_count(), 2);
        // Redo from `a` follows the branch last visited; jumping to the old
        // branch and back up makes it the default again.
        h.go(a);
        assert_eq!(h.redo_target(), Some(d));
        c = h.go(b).expect("old branch is reachable");
        assert_eq!(c.component_count(), 2);
        h.go(a);
        assert_eq!(h.redo_target(), Some(b));
    }

    #[test]
    fn graph_layout_puts_branches_in_their_own_lanes() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        let a = step(&mut c, &mut h, 0);
        let b = step(&mut c, &mut h, 10);
        undo(&mut c, &mut h);
        let d = step(&mut c, &mut h, 20);
        let e = step(&mut c, &mut h, 30);
        let (rows, lanes) = h.layout();
        let lane = |id| rows.iter().find(|r| r.id == id).expect("row").lane;
        assert_eq!(lanes, 2);
        assert_eq!([lane(0), lane(a), lane(b)], [0, 0, 0], "the first line stays on the trunk");
        assert_eq!([lane(d), lane(e)], [1, 1], "the new branch moves right");
        assert_eq!(rows[usize::try_from(d).expect("small")].parent, Some(1));
    }

    #[test]
    fn several_edits_in_one_pass_are_one_node() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        add(&mut c, &mut h, 0);
        add(&mut c, &mut h, 10);
        add(&mut c, &mut h, 20);
        h.commit(&c);
        assert_eq!(h.nodes.len(), 2);
        assert_eq!(h.node(1).label, "Add component (×3)");
    }

    #[test]
    fn budget_drops_old_nodes_but_never_the_current_path() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        const { assert!(MAX_STATES < 220) };
        for i in 0..220 {
            step(&mut c, &mut h, i * 10);
        }
        assert_eq!(h.nodes.len(), MAX_STATES);
        assert_eq!(h.node(h.cursor).circuit.component_count(), 220);
        // The oldest went first and the next one became the root.
        let root = h.nodes.iter().find(|(_, n)| n.parent.is_none()).map(|(id, _)| *id).expect("a root");
        assert_eq!(usize::try_from(root).expect("small"), 220 - MAX_STATES + 1);
    }

    #[test]
    fn budget_prefers_old_branch_tips_over_the_trunk() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        step(&mut c, &mut h, 0);
        let b = step(&mut c, &mut h, 10);
        undo(&mut c, &mut h);
        for i in 0..MAX_STATES {
            step(&mut c, &mut h, 100 + i32::try_from(i).expect("small") * 10);
        }
        assert!(!h.nodes.contains_key(&b), "the abandoned tip was dropped first");
        assert!(h.nodes.len() <= MAX_STATES);
        assert!(h.nodes.contains_key(&h.cursor));
    }

    fn memory_edit(h: &mut History, c: &Arc<Circuit>) -> StateId {
        h.note_edit(&Edit::SetMemoryWord { id: ComponentId(0), addr: 0, value: 1 });
        h.commit(c);
        h.cursor
    }

    #[test]
    fn a_name_is_used_once_and_only_for_its_own_step() {
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        // Nothing to name: no step, and the name does not wait for one.
        assert_eq!(h.commit_named(&c, "Create macro", Origin::User), None);
        let a = step(&mut c, &mut h, 0);
        assert_eq!(h.node(a).label, "Add component");
        add(&mut c, &mut h, 10);
        add(&mut c, &mut h, 20);
        let ai = Origin::ai("s1", "Assistant", Some("r1"));
        let b = h.commit_named(&c, "Add carry", ai.clone()).expect("a step");
        assert_eq!((h.current(), h.node(b).label.as_str(), h.origin_of(b)), (b, "Add carry", Some(&ai)));
        assert_eq!(h.circuit_of(b).expect("kept").component_count(), 3);
        assert_eq!(h.circuit_of(h.parent_of(b).expect("parent")).expect("kept").component_count(), 1);
        let d = step(&mut c, &mut h, 30);
        assert_eq!((h.node(d).label.as_str(), h.origin_of(d)), ("Add component", Some(&Origin::User)));
        assert!(h.circuit_of(99).is_none());
    }

    #[test]
    fn a_named_step_never_merges_with_its_neighbours() {
        let c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        let first = memory_edit(&mut h, &c);
        assert_eq!(memory_edit(&mut h, &c), first, "typing merges");
        h.note_edit(&Edit::SetMemoryWord { id: ComponentId(0), addr: 1, value: 2 });
        let named = h.commit_named(&c, "Fill memory", Origin::ai("s", "Assistant", None)).expect("a step");
        assert_ne!(named, first);
        let after = memory_edit(&mut h, &c);
        assert_ne!(after, named);
        assert_eq!(memory_edit(&mut h, &c), after);
        assert_eq!(h.node(named).label, "Fill memory");
    }

    #[test]
    fn switches_belong_to_the_state_they_were_toggled_in() {
        let on =
            |c: &Circuit| matches!(c.components().next().map(|c| c.kind), Some(ComponentKind::Switch { on, .. }) if on);
        let mut c = Arc::new(Circuit::new());
        let mut h = History::new(Arc::clone(&c));
        let a = step(&mut c, &mut h, 0);
        let kind = ComponentKind::Switch { on: true, mode: bw_core::SwitchMode::Toggle };
        Arc::make_mut(&mut c).set_kind(ComponentId(0), kind).expect("a switch");
        h.note_switch();
        assert!(!on(&h.circuit_of(a).expect("kept")));
        h.absorb_switches(&c);
        let b = step(&mut c, &mut h, 10);
        assert!(on(&h.circuit_of(a).expect("kept")), "undoing `b` leaves the switch on");
        assert!(on(&h.circuit_of(b).expect("kept")));
    }

    /// The simulator numbers the components of its own copy: its outputs
    /// show whether it agrees.
    fn sim_knows(h: &mut Headless, id: ComponentId) {
        h.until("the simulator", move |app| app.sim.snapshot().net_map.pins.contains(&(id, 0)));
    }

    fn wired_switch(h: &mut Headless, x: i32) -> ComponentId {
        let id = switch(&mut h.app, x);
        let to = led(&mut h.app, x + 4);
        let pin = |component| bw_core::WireEnd::Pin(bw_core::PinRef { component, pin: 0 });
        h.app.edit_wire(pin(id), pin(to), vec![]).expect("wired");
        h.app.history_commit();
        id
    }

    #[test]
    fn undo_then_add_gives_a_new_number() {
        let mut h = Headless::new();
        let a = led(&mut h.app, 0);
        h.app.undo();
        let b = led(&mut h.app, 0);
        assert!(b > a, "{b:?} after {a:?}");
        // Going back further, along another branch and forward again.
        h.app.undo();
        h.app.redo();
        h.app.undo();
        let c = wired_switch(&mut h, 10);
        assert!(c > b);
        sim_knows(&mut h, c);
    }

    #[test]
    fn numbers_inside_a_macro_are_not_reused_either() {
        let mut h = Headless::new();
        h.app.new_macro();
        h.app.history_commit();
        let def = h.app.current_def().expect("open");
        let a = led(&mut h.app, 0);
        h.app.undo();
        assert_eq!(h.app.current_def(), Some(def), "still inside");
        let b = led(&mut h.app, 0);
        assert!(b > a);
        h.app.undo();
        // Also after leaving and opening it again.
        h.app.go_up();
        h.app.enter_def(def);
        let c = led(&mut h.app, 0);
        assert!(c > b);
        // And while it was closed when the undo happened.
        h.app.go_up();
        h.app.undo();
        h.app.enter_def(def);
        let d = led(&mut h.app, 0);
        assert!(d > c);
        assert_eq!(h.app.circuit.macros().def(def).map(|m| m.body.next_id().0), Some(d.0 + 1));
    }

    #[test]
    fn a_failed_macro_does_not_name_the_next_step() {
        let mut h = Headless::new();
        let a = led(&mut h.app, 0);
        h.app.selection = Some(a);
        h.app.create_macro_from_selection(&"x".repeat(bw_core::MAX_MACRO_NAME + 1));
        assert_eq!(h.app.circuit.macros().len(), 0, "{}", h.app.status);
        led(&mut h.app, 10);
        assert_eq!(h.app.history.node(h.app.history.cursor).label, "Add component");
        h.app.selection = Some(a);
        h.app.create_macro_from_selection("M");
        assert_eq!(h.app.history.node(h.app.history.cursor).label, "Create macro");
    }

    #[test]
    fn every_change_moves_the_counter_and_is_logged() {
        let mut h = Headless::new();
        let start = h.app.journal.rev();
        let a = switch(&mut h.app, 0);
        let (scene_rev, rev) = (h.app.revision, h.app.journal.rev());
        h.app.toggle_root_switch(a, true, bw_core::SwitchMode::Toggle).expect("a switch");
        assert_eq!((h.app.revision, h.app.journal.rev()), (scene_rev, rev + 1));
        h.app.edit_move(a, GridPos::new(3, 3));
        h.app.undo();
        assert!(h.app.undo_as(&Origin::ai("s", "Assistant", None)));
        h.app.redo();
        h.app.new_macro();
        led(&mut h.app, 0);
        h.app.replace_circuit(Circuit::new(), "other".into(), None);
        let log: Vec<String> = h.app.journal.since(start).map(|c| c.text.clone()).collect();
        assert_eq!(
            log,
            [
                "added Switch #0",
                "turned Switch #0 on",
                "moved Switch #0",
                "undid 'Move component'",
                "undid 'Add component'",
                "redid 'Add component'",
                "added macro 'Macro 1'",
                "added LED #0 in macro 'Macro 1'",
                "opened another project: 'other'",
            ]
        );
        let revs: Vec<u64> = h.app.journal.since(start).map(|c| c.rev - start).collect();
        assert_eq!(revs, (1..=9).collect::<Vec<u64>>());
        assert_eq!(h.app.journal.user_changes_since(start), 8, "one undo was not the user's");
    }
}
