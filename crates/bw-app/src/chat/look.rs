//! Colors, icons and buttons of the chat.
//!
//! Icons are drawn as lines: not every font on every computer has them.

use egui::{
    Align2, Color32, FontId, Painter, Pos2, Rect, Response, Role, Sense, Shape, Stroke, Ui, WidgetInfo, pos2, vec2,
};

/// Colors the application may choose, so that they match the visual diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatColors {
    /// Links, the user's messages and the main button.
    pub accent: Color32,
    pub good: Color32,
    pub warning: Color32,
    pub bad: Color32,
}

impl ChatColors {
    #[must_use]
    pub const fn new(dark: bool) -> Self {
        if dark {
            Self {
                accent: Color32::from_rgb(96, 156, 240),
                good: Color32::from_rgb(110, 200, 130),
                warning: Color32::from_rgb(232, 184, 92),
                bad: Color32::from_rgb(240, 120, 110),
            }
        } else {
            Self {
                accent: Color32::from_rgb(32, 98, 196),
                good: Color32::from_rgb(28, 128, 62),
                warning: Color32::from_rgb(158, 98, 0),
                bad: Color32::from_rgb(190, 44, 36),
            }
        }
    }
}

/// All colors of one frame.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub colors: ChatColors,
    pub dark: bool,
    pub text: Color32,
    pub strong: Color32,
    pub weak: Color32,
    /// Background of the panel.
    pub panel: Color32,
    pub card: Color32,
    pub line: Color32,
    /// Background of code and of the input box.
    pub deep: Color32,
    /// Background of the user's messages.
    pub mine: Color32,
}

impl Look {
    pub fn new(visuals: &egui::Visuals, colors: Option<ChatColors>) -> Self {
        let dark = visuals.dark_mode;
        let colors = colors.unwrap_or(ChatColors::new(dark));
        let gray = Color32::from_gray;
        let panel = visuals.panel_fill;
        if dark {
            Self {
                colors,
                dark,
                text: gray(212),
                strong: gray(245),
                weak: gray(150),
                panel,
                card: mix(panel, Color32::WHITE, 0.045),
                line: mix(panel, Color32::WHITE, 0.13),
                deep: mix(panel, Color32::BLACK, 0.35),
                mine: mix(panel, colors.accent, 0.26),
            }
        } else {
            Self {
                colors,
                dark,
                text: gray(38),
                strong: gray(10),
                weak: gray(96),
                panel,
                card: mix(panel, Color32::WHITE, 0.75),
                line: mix(panel, Color32::BLACK, 0.16),
                deep: mix(panel, Color32::WHITE, 0.95),
                mine: mix(panel, colors.accent, 0.16),
            }
        }
    }
}

/// `a` with some of `b`: 0 is only `a`.
pub fn mix(a: Color32, b: Color32, part: f32) -> Color32 {
    a.lerp_to_gamma(b, part)
}

/// Slow at the end, as things that come to rest.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Check,
    Cross,
    Dots,
    Copy,
    Pencil,
    ArrowUp,
    ArrowDown,
    Back,
    Stop,
    Clip,
    Clock,
    Info,
    Warning,
    Shield,
    Circuit,
    Open,
    Closed,
}

