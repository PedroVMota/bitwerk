//! The visual diff: what a change did, or would do, shown on the canvas.
//!
//! [`DiffView`] belongs to [`BitwerkApp`] (`app.diff_view`). To show a
//! change, call [`DiffView::show`] from anywhere on the UI thread; call it
//! again with the same [`ChangeId`] when the change grows. The canvas then
//! draws the marks and the compare bar, and [`DiffView::take_actions`] says
//! which buttons were pressed: this module never changes the circuit.
//!
//! * [`comparison`]: the two versions compared, made by [`worker`] on the
//!   `bw-diff` thread; a result that is no longer wanted is dropped;
//! * [`overlay`]: the marks; [`pictures`]: older versions drawn by the GPU;
//! * [`bar`]: compare bar, change list, truth table, slider;
//! * [`card`]: small pictures for the chat; [`motion`]: camera and pulse.
//!
//! **Which picture is under the marks.** The marks of an applied change are
//! drawn on the new version, those of a proposal on the old one. If that is
//! the circuit being edited, it is the live canvas and the user can go on
//! working; if not (an earlier step, or the circuit has changed since), that
//! version is drawn instead and the canvas only moves and zooms.
//!
//! While nothing is shown, a frame costs a few comparisons here, and while
//! the window is hidden or a macro is open nothing is worked out.

mod bar;
#[allow(dead_code, reason = "for the AI chat")]
mod card;
mod comparison;
mod motion;
mod overlay;
mod pictures;
#[cfg(test)]
mod shots;
#[cfg(test)]
mod tests;
mod worker;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bw_control::behaviour::BehaviourDiff;
use bw_core::{Circuit, Component, ComponentId};
use bw_render::FrameView;
use bw_sim::Snapshot;
use egui::Rect;
use glam::Vec2;

#[allow(unused_imports, reason = "for the AI chat")]
pub use card::{ChangePicture, paint_change_thumb};

use crate::app::BitwerkApp;
use comparison::{Comparison, EntryKey};
use motion::{Flight, Insets, Pulse};
use overlay::{Look, Marks, On, View};
use pictures::Pictures;
use worker::{Done, Job, Slot, Worker};

/// Comparisons kept, so that going back and forth between steps is
/// immediate.
const KEPT: usize = 6;

/// Identifies a change for whoever shows it, e.g. the chat's request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChangeId(pub Arc<str>);

#[allow(dead_code, reason = "for the AI chat")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// It is in the circuit already: Keep or Undo.
    Applied,
    /// A draft over the unchanged circuit: Accept, Reject or Ask for changes.
    Proposal,
}

/// The new version of a change.
#[allow(dead_code, reason = "for the AI chat")]
#[derive(Debug, Clone)]
pub enum After {
    /// The circuit being edited, whatever it becomes.
    Live,
    Snapshot(Arc<Circuit>),
}

/// One batch of a change.
#[derive(Debug, Clone)]
pub struct Step {
    pub title: String,
    pub after: Arc<Circuit>,
}

/// A change to show. Circuits are snapshots, such as those of the history.
#[derive(Debug, Clone)]
pub struct Change {
    pub id: ChangeId,
    pub title: String,
    pub kind: DiffKind,
    pub before: Arc<Circuit>,
    pub after: After,
    /// In order; the last one ends at `after`.
    pub steps: Vec<Step>,
    /// More is coming: the buttons that decide wait.
    pub working: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Both versions in one picture.
    #[default]
    Overlay,
    /// A divider between before and after.
    Slider,
    /// One batch at a time.
    Steps,
    /// The rows of the truth table that differ.
    Behaviour,
}

/// What the user decided, for the app to carry out and then
/// [`DiffView::close`] the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffAction {
    Keep(ChangeId),
    Undo(ChangeId),
    Accept(ChangeId),
    Reject(ChangeId),
    AskForChanges(ChangeId),
    /// The view was closed without a decision; there is nothing to do.
    Closed(ChangeId),
}

/// One version as drawn: by the live canvas or from its snapshot.
#[derive(Clone)]
struct Side {
    circuit: Arc<Circuit>,
    live: bool,
}

/// What is on the canvas now.
struct Shown {
    comparison: Arc<Comparison>,
    /// Request that made it.
    ticket: u64,
    /// The version under the marks, or the two sides of the slider.
    sides: Vec<Side>,
    on: On,
}

