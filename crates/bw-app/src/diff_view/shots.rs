//! Example changes, and pictures of the visual diff in every mode:
//! `BW_DIFF_PNG=<dir> cargo test -p bw-app diff_pictures` writes PNG files,
//! to look at a change of the interface without opening a window.

#![allow(clippy::many_single_char_names, reason = "short test fixtures")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bw_core::{Circuit, ComponentId, ComponentKind, Edit, GateOp, GridPos, PinRef, Rotation, SwitchMode};
use egui::{Event, Pos2, Rect, pos2, vec2};
use glam::Vec2;

use super::{After, Change, ChangeId, DiffKind, Mode, Step, paint_change_thumb};
use crate::headless::{Headless, TempDir};

pub const SWITCH: ComponentKind = ComponentKind::Switch { on: false, mode: SwitchMode::Toggle };

pub fn gate(op: GateOp) -> ComponentKind {
    ComponentKind::Gate { op, inputs: 2 }
}

pub fn pin(component: ComponentId, pin: u8) -> PinRef {
    PinRef { component, pin }
}

pub fn add(c: &mut Circuit, kind: ComponentKind, x: i32, y: i32, label: &str) -> ComponentId {
    let id = c.add_component(kind, GridPos::new(x, y), Rotation::R0).expect("room");
    if !label.is_empty() {
        c.set_label(id, Some(label.into())).expect("free");
    }
    id
}

/// A half adder that becomes a full adder in four steps: every class of
/// change is in it.
pub struct Example {
    pub before: Arc<Circuit>,
    pub steps: Vec<Step>,
}

impl Example {
    pub fn new() -> Self {
        let mut c = Circuit::new();
        let (a, b) = (add(&mut c, SWITCH, 0, 0, "A"), add(&mut c, SWITCH, 0, 8, "B"));
        let (x, y) = (add(&mut c, gate(GateOp::Xor), 12, 0, "U1"), add(&mut c, gate(GateOp::And), 12, 12, "U2"));
        let (s, k) = (add(&mut c, ComponentKind::Led, 24, 1, "S"), add(&mut c, ComponentKind::Led, 24, 13, "C"));
        let old = add(&mut c, gate(GateOp::Nor), 12, 22, "U9");
        let inv = add(&mut c, ComponentKind::Not, 24, 22, "U8");
        for (from, to) in [(a, pin(x, 0)), (b, pin(x, 1)), (a, pin(y, 0)), (b, pin(y, 1)), (b, pin(old, 0))] {
            c.connect(pin(from, 0), to, vec![]).expect("free");
        }
        for (from, to) in [(x, pin(s, 0)), (y, pin(k, 0)), (old, pin(inv, 0))] {
            c.connect(pin(from, if from == inv { 1 } else { 2 }), to, vec![]).expect("free");
        }
        let before = Arc::new(c.clone());
        let mut steps = Vec::new();
        let mut step = |title: &str, c: &Circuit| {
            steps.push(Step { title: title.into(), after: Arc::new(c.clone()) });
        };
        c.remove_component(old).expect("there");
        c.remove_component(inv).expect("there");
        step("Remove the unused gates", &c);
        c.move_component(s, GridPos::new(44, 5)).expect("room");
        c.move_component(k, GridPos::new(44, 17)).expect("room");
        step("Make room on the right", &c);
        let cin = add(&mut c, SWITCH, 0, 26, "CIN");
        let (x2, y2) = (add(&mut c, gate(GateOp::Xor), 24, 4, "U3"), add(&mut c, gate(GateOp::And), 24, 24, "U4"));
        let or = add(&mut c, gate(GateOp::Or), 34, 16, "U5");
        // S and C get new drivers: their old wires go.
        for led in [s, k] {
            let node = c.pin_node(pin(led, 0)).expect("wired");
            let wire = c.node(node).and_then(|n| n.segments().first().copied()).expect("wired");
            c.apply(&Edit::RemoveSegment(wire)).expect("there");
        }
        for (from, to) in [
            (pin(cin, 0), pin(x2, 1)),
            (pin(cin, 0), pin(y2, 1)),
            (pin(x, 2), pin(x2, 0)),
            (pin(x, 2), pin(y2, 0)),
            (pin(x2, 2), pin(s, 0)),
            (pin(y, 2), pin(or, 0)),
            (pin(y2, 2), pin(or, 1)),
            (pin(or, 2), pin(k, 0)),
        ] {
            c.connect(from, to, vec![]).unwrap_or_else(|e| panic!("{from:?} {to:?}: {e}"));
        }
        step("Add the carry input and three gates", &c);
        c.set_label(k, Some("COUT".into())).expect("free");
        c.set_color(k, Some(bw_core::Color::Green)).expect("a LED");
        c.set_kind(cin, ComponentKind::Switch { on: true, mode: SwitchMode::Toggle }).expect("same pins");
        step("Name the carry output", &c);
        Self { before, steps }
    }

