//! Component labels (`U1`, `CLK`) on the canvas and in Properties.
//!
//! On the canvas a label sits just outside the body, on the first side
//! without pins (above, right, below, left), so it does not cover the wires
//! and follows the rotation. They are drawn with the egui painter from what
//! the scene's R-tree finds in view, from [`MIN_ZOOM`] on and at most
//! [`MAX_DRAWN`] per frame: the cost depends on the screen, not on how many
//! components are labelled.
//!
//! In Properties a label is typed into a draft that shows at once what is
//! wrong with it, and is applied on Enter or when the field loses the focus.

use std::sync::Arc;

use bw_core::{
    Circuit, Component, ComponentId, Edit, GridPos, MAX_LABEL_LEN, MacroId, PinSide, Rotation, is_valid_label,
};
use bw_render::Item;
use egui::{Align2, Color32, FontId, Rect};
use glam::Vec2;

use crate::app::BitwerkApp;
use crate::canvas::DragState;
use crate::journal::component_name;

/// Labels are drawn from this zoom (points per grid unit) on: below it they
/// would be larger than the parts they name.
const MIN_ZOOM: f32 = 7.0;
/// Most labels drawn in one frame.
const MAX_DRAWN: usize = 1_500;
/// Distance from the body, in points.
const GAP: f32 = 4.0;
const COLOR: Color32 = Color32::from_rgb(190, 214, 255);

/// Side of a body (rotated, as on the canvas) a label is put on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Above,
    Right,
    Below,
    Left,
}

/// The first side without pins; above if every side has some.
fn side_of(c: &Component) -> Side {
    /// Clockwise, in the order of preference.
    const SIDES: [Side; 4] = [Side::Above, Side::Right, Side::Below, Side::Left];
    let turns = match c.rotation {
        Rotation::R0 => 0,
        Rotation::R90 => 1,
        Rotation::R180 => 2,
        Rotation::R270 => 3,
    };
    let mut taken = [false; 4];
    for side in (0..c.kind.pin_count()).filter_map(|pin| c.kind.pin_side(pin)) {
        let unrotated = match side {
            PinSide::Top => 0,
            PinSide::Right => 1,
            PinSide::Bottom => 2,
            PinSide::Left => 3,
        };
        taken[(unrotated + turns) % 4] = true;
    }
    SIDES.into_iter().zip(taken).find(|(_, t)| !t).map_or(Side::Above, |(s, _)| s)
}

/// Where the text goes relative to the body at `min..max` (screen).
fn anchor(side: Side, body: Rect) -> (egui::Pos2, Align2) {
    match side {
        Side::Above => (body.center_top() - egui::vec2(0.0, GAP), Align2::CENTER_BOTTOM),
        Side::Right => (body.right_center() + egui::vec2(GAP, 0.0), Align2::LEFT_CENTER),
        Side::Below => (body.center_bottom() + egui::vec2(0.0, GAP), Align2::CENTER_TOP),
        Side::Left => (body.left_center() - egui::vec2(GAP, 0.0), Align2::RIGHT_CENTER),
    }
}

/// Text size at a zoom, in whole points: every size used costs room in the
/// font atlas.
fn text_size(zoom: f32) -> f32 {
    (0.9 * zoom).round().clamp(9.0, 18.0)
}

/// A labelled component in view.
#[derive(Debug, PartialEq)]
struct Placed<'a> {
    text: &'a str,
    side: Side,
    /// Body in world units.
    min: Vec2,
    max: Vec2,
}

#[allow(clippy::cast_precision_loss, reason = "grid coordinates are far below 2^24 in practice")]
fn world(p: GridPos) -> Vec2 {
    Vec2::new(p.x as f32, p.y as f32)
}

/// The labels in the world rectangle `lo..hi`. The component being dragged
/// carries its label to where it would land.
fn visible<'a>(
    circuit: &'a Circuit,
    scene: &bw_render::Scene,
    lo: Vec2,
    hi: Vec2,
    dragged: Option<(ComponentId, GridPos)>,
) -> Vec<Placed<'a>> {
    let place = |c: &Component, pos: GridPos| {
        let b = c.bounds();
        let min = world(pos);
        circuit.label(c.id).map(|text| Placed { text, side: side_of(c), min, max: min + world(b.max) - world(b.min) })
    };
    let mut out = Vec::new();
    if circuit.labels().len() == 0 {
        return out;
    }
    if let Some((id, to)) = dragged {
        out.extend(circuit.component(id).and_then(|c| place(c, to)));
    }
    // Labels reach a little into view from bodies just outside it.
    let margin = Vec2::splat(2.0);
    scene.query(lo - margin, hi + margin, |it| {
        let Item::Body(slot) = it else { return };
        if out.len() >= MAX_DRAWN {
            return;
        }
        // The scene may lag a rebuild behind: the circuit decides.
        let Some(c) = scene.body_id(slot).and_then(|id| circuit.component(id)) else { return };
        if dragged.is_none_or(|(id, _)| id != c.id) {
            out.extend(place(c, c.pos));
        }
    });
    out
}