/// A comparison that was asked for.
struct Asked {
    before: Arc<Circuit>,
    after: Arc<Circuit>,
    /// Of the live circuit at that time.
    revision: u64,
    ticket: u64,
    answered: bool,
}

struct Behaviour {
    before: Arc<Circuit>,
    after: Arc<Circuit>,
    ticket: u64,
    /// `None` while it is being worked out.
    result: Option<Result<BehaviourDiff, String>>,
}

/// The change being shown.
struct Open {
    change: Change,
    /// Requests before this one were made for another change.
    first_ticket: u64,
    mode: Mode,
    step: usize,
    /// Place of the slider's divider, 0 to 1.
    split: f32,
    asked: [Option<Asked>; 2],
    /// The latest comparisons, oldest first.
    made: Vec<(u64, Slot, Arc<Comparison>)>,
    shown: Option<Shown>,
    /// What was on the canvas before `shown` was dropped.
    last: Option<Arc<Comparison>>,
    /// Entry of the change list being looked at, in `shown`.
    current: Option<usize>,
    /// The list must bring `current` into view.
    scroll: bool,
    behaviour: Option<Behaviour>,
    /// When parts that still fade in appeared.
    births: HashMap<ComponentId, f64>,
    /// Marks of the last frame, if nothing was moving, per side.
    cache: Vec<Cached>,
}

/// Marks that were drawn before.
struct Cached {
    look: Look,
    /// Nothing was fading in: they can be drawn again as they are.
    settled: bool,
    marks: Marks,
}

/// State and interface of the visual diff. See the module documentation.
pub struct DiffView {
    ctx: egui::Context,
    worker: Worker,
    pictures: Pictures,
    open: Option<Open>,
    /// Revisions at which a snapshot was the live circuit. A switch toggled
    /// since does not count as another circuit.
    live_at: HashMap<usize, u64>,
    tickets: u64,
    actions: Vec<DiffAction>,
    /// Everything [`DiffView::take_actions`] gave away.
    #[cfg(test)]
    taken: Vec<DiffAction>,
    list_open: bool,
    insets: Insets,
    reduce_motion: bool,
    /// A text field had the keyboard in the last frame. egui takes it away on
    /// Esc before anyone can ask.
    typing: bool,
    flight: Option<Flight>,
    /// World rectangle, or component, to bring into view.
    goal: Option<Goal>,
    pulse: Option<Pulse>,
}

#[derive(Debug, Clone, Copy)]
enum Goal {
    Area(Vec2, Vec2),
    Component(ComponentId),
}

impl DiffView {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            ctx: ctx.clone(),
            worker: Worker::new(ctx),
            pictures: Pictures::default(),
            open: None,
            live_at: HashMap::new(),
            tickets: 0,
            actions: Vec::new(),
            #[cfg(test)]
            taken: Vec::new(),
            list_open: false,
            insets: Insets::default(),
            reduce_motion: false,
            typing: false,
            flight: None,
            goal: None,
            pulse: None,
        }
    }
}

#[allow(dead_code, reason = "for the AI chat")]
impl DiffView {
    /// Shows a change on the canvas. With the id of the change being shown,
    /// updates it: the mode, the place in the list and the slider stay, and
    /// parts that are new fade in.
    pub fn show(&mut self, change: Change) {
        self.ctx.request_repaint();
        match &mut self.open {
            Some(open) if open.change.id == change.id => {
                open.step = open.step.min(change.steps.len().saturating_sub(1));
                if open.mode == Mode::Steps && change.steps.is_empty() {
                    open.mode = Mode::Overlay;
                }
                open.change = change;
            }
            _ => {
                self.drop_open();
                self.open = Some(Open {
                    change,
                    first_ticket: self.tickets + 1,
                    mode: Mode::default(),
                    step: 0,
                    split: 0.5,
                    asked: [None, None],
                    made: Vec::new(),
                    shown: None,
                    last: None,
                    current: None,
                    scroll: false,
                    behaviour: None,
                    births: HashMap::new(),
                    cache: Vec::new(),
                });
            }
        }
    }

    /// The change being shown.
    pub fn showing(&self) -> Option<&ChangeId> {
        self.open.as_ref().map(|o| &o.change.id)
    }

