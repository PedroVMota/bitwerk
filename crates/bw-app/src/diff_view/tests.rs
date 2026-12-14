//! The visual diff in the whole app, without a window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_core::{Circuit, ComponentId, ComponentKind, GateOp, GridPos, MacroDef};
use bw_render::SymbolStyle;
use egui::{Event, Key, Rect, vec2};
use glam::Vec2;

use super::comparison::{Comparison, EntryKey};
use super::shots::{Example, add, gate, large};
use super::{After, Change, ChangeId, DiffAction, DiffKind, Mode, overlay};
use crate::headless::{Headless, led};

const APPLIED: DiffKind = DiffKind::Applied;

/// The example as an applied change of the circuit on the canvas.
fn with_example() -> (Headless, Example) {
    let (mut h, ex) = (Headless::new(), Example::new());
    h.show_change(&ex.after(), ex.change(APPLIED));
    h.app.fit_view();
    h.pass(vec![]);
    (h, ex)
}

fn simple(name: &str, before: &Arc<Circuit>, after: &Arc<Circuit>) -> Change {
    Change {
        id: ChangeId(name.into()),
        title: name.into(),
        kind: APPLIED,
        before: Arc::clone(before),
        after: After::Snapshot(Arc::clone(after)),
        steps: Vec::new(),
        working: false,
    }
}

fn comparison(h: &Headless) -> Arc<Comparison> {
    let open = h.app.diff_view.open.as_ref().expect("open");
    Arc::clone(&open.shown.as_ref().expect("shown").comparison)
}

/// Buttons pressed since the last call, also those the app has dealt with.
fn reported(h: &mut Headless) -> Vec<DiffAction> {
    let _ = h.app.diff_view.take_actions();
    std::mem::take(&mut h.app.diff_view.taken)
}

/// Frames until nothing moves.
fn rest(h: &mut Headless) {
    for _ in 0..60 {
        h.pass(vec![]);
    }
}

#[test]
fn nothing_is_worked_out_unless_it_can_be_seen() {
    let mut h = Headless::new();
    rest(&mut h);
    assert!(!h.app.diff_view.worker.is_started());
    let ex = Example::new();
    h.app.replace_circuit((*ex.after()).clone(), "x".into(), None);
    h.app.diff_view.show(ex.change(APPLIED));
    for _ in 0..5 {
        h.hidden_pass();
    }
    assert!(!h.app.diff_view.worker.is_started(), "the window is hidden");
    h.until_shown();
    assert!(h.app.diff_view.worker.is_started());
}

#[test]
fn the_canvas_rests_when_nothing_moves() {
    let (mut h, _) = with_example();
    rest(&mut h);
    let delay = |h: &mut Headless| {
        let out = h.pass(vec![]);
        out.viewport_output.values().map(|v| v.repaint_delay).min().expect("a window")
    };
    assert!(delay(&mut h) > Duration::from_secs(1), "marks alone need no frames");
    h.app.diff_view.highlight(&[ComponentId(0)], Duration::from_millis(500));
    h.pass(vec![]);
    assert!(delay(&mut h) < Duration::from_millis(50), "a pulse moves");
    rest(&mut h);
    assert!(h.app.diff_view.pulse.is_none());
    h.app.diff_view.set_reduce_motion(true);
    h.app.diff_view.highlight(&[ComponentId(0)], Duration::from_mins(1));
    h.pass(vec![]);
    assert!(delay(&mut h) > Duration::from_secs(1), "without motion it just stays");
}

#[test]
fn a_late_result_for_another_change_is_dropped() {
    let mut h = Headless::new();
    let (a, b) = large(10_000, 1_000);
    h.app.diff_view.show(simple("slow", &a, &b));
    h.pass(vec![]);
    let ex = Example::new();
    h.show_change(&ex.after(), simple("quick", &ex.before, &ex.after()));
    // Whatever still arrives does not replace it.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(300) {
        h.pass(vec![]);
        std::thread::sleep(Duration::from_millis(5));
        assert!(Arc::ptr_eq(&comparison(&h).before, &ex.before));
    }
    let open = h.app.diff_view.open.as_ref().expect("open");
    assert!(open.made.iter().all(|(ticket, _, c)| *ticket >= open.first_ticket && Arc::ptr_eq(&c.before, &ex.before)));
}

