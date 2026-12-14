//! The compare bar and what belongs to it: the list of changes, the truth
//! table, the divider of the slider, and the note shown while a macro is
//! open.

use bw_control::behaviour::BehaviourDiff;
use egui::{Align, Align2, Area, Button, Color32, CursorIcon, Frame, Id, Layout, Order, Pos2, Rect, RichText, Sense};
use egui::{Shape, Stroke, Ui, pos2, vec2};

use super::comparison::{Class, Comparison, Subject};
use super::overlay::{View, color, sign};
use super::{DiffAction, DiffKind, DiffView, Mode, divider};
use crate::app::BitwerkApp;

/// Between the bar and the edges of the canvas.
const MARGIN: f32 = 10.0;
/// Width of the change list.
const LIST: f32 = 250.0;
const ROW: f32 = 34.0;

/// A button that was pressed.
enum Press {
    Mode(Mode),
    Entry(usize),
    Neighbour(bool),
    Step(usize),
    List,
    Action(DiffAction),
    Close,
}

/// Draws the bar, the list, the truth table and the divider.
pub fn show(diff: &mut DiffView, ui: &Ui, rect: Rect) {
    let mut pressed = Vec::new();
    slider(diff, ui, rect);
    let bar = area("diff-bar", rect)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(rect.center_bottom() - vec2(0.0, MARGIN))
        .show(ui.ctx(), |ui| {
            Frame::window(ui.style()).inner_margin(8.0).show(ui, |ui| bar(diff, ui, rect.width(), &mut pressed));
        })
        .response
        .rect;
    diff.insets.bottom = bar.height() + MARGIN;
    diff.insets.right = 0.0;
    let above = Rect::from_min_max(rect.min, pos2(rect.right(), bar.top() - MARGIN));
    if diff.list_open {
        let width = LIST.min(rect.width() - 2.0 * MARGIN);
        area("diff-list", rect).pivot(Align2::RIGHT_TOP).fixed_pos(above.right_top() + vec2(-MARGIN, MARGIN)).show(
            ui.ctx(),
            |ui| {
                Frame::window(ui.style()).inner_margin(6.0).show(ui, |ui| {
                    ui.set_width(width - 12.0);
                    ui.set_max_height(above.height() - 2.0 * MARGIN - 14.0);
                    list(diff, ui, &mut pressed);
                });
            },
        );
        diff.insets.right = width + MARGIN;
    }
    if diff.mode() == Some(Mode::Behaviour) {
        area("diff-behaviour", rect).pivot(Align2::CENTER_BOTTOM).fixed_pos(above.center_bottom()).show(
            ui.ctx(),
            |ui| {
                Frame::window(ui.style()).inner_margin(10.0).show(ui, |ui| {
                    ui.set_max_size(vec2(
                        (rect.width() - 4.0 * MARGIN).min(620.0),
                        (above.height() - 4.0 * MARGIN).min(320.0),
                    ));
                    behaviour(diff, ui);
                });
            },
        );
    }
    for p in pressed {
        match p {
            Press::Mode(m) => diff.set_mode(m),
            Press::Entry(i) => diff.visit(i),
            Press::Neighbour(forward) => {
                if let Some(i) = diff.neighbour(forward) {
                    diff.visit(i);
                }
            }
            Press::Step(i) => {
                if let Some(o) = &mut diff.open {
                    o.step = i;
                }
            }
            Press::List => diff.list_open = !diff.list_open,
            Press::Action(a) => diff.actions.push(a),
            Press::Close => diff.dismiss(),
        }
        ui.ctx().request_repaint();
    }
}

/// A panel over the canvas.
fn area(name: &'static str, canvas: Rect) -> Area {
    Area::new(Id::unique(name)).order(Order::Middle).constrain_to(canvas).movable(false).fade_in(false)
}

// ---- bar -------------------------------------------------------------------