/// Draws the labels of the circuit on the canvas.
pub fn draw(app: &BitwerkApp, painter: &egui::Painter, rect: Rect) {
    if !app.show_labels {
        return;
    }
    let dragged = match app.drag {
        Some(DragState::Component { id, to, .. }) => Some((id, to)),
        _ => None,
    };
    draw_of(app.shown(), &app.scene, &app.camera, painter, rect, dragged);
}

/// Draws the labels of a circuit whose scene is shown in `rect`.
pub(crate) fn draw_of(
    circuit: &Circuit,
    scene: &bw_render::Scene,
    camera: &bw_render::Camera,
    painter: &egui::Painter,
    rect: Rect,
    dragged: Option<(ComponentId, GridPos)>,
) {
    let zoom = camera.zoom;
    if zoom < MIN_ZOOM {
        return;
    }
    let viewport = Vec2::new(rect.width(), rect.height());
    let (lo, hi) = camera.visible_rect(viewport);
    let to_screen = |w: Vec2| {
        let s = camera.world_to_screen(w, viewport);
        rect.min + egui::vec2(s.x, s.y)
    };
    for l in visible(circuit, scene, lo, hi, dragged) {
        paint(painter, l.side, l.text, Rect::from_min_max(to_screen(l.min), to_screen(l.max)), zoom, COLOR);
    }
}

fn paint(painter: &egui::Painter, side: Side, text: &str, body: Rect, zoom: f32, color: Color32) {
    let font = FontId::proportional(text_size(zoom));
    let (at, align) = anchor(side, body);
    // A dark copy underneath keeps it readable on top of wires.
    painter.text(at + egui::vec2(1.0, 1.0), align, text, font.clone(), Color32::from_black_alpha(200));
    painter.text(at, align, text, font, color);
}

/// Draws the label of a component that is not in the scene, whose body is
/// at `body` on the screen.
pub(crate) fn draw_one(painter: &egui::Painter, c: &Component, text: &str, body: Rect, zoom: f32, color: Color32) {
    if zoom >= MIN_ZOOM {
        paint(painter, side_of(c), text, body, zoom, color);
    }
}

/// About the room a label takes on the screen; nothing when labels are not
/// drawn at this zoom.
pub(crate) fn room(c: &Component, text: &str, body: Rect, zoom: f32) -> Option<Rect> {
    (zoom >= MIN_ZOOM).then(|| {
        let size = text_size(zoom);
        let (at, align) = anchor(side_of(c), body);
        #[allow(clippy::cast_precision_loss, reason = "a short label")]
        let width = text.len() as f32 * size * 0.6;
        align.anchor_size(at, egui::vec2(width, size * 1.2))
    })
}

/// A label being typed.
#[derive(Debug)]
pub struct LabelDraft {
    id: ComponentId,
    /// Definition open on the canvas (the same number exists in each).
    place: Option<MacroId>,
    /// Label the draft started from (another stored label resets it).
    base: String,
    text: String,
}

/// Checks a typed label for component `id`: the label to store (`None`:
/// remove it), or what is wrong.
///
/// # Errors
/// Not a valid label, or the label of another component.
pub fn check(c: &Circuit, id: ComponentId, text: &str) -> Result<Option<Arc<str>>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if !is_valid_label(text) {
        return Err(if text.len() > MAX_LABEL_LEN && text.is_ascii() {
            format!("Too long: at most {MAX_LABEL_LEN} characters")
        } else if text.starts_with(|c: char| c.is_ascii_digit()) {
            "Start with a letter or _".into()
        } else {
            "Use only letters without accents, digits and _ (no spaces)".into()
        });
    }
    match c.find_label(text) {
        Some(o) if o != id => Err(match c.component(o) {
            Some(comp) => format!("{text} is already the label of {} #{}", comp.kind.label(), o.0),
            None => format!("{text} is already in use"),
        }),
        _ => Ok(Some(text.into())),
    }
}