#[test]
fn a_growing_change_keeps_its_place_and_fades_in_what_is_new() {
    let ex = Example::new();
    let mut h = Headless::new();
    let until = |n: usize| {
        let mut c = simple("r", &ex.before, &ex.steps[n].after);
        c.working = true;
        c
    };
    h.show_change(&ex.steps[0].after, until(0));
    rest(&mut h);
    assert!(h.find("Working…").is_some() && h.find("Keep").is_none());
    h.app.diff_view.visit(1);
    let key = comparison(&h).key(1);
    assert!(h.app.diff_view.open.as_ref().is_some_and(|o| o.births.is_empty()));
    h.app.diff_view.set_mode(Mode::Slider);
    h.until_shown();
    h.app.circuit = Arc::clone(&ex.steps[2].after);
    h.app.revision += 1;
    h.app.diff_view.show(until(2));
    h.until("the larger change", |app| app.diff_view.is_complete(app));
    let open = h.app.diff_view.open.as_ref().expect("open");
    assert_eq!(open.mode, Mode::Slider);
    assert_eq!(open.current.and_then(|i| comparison(&h).key(i)), key);
    assert!(open.births.len() >= 4, "{}", open.births.len());
    assert!(matches!(key, Some(EntryKey::Component(id)) if !open.births.contains_key(&id)));
    h.app.diff_view.set_working(&ChangeId("r".into()), false);
    h.app.diff_view.set_reduce_motion(true);
    h.app.diff_view.show(simple("r", &ex.before, &ex.steps[3].after));
    h.app.circuit = ex.after();
    h.until_shown();
    assert!(h.app.diff_view.open.as_ref().is_some_and(|o| o.births.is_empty()), "reduced motion");
    assert!(h.find("Keep").is_some());
}

#[test]
fn the_buttons_only_report() {
    let (mut h, ex) = with_example();
    let id = ChangeId("request-1".into());
    rest(&mut h);
    let revision = h.app.revision;
    h.click("Keep");
    h.click("Undo");
    assert_eq!(reported(&mut h), [DiffAction::Keep(id.clone()), DiffAction::Undo(id.clone())]);
    assert_eq!(reported(&mut h), []);
    assert_eq!(h.app.revision, revision);
    h.app.circuit = Arc::new(Circuit::new());
    h.show_change(&ex.before, ex.change(DiffKind::Proposal));
    rest(&mut h);
    for text in ["Accept", "Reject", "Ask for changes"] {
        h.click(text);
    }
    let [a, r, c] = [DiffAction::Accept, DiffAction::Reject, DiffAction::AskForChanges].map(|f| f(id.clone()));
    assert_eq!(reported(&mut h), [a, r, c]);
}

#[test]
fn escape_closes_the_comparison_last() {
    let (mut h, ex) = with_example();
    let id = h.app.circuit.components().next().expect("some").id;
    // Typing a label.
    h.app.selection = Some(id);
    h.pass(vec![]);
    h.ctx.memory_mut(|m| m.request_focus(crate::labels::field_id(id)));
    h.pass(vec![Event::Text("Q".into())]);
    h.key(Key::Escape);
    assert!(h.app.diff_view.showing().is_some(), "the field had the keyboard");
    // A wire being drawn goes first.
    h.app.tool = crate::app::Tool::Wire;
    let start = bw_core::WireEnd::Pin(super::shots::pin(id, 0));
    let draft = crate::canvas::WireDraft { start, start_pos: GridPos::new(0, 0), bends: vec![], vertical_first: false };
    h.app.wire_draft = Some(draft);
    h.key(Key::Escape);
    assert!(h.app.wire_draft.is_none() && h.app.diff_view.showing().is_some());
    h.key(Key::Escape);
    assert!(h.app.diff_view.showing().is_none());
    assert_eq!(reported(&mut h), [DiffAction::Closed(ex.change(APPLIED).id)]);
    assert_eq!(h.app.tool, crate::app::Tool::Wire, "the key was used up");
}