fn bar(diff: &DiffView, ui: &mut Ui, room: f32, pressed: &mut Vec<Press>) {
    let Some(open) = &diff.open else { return };
    // All buttons in one row, if there is room.
    let row = if open.change.kind == DiffKind::Proposal { 690.0 } else { 590.0 };
    let width = (room - 2.0 * MARGIN - 18.0).min(row);
    let wide = width >= row;
    ui.set_width(width);
    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
    let comparison = open.shown.as_ref().map(|s| &*s.comparison);
    ui.allocate_ui_with_layout(vec2(width, 20.0), Layout::right_to_left(Align::Center), |ui| {
        if icon_button(ui, Icon::Close, "Close the comparison (Esc)").clicked() {
            pressed.push(Press::Close);
        }
        match comparison {
            Some(c) => counts(ui, c),
            None => {
                ui.weak("Comparing…");
            }
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(&open.change.title).strong()).truncate());
        });
    });
    if let Some(text) = past(open) {
        ui.weak(text);
    }
    if open.mode == Mode::Steps {
        steps(open, ui, pressed);
    }
    let modes = |ui: &mut Ui, pressed: &mut Vec<Press>| modes(open, ui, wide, pressed);
    let browse = |ui: &mut Ui, pressed: &mut Vec<Press>| browse(diff, open, comparison, ui, pressed);
    let decide = |ui: &mut Ui, pressed: &mut Vec<Press>| decide(open, ui, pressed);
    if wide {
        ui.horizontal(|ui| {
            modes(ui, pressed);
            ui.separator();
            browse(ui, pressed);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| decide(ui, pressed));
        });
    } else {
        ui.horizontal(|ui| {
            modes(ui, pressed);
            browse(ui, pressed);
        });
        ui.horizontal(|ui| decide(ui, pressed));
    }
}

/// Says so when the picture is not the circuit being edited.
fn past(open: &super::Open) -> Option<&'static str> {
    let shown = open.shown.as_ref()?;
    let base = match (shown.sides.as_slice(), open.change.kind) {
        ([before, _], DiffKind::Proposal) => before,
        ([.., last], _) => last,
        ([], _) => return None,
    };
    if base.live || open.mode == Mode::Steps {
        return None;
    }
    Some(match open.change.kind {
        DiffKind::Applied => "The circuit has changed since. This is how it was right after this change.",
        DiffKind::Proposal => "The circuit has changed since. This is how it was when this was proposed.",
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Back,
    Forward,
    Close,
}

/// A small button with a drawn icon: the fonts have no arrows or crosses.
fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 18.0), Sense::click());
    let visuals = if ui.is_enabled() { *ui.style().interact(&resp) } else { ui.visuals().widgets.noninteractive };
    if icon != Icon::Close || resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, visuals.weak_bg_fill);
    }
    let ink = if ui.is_enabled() { visuals.fg_stroke.color } else { ui.visuals().weak_text_color() };
    let (mid, stroke) = (rect.center(), Stroke::new(1.6, ink));
    let line = |points: &[(f32, f32)]| {
        ui.painter().add(Shape::line(points.iter().map(|&(x, y)| mid + vec2(x, y)).collect(), stroke));
    };
    match icon {
        Icon::Back => line(&[(2.0, -4.0), (-2.0, 0.0), (2.0, 4.0)]),
        Icon::Forward => line(&[(-2.0, -4.0), (2.0, 0.0), (-2.0, 4.0)]),
        Icon::Close => {
            line(&[(-3.5, -3.5), (3.5, 3.5)]);
            line(&[(-3.5, 3.5), (3.5, -3.5)]);
        }
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    resp.on_hover_text(tip)
}

/// Text in which the arrows come from the only font that has them.
fn with_arrows(text: &str, size: f32, color: Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for (i, part) in text.split('→').enumerate() {
        if i > 0 {
            job.append("→", 0.0, egui::TextFormat::simple(egui::FontId::monospace(size), color));
        }
        job.append(part, 0.0, egui::TextFormat::simple(egui::FontId::proportional(size), color));
    }
    job
}

/// Signs and numbers: `+6 −2 ~3`.
fn counts(ui: &mut Ui, c: &Comparison) {
    let n = &c.set.counts;
    let connections = n.connected + n.disconnected;
    // Right to left.
    if connections > 0 {
        let text = format!("{connections} wired");
        ui.weak(text).on_hover_text(format!("{} connections added, {} removed", n.connected, n.disconnected));
    }
    let changed = n.changed + n.macros + usize::from(c.set.simulation.is_some());
    for (class, n) in
        [(Class::Changed, changed), (Class::Moved, n.moved), (Class::Removed, n.removed), (Class::Added, n.added)]
    {
        if n > 0 {
            let what = format!("{} {n}", class.verb());
            let tint = color(class, ui.visuals().dark_mode);
            ui.spacing_mut().item_spacing.x = 3.0;
            ui.label(RichText::new(n.to_string()).color(tint).strong()).on_hover_text(&what);
            let (r, resp) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
            let mut shapes = Vec::new();
            sign(&mut shapes, class, r.center(), 4.0, Stroke::new(2.0, tint));
            ui.painter().extend(shapes);
            resp.on_hover_text(what);
            ui.add_space(5.0);
        }
    }
    if c.set.is_empty() {
        ui.weak("No changes");
    }
}