/// Stores a typed label if it is valid and different.
fn apply(app: &mut BitwerkApp, id: ComponentId, text: &str) {
    let new = match check(app.shown(), id, text) {
        Ok(l) => l,
        Err(e) => {
            app.status = format!("Label of {} not changed: {e}", component_name(app.shown(), id));
            return;
        }
    };
    if app.shown().label(id) != new.as_deref()
        && let Err(e) = app.apply_edit(Edit::SetLabel(id, new))
    {
        app.status = e.to_string();
    }
}

/// Finishes a draft whose component is no longer the one in Properties (the
/// user typed a label and went straight to another part).
pub fn settle_draft(app: &mut BitwerkApp) {
    let shown = if app.multi.is_empty() && app.selected_segment.is_none() { app.selection } else { None };
    if app.prop_drafts.label.as_ref().is_none_or(|d| shown == Some(d.id) && d.place == app.current_def()) {
        return;
    }
    if let Some(d) = app.prop_drafts.label.take()
        && d.place == app.current_def()
        && d.text.trim() != d.base
        && app.shown().component(d.id).is_some()
        && app.shown().label(d.id).unwrap_or_default() == d.base
    {
        apply(app, d.id, &d.text);
    }
}

/// Focus id of the label field of component `id`. Each has its own, so
/// that the focus does not jump to the next component selected.
pub(crate) fn field_id(id: ComponentId) -> egui::Id {
    egui::Id::unique(("component-label", id.0))
}

