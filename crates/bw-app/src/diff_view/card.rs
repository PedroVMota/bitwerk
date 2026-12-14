//! Small pictures of a change for the cards of the chat: the changed area
//! with some context, drawn with the real symbols and the same marks as the
//! canvas.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::Arc;

use bw_control::diff::Counts;
use bw_core::{Component, GridRect};
use bw_render::SymbolStyle;
use crossbeam_channel::Receiver;
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use glam::Vec2;

use super::comparison::{Class, Comparison, Group, Line, corners, world};
use super::overlay::{color, sign, soften};
use crate::thumb::Drawn;

/// Grid units shown around the change.
const CONTEXT: f32 = 4.0;
/// Smallest area shown, so that one small part is not drawn huge.
const SMALLEST: Vec2 = Vec2::new(30.0, 14.0);
/// Most marked and unmarked parts and wires kept; the rest is sampled or
/// grouped.
const MAX_PARTS: usize = 300;
const MAX_AROUND: usize = 300;
const MAX_WIRES: usize = 1_500;
/// Vertices from which the remaining symbols become boxes.
const MAX_VERTICES: usize = 40_000;
/// Width a card is assumed to have when the outlines of a large change are
/// chosen.
const CARD: f32 = 300.0;

struct Marked {
    class: Class,
    /// In the version where it is visible, and for a moved part where it was.
    drawn: Drawn,
    from: Option<Rect>,
}

/// What a picture needs, without the circuits.
pub struct Drawing {
    lo: Vec2,
    hi: Vec2,
    parts: Vec<Marked>,
    /// Instead of `parts` when there are too many.
    groups: Vec<Group>,
    around: Vec<Drawn>,
    wires: Vec<(Vec2, Vec2)>,
    lines: Vec<Line>,
    counts: Counts,
    summary: String,
    /// Something changed that can be seen on the canvas.
    visible: bool,
}