    pub fn after(&self) -> Arc<Circuit> {
        Arc::clone(&self.steps.last().expect("steps").after)
    }

    pub fn change(&self, kind: DiffKind) -> Change {
        Change {
            id: ChangeId("request-1".into()),
            title: "Turn the half adder into a full adder".into(),
            kind,
            before: Arc::clone(&self.before),
            after: After::Snapshot(self.after()),
            steps: self.steps.clone(),
            working: false,
        }
    }
}

impl super::DiffView {
    /// Does the canvas show what the mode asks for?
    pub fn is_complete(&self, app: &crate::app::BitwerkApp) -> bool {
        let Some((.., before, after, follow)) = self.versions(app) else { return false };
        let Some(shown) = self.open.as_ref().and_then(|o| o.shown.as_ref()) else { return false };
        let sides = if self.mode() == Some(Mode::Slider) { 2 } else { 1 };
        let c = &shown.comparison;
        Arc::ptr_eq(&c.before, &before) && (follow || Arc::ptr_eq(&c.after, &after)) && shown.sides.len() == sides
    }

    pub fn has_behaviour(&self) -> bool {
        self.open.as_ref().and_then(|o| o.behaviour.as_ref()).is_some_and(|b| b.result.is_some())
    }
}

impl Headless {
    /// Shows a change over this circuit and waits for the marks.
    pub fn show_change(&mut self, live: &Arc<Circuit>, change: Change) {
        if !Arc::ptr_eq(&self.app.circuit, live) {
            self.app.replace_circuit((**live).clone(), "example".into(), None);
            self.app.circuit = Arc::clone(live);
            self.settle();
        }
        self.app.diff_view.show(change);
        self.until_shown();
    }

    /// Waits until the canvas shows what the mode asks for.
    pub fn until_shown(&mut self) {
        self.pass(vec![]);
        self.until("the comparison", |app| app.diff_view.is_complete(app));
        self.pass(vec![]);
    }

    /// The middle of a text on the screen.
    pub fn find(&mut self, text: &str) -> Option<Pos2> {
        let out = self.pass(vec![]);
        let mut found = None;
        for s in &out.shapes {
            visit(&s.shape, &mut |t| {
                if t.galley.text() == text {
                    found = Some(t.pos + t.galley.rect.center().to_vec2());
                }
            });
        }
        found
    }

    /// Clicks a point of the screen.
    pub fn click_at(&mut self, pos: Pos2) {
        self.pass(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::NONE);
            self.pass(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
        }
    }

    /// Presses the button beside the counter of the compare bar.
    pub fn next_change(&mut self, forward: bool) {
        let out = self.pass(vec![]);
        let mut counter = None;
        for s in &out.shapes {
            visit(&s.shape, &mut |t| {
                let text = t.galley.text();
                if text.ends_with(" changes") || text.contains(" of ") && !text.starts_with("Step") {
                    counter = Some(t.pos + t.galley.rect.center().to_vec2());
                }
            });
        }
        let at = counter.expect("the bar is open");
        self.click_at(at + vec2(if forward { 55.0 } else { -55.0 }, 0.0));
    }

    pub fn click(&mut self, text: &str) {
        let at = self.find(text).unwrap_or_else(|| panic!("no '{text}' on the screen"));
        self.click_at(at);
    }
}

fn visit(s: &egui::Shape, f: &mut impl FnMut(&egui::epaint::TextShape)) {
    match s {
        egui::Shape::Text(t) => f(t),
        egui::Shape::Vec(v) => v.iter().for_each(|s| visit(s, f)),
        _ => {}
    }
}