#[test]
fn next_and_previous_go_around_and_move_the_view() {
    let (mut h, _) = with_example();
    rest(&mut h);
    let n = comparison(&h).entries.len();
    let current = |h: &Headless| h.app.diff_view.open.as_ref().and_then(|o| o.current);
    let mut seen = Vec::new();
    for _ in 0..n {
        h.next_change(true);
        seen.push(current(&h));
        rest(&mut h);
        let i = current(&h).expect("at one");
        let Some((lo, hi)) = comparison(&h).entries[i].area else { continue };
        let on_screen = |w: Vec2| h.app.camera.world_to_screen(w, h.app.canvas_size);
        let free = h.app.canvas_size - Vec2::new(0.0, h.app.diff_view.insets.bottom);
        assert!(on_screen(lo).cmpge(Vec2::ZERO).all() && on_screen(hi).cmple(free).all(), "entry {i} is in view");
    }
    assert_eq!(seen, (0..n).map(Some).collect::<Vec<_>>());
    h.next_change(true);
    assert_eq!(current(&h), Some(0));
    h.next_change(false);
    assert_eq!(current(&h), Some(n - 1));
    rest(&mut h);
    assert!(h.app.diff_view.flight.is_none());
}

#[test]
fn a_click_on_a_mark_selects_its_entry() {
    let (mut h, _) = with_example();
    rest(&mut h);
    let c = comparison(&h);
    let added = c.parts.iter().find(|p| p.class == super::comparison::Class::Added).expect("one");
    let r = added.new.expect("new");
    h.button(GridPos::new(i32::midpoint(r.min.x, r.max.x), i32::midpoint(r.min.y, r.max.y)), true);
    h.button(GridPos::new(i32::midpoint(r.min.x, r.max.x), i32::midpoint(r.min.y, r.max.y)), false);
    let open = h.app.diff_view.open.as_ref().expect("open");
    assert_eq!(open.current, Some(added.entry as usize));
    assert_eq!(h.app.selection, Some(added.id), "the live circuit can still be used");
}

#[test]
fn a_live_change_follows_every_edit() {
    let mut h = Headless::new();
    led(&mut h.app, 0);
    let before = Arc::clone(&h.app.circuit);
    let change = Change { after: After::Live, ..simple("live", &before, &before) };
    h.app.diff_view.show(change);
    h.until_shown();
    assert!(comparison(&h).entries.is_empty());
    let new = led(&mut h.app, 10);
    h.until("the new part", |app| {
        let shown = app.diff_view.open.as_ref().and_then(|o| o.shown.as_ref());
        shown.is_some_and(|s| s.comparison.parts.iter().any(|p| p.id == new))
    });
    h.app.undo();
    h.until("the undo", |app| {
        let shown = app.diff_view.open.as_ref().and_then(|o| o.shown.as_ref());
        shown.is_some_and(|s| s.comparison.parts.is_empty())
    });
}