    /// Says whether more is coming (see [`Change::working`]).
    pub fn set_working(&mut self, id: &ChangeId, working: bool) {
        if let Some(o) = self.open.as_mut().filter(|o| o.change.id == *id) {
            o.change.working = working;
            self.ctx.request_repaint();
        }
    }

    pub fn mode(&self) -> Option<Mode> {
        self.open.as_ref().map(|o| o.mode)
    }

    /// Without steps, [`Mode::Steps`] is ignored.
    pub fn set_mode(&mut self, mode: Mode) {
        if let Some(o) = &mut self.open
            && (mode != Mode::Steps || !o.change.steps.is_empty())
            && o.mode != mode
        {
            if mode == Mode::Steps {
                // While more is coming, the latest is what the user follows.
                o.step = if o.change.working { o.change.steps.len() - 1 } else { 0 };
            }
            o.mode = mode;
            self.ctx.request_repaint();
        }
    }

    /// Removes the marks and the compare bar. No action is reported.
    pub fn close(&mut self) {
        self.drop_open();
        self.ctx.request_repaint();
    }

    /// Buttons pressed since the last call. Every frame, please.
    pub fn take_actions(&mut self) -> Vec<DiffAction> {
        #[cfg(test)]
        self.taken.extend(self.actions.iter().cloned());
        std::mem::take(&mut self.actions)
    }

    /// No camera moves, pulses or fading; things just appear.
    pub fn set_reduce_motion(&mut self, reduce: bool) {
        self.reduce_motion = reduce;
    }

    /// A soft pulse around components of the main circuit (the chat points
    /// at them). A new call replaces the last one; no components: ends it.
    pub fn highlight(&mut self, components: &[ComponentId], duration: Duration) {
        self.pulse = (!components.is_empty()).then(|| Pulse::new(components, duration));
        self.ctx.request_repaint();
    }

    /// Moves the view to a component of the main circuit, leaving an open
    /// macro. Nothing happens if it does not exist (any more).
    pub fn go_to(&mut self, component: ComponentId) {
        self.goal = Some(Goal::Component(component));
        self.ctx.request_repaint();
    }

    /// A picture of a change for a card, with its counts. The circuits are
    /// not kept after it is made.
    pub fn picture(&mut self, before: &Arc<Circuit>, after: &Arc<Circuit>) -> ChangePicture {
        let (reply, waiting) = crossbeam_channel::bounded(1);
        self.worker.send(Job::Card { before: Arc::clone(before), after: Arc::clone(after), reply });
        ChangePicture::new(waiting)
    }
}

impl DiffView {
    fn drop_open(&mut self) {
        if let Some(o) = self.open.take() {
            self.worker.free((o.change, o.asked.map(|a| a.map(|a| (a.before, a.after))), o.made));
            self.worker.free((o.shown.map(|s| s.comparison), o.behaviour.map(|b| (b.before, b.after))));
        }
        self.live_at.clear();
    }

    /// Is this the circuit being edited? A pointer comparison: a snapshot
    /// taken from the live circuit stays equal to it until the revision
    /// changes.
    fn is_live(&mut self, c: &Arc<Circuit>, app: &BitwerkApp) -> bool {
        let key = Arc::as_ptr(c) as usize;
        if Arc::ptr_eq(c, &app.circuit) {
            self.live_at.insert(key, app.revision);
            return true;
        }
        self.live_at.get(&key) == Some(&app.revision)
    }

    fn poll(&mut self, app: &BitwerkApp) {
        while let Some(done) = self.worker.poll() {
            match done {
                Done::Compared { ticket, slot, comparison } => {
                    let Some(open) = self.open.as_mut().filter(|o| ticket >= o.first_ticket) else {
                        // For a change that is no longer shown.
                        self.worker.free(comparison);
                        continue;
                    };
                    for a in open.asked.iter_mut().flatten().filter(|a| a.ticket == ticket) {
                        a.answered = true;
                    }
                    if open.made.len() >= KEPT {
                        self.worker.free(open.made.remove(0));
                    }
                    open.made.push((ticket, slot, comparison));
                }
                Done::Scene { circuit, scene } => self.pictures.built(&circuit, scene, &self.worker),
                Done::Renderer(r) => self.pictures.add_renderer(*r, app.gpu.as_ref()),
                Done::Behaviour { ticket, result } => {
                    if let Some(b) = self.open.as_mut().and_then(|o| o.behaviour.as_mut())
                        && b.ticket == ticket
                    {
                        b.result = Some(result);
                    }
                }
            }
        }
    }