fn modes(open: &super::Open, ui: &mut Ui, wide: bool, pressed: &mut Vec<Press>) {
    let all = [
        (Mode::Overlay, "Overlay", "Before and after in one picture"),
        (Mode::Slider, "Slider", "Drag a divider between before and after"),
        (Mode::Steps, "Steps", "One batch at a time"),
        (Mode::Behaviour, "Behaviour", "The rows of the truth table that differ"),
    ];
    let usable = |m: Mode| m != Mode::Steps || !open.change.steps.is_empty();
    if !wide {
        let name = all.iter().find(|m| m.0 == open.mode).map_or("", |m| m.1);
        egui::ComboBox::from_id_salt("diff-mode").selected_text(name).width(90.0).show_ui(ui, |ui| {
            for (mode, name, tip) in all {
                let label = Button::selectable(open.mode == mode, name);
                if ui.add_enabled(usable(mode), label).on_hover_text(tip).clicked() {
                    pressed.push(Press::Mode(mode));
                }
            }
        });
        return;
    }
    ui.spacing_mut().item_spacing.x = 2.0;
    for (mode, name, tip) in all {
        let resp = ui.add_enabled(usable(mode), Button::selectable(open.mode == mode, name));
        if resp.on_hover_text(tip).on_disabled_hover_text("This change was made in one step").clicked() {
            pressed.push(Press::Mode(mode));
        }
    }
    ui.spacing_mut().item_spacing.x = 6.0;
}

/// Previous and next change, where we are, and the list.
fn browse(diff: &DiffView, open: &super::Open, comparison: Option<&Comparison>, ui: &mut Ui, pressed: &mut Vec<Press>) {
    let n = comparison.map_or(0, |c| c.entries.len());
    let step = |ui: &mut Ui, icon, tip| ui.add_enabled_ui(n > 0, |ui| icon_button(ui, icon, tip)).inner.clicked();
    if step(ui, Icon::Back, "Previous change") {
        pressed.push(Press::Neighbour(false));
    }
    let text = match open.current {
        Some(i) => format!("{} of {n}", i + 1),
        None if n == 1 => "1 change".into(),
        None => format!("{n} changes"),
    };
    let label = Button::selectable(diff.list_open, text).min_size(vec2(76.0, 0.0));
    if ui.add(label).on_hover_text("Show the list of changes").clicked() {
        pressed.push(Press::List);
    }
    if step(ui, Icon::Forward, "Next change") {
        pressed.push(Press::Neighbour(true));
    }
}

/// The buttons that decide, right to left.
fn decide(open: &super::Open, ui: &mut Ui, pressed: &mut Vec<Press>) {
    if open.change.working {
        ui.weak("Working…");
        return;
    }
    let id = || open.change.id.clone();
    let mut button = |ui: &mut Ui, text: &str, main: bool, tip: &str, action: DiffAction| {
        let mut b = Button::new(text);
        if main {
            let fill =
                if ui.visuals().dark_mode { Color32::from_rgb(30, 104, 58) } else { Color32::from_rgb(34, 139, 74) };
            b = Button::new(RichText::new(text).color(Color32::WHITE).strong()).fill(fill);
        }
        if ui.add(b).on_hover_text(tip).clicked() {
            pressed.push(Press::Action(action));
        }
    };
    match open.change.kind {
        DiffKind::Applied => {
            button(ui, "Keep", true, "Keep the change and remove the marks", DiffAction::Keep(id()));
            let tip = "Go back to how it was. A running simulation starts again.";
            button(ui, "Undo", false, tip, DiffAction::Undo(id()));
        }
        DiffKind::Proposal => {
            button(ui, "Accept", true, "Make this change in the circuit", DiffAction::Accept(id()));
            button(ui, "Reject", false, "Drop the proposal; nothing changes", DiffAction::Reject(id()));
            let tip = "Say what should be different";
            button(ui, "Ask for changes", false, tip, DiffAction::AskForChanges(id()));
        }
    }
}

