//! Draws the AI's messages: text that can be selected, with links.

use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::text_selection::LabelSelectionState;
use egui::{
    Color32, FontFamily, FontId, Frame, Margin, Rect, Role, Sense, Stroke, Ui, WidgetInfo, WidgetText, pos2, vec2,
};

use super::look::{BOLD_SHIFT, Icon, Look, icon_button, mix};
use super::markdown::{Block, Line, Link, Marker, Rich, component_of};

const SIZE: f32 = 13.5;
const CODE_SIZE: f32 = 12.0;
const INDENT: f32 = 18.0;
/// Widest table column before its text wraps.
const COLUMN: f32 = 220.0;

/// What the pointer does to a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkUse {
    Hover(String),
    Open(String),
}

/// How to draw a message, and what came back.
pub struct Page<'a> {
    pub look: &'a Look,
    /// Does the open circuit have this component?
    pub has_label: &'a dyn Fn(&str) -> bool,
    /// Characters already shown; the rest is laid out but still invisible.
    pub shown: f32,
    /// Filled in while drawing.
    pub links: Vec<LinkUse>,
    /// Characters drawn so far.
    pub drawn: f32,
}

impl Page<'_> {
    pub fn show(&mut self, ui: &mut Ui, lines: &[Line]) {
        ui.spacing_mut().item_spacing.y = 7.0;
        for (i, line) in lines.iter().enumerate() {
            ui.push_id(i, |ui| self.line(ui, line));
        }
    }

    fn line(&mut self, ui: &mut Ui, line: &Line) {
        let quote = f32::from(line.quote) * 12.0;
        let indent = quote + f32::from(line.indent) * INDENT;
        let shown = self.drawn <= self.shown;
        let response = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            // Keep some room for the text in a very narrow panel.
            ui.add_space(indent.min(ui.available_width() * 0.5));
            if let Some(marker) = line.marker.as_ref().filter(|_| shown) {
                self.marker(ui, marker);
            }
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                match &line.block {
                    Block::Text(text) => self.text(ui, text, SIZE, self.look.text),
                    Block::Heading(level, text) => {
                        ui.add_space(2.0);
                        let size = [18.0, 16.0, 14.5].get(usize::from(*level).saturating_sub(1)).map_or(14.5, |s| *s);
                        self.text(ui, text, size, self.look.strong);
                    }
                    Block::Code { text } => self.code(ui, text),
                    Block::Table { rows } => self.table(ui, rows),
                    Block::Rule => {
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), Sense::hover());
                        ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, self.look.line));
                    }
                }
            });
        });
        let rect = response.response.rect;
        for level in 0..if shown { line.quote } else { 0 } {
            let x = rect.left() + f32::from(level) * 12.0 + 2.0;
            ui.painter().vline(x, rect.y_range(), Stroke::new(2.0, self.look.line));
        }
    }

    /// The mark sits in the space of the indent, beside the first line.
    fn marker(&self, ui: &Ui, marker: &Marker) {
        let at = ui.cursor().min;
        let (painter, color) = (ui.painter(), self.look.weak);
        let middle = at.y + SIZE * 0.74;
        match marker {
            Marker::Bullet => {
                painter.circle_filled(pos2(at.x - 9.0, middle), 2.2, color);
            }
            Marker::Number(n) => {
                let font = FontId::proportional(SIZE);
                painter.text(pos2(at.x - 4.0, at.y + 2.0), egui::Align2::RIGHT_TOP, format!("{n}."), font, color);
            }
            Marker::Task(done) => {
                let rect = Rect::from_center_size(pos2(at.x - 9.0, middle), vec2(10.0, 10.0));
                painter.rect_stroke(rect, 2.0, Stroke::new(1.2, color), egui::StrokeKind::Inside);
                if *done {
                    Icon::Check.paint(painter, rect.shrink(1.5), self.look.colors.good);
                }
            }
        }
    }

    fn text(&mut self, ui: &mut Ui, text: &Rich, size: f32, color: Color32) {
        let job = self.job(ui, text, size, color);
        self.paint(ui, job);
    }

    fn paint(&mut self, ui: &mut Ui, job: Job) {
        let Job { plain, bold, links, marks } = job;
        let label = egui::Label::new(WidgetText::from(plain)).wrap().selectable(true);
        let (at, galley, response) = label.layout_in_ui(ui);
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, galley.text()));
        if !ui.is_rect_visible(response.rect) {
            return;
        }
        for (from, to, color) in marks {
            for rect in rects_of(&galley, from, to) {
                // The row is higher than the text in it.
                let rect = rect.translate(at.to_vec2()).shrink2(vec2(0.0, 1.5)).expand2(vec2(0.8, 0.0));
                ui.painter().rect_filled(rect, 4.0, color);
            }
        }
        // Links lie above the text that can be selected.
        let mut under = Vec::new();
        for (i, link) in links.iter().enumerate() {
            let rects = rects_of(&galley, link.from, link.to);
            let mut area: Option<egui::Response> = None;
            for (k, rect) in rects.iter().enumerate() {
                let id = response.id.with(("link", i, k));
                let part = ui.interact(rect.translate(at.to_vec2()), id, Sense::click());
                area = Some(match area {
                    Some(area) => area | part,
                    None => part,
                });
            }
            let Some(area) = area else { continue };
            let hot = area.hovered() || area.has_focus();
            if hot {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                under.extend(rects.iter().map(|r| r.translate(at.to_vec2())));
            }
            match &link.target {
                Link::Component(name) => {
                    let label = component_of(name).to_owned();
                    let tip = format!("Go to {label}");
                    area.widget_info(|| WidgetInfo::labeled(Role::Link, true, &tip));
                    if hot {
                        self.links.push(LinkUse::Hover(label.clone()));
                    }
                    if area.clicked() {
                        self.links.push(LinkUse::Open(label));
                    }
                }
                Link::Web(url) => {
                    area.widget_info(|| WidgetInfo::labeled(Role::Link, true, format!("Open {url}")));
                    if area.clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                    }
                    // The text of a link can say anything; the address cannot.
                    area.on_hover_text(url);
                }
            }
        }
        LabelSelectionState::label_text_selection(ui, &response, at, galley, self.look.text, Stroke::NONE);
        for rect in under {
            let y = rect.bottom() - 1.0;
            ui.painter().hline(rect.x_range(), y, Stroke::new(1.0, self.look.colors.accent));
        }
        if let Some(mut bold) = bold {
            bold.wrap.max_width = ui.available_width().max(response.rect.width());
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(bold));
            ui.painter().galley(at + vec2(BOLD_SHIFT, 0.0), galley, self.look.text);
        }
    }

    /// Lays a text out. Characters that are not shown yet are transparent,
    /// so nothing moves while they appear.
    fn job(&mut self, ui: &Ui, text: &Rich, size: f32, color: Color32) -> Job {
        let look = self.look;
        let mut job = Job { plain: LayoutJob::default(), bold: None, links: Vec::new(), marks: Vec::new() };
        job.plain.wrap.max_width = ui.available_width();
        let any_bold = text.iter().any(|p| p.style.bold);
        let mut bold = LayoutJob { wrap: job.plain.wrap.clone(), ..LayoutJob::default() };
        let mut chars = 0;
        for piece in text {
            let exists = |name: &str| (self.has_label)(component_of(name));
            let mut content = piece.text.as_str();
            let bracketed;
            let link = match &piece.link {
                Some(Link::Component(name)) if !exists(name) => {
                    bracketed = format!("[{content}]");
                    content = &bracketed;
                    None
                }
                other => other.clone(),
            };
            let code = piece.style.code;
            let mut format = TextFormat {
                font_id: if code { FontId::monospace(size * 0.92) } else { FontId::proportional(size) },
                color: match &link {
                    Some(_) => look.colors.accent,
                    None if piece.style.bold || code => look.strong,
                    None => color,
                },
                italics: piece.style.italic,
                line_height: Some((size * 1.42).round()),
                valign: egui::Align::Center,
                ..TextFormat::default()
            };
            if piece.style.strike {
                format.strikethrough = Stroke::new(1.0, format.color);
            }
            let from = chars;
            let visible = self.drawn <= self.shown;
            for (part, family) in by_font(ui, content, &format.font_id) {
                let mut format = format.clone();
                format.font_id.family = family;
                self.append(&mut job.plain, &mut bold, part, &format, piece.style.bold);
                chars += part.chars().count();
            }
            let mark = match &link {
                Some(Link::Component(_)) => Some(look.colors.accent.gamma_multiply(0.16)),
                _ => code.then(|| mix(look.panel, look.line, 0.75)),
            };
            if let Some(color) = mark.filter(|_| visible) {
                job.marks.push((from, chars, color));
            }
            if let Some(target) = link {
                job.links.push(LinkAt { from, to: chars, target });
            }
        }
        if any_bold {
            job.bold = Some(bold);
        }
        job
    }

    /// Appends a piece in two or more steps while it is being revealed.
    fn append(&mut self, plain: &mut LayoutJob, bold: &mut LayoutJob, text: &str, format: &TextFormat, strong: bool) {
        /// Characters that are only partly visible.
        const SOFT: f32 = 14.0;
        let mut add = |text: &str, visible: f32| {
            let dimmed = |visible: f32| {
                let mut f = format.clone();
                if visible < 1.0 {
                    f.color = f.color.gamma_multiply(visible);
                    f.strikethrough.color = f.strikethrough.color.gamma_multiply(visible);
                }
                f
            };
            plain.append(text, 0.0, dimmed(visible));
            let mut over = dimmed(if strong { visible } else { 0.0 });
            over.strikethrough = Stroke::NONE;
            bold.append(text, 0.0, over);
        };
        if self.shown.is_infinite() {
            add(text, 1.0);
            return;
        }
        // Groups of characters with the same visibility.
        let mut group = String::new();
        let mut level = 1.0_f32;
        for c in text.chars() {
            let visible = ((self.shown - self.drawn) / SOFT).clamp(0.0, 1.0);
            #[allow(clippy::float_cmp, reason = "only groups equal steps")]
            if visible != level && !group.is_empty() {
                add(&group, level);
                group.clear();
            }
            level = visible;
            group.push(c);
            self.drawn += 1.0;
        }
        if !group.is_empty() {
            add(&group, level);
        }
    }

    fn code(&mut self, ui: &mut Ui, text: &str) {
        let look = self.look;
        let frame = Frame::new()
            .fill(look.deep)
            .stroke(Stroke::new(1.0, look.line))
            .corner_radius(6.0)
            .inner_margin(Margin::symmetric(10, 8));
        let response = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Copies the original text, not what the scroll area shows.
            egui::ScrollArea::horizontal().show(ui, |ui| {
                let format = TextFormat::simple(FontId::monospace(CODE_SIZE), look.text);
                let (mut job, mut unused) = (LayoutJob::default(), LayoutJob::default());
                self.append(&mut job, &mut unused, text, &format, false);
                ui.add(egui::Label::new(job).extend().selectable(true));
            });
        });
        if self.drawn <= self.shown {
            let corner = response.response.rect.right_top() + vec2(-28.0, 4.0);
            let area = Rect::from_min_size(corner, vec2(24.0, 24.0));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
            ui.painter().rect_filled(area, 6.0, look.deep);
            if icon_button(&mut ui, Icon::Copy, "Copy code", look).clicked() {
                ui.copy_text(text.to_owned());
            }
        }
    }

    fn table(&mut self, ui: &mut Ui, rows: &[Vec<Rich>]) {
        const PAD: egui::Vec2 = vec2(8.0, 5.0);
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let look = self.look;
        let mut jobs: Vec<Vec<Job>> = Vec::new();
        let mut widths = vec![20.0_f32; columns];
        for row in rows {
            let mut cells = Vec::new();
            for (cell, width) in row.iter().zip(&mut widths) {
                let mut job = self.job(ui, cell, SIZE - 0.5, look.text);
                job.plain.wrap.max_width = COLUMN;
                let size = ui.fonts_mut(|fonts| fonts.layout_job(job.plain.clone())).size();
                *width = width.max(size.x.ceil() + 1.0);
                cells.push(job);
            }
            jobs.push(cells);
        }
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            let left = ui.cursor().left();
            let total: f32 = widths.iter().map(|w| w + 2.0 * PAD.x).sum();
            let top = ui.cursor().top();
            let mut y = top;
            let mut lines = Vec::new();
            for (r, cells) in jobs.into_iter().enumerate() {
                let (mut x, mut height) = (left, 0.0_f32);
                for (c, (job, width)) in cells.into_iter().zip(&widths).enumerate() {
                    let room = Rect::from_min_size(pos2(x, y) + PAD, vec2(*width, f32::INFINITY));
                    let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(room).id_salt((r, c)));
                    self.paint(&mut cell, job);
                    height = height.max(cell.min_rect().height());
                    x += width + 2.0 * PAD.x;
                }
                y += height.max(SIZE) + 2.0 * PAD.y;
                lines.push(y);
            }
            ui.allocate_rect(Rect::from_min_max(pos2(left, top), pos2(left + total, y)), Sense::hover());
            let stroke = Stroke::new(1.0, look.line);
            lines.pop();
            for (i, line) in lines.into_iter().enumerate() {
                // The line below the names is stronger.
                let stroke = if i == 0 { Stroke::new(1.5, look.weak) } else { stroke };
                ui.painter().hline(left..=left + total, line, stroke);
            }
        });
    }
}