impl Icon {
    /// Draws the icon as large as fits into `rect`.
    pub fn paint(self, painter: &Painter, rect: Rect, color: Color32) {
        let size = rect.width().min(rect.height());
        let frame = Rect::from_center_size(rect.center(), vec2(size, size));
        // Points in a square from 0 to 1.
        let at = |(x, y): (f32, f32)| frame.lerp_inside(vec2(x, y));
        let stroke = Stroke::new((size * 0.1).clamp(1.2, 3.0), color);
        let line = |points: &[(f32, f32)]| {
            painter.add(Shape::line(points.iter().copied().map(at).collect(), stroke));
        };
        let closed = |points: &[(f32, f32)]| {
            painter.add(Shape::closed_line(points.iter().copied().map(at).collect(), stroke));
        };
        let dot = |x, y, r: f32| {
            painter.circle_filled(at((x, y)), r * size, color);
        };
        match self {
            Self::Check => line(&[(0.16, 0.54), (0.4, 0.78), (0.86, 0.24)]),
            Self::Cross => {
                line(&[(0.22, 0.22), (0.78, 0.78)]);
                line(&[(0.78, 0.22), (0.22, 0.78)]);
            }
            Self::Dots => {
                for x in [0.18, 0.5, 0.82] {
                    dot(x, 0.5, 0.085);
                }
            }
            Self::Copy => {
                closed(&[(0.34, 0.34), (0.86, 0.34), (0.86, 0.88), (0.34, 0.88)]);
                line(&[(0.2, 0.66), (0.14, 0.66), (0.14, 0.12), (0.66, 0.12), (0.66, 0.2)]);
            }
            Self::Pencil => {
                closed(&[(0.16, 0.84), (0.2, 0.64), (0.7, 0.14), (0.86, 0.3), (0.36, 0.8)]);
            }
            Self::ArrowUp => {
                line(&[(0.5, 0.86), (0.5, 0.16)]);
                line(&[(0.2, 0.46), (0.5, 0.16), (0.8, 0.46)]);
            }
            Self::ArrowDown => {
                line(&[(0.5, 0.14), (0.5, 0.84)]);
                line(&[(0.2, 0.54), (0.5, 0.84), (0.8, 0.54)]);
            }
            Self::Back => line(&[(0.64, 0.16), (0.3, 0.5), (0.64, 0.84)]),
            Self::Closed => line(&[(0.36, 0.2), (0.66, 0.5), (0.36, 0.8)]),
            Self::Open => line(&[(0.2, 0.36), (0.5, 0.66), (0.8, 0.36)]),
            Self::Stop => {
                painter.rect_filled(Rect::from_center_size(frame.center(), frame.size() * 0.62), size * 0.1, color);
            }
            Self::Clip => {
                line(&[(0.74, 0.3), (0.74, 0.7), (0.62, 0.88), (0.42, 0.88), (0.3, 0.7), (0.3, 0.24), (0.4, 0.12)]);
                line(&[(0.4, 0.12), (0.52, 0.12), (0.6, 0.24), (0.6, 0.64), (0.52, 0.72), (0.44, 0.64), (0.44, 0.32)]);
            }
            Self::Clock => {
                painter.circle_stroke(frame.center(), size * 0.4, stroke);
                line(&[(0.5, 0.26), (0.5, 0.52), (0.68, 0.62)]);
            }
            Self::Info => {
                painter.circle_stroke(frame.center(), size * 0.42, stroke);
                line(&[(0.5, 0.46), (0.5, 0.74)]);
                dot(0.5, 0.3, 0.06);
            }
            Self::Warning => {
                closed(&[(0.5, 0.1), (0.95, 0.88), (0.05, 0.88)]);
                line(&[(0.5, 0.38), (0.5, 0.62)]);
                dot(0.5, 0.75, 0.05);
            }
            Self::Shield => {
                closed(&[(0.5, 0.08), (0.86, 0.22), (0.82, 0.6), (0.5, 0.92), (0.18, 0.6), (0.14, 0.22)]);
                line(&[(0.34, 0.5), (0.46, 0.62), (0.68, 0.36)]);
            }
            Self::Circuit => {
                closed(&[(0.3, 0.24), (0.7, 0.24), (0.7, 0.76), (0.3, 0.76)]);
                line(&[(0.06, 0.38), (0.3, 0.38)]);
                line(&[(0.06, 0.62), (0.3, 0.62)]);
                line(&[(0.7, 0.5), (0.94, 0.5)]);
            }
        }
    }

    /// Room for the icon in a row of text.
    pub fn show(self, ui: &mut Ui, size: f32, color: Color32) -> Response {
        let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        self.paint(ui.painter(), rect, color);
        response
    }
}