fn steps(open: &super::Open, ui: &mut Ui, pressed: &mut Vec<Press>) {
    let n = open.change.steps.len();
    ui.horizontal(|ui| {
        let step =
            |ui: &mut Ui, can, icon, tip| ui.add_enabled_ui(can, |ui| icon_button(ui, icon, tip)).inner.clicked();
        if step(ui, open.step > 0, Icon::Back, "Previous step") {
            pressed.push(Press::Step(open.step - 1));
        }
        ui.label(format!("Step {} of {n}", open.step + 1));
        if step(ui, open.step + 1 < n, Icon::Forward, "Next step") {
            pressed.push(Press::Step(open.step + 1));
        }
        let title = open.change.steps.get(open.step).map_or("", |s| s.title.as_str());
        ui.add(egui::Label::new(title).truncate());
    });
}

// ---- list ------------------------------------------------------------------

fn list(diff: &mut DiffView, ui: &mut Ui, pressed: &mut Vec<Press>) {
    ui.horizontal(|ui| {
        ui.strong("Changes");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, Icon::Close, "Hide the list").clicked() {
                pressed.push(Press::List);
            }
        });
    });
    let Some(open) = diff.open.as_mut() else { return };
    let Some(shown) = &open.shown else {
        ui.weak("Comparing…");
        return;
    };
    let c = &shown.comparison;
    if c.entries.is_empty() {
        ui.weak("Nothing changed.");
        return;
    }
    let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, true]);
    if std::mem::take(&mut open.scroll)
        && let Some(i) = open.current
    {
        #[allow(clippy::cast_precision_loss, reason = "a place in a list")]
        let at = i as f32 * (ROW + ui.spacing().item_spacing.y) - ui.available_height() * 0.4;
        scroll = scroll.vertical_scroll_offset(at.max(0.0));
    }
    scroll.show_rows(ui, ROW, c.entries.len(), |ui, rows| {
        for i in rows {
            if entry(ui, c, i, open.current == Some(i)) {
                pressed.push(Press::Entry(i));
            }
        }
    });
}