    /// The two versions the mode compares, and whether the new one is the
    /// live circuit whatever it becomes.
    fn versions(&self, app: &BitwerkApp) -> Option<(Slot, Arc<Circuit>, Arc<Circuit>, bool)> {
        let o = self.open.as_ref()?;
        if o.mode == Mode::Steps
            && let Some(step) = o.change.steps.get(o.step)
        {
            let before = match o.step.checked_sub(1).and_then(|i| o.change.steps.get(i)) {
                Some(previous) => &previous.after,
                None => &o.change.before,
            };
            return Some((Slot::Step, Arc::clone(before), Arc::clone(&step.after), false));
        }
        let (after, live) = match &o.change.after {
            After::Live => (&app.circuit, true),
            After::Snapshot(c) => (c, false),
        };
        Some((Slot::Whole, Arc::clone(&o.change.before), Arc::clone(after), live))
    }

    /// Asks for what is missing and puts on the canvas what is complete.
    /// Until then the last complete picture stays.
    fn sync(&mut self, app: &BitwerkApp, now: f64) {
        let Some((slot, before, after, follow)) = self.versions(app) else { return };
        let Some(open) = self.open.as_mut() else { return };
        let same = |b: &Arc<Circuit>, a: &Arc<Circuit>| Arc::ptr_eq(b, &before) && Arc::ptr_eq(a, &after);
        let exact = open.made.iter().rfind(|(_, _, c)| same(&c.before, &c.after));
        let asked = &mut open.asked[slot as usize];
        let missing = if follow {
            // It may change in every frame: one request at a time.
            asked.as_ref().is_none_or(|a| a.answered && a.revision != app.revision)
        } else {
            exact.is_none() && !asked.as_ref().is_some_and(|a| same(&a.before, &a.after))
        };
        if missing {
            self.tickets += 1;
            let ticket = self.tickets;
            let (b, a) = (Arc::clone(&before), Arc::clone(&after));
            *asked = Some(Asked { before: b, after: a, revision: app.revision, ticket, answered: false });
            let (before, after) = (Arc::clone(&before), Arc::clone(&after));
            self.worker.send(Job::Compare { ticket, slot, before, after });
        }
        // While a change grows quickly, what is ready is better than nothing.
        let last = open.shown.as_ref().map_or(0, |s| s.ticket);
        let newest = || {
            open.made.iter().rfind(|(t, s, c)| {
                slot == Slot::Whole && *s == slot && Arc::ptr_eq(&c.before, &before) && (follow || *t > last)
            })
        };
        let Some((ticket, _, comparison)) = exact.filter(|_| !follow).or_else(newest) else { return };
        let (ticket, comparison) = (*ticket, Arc::clone(comparison));
        let (kind, slider) = (open.change.kind, open.mode == Mode::Slider);
        let mut side =
            |c: &Arc<Circuit>, follow: bool| Side { circuit: Arc::clone(c), live: follow || self.is_live(c, app) };
        let (sides, on) = if slider {
            (vec![side(&comparison.before, false), side(&comparison.after, follow)], On::After)
        } else if kind == DiffKind::Proposal {
            (vec![side(&comparison.before, false)], On::Before)
        } else {
            (vec![side(&comparison.after, follow)], On::After)
        };
        let versions = |sides: &[Side]| -> Vec<Arc<Circuit>> {
            sides.iter().filter(|s| !s.live).map(|s| Arc::clone(&s.circuit)).collect()
        };
        let wanted = versions(&sides);
        let shown = self.open.as_ref().and_then(|o| o.shown.as_ref()).map(|s| versions(&s.sides)).unwrap_or_default();
        self.pictures.want(&wanted, &shown, &mut self.worker, app.gpu.as_ref());
        if self.pictures.are_ready(&wanted, app.gpu.is_some()) {
            self.put(Shown { comparison, ticket, sides, on }, now);
        }
    }

