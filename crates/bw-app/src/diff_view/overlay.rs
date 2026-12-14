//! The marks on the canvas: outlines, ghosts, arrows and wires.
//!
//! Every mark has a shape of its own besides its color (solid, dashed, with
//! an arrow, and a sign in a badge). Only what is in view is looked at, and
//! when that is still too much, or too small to tell apart, outlines stand
//! for many marks ([`super::comparison::Group`]): the cost of a frame has a
//! limit whatever the size of the change.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use bw_core::{Circuit, Component, ComponentId, ComponentKind, GridPos, GridRect};
use bw_render::{Camera, SymbolStyle};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use glam::Vec2;

use super::comparison::{Class, Comparison, Mark, Part, corners, world};
use super::motion::appeared;
use crate::thumb::Drawn;

/// Below this zoom (points per grid unit) parts are too small for a badge
/// at their corner and a symbol: the sign is drawn on them.
const NEAR: f32 = 4.5;
/// Below this one they are too small to mark one by one.
const FAR: f32 = 2.0;
/// Most parts marked one by one, and most wires drawn, in one frame.
const MAX_PARTS: usize = 400;
const MAX_LINES: usize = 3_000;
/// Most wires that were only drawn differently.
const MAX_QUIET: usize = 1_000;
/// Arrows of more moved parts than this hide more than they tell.
const MAX_ARROWS: usize = 60;
/// Ghosts are drawn with their symbols up to this many vertices.
const MAX_VERTICES: usize = 150_000;
/// Smallest outline that stands for a group, in points.
const GROUP: f32 = 56.0;
/// Background of the canvas (`grid.wgsl`).
const CANVAS: Color32 = Color32::from_rgb(29, 31, 34);

/// Color of a class of changes on a dark or a light background. The canvas
/// is always dark. None of them is red: that is a bus conflict.
pub fn color(class: Class, dark: bool) -> Color32 {
    match (class, dark) {
        (Class::Added, true) => Color32::from_rgb(86, 224, 130),
        (Class::Removed, true) => Color32::from_rgb(200, 160, 255),
        (Class::Moved, true) => Color32::from_rgb(112, 178, 255),
        (Class::Changed, true) => Color32::from_rgb(255, 190, 74),
        (Class::Added, false) => Color32::from_rgb(20, 128, 62),
        (Class::Removed, false) => Color32::from_rgb(122, 62, 206),
        (Class::Moved, false) => Color32::from_rgb(28, 98, 210),
        (Class::Changed, false) => Color32::from_rgb(168, 92, 0),
    }
}

/// The camera on the canvas rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub camera: Camera,
    pub rect: Rect,
}

impl View {
    pub fn size(&self) -> Vec2 {
        Vec2::new(self.rect.width(), self.rect.height())
    }

    pub fn to_screen(self, w: Vec2) -> Pos2 {
        let s = self.camera.world_to_screen(w, self.size());
        self.rect.min + vec2(s.x, s.y)
    }

    pub fn to_world(self, p: Pos2) -> Vec2 {
        let p = p - self.rect.min;
        self.camera.screen_to_world(Vec2::new(p.x, p.y), self.size())
    }

    fn area(self, r: GridRect) -> Rect {
        let (lo, hi) = corners(r);
        Rect::from_min_max(self.to_screen(lo), self.to_screen(hi))
    }
}

/// Which version the marks are drawn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    /// The new version: what is gone is added as a ghost.
    After,
    /// The old version with a proposal over it: what would come is added.
    Before,
    /// One side of the slider: that version, nothing added.
    OnlyBefore,
    OnlyAfter,
}

/// Everything the marks depend on, besides fading in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub view: View,
    pub on: On,
    pub style: SymbolStyle,
    pub labels: bool,
    /// Entry of the change list being looked at.
    pub current: Option<usize>,
}

/// Text is laid out again in every frame: its place in the font texture can
/// change.
enum Text {
    Label {
        id: ComponentId,
        old: bool,
        at: Rect,
        color: Color32,
    },
    /// A number next to a sign.
    Count {
        at: Pos2,
        text: String,
        color: Color32,
    },
}