/// When the circuit is no longer that of the change, its marks are not put
/// on it: the version they belong to is shown, and cannot be edited.
#[test]
fn another_circuit_than_the_change_is_never_marked() {
    let (mut h, ex) = with_example();
    let view_only = |h: &Headless| {
        let shown = h.app.diff_view.open.as_ref().and_then(|o| o.shown.as_ref());
        shown.map(|s| s.sides.iter().any(|s| !s.live))
    };
    assert_eq!(view_only(&h), Some(false));
    // A toggled switch is not another circuit.
    h.app.toggle_root_switch(ComponentId(0), true, bw_core::SwitchMode::Toggle).expect("a switch");
    h.pass(vec![]);
    assert_eq!(view_only(&h), Some(false));
    let moved = ComponentId(1);
    h.app.edit_move(moved, GridPos::new(-20, 8));
    h.pass(vec![]);
    assert_ne!(view_only(&h), Some(false), "not for a single frame");
    h.until_shown();
    assert_eq!(view_only(&h), Some(true));
    h.app.selection = Some(moved);
    h.pass(vec![]);
    h.key(Key::Delete);
    assert!(h.app.circuit.component(moved).is_some(), "what is not shown cannot be deleted");
    // A step that is not the last one is an older version, too.
    h.app.circuit = ex.after();
    h.app.revision += 1;
    h.until_shown();
    assert_eq!(view_only(&h), Some(false));
    h.app.diff_view.set_mode(Mode::Steps);
    h.until_shown();
    assert_eq!(view_only(&h), Some(true), "the first step");
    let at = h.find("Step 1 of 4").expect("shown");
    h.click_at(at + vec2(50.0, 0.0));
    h.until_shown();
    assert!(h.find("Step 2 of 4").is_some());
    assert_eq!(view_only(&h), Some(true));
}

#[test]
fn a_proposal_is_drawn_on_the_unchanged_circuit() {
    let (mut h, ex) = (Headless::new(), Example::new());
    h.show_change(&ex.before, ex.change(DiffKind::Proposal));
    let open = h.app.diff_view.open.as_ref().expect("open");
    let shown = open.shown.as_ref().expect("shown");
    assert_eq!(shown.on, overlay::On::Before);
    assert!(shown.sides[0].live && Arc::ptr_eq(&shown.sides[0].circuit, &ex.before));
}

#[test]
fn the_divider_is_dragged_without_moving_the_view() {
    let (mut h, _) = with_example();
    h.app.diff_view.set_mode(Mode::Slider);
    h.until_shown();
    rest(&mut h);
    let camera = h.app.camera;
    let canvas = h.canvas_rect();
    let from = canvas.center() - vec2(0.0, 100.0);
    let to = from + vec2(-120.0, 10.0);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    h.pass(vec![Event::PointerMoved(from)]);
    h.pass(vec![button(from, true)]);
    h.pass(vec![Event::PointerMoved(from - vec2(60.0, 0.0))]);
    h.pass(vec![Event::PointerMoved(to)]);
    h.pass(vec![button(to, false)]);
    let split = h.app.diff_view.open.as_ref().expect("open").split;
    assert!((super::divider(canvas, split) - to.x).abs() < 2.0, "{split}");
    assert_eq!(h.app.camera, camera);
}

#[test]
fn inside_a_macro_there_is_only_a_way_back() {
    let mut h = Headless::new();
    let mut def = MacroDef::new("Box");
    add(&mut def.body, gate(GateOp::And), 0, 0, "");
    let mut c = Circuit::new();
    let id = c.macros().free_id().expect("room");
    c.apply(&bw_core::Edit::DefineMacro { id, def: Arc::new(def) }).expect("valid");
    let shape = c.macros().get(id).expect("defined").shape;
    let before = Arc::new(c.clone());
    let inst = add(&mut c, ComponentKind::Macro(shape), 0, 0, "M1");
    let after = Arc::new(c);
    h.show_change(&after, simple("m", &before, &after));
    h.app.enter_instance(inst);
    rest(&mut h);
    assert!(h.find("Keep").is_none());
    assert_eq!(h.app.levels.len(), 1);
    h.click("Back to main circuit");
    h.pass(vec![]);
    assert!(h.app.levels.is_empty());
    assert!(h.find("Keep").is_some());
    // Going to a part of the main circuit also leaves the macro.
    h.app.enter_instance(inst);
    h.pass(vec![]);
    h.app.diff_view.go_to(inst);
    rest(&mut h);
    assert!(h.app.levels.is_empty());
    let mid = h.app.circuit.component(inst).map(bw_core::Component::bounds).expect("there");
    let at = h.app.camera.world_to_screen(super::comparison::world(mid.min), h.app.canvas_size);
    assert!(at.cmpge(Vec2::ZERO).all() && at.cmple(h.app.canvas_size).all(), "{at}");
    // One that does not exist changes nothing.
    let camera = h.app.camera;
    h.app.diff_view.go_to(ComponentId(999));
    rest(&mut h);
    assert_eq!(h.app.camera, camera);
}