/// One row: the sign, what, and how. Returns whether it was clicked.
fn entry(ui: &mut Ui, c: &Comparison, i: usize, current: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp.clicked();
    }
    let (class, title, detail) = c.describe(i);
    let visuals = ui.visuals();
    if current {
        ui.painter().rect_filled(rect, 4.0, visuals.selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let strong = if current { visuals.selection.stroke.color } else { visuals.strong_text_color() };
    let weak = if current { strong } else { visuals.weak_text_color() };
    let quiet = c.entries.get(i).is_some_and(|e| e.subject == Subject::Rerouted);
    let tint = if quiet { weak } else { color(class, visuals.dark_mode || current) };
    let mut shapes = Vec::new();
    sign(&mut shapes, class, rect.left_center() + vec2(13.0, 0.0), 5.0, Stroke::new(2.0, tint));
    ui.painter().extend(shapes);
    let line = |y: f32, text: &str, size: f32, color: Color32| {
        let mut job = with_arrows(text, size, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 32.0);
        let galley = ui.painter().layout_job(job);
        ui.painter().galley(pos2(rect.left() + 28.0, y - galley.size().y * 0.5), galley, color);
    };
    let verb = if quiet { String::new() } else { format!("{} ", class.verb()) };
    if detail.is_empty() {
        line(rect.center().y, &format!("{verb}{title}"), 13.0, strong);
    } else {
        line(rect.center().y - 7.0, &format!("{verb}{title}"), 13.0, strong);
        line(rect.center().y + 8.0, &detail, 11.0, weak);
    }
    resp.clicked()
}

// ---- pointer ---------------------------------------------------------------

/// Points out the mark under the pointer, and selects it in the list when
/// clicked.
pub fn pointer(diff: &mut DiffView, ui: &Ui, view: View, resp: &egui::Response) {
    let pressed = ui.input(|i| i.pointer.any_down());
    let Some(open) = diff.open.as_mut() else { return };
    let Some(shown) = &open.shown else { return };
    let Some(at) = resp.hover_pos() else { return };
    let c = &shown.comparison;
    let w = view.to_world(at);
    let part = c.part_at(w).and_then(|i| c.parts.get(i as usize));
    if resp.clicked()
        && let Some(p) = part
    {
        (open.current, open.scroll) = (Some(p.entry as usize), true);
        ui.ctx().request_repaint();
    }
    if pressed {
        return;
    }
    let line = if part.is_none() { c.line_at(w, (6.0 / view.camera.zoom).clamp(0.2, 3.0)) } else { None };
    let line = line.and_then(|i| c.lines.get(i as usize));
    if part.is_none() && line.is_none() {
        return;
    }
    let tip = egui::Tooltip::always_open(
        ui.ctx().clone(),
        ui.layer_id(),
        Id::unique("diff-mark"),
        egui::PopupAnchor::Pointer,
    );
    tip.gap(14.0).show(|ui| {
        if let Some(p) = part {
            part_tip(ui, c, p);
        } else if let Some(l) = line {
            ui.label(match (l.quiet, l.added) {
                (true, true) => "Wire drawn differently (new path)",
                (true, false) => "Wire drawn differently (old path)",
                (false, true) => "New wire",
                (false, false) => "Removed wire",
            });
        }
    });
}

fn part_tip(ui: &mut Ui, c: &Comparison, p: &super::comparison::Part) {
    let (_, title, detail) = c.describe(p.entry as usize);
    let tint = color(p.class, ui.visuals().dark_mode);
    ui.label(RichText::new(format!("{} {title}", p.class.verb())).strong().color(tint));
    let Some(change) = c.component_change(p) else {
        ui.label(detail);
        return;
    };
    if change.fields.is_empty() {
        if !detail.is_empty() {
            ui.label(detail);
        }
        return;
    }
    let weak = ui.visuals().weak_text_color();
    egui::Grid::new("diff-fields").num_columns(4).spacing(vec2(6.0, 2.0)).show(ui, |ui| {
        for f in change.fields.iter().take(12) {
            ui.weak(f.name);
            ui.label(short(&f.before));
            ui.label(with_arrows("→", 13.0, weak));
            ui.label(RichText::new(short(&f.after)).strong());
            ui.end_row();
        }
    });
}

/// Text annotations can be long.
fn short(text: &str) -> String {
    const MAX: usize = 48;
    if text.chars().count() <= MAX { text.into() } else { text.chars().take(MAX).chain(['…']).collect() }
}

// ---- slider ----------------------------------------------------------------

fn slider(diff: &mut DiffView, ui: &Ui, rect: Rect) {
    let bottom = diff.insets.bottom;
    let dark = Color32::from_rgb(20, 22, 26);
    let Some(open) = diff.open.as_mut() else { return };
    if open.shown.as_ref().is_none_or(|s| s.sides.len() < 2) {
        return;
    }
    let grip = |split: f32| {
        let x = divider(rect, split);
        Rect::from_min_max(pos2(x - 9.0, rect.top()), pos2(x + 9.0, rect.bottom() - bottom))
    };
    let resp = ui.interact(grip(open.split), Id::unique("diff-divider"), Sense::drag());
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
        let split = ((p.x - rect.left()) / rect.width().max(1.0)).clamp(0.02, 0.98);
        if (split - open.split).abs() > f32::EPSILON {
            open.split = split;
            ui.ctx().request_repaint();
        }
    }
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    let painter = ui.painter_at(rect);
    let x = divider(rect, open.split);
    let white = Color32::from_rgb(235, 240, 248);
    painter.vline(x, rect.y_range(), Stroke::new(4.0, Color32::from_black_alpha(120)));
    painter.vline(x, rect.y_range(), Stroke::new(2.0, white));
    let handle = pos2(x, grip(open.split).center().y);
    painter.circle(handle, 13.0, if resp.hovered() || resp.dragged() { white } else { dark }, Stroke::new(2.0, white));
    let ink = if resp.hovered() || resp.dragged() { dark } else { white };
    for side in [-1.0, 1.0] {
        let tip = handle + vec2(7.5 * side, 0.0);
        let back = vec2(4.5 * side, 0.0);
        let points = vec![tip - back + vec2(0.0, -4.5), tip, tip - back + vec2(0.0, 4.5)];
        painter.add(Shape::line(points, Stroke::new(2.0, ink)));
    }
    let chip = |at: Pos2, align: Align2, text: &str| {
        let galley = painter.layout_no_wrap(text.into(), egui::FontId::proportional(13.0), white);
        let r = align.anchor_size(at, galley.size() + vec2(14.0, 6.0));
        painter.rect(
            r,
            4.0,
            dark.gamma_multiply(0.9),
            Stroke::new(1.0, white.gamma_multiply(0.4)),
            egui::StrokeKind::Inside,
        );
        painter.galley(r.min + vec2(7.0, 3.0), galley, white);
    };
    // Below the statistics in the corner of the canvas.
    let y = rect.top() + 56.0;
    chip(pos2(x - 12.0, y), Align2::RIGHT_TOP, "Before");
    let after = if open.change.kind == DiffKind::Proposal { "Proposed" } else { "After" };
    chip(pos2(x + 12.0, y), Align2::LEFT_TOP, after);
}