impl Drawing {
    /// Cost: one pass over the new circuit.
    pub(super) fn build(cmp: &Comparison) -> Self {
        let grid = |r: &GridRect| corners(*r);
        let area = cmp
            .parts
            .iter()
            .flat_map(|p| p.old.iter().chain(&p.new).map(grid))
            .chain(cmp.lines.iter().filter(|l| !l.quiet).map(|l| corners(GridRect::from_points(l.a, l.b))))
            .chain(cmp.entries.iter().filter_map(|e| e.area))
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
        let visible = area.is_some();
        let (lo, hi) = area.unwrap_or_default();
        let (mid, half) = ((lo + hi) * 0.5, ((hi - lo) * 0.5 + CONTEXT).max(SMALLEST * 0.5));
        let (lo, hi) = (mid - half, mid + half);
        let drawn = |c: &bw_core::Circuit, id| c.component(id).map(|k| Drawn::of(k, c.macros()));
        let (mut parts, mut groups) = (Vec::new(), Vec::new());
        if cmp.parts.len() <= MAX_PARTS {
            parts.extend(cmp.parts.iter().filter_map(|p| {
                let circuit = if p.class == Class::Removed { &cmp.before } else { &cmp.after };
                let from = p.old.filter(|_| p.class == Class::Moved).map(|r| {
                    let (a, b) = corners(r);
                    Rect::from_min_max(pos2(a.x, a.y), pos2(b.x, b.y))
                });
                Some(Marked { class: p.class, drawn: drawn(circuit, p.id)?, from })
            }));
        } else {
            groups.extend(cmp.groups_at(CARD / (hi - lo).x, 24.0));
        }
        let inside = |r: GridRect| {
            let (a, b) = corners(r);
            a.cmple(hi).all() && b.cmpge(lo).all()
        };
        // What is marked is drawn as such, not once more around it.
        let mut marked: Vec<_> = cmp.parts.iter().map(|p| p.id).collect();
        marked.sort_unstable();
        let near = |c: &&Component| inside(c.bounds()) && marked.binary_search(&c.id).is_err();
        let count = cmp.after.components().filter(near).count();
        let around = cmp.after.components().filter(near).step_by(count.div_ceil(MAX_AROUND).max(1));
        let around = around.map(|c| Drawn::of(c, cmp.after.macros())).collect();
        let ends = || {
            let segments = cmp.after.segments().filter_map(|(id, _)| cmp.after.segment_ends(id));
            segments.filter(|(a, b)| inside(GridRect::from_points(*a, *b)))
        };
        let step = ends().count().div_ceil(MAX_WIRES).max(1);
        let wires = ends().step_by(step).map(|(a, b)| (world(a), world(b))).collect();
        let mut lines = Vec::new();
        cmp.visit(lo, hi, |m| {
            if let super::comparison::Mark::Line(i) = m {
                lines.extend(cmp.lines.get(i as usize).filter(|l| !l.quiet));
            }
            if lines.len() < MAX_WIRES { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
        });
        let (counts, summary) = (cmp.set.counts, cmp.set.summary.clone());
        Self { lo, hi, parts, groups, around, wires, lines, counts, summary, visible }
    }

    fn shapes(&self, rect: Rect, style: SymbolStyle, dark: bool) -> Vec<Shape> {
        let (bg, wire) = if dark {
            (Color32::from_gray(22), Color32::from_gray(105))
        } else {
            (Color32::from_gray(246), Color32::from_gray(160))
        };
        let mut out = vec![Shape::rect_filled(rect, 4.0, bg)];
        let inner = rect.shrink(4.0);
        let size = self.hi - self.lo;
        let scale = (inner.width() / size.x).min(inner.height() / size.y).min(16.0);
        let mid = (self.lo + self.hi) * 0.5;
        let map = |x: f32, y: f32| inner.center() + vec2(x - mid.x, y - mid.y) * scale;
        let at = |w: Vec2| map(w.x, w.y);
        let thin = (scale * 0.12).clamp(0.6, 1.4);
        out.extend(self.wires.iter().map(|&(a, b)| Shape::line_segment([at(a), at(b)], Stroke::new(thin, wire))));
        for l in &self.lines {
            let class = if l.added { Class::Added } else { Class::Removed };
            let (a, b, stroke) = (at(world(l.a)), at(world(l.b)), Stroke::new(thin + 1.0, color(class, dark)));
            if l.added {
                out.push(Shape::line_segment([a, b], stroke));
            } else {
                out.extend(Shape::dashed_line(&[a, b], stroke, 4.0, 3.0));
            }
        }
        let mut mesh = egui::Mesh::default();
        let mut add = |d: &Drawn, tint: Option<Color32>, opacity: f32| {
            let body = d.body();
            if scale * body.size().min_elem() < 4.0 || mesh.vertices.len() > MAX_VERTICES {
                let r = Rect::from_min_max(map(body.min.x, body.min.y), map(body.max.x, body.max.y));
                let c = tint.unwrap_or(if dark { Color32::from_gray(150) } else { Color32::from_gray(110) });
                mesh.add_colored_rect(r, c.gamma_multiply(opacity * 0.7));
            } else {
                let mut symbol = d.mesh(style, scale, 1.0, map);
                if !dark {
                    for v in &mut symbol.vertices {
                        v.color = turned(v.color);
                    }
                }
                soften(&mut symbol, tint, opacity);
                mesh.append(symbol);
            }
        };
        for d in &self.around {
            add(d, None, 0.5);
        }
        for p in &self.parts {
            let gone = p.class == Class::Removed;
            add(&p.drawn, gone.then(|| color(Class::Removed, dark)), if gone { 0.45 } else { 1.0 });
        }
        if !mesh.is_empty() {
            out.push(Shape::mesh(mesh));
        }
        for p in &self.parts {
            let c = color(p.class, dark);
            let on_screen = |r: Rect| Rect::from_min_max(map(r.min.x, r.min.y), map(r.max.x, r.max.y));
            let body = on_screen(p.drawn.body());
            if let Some(from) = p.from.map(on_screen) {
                let faint = Stroke::new(1.0, c.gamma_multiply(0.6));
                out.push(Shape::rect_stroke(from.expand(1.0), 2.0, faint, StrokeKind::Middle));
                out.push(Shape::line_segment([from.center(), body.center()], faint));
            }
            mark(&mut out, p.class, body.expand(2.0), c, bg, self.parts.len() <= 24 && rect.width() >= 180.0);
        }
        for g in &self.groups {
            let r = Rect::from_min_max(at(g.lo), at(g.hi)).expand(2.0);
            let c = color(g.class, dark);
            out.push(Shape::rect_filled(r, 2.0, c.gamma_multiply(0.25)));
            mark(&mut out, g.class, r, c, bg, self.groups.len() <= 24 && rect.width() >= 180.0);
        }
        out
    }
}

/// The symbols are made for a dark canvas: the same hue, light for dark.
fn turned(c: Color32) -> Color32 {
    let [r, g, b, alpha] = c.to_array();
    let (lo, hi) = (r.min(g).min(b), r.max(g).max(b));
    // Every channel plus this stays within 0..=255.
    let turn = |v: u8| u8::try_from(i16::from(v) + 255 - i16::from(lo) - i16::from(hi)).unwrap_or(v);
    Color32::from_rgba_premultiplied(turn(r), turn(g), turn(b), alpha)
}

fn mark(out: &mut Vec<Shape>, class: Class, r: Rect, c: Color32, bg: Color32, badge: bool) {
    let stroke = Stroke::new(1.4, c);
    if class == Class::Removed {
        let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
        out.extend(Shape::dashed_line(&corners, stroke, 3.5, 2.5));
    } else {
        out.push(Shape::rect_stroke(r, 2.0, stroke, StrokeKind::Middle));
    }
    if badge {
        let at = r.right_top();
        out.push(Shape::circle_filled(at, 5.0, bg));
        out.push(Shape::circle_stroke(at, 5.0, Stroke::new(1.0, c)));
        sign(out, class, at, 2.8, Stroke::new(1.4, c));
    }
}

/// Size, style and theme, and where the shapes are.
type CacheKey = ([i32; 2], SymbolStyle, bool, Pos2);

struct Inner {
    waiting: Receiver<Arc<Drawing>>,
    drawing: RefCell<Option<Arc<Drawing>>>,
    cache: RefCell<Option<(CacheKey, Vec<Shape>)>>,
}

/// A picture of a change and its counts. It is worked out on another thread
/// (see [`super::DiffView::picture`]) and does not keep the circuits. A
/// clone is the same picture.
#[derive(Clone)]
pub struct ChangePicture(Rc<Inner>);

impl ChangePicture {
    pub(super) fn new(waiting: Receiver<Arc<Drawing>>) -> Self {
        Self(Rc::new(Inner { waiting, drawing: RefCell::default(), cache: RefCell::default() }))
    }