/// A gate grid in which many parts were added, removed, moved and changed.
pub fn large(n: usize, changes: usize) -> (Arc<Circuit>, Arc<Circuit>) {
    let before = bw_core::stress::generate(n).expect("valid");
    let mut after = before.clone();
    let ids: Vec<ComponentId> = before.components().map(|c| c.id).collect();
    for i in 0..changes {
        let id = ids[(i * 7) % ids.len()];
        let at = after.component(id).map(|c| c.pos);
        match (i / 40 % 4, at) {
            (0, Some(_)) => drop(after.remove_component(id)),
            (1, Some(p)) => drop(after.move_component(id, p.offset(1, 2))),
            (2, Some(_)) => drop(after.set_label(id, Some(format!("N{i}").into()))),
            (_, Some(p)) => {
                let _ = after.add_component(ComponentKind::Not, p.offset(0, 7), Rotation::R0);
            }
            _ => {}
        }
    }
    (Arc::new(before), Arc::new(after))
}

fn theme(h: &Headless, dark: bool) {
    h.ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
}

fn hover(h: &mut Headless, at: Vec2) {
    let w = h.app.camera.world_to_screen(at, h.app.canvas_size);
    let pos = h.canvas_rect().min + vec2(w.x, w.y);
    h.pass(vec![Event::PointerMoved(pos)]);
}

/// See the module documentation. Does nothing unless `BW_DIFF_PNG` is set.
#[test]
#[allow(clippy::too_many_lines, reason = "one picture after the other")]
fn diff_pictures() {
    let Some(dir) = std::env::var_os("BW_DIFF_PNG").map(PathBuf::from) else { return };
    let only = std::env::var("BW_DIFF_ONLY").unwrap_or_default();
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = TempDir::new("diff-pictures");
    let Some(mut h) = Headless::with_gpu(tmp.path()) else { return };
    let shot = |h: &mut Headless, name: &str| {
        if name.contains(&only) {
            // What is new has faded in.
            for _ in 0..40 {
                h.pass(vec![]);
            }
            h.picture(&dir.join(format!("{name}.png")));
        }
    };
    let ex = Example::new();
    let change = ex.change(DiffKind::Applied);
    for (dark, name) in [(true, "dark"), (false, "light")] {
        theme(&h, dark);
        h.show_change(&ex.after(), change.clone());
        h.app.diff_view.set_mode(Mode::Overlay);
        h.app.fit_view();
        h.app.camera.center.y += 4.0;
        h.app.diff_view.list_open = true;
        h.until_shown();
        shot(&mut h, &format!("overlay-{name}"));
        hover(&mut h, Vec2::new(45.0, 18.0));
        shot(&mut h, &format!("overlay-hover-{name}"));
        h.app.diff_view.list_open = false;
        h.app.diff_view.set_mode(Mode::Slider);
        h.until_shown();
        shot(&mut h, &format!("slider-{name}"));
        h.app.diff_view.set_mode(Mode::Behaviour);
        h.until_shown();
        h.until("the truth table", |app| app.diff_view.has_behaviour());
        shot(&mut h, &format!("behaviour-{name}"));
        h.app.diff_view.close();
    }
    theme(&h, true);
    h.show_change(&ex.after(), change.clone());
    h.app.diff_view.set_mode(Mode::Steps);
    for step in 0..ex.steps.len() {
        h.app.diff_view.open.as_mut().unwrap().step = step;
        h.until_shown();
        shot(&mut h, &format!("steps-{}", step + 1));
    }
    h.app.diff_view.set_mode(Mode::Overlay);
    h.until_shown();
    for _ in 0..4 {
        h.next_change(true);
        for _ in 0..30 {
            h.pass(vec![]);
        }
    }
    h.app.diff_view.highlight(&[ComponentId(3), ComponentId(10)], std::time::Duration::from_secs(30));
    shot(&mut h, "next-change-and-highlight");
    // Edited since: the version of the change is shown, not the live one.
    h.app.diff_view.highlight(&[], std::time::Duration::ZERO);
    h.app.edit_move(ComponentId(0), GridPos::new(-8, 0));
    h.until_shown();
    h.app.fit_view();
    shot(&mut h, "circuit-changed-since");
    h.app.diff_view.close();

    // The same inputs and outputs, another function.
    let mut other = (*ex.before).clone();
    other.set_kind(ComponentId(2), gate(GateOp::Nand)).unwrap();
    let other = Arc::new(other);
    let after = After::Snapshot(Arc::clone(&other));
    let change = Change { id: ChangeId("other".into()), title: "Use a NAND".into(), after, steps: vec![], ..change };
    h.show_change(&other, change);
    h.app.fit_view();
    h.app.diff_view.set_mode(Mode::Behaviour);
    h.until("the truth table", |app| app.diff_view.has_behaviour());
    shot(&mut h, "behaviour-rows");
    h.app.diff_view.close();

    // A proposal, over the unchanged circuit.
    h.app.circuit = Arc::new(Circuit::new());
    h.show_change(&ex.before, ex.change(DiffKind::Proposal));
    h.app.camera = bw_render::Camera { center: Vec2::new(22.0, 17.0), zoom: 15.0 };
    for (dark, name) in [(true, "dark"), (false, "light")] {
        theme(&h, dark);
        shot(&mut h, &format!("proposal-{name}"));
    }
    theme(&h, true);
    h.app.diff_view.set_mode(Mode::Slider);
    h.until_shown();
    shot(&mut h, "proposal-slider");
    // With another panel there is less room.
    h.app.history.open = true;
    h.app.diff_view.set_mode(Mode::Steps);
    h.until_shown();
    shot(&mut h, "narrow");
    h.app.history.open = false;
    h.app.diff_view.close();

    // A large change, from far and from near.
    let (a, b) = large(20_000, 6_000);
    let huge = Change {
        id: ChangeId("request-2".into()),
        title: "Rework the whole circuit, with a title that is too long for the bar of a small window".into(),
        kind: DiffKind::Applied,
        before: a,
        after: After::Snapshot(Arc::clone(&b)),
        steps: Vec::new(),
        working: true,
    };
    h.show_change(&b, huge.clone());
    h.app.fit_view();
    shot(&mut h, "large-far");
    h.app.camera = bw_render::Camera { center: Vec2::new(700.0, 60.0), zoom: 3.0 };
    shot(&mut h, "large-middle");
    h.app.camera = bw_render::Camera { center: Vec2::new(700.0, 60.0), zoom: 9.0 };
    shot(&mut h, "large-near");
    h.app.diff_view.set_mode(Mode::Slider);
    h.until_shown();
    shot(&mut h, "large-slider");
    h.app.diff_view.set_mode(Mode::Behaviour);
    h.until("the reason", |app| app.diff_view.has_behaviour());
    shot(&mut h, "large-behaviour");

    // A macro is open.
    let macros = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/macros-demo.bitwerk");
    let before = Arc::new(bw_io::load_from_path(&macros).unwrap().circuit);
    let mut after = (*before).clone();
    let inst = after.components().find(|c| matches!(c.kind, ComponentKind::Macro(_))).unwrap().id;
    let at = after.component(inst).unwrap().pos;
    after.move_component(inst, at.offset(6, -9)).unwrap();
    add(&mut after, SWITCH, at.x - 10, at.y - 14, "EN");
    let after = Arc::new(after);
    let moved = Change { before, after: After::Snapshot(Arc::clone(&after)), working: false, ..huge };
    h.show_change(&after, moved);
    h.app.fit_view();
    shot(&mut h, "macro-moved");
    h.app.enter_instance(inst);
    h.pass(vec![]);
    shot(&mut h, "inside-macro");
    h.app.diff_view.close();
    cards(&mut h, &ex, &dir);
}