/// The label field of the Properties panel.
pub fn editor(app: &mut BitwerkApp, ui: &mut egui::Ui, id: ComponentId) {
    let stored = app.shown().label(id).unwrap_or_default().to_string();
    let place = app.current_def();
    if app.prop_drafts.label.as_ref().is_none_or(|d| d.id != id || d.place != place || d.base != stored) {
        app.prop_drafts.label = Some(LabelDraft { id, place, text: stored.clone(), base: stored.clone() });
    }
    let Some(d) = app.prop_drafts.label.as_mut() else { return };
    let resp = ui
        .horizontal(|ui| {
            ui.label("label");
            ui.add(
                egui::TextEdit::singleline(&mut d.text)
                    .id(field_id(id))
                    .hint_text("none")
                    // Room to see that a pasted text is too long.
                    .char_limit(2 * MAX_LABEL_LEN)
                    .desired_width(f32::INFINITY),
            )
        })
        .inner
        .on_hover_text("A name for this component, such as U1 or CLK");
    // Escape gives up the focus too, so it must undo the typing first.
    if (resp.has_focus() || resp.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        d.text.clone_from(&stored);
    }
    let text = d.text.clone();
    if let Err(e) = check(app.shown(), id, &text) {
        ui.colored_label(Color32::LIGHT_RED, e);
    } else if resp.lost_focus() {
        apply(app, id, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::{Headless, led};
    use bw_core::{ComponentKind, FlipFlopType, GateOp};
    use bw_render::Scene;

    fn gate(c: &mut Circuit, x: i32, rotation: Rotation) -> ComponentId {
        let kind = ComponentKind::Gate { op: GateOp::And, inputs: 2 };
        c.add_component(kind, GridPos::new(x, 0), rotation).expect("room")
    }

    #[test]
    fn a_label_is_put_where_there_are_no_pins() {
        let mut c = Circuit::new();
        let sides: Vec<Side> = [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270]
            .into_iter()
            .map(|r| {
                let id = gate(&mut c, 0, r);
                side_of(c.component(id).expect("added"))
            })
            .collect();
        assert_eq!(sides, [Side::Above, Side::Right, Side::Above, Side::Right]);
        // Preset and clear pins are above and below: all sides are taken.
        let ff = c.add_component(ComponentKind::flip_flop(FlipFlopType::D), GridPos::new(0, 0), Rotation::R0);
        assert_eq!(side_of(c.component(ff.expect("room")).expect("added")), Side::Above);
    }

    #[test]
    fn only_labels_in_view_are_drawn_and_the_dragged_one_moves() {
        let mut c = Circuit::new();
        let ids: Vec<_> = (0..100).map(|i| gate(&mut c, i * 10, Rotation::R0)).collect();
        for (i, id) in ids.iter().enumerate().filter(|(i, _)| *i != 1) {
            c.set_label(*id, Some(format!("U{i}").into())).expect("free");
        }
        let scene = Scene::build(&c, 1);
        let names = |dragged| {
            let mut v: Vec<(String, Vec2)> = visible(&c, &scene, Vec2::ZERO, Vec2::new(24.0, 10.0), dragged)
                .into_iter()
                .map(|p| (p.text.to_string(), p.min))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        assert_eq!(names(None), [("U0".into(), Vec2::ZERO), ("U2".into(), Vec2::new(20.0, 0.0))]);
        let moved = names(Some((ids[2], GridPos::new(4, 7))));
        assert_eq!(moved, [("U0".into(), Vec2::ZERO), ("U2".into(), Vec2::new(4.0, 7.0))]);
    }

    /// The number of labelled parts does not matter, only the view does.
    #[test]
    fn a_huge_labelled_circuit_costs_what_is_in_view() {
        let mut c = Circuit::new();
        for i in 0..100_000 {
            let pos = GridPos::new((i % 400) * 8, (i / 400) * 8);
            let id = c.add_component(ComponentKind::Led, pos, Rotation::R0).expect("room");
            c.set_label(id, Some(format!("U{i}").into())).expect("free");
        }
        let scene = Scene::build(&c, 1);
        let t = std::time::Instant::now();
        let few = visible(&c, &scene, Vec2::ZERO, Vec2::new(200.0, 120.0), None).len();
        let one_view = t.elapsed();
        assert!((300..=500).contains(&few), "{few}");
        assert_eq!(visible(&c, &scene, Vec2::ZERO, Vec2::splat(1e5), None).len(), MAX_DRAWN);
        println!("labels in view: {few} of 100000 in {one_view:?}");
        // Generous: an unoptimised build on a busy machine.
        assert!(one_view < std::time::Duration::from_millis(100), "{one_view:?}");
    }

    #[test]
    fn typed_labels_are_checked_with_a_reason() {
        let mut c = Circuit::new();
        let (a, b) = (gate(&mut c, 0, Rotation::R0), gate(&mut c, 10, Rotation::R0));
        c.set_label(a, Some("U1".into())).expect("free");
        assert_eq!(check(&c, b, " U2 "), Ok(Some("U2".into())));
        assert_eq!(check(&c, b, "  "), Ok(None));
        assert_eq!(check(&c, a, "U1"), Ok(Some("U1".into())), "its own label");
        assert_eq!(check(&c, b, "U1"), Err("U1 is already the label of AND #0".into()));
        assert!(check(&c, b, "1U").is_err_and(|e| e.contains("Start with a letter")));
        assert!(check(&c, b, "a b").is_err_and(|e| e.contains("no spaces")));
        assert!(check(&c, b, "Saída").is_err_and(|e| e.contains("accents")));
        assert!(check(&c, b, &"x".repeat(33)).is_err_and(|e| e.contains("at most 32")));
    }

    /// Types `text` into the label field of `id` (selected, focused).
    fn type_label(h: &mut Headless, id: ComponentId, text: &str) {
        h.app.selection = Some(id);
        h.pass(vec![]);
        h.ctx.memory_mut(|m| m.request_focus(field_id(id)));
        h.pass(vec![egui::Event::Text(text.into())]);
    }

    #[test]
    fn a_label_is_typed_in_properties() {
        let mut h = Headless::new();
        let (a, b, c) = (led(&mut h.app, 0), led(&mut h.app, 10), led(&mut h.app, 20));
        type_label(&mut h, a, "U1");
        assert_eq!(h.app.circuit.label(a), None, "still typing");
        h.key(egui::Key::Enter);
        assert_eq!(h.app.circuit.label(a), Some("U1"));
        // Going straight to another component keeps what was typed…
        type_label(&mut h, b, "U2");
        h.app.selection = Some(c);
        h.pass(vec![]);
        assert_eq!((h.app.circuit.label(b), h.app.circuit.label(c)), (Some("U2"), None));
        // …unless it cannot be used, which is said.
        type_label(&mut h, c, "U1");
        h.key(egui::Key::Enter);
        assert_eq!(h.app.circuit.label(c), None);
        h.app.selection = None;
        h.pass(vec![]);
        assert!(h.app.status.contains("U1 is already the label of LED #0"), "{}", h.app.status);
        // Escape gives up.
        type_label(&mut h, c, "U3");
        h.key(egui::Key::Escape);
        assert_eq!(h.app.circuit.label(c), None);
        h.app.undo();
        assert_eq!((h.app.circuit.label(a), h.app.circuit.label(b)), (Some("U1"), None));
    }
}