// ---- behaviour -------------------------------------------------------------

fn behaviour(diff: &DiffView, ui: &mut Ui) {
    let result = diff.open.as_ref().and_then(|o| o.behaviour.as_ref()).and_then(|b| b.result.as_ref());
    match result {
        None => {
            ui.horizontal(|ui| {
                if !diff.reduce_motion {
                    ui.spinner();
                }
                ui.label("Trying every combination of the inputs before and after…");
            });
        }
        Some(Err(why)) => {
            ui.strong("The behaviour cannot be compared");
            ui.label(why);
            ui.weak("A truth table needs a small circuit without clocks, flip-flops or memories, with the same switches before and after.");
        }
        Some(Ok(d)) if d.changed.is_empty() => {
            ui.strong("Same behaviour");
            ui.label(format!("All {} rows of the truth table are equal before and after.", d.rows));
        }
        Some(Ok(d)) => table(ui, d),
    }
}

fn table(ui: &mut Ui, d: &BehaviourDiff) {
    // Outputs that are always equal only take room.
    let differs = |k: usize| d.changed.iter().any(|r| r.before.get(k) != r.after.get(k));
    let shown: Vec<usize> = (0..d.outputs.len()).filter(|&k| differs(k)).collect();
    ui.horizontal(|ui| {
        ui.strong(format!("{} of {} rows differ", d.changed.len(), d.rows));
        let same = d.outputs.len() - shown.len();
        if same > 0 {
            ui.weak(format!(
                "· {same} other output{} never differ{}",
                if same == 1 { "" } else { "s" },
                if same == 1 { "s" } else { "" }
            ));
        }
    });
    let tint = color(Class::Changed, ui.visuals().dark_mode);
    let text = |t: &str| RichText::new(t.to_owned()).monospace();
    let width = |name: &str, least: f32| {
        #[allow(clippy::cast_precision_loss, reason = "a short name")]
        let w = name.chars().count() as f32 * 8.0 + 6.0;
        w.max(least)
    };
    let cell = |ui: &mut Ui, w: f32, t: RichText| {
        ui.add_sized([w, 18.0], egui::Label::new(t).truncate());
    };
    let row_height = 18.0;
    egui::ScrollArea::horizontal().id_salt("diff-columns").show(ui, |ui| {
        ui.horizontal(|ui| {
            for name in &d.inputs {
                cell(ui, width(name, 22.0), text(name).strong());
            }
            ui.add_space(14.0);
            for name in shown.iter().filter_map(|&k| d.outputs.get(k)) {
                cell(ui, width(name, 84.0), text(name).strong());
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().id_salt("diff-rows").max_height(220.0).show_rows(
            ui,
            row_height,
            d.changed.len(),
            |ui, rows| {
                for r in rows.filter_map(|i| d.changed.get(i)) {
                    ui.horizontal(|ui| {
                        for (name, level) in d.inputs.iter().zip(r.inputs.chars()) {
                            cell(ui, width(name, 22.0), text(&level.to_string()));
                        }
                        ui.add_space(14.0);
                        for &k in &shown {
                            let value = |v: &[String]| v.get(k).cloned().unwrap_or_default();
                            let (a, b) = (value(&r.before), value(&r.after));
                            let w = width(d.outputs.get(k).map_or("", String::as_str), 84.0);
                            if a == b {
                                cell(ui, w, text(&a).weak());
                            } else {
                                cell(ui, w, text(&format!("{a} → {b}")).color(tint).strong());
                            }
                        }
                    });
                }
            },
        );
    });
}

// ---- note ------------------------------------------------------------------

/// While a macro is open the marks would be on the wrong circuit: says so,
/// with the way back.
pub fn note(diff: &mut DiffView, app: &mut BitwerkApp, ui: &Ui, rect: Rect) {
    let Some(open) = &diff.open else { return };
    let title = short(&open.change.title);
    let (mut back, mut close) = (false, false);
    area("diff-note", rect).pivot(Align2::CENTER_BOTTOM).fixed_pos(rect.center_bottom() - vec2(0.0, MARGIN)).show(
        ui.ctx(),
        |ui| {
            Frame::window(ui.style()).inner_margin(8.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("Comparing “{title}” in the main circuit"));
                    back = ui.button("Back to main circuit").clicked();
                    close = icon_button(ui, Icon::Close, "Close the comparison (Esc)").clicked();
                });
            });
        },
    );
    if back {
        app.go_to_depth(0);
    }
    if close {
        diff.dismiss();
    }
}