/// Text in one style for labels, with the characters of both fonts.
pub fn plain(ui: &Ui, text: &str, size: f32, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let font = FontId::proportional(size);
    for (part, family) in by_font(ui, text, &font) {
        job.append(part, 0.0, TextFormat::simple(FontId::new(size, family), color));
    }
    job
}

struct LinkAt {
    /// Range in characters.
    from: usize,
    to: usize,
    target: Link,
}

struct Job {
    plain: LayoutJob,
    /// The same text with only the bold parts visible.
    bold: Option<LayoutJob>,
    links: Vec<LinkAt>,
    /// Code and component names have a background: from, to and its color.
    marks: Vec<(usize, usize, Color32)>,
}

/// Cuts a text where the proportional font lacks a character that the
/// monospace font has, such as arrows.
fn by_font<'t>(ui: &Ui, text: &'t str, font: &FontId) -> Vec<(&'t str, FontFamily)> {
    if font.family == FontFamily::Monospace || text.is_ascii() {
        return vec![(text, font.family.clone())];
    }
    let mono = FontId::monospace(font.size);
    let mut parts: Vec<(&str, FontFamily)> = Vec::new();
    let mut start = 0;
    let mut last = FontFamily::Proportional;
    ui.fonts_mut(|fonts| {
        for (at, c) in text.char_indices() {
            // Latin, Greek and Cyrillic letters are always there.
            let plain = c < '\u{2000}' || fonts.has_glyph(font, c) || !fonts.has_glyph(&mono, c);
            let family = if plain { FontFamily::Proportional } else { FontFamily::Monospace };
            if family != last {
                if at > start {
                    parts.push((text.get(start..at).unwrap_or_default(), last.clone()));
                }
                (start, last) = (at, family);
            }
        }
    });
    parts.push((text.get(start..).unwrap_or_default(), last));
    parts
}

/// Where a range of characters is: one rectangle per row.
fn rects_of(galley: &egui::Galley, from: usize, to: usize) -> Vec<Rect> {
    let mut rects: Vec<Rect> = Vec::new();
    for i in from..to {
        let start = galley.pos_from_cursor(CCursor { index: i.into(), prefer_next_row: true });
        let end = galley.pos_from_cursor(CCursor { index: (i + 1).into(), prefer_next_row: false });
        if end.top() > start.top() + 1.0 || end.right() <= start.left() {
            continue;
        }
        let rect = Rect::from_min_max(start.min, end.max);
        match rects.last_mut() {
            Some(last) if (last.top() - rect.top()).abs() < 1.0 => *last = last.union(rect),
            _ => rects.push(rect),
        }
    }
    rects
}