    /// Puts a complete picture on the canvas.
    fn put(&mut self, new: Shown, now: f64) {
        let still = self.reduce_motion;
        let Some(open) = self.open.as_mut() else { return };
        let last = open.last.take();
        let old = open.shown.as_ref().map(|s| &s.comparison).or(last.as_ref());
        if old.is_none_or(|o| !Arc::ptr_eq(o, &new.comparison)) {
            let key = old.zip(open.current).and_then(|(o, i)| o.key(i));
            open.current = key.and_then(|k: EntryKey| {
                (0..new.comparison.entries.len().min(10_000)).find(|&i| new.comparison.key(i) == Some(k))
            });
            open.births.clear();
            if !still {
                let born = overlay::newcomers(old.map(Arc::as_ref), &new.comparison).unwrap_or_default();
                open.births.extend(born.into_iter().map(|id| (id, now)));
            }
            open.cache.clear();
        }
        open.shown = Some(new);
    }

    /// Drops a picture that would put marks on the wrong circuit: the live
    /// canvas no longer shows that version. When it already shows the next
    /// version of the same change, the old marks stay for the few frames
    /// until the new ones are ready.
    fn drop_outdated(&mut self, app: &BitwerkApp) {
        let Some(open) = &self.open else { return };
        let base = match (&open.change.after, open.change.kind) {
            (After::Snapshot(c), DiffKind::Applied) if open.mode != Mode::Steps => Some(Arc::clone(c)),
            (After::Live, DiffKind::Applied) => None,
            _ => Some(Arc::clone(&open.change.before)),
        };
        let live: Vec<Arc<Circuit>> =
            open.shown.iter().flat_map(|s| &s.sides).filter(|s| s.live).map(|s| Arc::clone(&s.circuit)).collect();
        if live.iter().all(|c| self.is_live(c, app)) || base.is_none_or(|c| self.is_live(&c, app)) {
            return;
        }
        if let Some(open) = &mut self.open {
            open.last = open.shown.take().map(|s| s.comparison);
        }
    }

    fn sync_behaviour(&mut self, app: &BitwerkApp) {
        let Some(open) = self.open.as_mut().filter(|o| o.mode == Mode::Behaviour) else { return };
        let before = &open.change.before;
        let after = match &open.change.after {
            After::Live => &app.circuit,
            After::Snapshot(c) => c,
        };
        if let Some(b) = &open.behaviour
            && (b.result.is_none() || Arc::ptr_eq(&b.before, before) && Arc::ptr_eq(&b.after, after))
        {
            return;
        }
        self.tickets += 1;
        let ticket = self.tickets;
        self.worker.behaviour(ticket, Arc::clone(before), Arc::clone(after));
        let (before, after) = (Arc::clone(before), Arc::clone(after));
        open.behaviour = Some(Behaviour { before, after, ticket, result: None });
    }

    /// Starts or continues a camera move.
    fn move_camera(&mut self, app: &mut BitwerkApp, rect: Rect, now: f64) {
        if let Some(goal) = self.goal.take() {
            let area = match goal {
                Goal::Area(lo, hi) => Some((lo, hi)),
                Goal::Component(id) => {
                    let shown = self.open.as_ref().and_then(|o| o.shown.as_ref()).map(|s| &s.comparison);
                    let found = app.circuit.component(id).or_else(|| shown.and_then(|c| c.after.component(id)));
                    found.map(|c| comparison::corners(c.bounds()))
                }
            };
            if let Some((lo, hi)) = area {
                if !app.levels.is_empty() {
                    app.go_to_depth(0);
                }
                let to = motion::framing(lo, hi, Vec2::new(rect.width(), rect.height()), self.insets);
                if self.reduce_motion {
                    app.camera = to;
                } else {
                    self.flight = Some(Flight::new(app.camera, to, now));
                }
            }
        }
        if let Some(f) = &mut self.flight {
            if f.step(&mut app.camera, now) {
                self.ctx.request_repaint();
            } else {
                self.flight = None;
            }
        }
    }

    /// Is the diff on the canvas now (a change is shown and no macro is
    /// open)?
    fn is_active(&self, app: &BitwerkApp) -> bool {
        self.open.is_some() && app.levels.is_empty()
    }
}

/// What the canvas must do this frame, from [`begin`].
#[derive(Default)]
pub struct Canvas {
    /// Another version than the live circuit is (partly) on the canvas: it
    /// only moves and zooms.
    pub view_only: bool,
    /// Values on wires are not shown while comparing.
    muted: bool,
    /// The picture of each side; empty: just the live circuit.
    layers: Vec<(Rect, Side)>,
}