/// The marks of one frame.
#[derive(Default)]
pub struct Marks {
    shapes: Vec<Shape>,
    texts: Vec<Text>,
    /// Outlines of groups instead of parts.
    pub grouped: bool,
    /// Parts or groups drawn.
    pub drawn: usize,
}

impl Marks {
    /// Cost: what is in view, at most the limits above. `births`: when
    /// parts appeared, if they still fade in.
    pub fn build(cmp: &Comparison, look: &Look, births: &HashMap<ComponentId, f64>, now: f64) -> Self {
        let mut out = Self::default();
        let clip = look.view.rect;
        let (lo, hi) = (look.view.to_world(clip.min), look.view.to_world(clip.max));
        let (mut parts, mut lines, mut quiet) = (Vec::new(), Vec::new(), Vec::new());
        let mut many = look.view.camera.zoom < FAR;
        cmp.visit(lo, hi, |m| {
            match m {
                Mark::Part(i) if !many => {
                    parts.push(i);
                    many = parts.len() > MAX_PARTS;
                }
                Mark::Part(_) => {}
                Mark::Line(i) => match cmp.lines.get(i as usize) {
                    Some(l) if l.quiet && quiet.len() < MAX_QUIET => quiet.push(*l),
                    Some(l) if !l.quiet && lines.len() <= MAX_LINES => lines.push(*l),
                    _ => {}
                },
            }
            // Enough of both: nothing that follows would be drawn.
            if many && lines.len() > MAX_LINES { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        });
        // The index has no order; overlaps should look the same every time.
        parts.sort_unstable();
        out.wires(cmp, look, &lines, &quiet);
        if many {
            out.groups(cmp, look, lo, hi);
        } else {
            let parts: Vec<Part> = parts.iter().filter_map(|&i| cmp.parts.get(i as usize)).copied().collect();
            out.parts(cmp, look, &parts, births, now);
        }
        if let Some(i) = look.current {
            out.current(cmp, look, i);
        }
        out
    }

    pub fn paint(&self, painter: &Painter, cmp: &Comparison, zoom: f32) {
        painter.extend(self.shapes.iter().cloned());
        for t in &self.texts {
            match t {
                Text::Label { id, old, at, color } => {
                    let circuit = if *old { &cmp.before } else { &cmp.after };
                    if let Some((c, text)) = circuit.component(*id).zip(circuit.label(*id)) {
                        crate::labels::draw_one(painter, c, text, *at, zoom, *color);
                    }
                }
                Text::Count { at, text, color } => {
                    let font = egui::FontId::proportional(12.0);
                    painter.text(*at, egui::Align2::LEFT_CENTER, text, font, *color);
                }
            }
        }
    }

    fn wires(
        &mut self,
        cmp: &Comparison,
        look: &Look,
        lines: &[super::comparison::Line],
        quiet: &[super::comparison::Line],
    ) {
        let (view, clip) = (look.view, look.view.rect);
        let wire = (0.12 * view.camera.zoom).max(1.0);
        let ends = |l: &super::comparison::Line| (view.to_screen(world(l.a)), view.to_screen(world(l.b)));
        for l in quiet {
            let (a, b) = ends(l);
            match (look.on, l.added) {
                (On::OnlyBefore, true) | (On::OnlyAfter, false) => {}
                (_, true) => {
                    let c = color(Class::Moved, true).gamma_multiply(0.45);
                    self.shapes.push(Shape::line_segment([a, b], Stroke::new(wire.max(1.5), c)));
                }
                (_, false) => {
                    let c = Color32::from_gray(150).gamma_multiply(0.5);
                    dashed(&mut self.shapes, a, b, clip, Stroke::new(1.0, c), [2.0, 4.0]);
                }
            }
        }
        if lines.len() > MAX_LINES {
            return;
        }
        // What is gone first: where a new wire takes its place, that shows.
        for l in lines.iter().filter(|l| !l.added && look.on != On::OnlyAfter) {
            let (a, b) = ends(l);
            if look.on == On::Before {
                // The wire is still in the picture.
                self.shapes.push(Shape::line_segment([a, b], Stroke::new(wire + 2.0, CANVAS.gamma_multiply(0.75))));
            }
            let c = color(Class::Removed, true);
            dashed(&mut self.shapes, a, b, clip, Stroke::new((wire + 1.0).max(2.0), c), [8.0, 5.0]);
        }
        let green = color(Class::Added, true);
        let added = || lines.iter().filter(|l| l.added && look.on != On::OnlyBefore);
        for l in added() {
            let (a, b) = ends(l);
            self.shapes.push(Shape::line_segment([a, b], Stroke::new(wire + 7.0, green.gamma_multiply(0.16))));
        }
        for l in added() {
            let (a, b) = ends(l);
            self.shapes.push(Shape::line_segment([a, b], Stroke::new((wire + 1.0).max(2.0), green)));
        }
        if look.on == On::Before && view.camera.zoom >= NEAR {
            for &p in &cmp.dots {
                let at = view.to_screen(world(p));
                if clip.contains(at) {
                    self.shapes.push(Shape::circle_filled(at, (0.25 * view.camera.zoom).max(2.0), green));
                }
            }
        }
    }

    fn groups(&mut self, cmp: &Comparison, look: &Look, lo: Vec2, hi: Vec2) {
        self.grouped = true;
        let mut chips = Vec::new();
        for g in cmp.groups_at(look.view.camera.zoom, GROUP) {
            let shown = match (look.on, g.class) {
                (On::OnlyBefore, Class::Added) | (On::OnlyAfter, Class::Removed) => false,
                _ => g.lo.cmple(hi).all() && g.hi.cmpge(lo).all(),
            };
            if !shown {
                continue;
            }
            self.drawn += 1;
            let c = color(g.class, true);
            // Outlines of several classes in one place lie inside each other,
            // and each has its sign in another corner.
            let nth = g.class as u8;
            let body = Rect::from_min_max(look.view.to_screen(g.lo), look.view.to_screen(g.hi));
            let r = Rect::from_center_size(body.center(), body.size().max(vec2(14.0, 14.0)))
                .expand(4.0 + 3.0 * f32::from(nth));
            self.shapes.push(Shape::rect_filled(r, 4.0, c.gamma_multiply(0.07)));
            self.outline(g.class, r, c, look.view.rect);
            let text = if g.parts > 0 { g.parts.to_string() } else { format!("{} wires", g.wires) };
            #[allow(clippy::cast_precision_loss, reason = "a short number")]
            let size = vec2(text.len() as f32 * 7.0 + 22.0, 17.0);
            let at = match g.class {
                Class::Added => pos2(r.right() - size.x, r.top() - size.y),
                Class::Removed => pos2(r.left(), r.top() - size.y),
                Class::Moved => pos2(r.right() - size.x, r.bottom()),
                Class::Changed => pos2(r.left(), r.bottom()),
            };
            let chip = Rect::from_min_size(at, size);
            chips.push(Shape::rect_filled(chip, 4.0, CANVAS.gamma_multiply(0.95)));
            chips.push(Shape::rect_stroke(chip, 4.0, Stroke::new(1.0, c), StrokeKind::Inside));
            sign(&mut chips, g.class, chip.left_center() + vec2(9.0, 0.0), 4.0, Stroke::new(1.8, c));
            self.texts.push(Text::Count { at: chip.left_center() + vec2(17.0, 0.0), text, color: c });
        }
        // On top of every outline.
        self.shapes.append(&mut chips);
    }

    fn outline(&mut self, class: Class, r: Rect, c: Color32, clip: Rect) {
        match class {
            Class::Removed => {
                let stroke = Stroke::new(1.6, c);
                for (a, b) in [
                    (r.left_top(), r.right_top()),
                    (r.right_top(), r.right_bottom()),
                    (r.right_bottom(), r.left_bottom()),
                    (r.left_bottom(), r.left_top()),
                ] {
                    dashed(&mut self.shapes, a, b, clip, stroke, [6.0, 4.0]);
                }
            }
            _ => self.shapes.push(Shape::rect_stroke(r, 3.0, Stroke::new(2.0, c), StrokeKind::Middle)),
        }
    }

    #[allow(clippy::too_many_lines, reason = "one case per class and version drawn on")]
    fn parts(&mut self, cmp: &Comparison, look: &Look, parts: &[Part], births: &HashMap<ComponentId, f64>, now: f64) {
        self.drawn = parts.len();
        let view = look.view;
        let zoom = view.camera.zoom;
        let screen = |r: Option<GridRect>| r.map(|r| view.area(r));
        let mut ghosts = Ghosts { mesh: egui::Mesh::default(), look: *look };
        // Veils hide what the picture shows but the change takes away.
        for p in parts.iter().filter(|_| look.on == On::Before) {
            if p.class == Class::Removed || p.class == Class::Moved || p.redrawn {
                let veil = screen(p.old).map(|r| Shape::rect_filled(r.expand(1.0), 0.0, CANVAS.gamma_multiply(0.72)));
                self.shapes.extend(veil);
            }
        }
        let new_bodies: Vec<Rect> =
            parts.iter().filter(|p| p.class != Class::Changed).filter_map(|p| screen(p.new)).collect();
        for p in parts {
            let appear = births.get(&p.id).map_or(1.0, |b| appeared(*b, now));
            match (look.on, p.class) {
                (On::After, Class::Removed | Class::Moved) if p.old != p.new => {
                    // Under something new only the outline is drawn.
                    let free = screen(p.old).is_some_and(|r| !new_bodies.iter().any(|n| n.intersects(r.shrink(2.0))));
                    if free {
                        let faint = if p.class == Class::Removed { 0.5 } else { 0.28 };
                        ghosts.add(&cmp.before, p.id, Some(color(p.class, true)), faint * appear);
                    }
                }
                (On::Before, Class::Added | Class::Moved) => ghosts.add(&cmp.after, p.id, None, 0.8 * appear),
                (On::Before, Class::Changed) if p.redrawn => ghosts.add(&cmp.after, p.id, None, 0.8 * appear),
                _ => {}
            }
        }
        if !ghosts.mesh.is_empty() {
            self.shapes.push(Shape::mesh(ghosts.mesh));
        }
        // Badges keep off labels, pins and each other.
        let mut taken = taken(cmp, look, parts);
        let moved = parts.iter().filter(|p| p.class == Class::Moved).count();
        for p in parts {
            let c = color(p.class, true);
            let (old, new) = (screen(p.old), screen(p.new));
            let body = match (look.on, p.class) {
                (On::OnlyBefore, Class::Added) | (On::OnlyAfter, Class::Removed) => continue,
                (On::OnlyBefore, _) | (_, Class::Removed) => old,
                _ => new,
            };
            let Some(body) = body else { continue };
            let t = births.get(&p.id).map_or(1.0, |b| appeared(*b, now));
            let r = body.expand(if zoom < NEAR { 1.5 } else { 4.0 } + 10.0 * (1.0 - t));
            if t < 1.0 {
                self.shapes.push(Shape::rect_filled(r, 4.0, c.gamma_multiply(0.4 * (1.0 - t))));
            }
            let c = c.gamma_multiply(t);
            if p.class == Class::Moved
                && matches!(look.on, On::After | On::Before)
                && let (Some(old), Some(new)) = (old, new)
            {
                if p.old != p.new {
                    self.shapes.push(Shape::rect_stroke(
                        old.expand(2.0),
                        3.0,
                        Stroke::new(1.0, c.gamma_multiply(0.5)),
                        StrokeKind::Middle,
                    ));
                }
                if moved <= MAX_ARROWS || look.current == Some(p.entry as usize) {
                    arrow(&mut self.shapes, old.expand(2.0), new.expand(4.0), Stroke::new(1.6, c));
                }
            }
            self.outline(p.class, r, c, view.rect);
            // Their labels are not in the picture either.
            let faded =
                matches!((look.on, p.class), (On::After, Class::Removed) | (On::Before, Class::Added | Class::Moved));
            if faded && look.labels {
                self.texts.push(Text::Label { id: p.id, old: p.class == Class::Removed, at: body, color: c });
            }
            if zoom < NEAR {
                self.disc(p.class, body.center(), (zoom * 1.3).max(3.5), c);
                continue;
            }
            let radius = (zoom * 0.5).clamp(6.0, 8.5);
            self.badge(p.class, r, radius, c, &mut taken);
            if p.edited {
                self.badge(Class::Changed, r, radius, color(Class::Changed, true).gamma_multiply(t), &mut taken);
            }
        }
    }

    /// A sign in a disc at the corner of an outline where it covers least.
    fn badge(&mut self, class: Class, outline: Rect, radius: f32, c: Color32, taken: &mut Vec<Rect>) {
        let out = radius * 0.55;
        let spots = [
            outline.right_top() + vec2(out, -out),
            outline.left_top() + vec2(-out, -out),
            outline.right_bottom() + vec2(out, out),
            outline.left_bottom() + vec2(-out, out),
        ];
        let room = |p: Pos2| Rect::from_center_size(p, vec2(2.0, 2.0) * radius);
        let at = spots.into_iter().find(|&p| !taken.iter().any(|t| t.intersects(room(p)))).unwrap_or(spots[0]);
        if taken.len() < MAX_TAKEN {
            taken.push(room(at));
        }
        self.disc(class, at, radius, c);
    }

    fn disc(&mut self, class: Class, at: Pos2, radius: f32, c: Color32) {
        self.shapes.push(Shape::circle_filled(at, radius, CANVAS.gamma_multiply(0.95)));
        self.shapes.push(Shape::circle_stroke(at, radius, Stroke::new(1.4, c)));
        sign(&mut self.shapes, class, at, radius * 0.55, Stroke::new(1.8, c));
    }

    /// Corners around the change being looked at.
    fn current(&mut self, cmp: &Comparison, look: &Look, entry: usize) {
        let Some((lo, hi)) = cmp.entries.get(entry).and_then(|e| e.area) else { return };
        let white = Color32::from_rgb(240, 244, 250);
        if let Some(ends) = cmp.connection_ends(entry) {
            for p in ends {
                let at = look.view.to_screen(p);
                self.shapes.push(Shape::circle_stroke(
                    at,
                    (0.7 * look.view.camera.zoom).clamp(6.0, 14.0),
                    Stroke::new(2.0, white),
                ));
            }
            return;
        }
        let r = Rect::from_min_max(look.view.to_screen(lo), look.view.to_screen(hi)).expand(19.0);
        let arm = (r.size().min_elem() * 0.3).clamp(5.0, 16.0);
        for (p, dx, dy) in [
            (r.left_top(), 1.0, 1.0),
            (r.right_top(), -1.0, 1.0),
            (r.left_bottom(), 1.0, -1.0),
            (r.right_bottom(), -1.0, -1.0),
        ] {
            let line = vec![p + vec2(arm * dx, 0.0), p, p + vec2(0.0, arm * dy)];
            self.shapes.push(Shape::line(line, Stroke::new(2.0, white)));
        }
    }
}

/// Most places badges keep off.
const MAX_TAKEN: usize = 1_200;

/// Room taken by the labels and pins of the marked parts.
fn taken(cmp: &Comparison, look: &Look, parts: &[Part]) -> Vec<Rect> {
    /// With more parts than this the badges just go to the first corner.
    const MANY: usize = 150;
    let mut out = Vec::new();
    if parts.len() > MANY {
        return out;
    }
    let zoom = look.view.camera.zoom;
    for p in parts {
        for (circuit, at) in [(&cmp.before, p.old), (&cmp.after, p.new)] {
            let Some((c, at)) = circuit.component(p.id).zip(at) else { continue };
            let body = look.view.area(at);
            if look.labels
                && let Some(text) = circuit.label(p.id)
            {
                out.extend(crate::labels::room(c, text, body, zoom));
            }
            let pins = (0..c.kind.pin_count()).filter_map(|i| c.pin_pos(i));
            out.extend(pins.map(|p| Rect::from_center_size(look.view.to_screen(world(p)), vec2(6.0, 6.0))));
        }
        if out.len() >= MAX_TAKEN {
            break;
        }
    }
    out
}

/// Symbols that are not in the picture, joined in one mesh.
struct Ghosts {
    mesh: egui::Mesh,
    look: Look,
}

impl Ghosts {
    fn add(&mut self, circuit: &Circuit, id: ComponentId, tint: Option<Color32>, opacity: f32) {
        let Some(c) = circuit.component(id) else { return };
        let view = self.look.view;
        let drawn = Drawn::of(c, circuit.macros());
        let map = |x, y| view.to_screen(Vec2::new(x, y));
        if self.mesh.vertices.len() > MAX_VERTICES || view.camera.zoom < NEAR {
            let at = drawn.body();
            let r = Rect::from_min_max(map(at.min.x, at.min.y), map(at.max.x, at.max.y));
            self.mesh.add_colored_rect(r, tint.unwrap_or(Color32::from_gray(150)).gamma_multiply(opacity * 0.5));
            return;
        }
        let scale = view.camera.zoom;
        let mut mesh = match (c.kind, circuit.note(id)) {
            (ComponentKind::Text { .. }, Some(note)) => {
                let verts = bw_render::symbols::note_mesh(note);
                crate::icons::vertices_mesh(&verts, scale, 1.0, |p| drawn.to_screen(p, map))
            }
            _ => drawn.mesh(self.look.style, scale, 1.0, map),
        };
        soften(&mut mesh, tint, opacity);
        self.mesh.append(mesh);
    }
}

/// Makes a symbol transparent and, with a tint, pulls its colors towards it.
pub fn soften(mesh: &mut egui::Mesh, tint: Option<Color32>, opacity: f32) {
    for v in &mut mesh.vertices {
        let c = tint.map_or(v.color, |t| v.color.lerp_to_gamma(t, 0.45));
        v.color = c.gamma_multiply(opacity);
    }
}

/// The sign of a class, about `r` points from its middle to its ends.
pub fn sign(out: &mut Vec<Shape>, class: Class, at: Pos2, r: f32, stroke: Stroke) {
    let mut line = |a: egui::Vec2, b: egui::Vec2| out.push(Shape::line_segment([at + a * r, at + b * r], stroke));
    match class {
        Class::Added => {
            line(vec2(-1.0, 0.0), vec2(1.0, 0.0));
            line(vec2(0.0, -1.0), vec2(0.0, 1.0));
        }
        Class::Removed => line(vec2(-1.0, 0.0), vec2(1.0, 0.0)),
        Class::Moved => {
            line(vec2(-1.0, 0.0), vec2(1.0, 0.0));
            line(vec2(0.3, -0.7), vec2(1.0, 0.0));
            line(vec2(0.3, 0.7), vec2(1.0, 0.0));
        }
        Class::Changed => {
            let wave = [(-1.0, 0.25), (-0.6, -0.3), (-0.2, -0.25), (0.2, 0.25), (0.6, 0.3), (1.0, -0.25)];
            out.push(Shape::line(wave.iter().map(|&(x, y)| at + vec2(x, y) * r).collect(), stroke));
        }
    }
}

/// An arrow between two bodies, from border to border.
fn arrow(out: &mut Vec<Shape>, from: Rect, to: Rect, stroke: Stroke) {
    let way = to.center() - from.center();
    let length = way.length();
    let dir = way / length.max(1e-3);
    // How far the border is from the middle in this direction.
    let border = |r: Rect| {
        let half = r.size() * 0.5;
        (half.x / dir.x.abs().max(1e-3)).min(half.y / dir.y.abs().max(1e-3))
    };
    let (a, b) = (border(from), length - border(to) - 2.0);
    if b - a < 6.0 {
        return;
    }
    let (start, end) = (from.center() + dir * a, from.center() + dir * b);
    out.push(Shape::line_segment([start, end], stroke));
    let side = dir.rot90();
    let head = (b - a).min(9.0);
    out.push(Shape::convex_polygon(
        vec![end, end - dir * head + side * head * 0.45, end - dir * head - side * head * 0.45],
        stroke.color,
        Stroke::NONE,
    ));
}

/// A dashed horizontal or vertical line; only the dashes inside `clip` are
/// made, and they stay in place while the line is panned.
fn dashed(out: &mut Vec<Shape>, a: Pos2, b: Pos2, clip: Rect, stroke: Stroke, [dash, gap]: [f32; 2]) {
    let horizontal = (a.y - b.y).abs() < (a.x - b.x).abs();
    let (from, to) = if horizontal { (a.x.min(b.x), a.x.max(b.x)) } else { (a.y.min(b.y), a.y.max(b.y)) };
    let (lo, hi, across, inside) = if horizontal {
        (clip.left(), clip.right(), a.y, clip.y_range().expand(stroke.width).contains(a.y))
    } else {
        (clip.top(), clip.bottom(), a.x, clip.x_range().expand(stroke.width).contains(a.x))
    };
    if !inside || to < lo || from > hi {
        return;
    }
    let step = dash + gap;
    let mut at = from + ((lo - from) / step).floor().max(0.0) * step;
    while at < to.min(hi) {
        let end = (at + dash).min(to);
        let p = |v: f32| if horizontal { pos2(v, across) } else { pos2(across, v) };
        out.push(Shape::line_segment([p(at), p(end)], stroke));
        at += step;
    }
}

/// A soft outline around parts the chat points at.
pub fn pulse(painter: &Painter, parts: &[Component], view: View, strength: f32) {
    /// More than this are outlined together.
    const MANY: usize = 300;
    let glow = Color32::from_rgb(120, 200, 255);
    let mut draw = |r: Rect| {
        for (grow, width, alpha) in [(9.0, 4.0, 0.16), (6.0, 4.0, 0.28), (3.5, 2.0, 0.9)] {
            let stroke = Stroke::new(width, glow.gamma_multiply(alpha * strength));
            painter.rect_stroke(r.expand(grow), 4.0, stroke, StrokeKind::Middle);
        }
    };
    let bodies = parts.iter().map(|c| view.area(c.bounds()));
    if parts.len() > MANY {
        bodies.reduce(Rect::union).into_iter().for_each(&mut draw);
    } else {
        bodies.filter(|r| r.intersects(view.rect)).for_each(&mut draw);
    }
}

/// Ids of the parts that are new in `to` compared with `from`; `None` if
/// there are too many to fade in.
pub fn newcomers(from: Option<&Comparison>, to: &Comparison) -> Option<Vec<ComponentId>> {
    const MANY: usize = 1_500;
    if to.parts.len() > MANY || from.is_some_and(|f| f.parts.len() > MANY) {
        return None;
    }
    let key = |p: &Part| (p.id, p.class, p.new.map(|r| r.min));
    let known: HashSet<(ComponentId, Class, Option<GridPos>)> =
        from.into_iter().flat_map(|f| f.parts.iter().map(key)).collect();
    Some(to.parts.iter().filter(|p| !known.contains(&key(p))).map(|p| p.id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_core::{GateOp, Rotation};
    use std::sync::Arc;

    const AND: ComponentKind = ComponentKind::Gate { op: GateOp::And, inputs: 2 };

    fn look(zoom: f32, center: Vec2, on: On) -> Look {
        let rect = Rect::from_min_size(pos2(100.0, 50.0), vec2(1000.0, 700.0));
        let view = View { camera: Camera { center, zoom }, rect };
        Look { view, on, style: SymbolStyle::Ansi, labels: true, current: None }
    }

    fn block(n: i32) -> Circuit {
        let mut c = Circuit::new();
        for i in 0..n {
            c.add_component(AND, GridPos::new((i % 100) * 8, (i / 100) * 8), Rotation::R0).expect("room");
        }
        c
    }

    fn marks(cmp: &Comparison, l: &Look) -> Marks {
        Marks::build(cmp, l, &HashMap::new(), 0.0)
    }

    #[test]
    fn view_and_world_agree() {
        let v = look(7.0, Vec2::new(3.0, -4.0), On::After).view;
        let p = pos2(321.0, 456.0);
        assert!((v.to_screen(v.to_world(p)) - p).length() < 1e-2);
        assert_eq!(v.to_screen(Vec2::new(3.0, -4.0)), v.rect.center());
    }

    #[test]
    fn dashes_are_only_made_in_view_and_do_not_crawl() {
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
        let run = |from: f32| {
            let mut out = Vec::new();
            dashed(
                &mut out,
                pos2(from, 50.0),
                pos2(from + 1e6, 50.0),
                clip,
                Stroke::new(1.0, Color32::WHITE),
                [6.0, 4.0],
            );
            out
        };
        let out = run(-5000.0);
        assert!((10..=12).contains(&out.len()), "{}", out.len());
        let start = |s: &Shape| if let Shape::LineSegment { points, .. } = s { points[0].x } else { f32::NAN };
        assert!((start(&run(-5003.0)[1]) - (start(&out[1]) - 3.0)).abs() < 0.01);
        let mut none = Vec::new();
        dashed(&mut none, pos2(0.0, 200.0), pos2(90.0, 200.0), clip, Stroke::new(1.0, Color32::WHITE), [6.0, 4.0]);
        assert!(none.is_empty());
    }

    #[test]
    fn near_marks_are_single_and_far_ones_grouped() {
        let (empty, full) = (Arc::new(Circuit::new()), Arc::new(block(5_000)));
        let cmp = Comparison::build(&empty, &full);
        let near = marks(&cmp, &look(20.0, Vec2::new(100.0, 100.0), On::After));
        assert!(!near.grouped && (20..80).contains(&near.drawn), "{}", near.drawn);
        let far = marks(&cmp, &look(1.0, Vec2::new(400.0, 200.0), On::After));
        assert!(far.grouped && far.drawn >= 1 && far.shapes.len() < 500);
        let small = marks(&cmp, &look(4.0, Vec2::new(-100.0, 0.0), On::After));
        assert!(!small.grouped && (1..100).contains(&small.drawn), "{}", small.drawn);
        // Large enough to mark one by one, but too many of them.
        let crowded = marks(&cmp, &look(2.1, Vec2::new(400.0, 200.0), On::After));
        assert!(crowded.grouped && crowded.drawn <= MAX_PARTS);
        let away = marks(&cmp, &look(20.0, Vec2::new(-9_000.0, 0.0), On::After));
        assert_eq!((away.drawn, away.shapes.len()), (0, 0));
    }

    /// A removed part is a ghost over the new version, and a proposed one a
    /// symbol over the old: neither is in the picture itself.
    #[test]
    fn what_the_picture_lacks_is_drawn_with_its_symbol() {
        let (empty, one) = (Arc::new(Circuit::new()), Arc::new(block(1)));
        let meshes = |cmp: &Comparison, on| {
            let m = marks(cmp, &look(20.0, Vec2::ZERO, on));
            m.shapes.iter().filter(|s| matches!(s, Shape::Mesh(_))).count()
        };
        let (added, removed) = (Comparison::build(&empty, &one), Comparison::build(&one, &empty));
        assert_eq!((meshes(&added, On::After), meshes(&added, On::Before)), (0, 1));
        assert_eq!((meshes(&removed, On::After), meshes(&removed, On::Before)), (1, 0));
        assert_eq!(marks(&added, &look(20.0, Vec2::ZERO, On::OnlyBefore)).shapes.len(), 0);
        assert_eq!(marks(&removed, &look(20.0, Vec2::ZERO, On::OnlyAfter)).shapes.len(), 0);
    }

    #[test]
    fn a_badge_avoids_the_label() {
        let mut c = block(1);
        let id = c.components().next().expect("one").id;
        // Long enough to reach over the corner.
        c.set_label(id, Some("A_VERY_LONG_LABEL_INDEED".into())).expect("free");
        let cmp = Comparison::build(&Arc::new(Circuit::new()), &Arc::new(c.clone()));
        let l = look(12.0, Vec2::ZERO, On::After);
        let body = l.view.area(c.component(id).expect("there").bounds());
        let room = crate::labels::room(c.component(id).expect("there"), "A_VERY_LONG_LABEL_INDEED", body, 12.0)
            .expect("drawn");
        let m = marks(&cmp, &l);
        let discs: Vec<_> =
            m.shapes.iter().filter_map(|s| if let Shape::Circle(c) = s { Some(*c) } else { None }).collect();
        assert!(!discs.is_empty());
        assert!(discs.iter().all(|d| !room.contains(d.center)), "{room:?}");
    }

    #[test]
    fn only_parts_that_were_not_there_fade_in() {
        let (empty, two, three) = (Arc::new(Circuit::new()), Arc::new(block(2)), Arc::new(block(3)));
        let (a, b) = (Comparison::build(&empty, &two), Comparison::build(&empty, &three));
        assert_eq!(newcomers(None, &a).expect("few").len(), 2);
        assert_eq!(newcomers(Some(&a), &b).expect("few"), [ComponentId(2)]);
        let many = Comparison::build(&empty, &Arc::new(block(2_000)));
        assert!(newcomers(Some(&a), &many).is_none());
    }
}