/// A mark that turns while something runs and becomes a check or a cross.
/// `since` is the time after it ended, in seconds.
pub fn progress_mark(painter: &Painter, rect: Rect, done: Option<bool>, time: f64, since: f32, look: &Look) {
    let (center, radius) = (rect.center(), rect.width() * 0.42);
    let width = (rect.width() * 0.11).max(1.3);
    let arc = |from: f32, turns: f32, color| {
        let points = (0_u8..=20)
            .map(|i| center + radius * egui::Vec2::angled(std::f32::consts::TAU * (from + turns * f32::from(i) / 20.0)))
            .collect();
        painter.add(Shape::line(points, Stroke::new(width, color)));
    };
    let Some(good) = done else {
        painter.circle_stroke(center, radius, Stroke::new(width, look.line));
        #[allow(clippy::cast_possible_truncation, reason = "below 1")]
        let turn = (time * 1.1).fract() as f32;
        arc(turn, 0.28, look.colors.accent);
        return;
    };
    let color = if good { look.colors.good } else { look.colors.bad };
    let t = ease_out(since / 0.3);
    painter.circle_filled(center, radius * (0.6 + 0.4 * t) + width * 0.5, color.gamma_multiply(0.18 * t));
    let inner = Rect::from_center_size(center, egui::Vec2::splat(rect.width() * 0.62 * (0.4 + 0.6 * t)));
    let icon = if good { Icon::Check } else { Icon::Cross };
    icon.paint(painter, inner, color.gamma_multiply(t));
}

/// A small button with only an icon; `name` is its tooltip and its name for
/// screen readers.
pub fn icon_button(ui: &mut Ui, icon: Icon, name: &str, look: &Look) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    let hot = response.hovered() || response.has_focus();
    if hot {
        ui.painter().rect_filled(rect, 6.0, look.line);
    }
    focus_ring(ui, &response, rect, 6.0, look);
    let color = if hot { look.strong } else { look.weak };
    icon.paint(ui.painter(), rect.shrink(5.5), color);
    response.on_hover_text(name)
}

fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32, look: &Look) {
    if response.has_focus() {
        let stroke = Stroke::new(1.5, look.colors.accent);
        ui.painter().rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The obvious next step.
    Main,
    Normal,
}

/// A button with text.
pub fn button(ui: &mut Ui, text: &str, tone: Tone, look: &Look) -> Response {
    let (fill, hover, color) = match tone {
        Tone::Main if look.dark => {
            (look.colors.accent, mix(look.colors.accent, Color32::WHITE, 0.15), Color32::from_gray(12))
        }
        Tone::Main => (look.colors.accent, mix(look.colors.accent, Color32::BLACK, 0.15), Color32::WHITE),
        Tone::Normal => (mix(look.card, look.line, 0.45), look.line, look.strong),
    };
    let room = (ui.available_width() - 20.0).max(40.0);
    let mut job = super::rich::plain(ui, text, 13.0, color);
    job.wrap.max_width = room;
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(20.0, 11.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), text));
    let fill = if response.is_pointer_button_down_on() {
        mix(hover, look.panel, 0.25)
    } else if response.hovered() {
        hover
    } else {
        fill
    };
    let stroke = if tone == Tone::Main { Stroke::NONE } else { Stroke::new(1.0, look.line) };
    ui.painter().rect(rect, 6.0, fill, stroke, egui::StrokeKind::Inside);
    if response.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), 8.0, Stroke::new(1.5, look.strong), egui::StrokeKind::Inside);
    }
    bold(ui.painter(), rect.center() - galley.size() * 0.5, &galley, color);
    response
}

/// The bundled font has no bold style: drawing it twice, a little apart,
/// gives the same impression.
pub fn bold(painter: &Painter, at: Pos2, galley: &std::sync::Arc<egui::Galley>, color: Color32) {
    painter.galley(at, std::sync::Arc::clone(galley), color);
    painter.galley(at + vec2(BOLD_SHIFT, 0.0), std::sync::Arc::clone(galley), color);
}

pub const BOLD_SHIFT: f32 = 0.45;

/// One line of bold text, as a label.
pub fn bold_label(ui: &mut Ui, text: &str, size: f32, color: Color32) -> Response {
    let galley = ui.painter().layout(text.to_owned(), FontId::proportional(size), color, ui.available_width());
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    bold(ui.painter(), rect.min, &galley, color);
    response
}

/// A colored dot with a word, such as `● Working`.
pub fn state_text(ui: &Ui, right: Pos2, text: &str, color: Color32, look: &Look) -> Rect {
    let font = FontId::proportional(12.0);
    let rect = ui.painter().text(right, Align2::RIGHT_CENTER, text, font, look.weak);
    let dot = pos2(rect.left() - 9.0, rect.center().y);
    ui.painter().circle_filled(dot, 3.5, color);
    Rect::from_min_max(pos2(dot.x - 4.0, rect.top()), rect.max)
}