/// Before the canvas is drawn: takes in finished work, moves the camera and
/// decides what is drawn. `rect` is the canvas.
pub fn begin(app: &mut BitwerkApp, ui: &egui::Ui, rect: Rect) -> Canvas {
    let mut diff = std::mem::replace(&mut app.diff_view, DiffView::new(ui.ctx()));
    let now = ui.input(|i| i.time);
    diff.typing = ui.ctx().egui_wants_keyboard_input();
    diff.poll(app);
    diff.move_camera(app, rect, now);
    let mut out = Canvas::default();
    if diff.open.is_none() {
        diff.pictures.close(&diff.worker, app.gpu.as_ref());
    } else if diff.is_active(app) {
        diff.drop_outdated(app);
        diff.sync(app, now);
        diff.sync_behaviour(app);
        if let Some(open) = &diff.open
            && let Some(shown) = &open.shown
        {
            out.muted = true;
            out.view_only = shown.sides.iter().any(|s| !s.live) || shown.sides.len() > 1;
            let clips = halves(rect, (shown.sides.len() > 1).then_some(open.split));
            out.layers = clips.into_iter().zip(shown.sides.iter().cloned()).collect();
        }
    }
    app.diff_view = diff;
    out
}

/// The canvas, divided if there is a slider.
fn halves(rect: Rect, split: Option<f32>) -> Vec<Rect> {
    match split {
        None => vec![rect],
        Some(s) => {
            let x = divider(rect, s);
            vec![rect.with_max_x(x), rect.with_min_x(x)]
        }
    }
}

fn divider(rect: Rect, split: f32) -> f32 {
    rect.left() + rect.width() * split
}

impl Canvas {
    /// The simulation values to draw: none while comparing.
    pub fn values(&self, snap: &Arc<Snapshot>) -> Arc<Snapshot> {
        if !self.muted {
            return Arc::clone(snap);
        }
        let mut without = Snapshot::clone(snap);
        without.view = None;
        Arc::new(without)
    }

    /// Draws the pictures; `live` makes the paint callback of the live
    /// canvas.
    pub fn paint(
        &self,
        app: &mut BitwerkApp,
        ui: &egui::Ui,
        rect: Rect,
        view: &FrameView,
        live: impl Fn() -> egui::PaintCallback,
    ) {
        if self.layers.is_empty() {
            ui.painter().add(live());
            return;
        }
        for (n, (clip, side)) in self.layers.iter().enumerate() {
            let painter = ui.painter_at(*clip);
            if side.live {
                painter.add(live());
                // Otherwise the canvas draws them with its own overlays.
                if self.view_only && app.show_labels {
                    let c = &app.circuit;
                    crate::labels::draw_of(c, &app.scene, &app.camera, &painter, rect, None);
                }
                continue;
            }
            let (pictures, gpu) = (&mut app.diff_view.pictures, app.gpu.as_ref());
            if let Some(gpu) = gpu {
                // Renderers are numbered by the versions drawn, not by side.
                let n = self.layers[..n].iter().filter(|(_, s)| !s.live).count();
                painter.extend(
                    pictures.prepare(n, &side.circuit, gpu, view, app.style, ui.ctx(), rect).map(egui::Shape::Callback),
                );
            }
            if app.show_labels
                && let Some(scene) = pictures.scene(&side.circuit)
            {
                crate::labels::draw_of(&side.circuit, scene, &app.camera, &painter, rect, None);
            }
        }
    }
}

/// After the canvas and its own overlays: the marks, highlights, the
/// compare bar and what belongs to it.
pub fn end(app: &mut BitwerkApp, ui: &egui::Ui, rect: Rect, resp: &egui::Response) {
    if app.diff_view.open.is_none() && app.diff_view.pulse.is_none() {
        return;
    }
    let mut diff = std::mem::replace(&mut app.diff_view, DiffView::new(ui.ctx()));
    let now = ui.input(|i| i.time);
    let view = View { camera: app.camera, rect };
    if diff.is_active(app) {
        diff.paint_marks(app, ui, view, now);
        diff.paint_pulse(app, ui, view, now);
        bar::pointer(&mut diff, ui, view, resp);
        bar::show(&mut diff, ui, rect);
    } else if diff.open.is_some() {
        diff.pulse = None;
        bar::note(&mut diff, app, ui, rect);
    } else {
        diff.paint_pulse(app, ui, view, now);
    }
    app.diff_view = diff;
}