    fn drawing(&self) -> Option<Arc<Drawing>> {
        let mut drawing = self.0.drawing.borrow_mut();
        if drawing.is_none() {
            *drawing = self.0.waiting.try_recv().ok();
        }
        drawing.clone()
    }

    /// What really changed, e.g. `Added 6 components`; `None` while it is
    /// being worked out (the canvas is repainted when it is done).
    pub fn summary(&self) -> Option<String> {
        self.drawing().map(|d| d.summary.clone())
    }

    pub fn counts(&self) -> Option<Counts> {
        self.drawing().map(|d| d.counts)
    }

    /// Is there something to see? Not if, for example, only the simulation
    /// mode changed.
    pub fn is_visible(&self) -> bool {
        self.drawing().is_some_and(|d| d.visible)
    }
}

/// Paints a picture fitted into `rect`; only the background while it is
/// still being worked out. The shapes of the last size are kept.
pub fn paint_change_thumb(painter: &Painter, rect: Rect, change: &ChangePicture, style: SymbolStyle, dark: bool) {
    let border = Stroke::new(1.0, Color32::from_gray(if dark { 70 } else { 190 }));
    let painter = painter.with_clip_rect(painter.clip_rect().intersect(rect));
    let Some(drawing) = change.drawing() else {
        painter.rect_filled(rect, 4.0, Color32::from_gray(if dark { 22 } else { 246 }));
        painter.rect_stroke(rect, 4.0, border, StrokeKind::Inside);
        return;
    };
    #[allow(clippy::cast_possible_truncation, reason = "a card size in points")]
    let size = [rect.width().round() as i32, rect.height().round() as i32];
    let mut cache = change.0.cache.borrow_mut();
    let shapes = match cache.take() {
        Some(((s, t, d, at), shapes)) if (s, t, d) == (size, style, dark) && at == rect.min => shapes,
        Some(((s, t, d, at), mut shapes)) if (s, t, d) == (size, style, dark) => {
            // The chat was scrolled.
            for s in &mut shapes {
                s.translate(rect.min - at);
            }
            shapes
        }
        _ => drawing.shapes(rect, style, dark),
    };
    painter.extend(shapes.iter().cloned());
    painter.rect_stroke(rect, 4.0, border, StrokeKind::Inside);
    *cache = Some(((size, style, dark, rect.min), shapes));
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_core::{Circuit, ComponentKind, GateOp, GridPos, Rotation};

    fn block(n: i32) -> Arc<Circuit> {
        let mut c = Circuit::new();
        for i in 0..n {
            let at = GridPos::new((i % 50) * 8, (i / 50) * 8);
            c.add_component(ComponentKind::Gate { op: GateOp::And, inputs: 2 }, at, Rotation::R0).expect("room");
        }
        Arc::new(c)
    }

    fn drawing(a: &Arc<Circuit>, b: &Arc<Circuit>) -> Drawing {
        Drawing::build(&Comparison::build(a, b))
    }

    #[test]
    fn a_picture_shows_the_change_with_context() {
        let (a, mut b) = (block(50), block(50));
        let extra = ComponentKind::Led;
        Arc::make_mut(&mut b).add_component(extra, GridPos::new(80, 10), Rotation::R0).expect("room");
        let d = drawing(&a, &b);
        assert_eq!((d.parts.len(), d.visible), (1, true));
        assert!((1..10).contains(&d.around.len()), "only what is near: {}", d.around.len());
        assert!(d.hi.x - d.lo.x >= SMALLEST.x && d.hi.x - d.lo.x < 40.0);
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(240.0, 120.0));
        for s in d.shapes(rect, SymbolStyle::Ansi, true) {
            if let Shape::Circle(c) = s {
                assert!(rect.contains(c.center), "the sign is inside");
            }
        }
    }

    #[test]
    fn a_large_change_stays_small_and_nothing_visible_is_said() {
        let (a, b) = (block(0), block(3_000));
        let d = drawing(&a, &b);
        assert!(d.parts.is_empty() && !d.groups.is_empty());
        assert_eq!(d.counts.added, 3_000);
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(240.0, 120.0));
        assert!(d.shapes(rect, SymbolStyle::Iec, false).len() < 2_000);
        let mut c = (*a).clone();
        c.set_eval_mode(bw_core::EvalMode::Sequential);
        assert!(!drawing(&a, &Arc::new(c)).visible);
    }
}