#[test]
fn another_project_ends_the_comparison() {
    let (mut h, _) = with_example();
    h.app.replace_circuit(Circuit::new(), "other".into(), None);
    h.settle();
    assert!(h.app.diff_view.showing().is_none());
    assert!(h.app.diff_view.pictures.scene(&h.app.circuit).is_none());
}

#[test]
fn behaviour_is_worked_out_only_when_asked_for() {
    let (mut h, _) = with_example();
    assert!(h.app.diff_view.open.as_ref().is_some_and(|o| o.behaviour.is_none()));
    h.app.diff_view.set_mode(Mode::Behaviour);
    h.until("the truth table", |app| app.diff_view.has_behaviour());
    assert!(h.find("Overlay").is_some());
}

#[test]
fn a_card_gets_its_picture_and_counts() {
    let mut h = Headless::new();
    let ex = Example::new();
    let picture = h.app.diff_view.picture(&ex.before, &ex.after());
    h.until("the picture", |_| picture.summary().is_some());
    assert_eq!(picture.counts().map(|c| (c.added, c.removed)), Some((4, 2)));
    assert!(picture.is_visible() && picture.summary().is_some_and(|s| s.contains("4 components")));
    let out = h.ctx.clone().run_ui(egui::RawInput::default(), |ui| {
        let rect = Rect::from_min_size(egui::pos2(5.0, 5.0), vec2(200.0, 100.0));
        super::paint_change_thumb(ui.painter(), rect, &picture, SymbolStyle::Ansi, false);
        // Scrolled: the same shapes elsewhere.
        super::paint_change_thumb(ui.painter(), rect.translate(vec2(0.0, 30.0)), &picture, SymbolStyle::Ansi, false);
    });
    assert!(out.shapes.len() > 20);
}

/// A 100,000-component circuit with thousands of changes: the work of a
/// frame does not depend on its size.
#[test]
fn a_huge_comparison_stays_smooth() {
    let (a, b) = large(100_000, 12_000);
    let t = Instant::now();
    let cmp = Comparison::build(&a, &b);
    let build = t.elapsed();
    println!("comparison: {} marks, {} wires, {build:?} (off the UI thread)", cmp.parts.len(), cmp.lines.len());
    assert!(cmp.parts.len() > 5_000);
    let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1400.0, 900.0));
    let births = std::collections::HashMap::new();
    for on in [overlay::On::After, overlay::On::Before] {
        for (zoom, center) in
            [(0.4, (1280.0, 1500.0)), (2.0, (700.0, 100.0)), (5.0, (700.0, 100.0)), (16.0, (700.0, 60.0))]
        {
            let camera = bw_render::Camera { center: Vec2::new(center.0, center.1), zoom };
            let view = overlay::View { camera, rect };
            let look = overlay::Look { view, on, style: SymbolStyle::Ansi, labels: true, current: None };
            let t = Instant::now();
            let marks = overlay::Marks::build(&cmp, &look, &births, 0.0);
            let took = t.elapsed();
            println!("{on:?} at zoom {zoom}: {} drawn, grouped: {}, {took:?}", marks.drawn, marks.grouped);
            // Generous: an unoptimised build on a busy machine.
            assert!(took < Duration::from_millis(400), "{took:?}");
        }
    }
    let mut h = Headless::new();
    h.show_change(&b, simple("huge", &a, &b));
    h.app.fit_view();
    rest(&mut h);
    let t = Instant::now();
    for _ in 0..30 {
        h.app.camera.pan_by(Vec2::new(3.0, 1.0));
        h.pass(vec![]);
    }
    println!("one frame of the whole app while panning: {:?}", t.elapsed() / 30);
    let t = Instant::now();
    for _ in 0..30 {
        h.pass(vec![]);
    }
    println!("one frame at rest: {:?}", t.elapsed() / 30);
}