impl DiffView {
    fn paint_marks(&mut self, app: &BitwerkApp, ui: &egui::Ui, view: View, now: f64) {
        let Some(open) = self.open.as_mut() else { return };
        let Some(shown) = open.shown.as_ref() else { return };
        let cmp = &shown.comparison;
        open.births.retain(|_, birth| motion::appeared(*birth, now) < 1.0);
        let moving = !open.births.is_empty();
        let slider = shown.sides.len() > 1;
        let clips = halves(view.rect, slider.then_some(open.split));
        let on = if slider { vec![On::OnlyBefore, On::OnlyAfter] } else { vec![shown.on] };
        for (i, (clip, on)) in clips.into_iter().zip(on).enumerate() {
            let current = open.current;
            let look = Look { view, on, style: app.style, labels: app.show_labels, current };
            if moving || !open.cache.get(i).is_some_and(|c| c.settled && c.look == look) {
                let marks = Marks::build(cmp, &look, &open.births, now);
                open.cache.truncate(i);
                open.cache.push(Cached { look, settled: !moving, marks });
            }
            if let Some(c) = open.cache.get(i) {
                c.marks.paint(&ui.painter_at(clip), cmp, view.camera.zoom);
            }
        }
        if moving {
            ui.ctx().request_repaint();
        }
    }

    fn paint_pulse(&mut self, app: &BitwerkApp, ui: &egui::Ui, view: View, now: f64) {
        let Some(pulse) = &mut self.pulse else { return };
        let Some((strength, next)) = pulse.strength(now, self.reduce_motion).filter(|_| app.levels.is_empty()) else {
            self.pulse = None;
            return;
        };
        let shown = self.open.as_ref().and_then(|o| o.shown.as_ref());
        let find = |id: ComponentId| -> Option<Component> {
            let versions = shown.map(|s| [&s.sides[0].circuit, &s.comparison.after]);
            let found = match versions {
                Some(v) => v.into_iter().find_map(|c| c.component(id)),
                None => app.circuit.component(id),
            };
            found.cloned()
        };
        let parts: Vec<Component> = pulse.ids.iter().filter_map(|&id| find(id)).collect();
        overlay::pulse(&ui.painter_at(view.rect), &parts, view, strength);
        ui.ctx().request_repaint_after(next);
    }

    /// Goes to an entry of the change list.
    fn visit(&mut self, entry: usize) {
        let Some(open) = self.open.as_mut() else { return };
        let Some(e) = open.shown.as_ref().and_then(|s| s.comparison.entries.get(entry)) else { return };
        (open.current, open.scroll) = (Some(entry), true);
        self.goal = e.area.map(|(lo, hi)| Goal::Area(lo, hi));
        self.ctx.request_repaint();
    }

    /// The entry after or before the current one, around the ends.
    fn neighbour(&self, forward: bool) -> Option<usize> {
        let open = self.open.as_ref()?;
        let n = open.shown.as_ref()?.comparison.entries.len();
        let last = n.checked_sub(1)?;
        Some(match (open.current, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(i), true) => {
                if i >= last {
                    0
                } else {
                    i + 1
                }
            }
            (Some(i), false) => i.checked_sub(1).unwrap_or(last),
        })
    }

    /// Closes the view because the user said so.
    fn dismiss(&mut self) {
        if let Some(o) = &self.open {
            self.actions.push(DiffAction::Closed(o.change.id.clone()));
        }
        self.close();
    }
}

/// Esc closes the compare bar, unless there is something closer to the user
/// to end first. Returns whether it did (and the key is used up). Called
/// when no text field has the keyboard.
pub fn escape(app: &mut BitwerkApp, ctx: &egui::Context) -> bool {
    let busy = app.diff_view.typing
        || app.wire_draft.is_some()
        || app.drag.is_some()
        || egui::Popup::is_any_open(ctx)
        || ctx.memory(|m| m.top_modal_layer().is_some());
    if busy || app.diff_view.open.is_none() {
        return false;
    }
    let pressed = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if pressed {
        app.diff_view.dismiss();
    }
    pressed
}