/// The pictures of chat cards, large and small, on both themes.
fn cards(h: &mut Headless, ex: &Example, dir: &Path) {
    let (a, b) = large(5_000, 2_500);
    let empty = Arc::new(Circuit::new());
    let first = &ex.steps[0].after;
    let pictures: Vec<_> =
        [(&ex.before, &ex.after()), (&ex.before, first), (first, &ex.steps[1].after), (&empty, &ex.before), (&a, &b)]
            .into_iter()
            .map(|(a, b)| h.app.diff_view.picture(a, b))
            .collect();
    let show = move |ui: &egui::Ui| {
        for (row, dark) in [true, false].into_iter().enumerate() {
            for (i, p) in pictures.iter().enumerate() {
                #[allow(clippy::cast_precision_loss, reason = "a few pictures")]
                let at = pos2(20.0 + 250.0 * i as f32, 40.0 + 380.0 * row as f32);
                let rect = Rect::from_min_size(at, vec2(240.0, 150.0));
                paint_change_thumb(ui.painter(), rect, p, bw_render::SymbolStyle::Ansi, dark);
                let rect = Rect::from_min_size(at + vec2(0.0, 170.0), vec2(120.0, 60.0));
                paint_change_thumb(ui.painter(), rect, p, bw_render::SymbolStyle::Iec, dark);
            }
        }
        pictures.iter().all(|p| p.summary().is_some())
    };
    h.picture_of(&dir.join("cards.png"), show);
}
