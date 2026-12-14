//! Draws a hidden terminal (`bw_term`) and passes keys to it.
//!
//! While it has the keyboard, every key goes to the program: also Tab, the
//! arrows and Esc, which egui would use itself, and Delete, which would
//! otherwise remove components from the circuit.

use bw_term::{Color, CursorShape, Key as TermKey, Modifiers as TermModifiers, Run, Size, Snapshot, Style, Terminal};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Color32, Event, EventFilter, FontId, ImeEvent, Key, Modifiers, Painter, Pos2, Rect, Response, Role, Sense, Shape,
    Stroke, Ui, WidgetInfo, pos2, vec2,
};

const FONT_SIZE: f32 = 12.0;
const PADDING: f32 = 6.0;
/// The named colors of `bw_term` are made for a dark background, so the
/// terminal is dark in both themes, as most terminals are.
const BACKGROUND: [u8; 3] = [24, 25, 28];
const FOREGROUND: [u8; 3] = [216, 216, 216];

/// One terminal on the screen.
#[derive(Default)]
pub struct TermView {
    /// The last size the terminal was given.
    size: Option<Size>,
    /// Part of a line that was scrolled.
    wheel: f32,
    /// Text of an input method that is not finished.
    preedit: String,
}

impl TermView {
    /// Fills the available space. `name` is for screen readers. Click it, or
    /// call [`Response::request_focus`], to type in it.
    pub fn show(&mut self, ui: &mut Ui, terminal: &Terminal, name: &str) -> Response {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        response.widget_info(|| WidgetInfo::labeled(Role::Terminal, true, name));
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        let font = FontId::monospace(FONT_SIZE);
        let cell = ui.fonts_mut(|fonts| vec2(fonts.glyph_width(&font, 'M'), fonts.row_height(&font).ceil()));
        self.resize(ui, terminal, rect, cell);
        if response.has_focus() {
            self.keyboard(ui, terminal, &response);
        } else {
            self.preedit.clear();
        }
        if response.hovered() {
            let lines = ui.input(|i| i.smooth_scroll_delta().y) / cell.y + self.wheel;
            self.wheel = lines.fract();
            let lines = whole(lines);
            if lines != 0 {
                terminal.scroll(lines);
            }
        }
        if ui.is_rect_visible(rect) {
            let grid = Grid { origin: rect.min + vec2(PADDING, PADDING), cell, painter: ui.painter_at(rect) };
            let [r, g, b] = BACKGROUND;
            ui.painter().rect_filled(rect, 4.0, Color32::from_rgb(r, g, b));
            let snapshot = terminal.snapshot();
            grid.paint(ui, &snapshot, response.has_focus(), &self.preedit);
            let stroke = if response.has_focus() {
                Stroke::new(1.5, ui.visuals().selection.stroke.color)
            } else {
                Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
            };
            ui.painter().rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);
        }
        response
    }

    /// Makes the terminal as large as the view, but not on every step while
    /// the user drags a border.
    fn resize(&mut self, ui: &Ui, terminal: &Terminal, rect: Rect, cell: egui::Vec2) {
        let room = rect.shrink(PADDING).size();
        let count = |room: f32, cell: f32| u16::try_from(whole(room / cell.max(1.0))).unwrap_or(1).max(1);
        let size = Size { cols: count(room.x, cell.x), rows: count(room.y, cell.y) };
        if self.size != Some(size) && (self.size.is_none() || !ui.input(|i| i.pointer.any_down())) {
            terminal.resize(size);
            self.size = Some(size);
        }
    }

    /// Forgets the size: the next terminal gets it again.
    pub fn forget(&mut self) {
        *self = Self::default();
    }

    fn keyboard(&mut self, ui: &Ui, terminal: &Terminal, response: &Response) {
        let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, filter));
        // Taken out, so that nothing else in the window acts on them.
        let events = ui.input_mut(|i| {
            let (mine, others) = std::mem::take(&mut i.events).into_iter().partition(is_keyboard);
            i.events = others;
            mine
        });
        let mut typed = false;
        for event in &events {
            match event {
                Event::Ime(ImeEvent::Preedit { text, .. }) => self.preedit.clone_from(text),
                Event::Ime(ImeEvent::Commit(_)) => self.preedit.clear(),
                _ => {}
            }
            let sent = match input(event) {
                Some(Input::Text(text)) => {
                    text.chars().try_for_each(|c| terminal.key(TermKey::Char(c), TermModifiers::default()))
                }
                Some(Input::Key(key, modifiers)) => terminal.key(key, modifiers),
                Some(Input::Paste(text)) => terminal.paste(&text),
                None => continue,
            };
            // It fails when the program has ended; the chat reports that.
            typed |= sent.is_ok();
        }
        if typed {
            terminal.scroll_to_bottom();
        }
    }
}

/// Towards zero.
#[allow(clippy::cast_possible_truncation, reason = "sizes and scroll distances on a screen")]
const fn whole(value: f32) -> i32 {
    value as i32
}

const fn is_keyboard(event: &Event) -> bool {
    matches!(event, Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut | Event::Ime(_))
}

#[derive(Debug, PartialEq, Eq)]
enum Input {
    Text(String),
    Key(TermKey, TermModifiers),
    Paste(String),
}

/// What an event of egui means for a terminal.
fn input(event: &Event) -> Option<Input> {
    let ctrl = TermModifiers { ctrl: true, ..TermModifiers::default() };
    Some(match event {
        Event::Text(text) | Event::Ime(ImeEvent::Commit(text)) => Input::Text(text.clone()),
        Event::Paste(text) => Input::Paste(text.clone()),
        // Elsewhere, these are Ctrl+C and Ctrl+X; on macOS they are Cmd+C
        // and Cmd+X, which mean nothing to a program.
        Event::Copy if !cfg!(target_os = "macos") => Input::Key(TermKey::Char('c'), ctrl),
        Event::Cut if !cfg!(target_os = "macos") => Input::Key(TermKey::Char('x'), ctrl),
        Event::Key { key, pressed: true, modifiers, .. } => key_input(*key, *modifiers)?,
        _ => return None,
    })
}

fn key_input(key: Key, modifiers: Modifiers) -> Option<Input> {
    if modifiers.mac_cmd {
        return None;
    }
    let mods = TermModifiers { shift: modifiers.shift, alt: modifiers.alt, ctrl: modifiers.ctrl };
    let named = match key {
        Key::Enter => TermKey::Enter,
        Key::Tab => TermKey::Tab,
        Key::Backspace => TermKey::Backspace,
        Key::Escape => TermKey::Escape,
        Key::ArrowUp => TermKey::Up,
        Key::ArrowDown => TermKey::Down,
        Key::ArrowLeft => TermKey::Left,
        Key::ArrowRight => TermKey::Right,
        Key::Home => TermKey::Home,
        Key::End => TermKey::End,
        Key::PageUp => TermKey::PageUp,
        Key::PageDown => TermKey::PageDown,
        Key::Insert => TermKey::Insert,
        Key::Delete => TermKey::Delete,
        Key::F1 => TermKey::F(1),
        Key::F2 => TermKey::F(2),
        Key::F3 => TermKey::F(3),
        Key::F4 => TermKey::F(4),
        Key::F5 => TermKey::F(5),
        Key::F6 => TermKey::F(6),
        Key::F7 => TermKey::F(7),
        Key::F8 => TermKey::F(8),
        Key::F9 => TermKey::F(9),
        Key::F10 => TermKey::F(10),
        Key::F11 => TermKey::F(11),
        Key::F12 => TermKey::F(12),
        // Without Ctrl, a character also arrives as text.
        _ if modifiers.ctrl => {
            let name = if key == Key::Space { " " } else { key.symbol_or_name() };
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => TermKey::Char(c),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(Input::Key(named, mods))
}

/// Characters that are drawn over the one before them.
const fn is_combining(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{200b}'..='\u{200f}'
        | '\u{20d0}'..='\u{20ff}' | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}')
}

struct Grid {
    origin: Pos2,
    cell: egui::Vec2,
    painter: Painter,
}

impl Grid {
    /// The area of some cells, on whole pixels: neighbours touch without a
    /// gap or an overlap.
    fn cells(&self, row: usize, col: usize, width: usize) -> Rect {
        #[allow(clippy::cast_precision_loss, reason = "a terminal has at most some hundred rows and columns")]
        let at = |row: usize, col: usize| self.origin + self.cell * vec2(col as f32, row as f32);
        let snap = |p: Pos2| {
            let scale = self.painter.pixels_per_point();
            pos2((p.x * scale).round() / scale, (p.y * scale).round() / scale)
        };
        Rect::from_min_max(snap(at(row, col)), snap(at(row + 1, col + width)))
    }

    fn paint(&self, ui: &Ui, snapshot: &Snapshot, focused: bool, preedit: &str) {
        for (row, line) in snapshot.rows.iter().enumerate() {
            for run in &line.runs {
                self.run(ui, row, run);
            }
        }
        let Some(cursor) = snapshot.cursor else { return };
        let cell = self.cells(cursor.row.into(), cursor.col.into(), 1);
        let color = rgb(Color::Foreground);
        if focused {
            let purpose = egui::IMEPurpose::Terminal;
            let ime = egui::output::IMEOutput {
                purpose,
                rect: self.painter.clip_rect(),
                cursor_rect: cell,
                should_interrupt_composition: false,
            };
            ui.ctx().output_mut(|o| o.ime = Some(ime));
        }
        match cursor.shape {
            CursorShape::Block if focused => {
                self.painter.rect_filled(cell, 0.0, color.gamma_multiply(0.55));
            }
            CursorShape::Block => {
                self.painter.rect_stroke(cell, 0.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
            }
            CursorShape::Underline => {
                self.painter.rect_filled(cell.with_min_y(cell.bottom() - 2.0), 0.0, color);
            }
            CursorShape::Beam => {
                self.painter.rect_filled(cell.with_max_x(cell.left() + 1.5), 0.0, color);
            }
        }
        if !preedit.is_empty() {
            let galley = self.painter.layout_no_wrap(preedit.to_owned(), FontId::monospace(FONT_SIZE), Color32::BLACK);
            let back = Rect::from_min_size(cell.min, galley.size());
            self.painter.rect_filled(back, 0.0, color);
            self.painter.galley(cell.min, galley, Color32::BLACK);
        }
    }

    fn run(&self, ui: &Ui, row: usize, run: &Run) {
        let (first, width) = (usize::from(run.col), usize::from(run.width));
        let area = self.cells(row, first, width);
        let style = run.style;
        let back = rgb(style.bg);
        if style.bg != Color::Background {
            self.painter.rect_filled(area, 0.0, back);
        }
        let mut color = rgb(style.fg);
        if style.dim {
            color = color.lerp_to_gamma(back, 0.4);
        }
        let mut col = first;
        // Plain characters that can be laid out together.
        let mut text = String::new();
        let mut start = col;
        let font = FontId::monospace(FONT_SIZE);
        for c in run.text.chars() {
            if is_combining(c) {
                text.push(c);
                continue;
            }
            let columns = if run.wide { 2 } else { 1 };
            let simple = c.is_ascii() || (c < '\u{2000}' && !run.wide);
            if simple {
                if text.is_empty() {
                    start = col;
                }
                text.push(c);
            } else {
                self.text(row, start, std::mem::take(&mut text), color, &style);
                let cell = self.cells(row, col, columns);
                if !draw_symbol(&self.painter, cell, c, color) {
                    let known = ui.fonts_mut(|fonts| fonts.has_glyph(&font, c));
                    self.symbol(cell, if known { c } else { '·' }, color);
                }
            }
            col += columns;
        }
        self.text(row, start, text, color, &style);
        let line = |y: f32| self.painter.hline(area.x_range(), y, Stroke::new(1.0, color));
        if style.underline {
            line(area.bottom() - 1.5);
        }
        if style.strikeout {
            line(area.center().y);
        }
    }

    fn text(&self, row: usize, col: usize, text: String, color: Color32, style: &Style) {
        if text.trim().is_empty() {
            return;
        }
        let at = self.cells(row, col, 1).min;
        let format = TextFormat { italics: style.italic, ..TextFormat::simple(FontId::monospace(FONT_SIZE), color) };
        let galley = self.painter.layout_job(LayoutJob::single_section(text, format));
        if style.bold {
            // There is no bold monospace font: twice, a little apart.
            self.painter.galley(at + vec2(0.4, 0.0), std::sync::Arc::clone(&galley), color);
        }
        self.painter.galley(at, galley, color);
    }

    /// A character from another font, made to fit its cell.
    fn symbol(&self, cell: Rect, c: char, color: Color32) {
        let layout = |size| self.painter.layout_no_wrap(c.to_string(), FontId::monospace(size), color);
        let mut galley = layout(FONT_SIZE);
        if galley.size().x > cell.width() + 0.5 {
            galley = layout(FONT_SIZE * (cell.width() / galley.size().x).max(0.5));
        }
        self.painter.galley(cell.center() - galley.size() * 0.5, galley, color);
    }
}

fn rgb(color: Color) -> Color32 {
    let [r, g, b] = color.rgb(FOREGROUND, BACKGROUND);
    Color32::from_rgb(r, g, b)
}

/// Draws box lines, blocks and the few signs that Claude Code and similar
/// programs use. The fonts lack some of them, and lines from a font would
/// have gaps between rows.
fn draw_symbol(painter: &Painter, cell: Rect, c: char, color: Color32) -> bool {
    let (center, size) = (cell.center(), cell.size());
    let at = |x: f32, y: f32| cell.lerp_inside(vec2(x, y));
    let fill = |x0, y0, x1, y1| {
        painter.rect_filled(Rect::from_min_max(at(x0, y0), at(x1, y1)), 0.0, color);
    };
    let line = |points: &[(f32, f32)]| {
        // Coordinates relative to the width, so that shapes stay square.
        let points = points.iter().map(|(x, y)| center + vec2(*x, *y) * size.x).collect();
        painter.add(Shape::line(points, Stroke::new(1.3, color)));
    };
    if let Some(arms) = box_arms(c) {
        draw_box(painter, cell, arms, matches!(c, '╭' | '╮' | '╰' | '╯'), color);
        return true;
    }
    match c {
        '█' => fill(0.0, 0.0, 1.0, 1.0),
        '▀' => fill(0.0, 0.0, 1.0, 0.5),
        '▔' => fill(0.0, 0.0, 1.0, 0.125),
        '▐' => fill(0.5, 0.0, 1.0, 1.0),
        '▕' => fill(0.875, 0.0, 1.0, 1.0),
        '▁'..='▇' => fill(0.0, 1.0 - eighths(c, '▁'), 1.0, 1.0),
        // From seven eighths down to one.
        '▉'..='▏' => fill(0.0, 0.0, 1.0 - eighths(c, '▉'), 1.0),
        '░' | '▒' | '▓' => {
            let part = eighths(c, '░') * 2.0;
            painter.rect_filled(cell, 0.0, color.gamma_multiply(part));
        }
        '▖'..='▟' => {
            for (i, (x, y)) in [(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.5, 0.5)].into_iter().enumerate() {
                if quadrants(c) & (1 << i) != 0 {
                    fill(x, y, x + 0.5, y + 0.5);
                }
            }
        }
        '⠀'..='⣿' => {
            let dots = u32::from(c) - u32::from('⠀');
            // Bits 0 to 2 and 6 are the left column, 3 to 5 and 7 the right.
            let places = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)];
            for (bit, (x, y)) in places.into_iter().enumerate() {
                if dots & (1 << bit) != 0 {
                    let (x, y) = ([0.28, 0.72][x], [0.2, 0.4, 0.6, 0.8][y]);
                    painter.circle_filled(at(x, y), size.x * 0.13, color);
                }
            }
        }
        '⏺' | '●' => _ = painter.circle_filled(center, size.x * 0.42, color),
        '○' | '◯' => _ = painter.circle_stroke(center, size.x * 0.4, Stroke::new(1.2, color)),
        // The corner in front of results.
        '⎿' => {
            let stroke = Stroke::new(1.0, color);
            painter.line_segment([at(0.4, 0.0), at(0.4, 0.55)], stroke);
            painter.line_segment([at(0.4, 0.55), at(1.0, 0.55)], stroke);
        }
        // The moving star while Claude works.
        '✢' | '✳' | '✶' | '✻' | '✽' | '✦' | '✺' => {
            let arms: u8 = match c {
                '✢' | '✦' => 4,
                '✶' => 6,
                _ => 8,
            };
            for arm in 0..arms {
                let turn = egui::Vec2::angled(std::f32::consts::TAU * f32::from(arm) / f32::from(arms));
                painter.line_segment([center, center + turn * size.x * 0.46], Stroke::new(1.3, color));
            }
        }
        '✓' | '✔' => line(&[(-0.42, 0.05), (-0.12, 0.35), (0.44, -0.38)]),
        '✗' | '✘' | '✕' | '✖' => {
            line(&[(-0.35, -0.35), (0.35, 0.35)]);
            line(&[(-0.35, 0.35), (0.35, -0.35)]);
        }
        '☐' | '☑' | '☒' => {
            line(&[(-0.42, -0.42), (0.42, -0.42), (0.42, 0.42), (-0.42, 0.42), (-0.42, -0.42)]);
            if c == '☑' {
                line(&[(-0.24, 0.0), (-0.05, 0.2), (0.25, -0.22)]);
            } else if c == '☒' {
                line(&[(-0.2, -0.2), (0.2, 0.2)]);
                line(&[(-0.2, 0.2), (0.2, -0.2)]);
            }
        }
        '⏵' | '▶' | '⮞' | '►' => {
            let points = [(-0.3, -0.42), (0.42, 0.0), (-0.3, 0.42)];
            let points = points.iter().map(|(x, y)| center + vec2(*x, *y) * size.x).collect();
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        '⏸' => {
            for x in [-0.22, 0.22] {
                let bar = Rect::from_center_size(center + vec2(x, 0.0) * size.x, vec2(size.x * 0.2, size.x * 0.85));
                painter.rect_filled(bar, 0.0, color);
            }
        }
        '⏹' | '■' => {
            _ = painter.rect_filled(Rect::from_center_size(center, vec2(size.x, size.x) * 0.8), 0.0, color);
        }
        '❯' => line(&[(-0.2, -0.42), (0.24, 0.0), (-0.2, 0.42)]),
        '⏎' => {
            line(&[(0.4, -0.4), (0.4, 0.12), (-0.4, 0.12)]);
            line(&[(-0.14, -0.12), (-0.42, 0.12), (-0.14, 0.36)]);
        }
        _ => return false,
    }
    true
}

/// `first` is one eighth, the next character two, and so on.
fn eighths(c: char, first: char) -> f32 {
    let steps = u32::from(c).saturating_sub(u32::from(first)) + 1;
    f32::from(u8::try_from(steps).unwrap_or(8).min(8)) / 8.0
}

/// Top left 1, top right 2, bottom left 4, bottom right 8.
const fn quadrants(c: char) -> u8 {
    match c {
        '▖' => 4,
        '▗' => 8,
        '▘' => 1,
        '▙' => 1 | 4 | 8,
        '▚' => 1 | 8,
        '▛' => 1 | 2 | 4,
        '▜' => 1 | 2 | 8,
        '▝' => 2,
        '▞' => 2 | 4,
        _ => 2 | 4 | 8,
    }
}

/// Lines from the middle of a cell: up, right, down, left. 1 is a light
/// line, 2 a heavy and 3 a double one.
const fn box_arms(c: char) -> Option<[u8; 4]> {
    Some(match c {
        '─' | '╌' | '┄' | '┈' => [0, 1, 0, 1],
        '━' => [0, 2, 0, 2],
        '│' | '╎' | '┆' | '┊' => [1, 0, 1, 0],
        '┃' => [2, 0, 2, 0],
        '┌' | '╭' => [0, 1, 1, 0],
        '┐' | '╮' => [0, 0, 1, 1],
        '└' | '╰' => [1, 1, 0, 0],
        '┘' | '╯' => [1, 0, 0, 1],
        '├' => [1, 1, 1, 0],
        '┤' => [1, 0, 1, 1],
        '┬' => [0, 1, 1, 1],
        '┴' => [1, 1, 0, 1],
        '┼' => [1, 1, 1, 1],
        '┏' => [0, 2, 2, 0],
        '┓' => [0, 0, 2, 2],
        '┗' => [2, 2, 0, 0],
        '┛' => [2, 0, 0, 2],
        '┣' => [2, 2, 2, 0],
        '┫' => [2, 0, 2, 2],
        '┳' => [0, 2, 2, 2],
        '┻' => [2, 2, 0, 2],
        '╋' => [2, 2, 2, 2],
        '═' => [0, 3, 0, 3],
        '║' => [3, 0, 3, 0],
        '╔' => [0, 3, 3, 0],
        '╗' => [0, 0, 3, 3],
        '╚' => [3, 3, 0, 0],
        '╝' => [3, 0, 0, 3],
        '╠' => [3, 3, 3, 0],
        '╣' => [3, 0, 3, 3],
        '╦' => [0, 3, 3, 3],
        '╩' => [3, 3, 0, 3],
        '╬' => [3, 3, 3, 3],
        '╴' => [0, 0, 0, 1],
        '╵' => [1, 0, 0, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 1, 0],
        _ => return None,
    })
}

fn draw_box(painter: &Painter, cell: Rect, arms: [u8; 4], round: bool, color: Color32) {
    let pixel = 1.0 / painter.pixels_per_point();
    // The middle of a pixel, the same in every cell.
    let middle = |from: f32, size: f32| from + (size * 0.5 / pixel).floor() * pixel + pixel * 0.5;
    let center = pos2(middle(cell.left(), cell.width()), middle(cell.top(), cell.height()));
    if round {
        let stroke = Stroke::new(1.0, color);
        let end = |arm: usize| match arm {
            0 => pos2(center.x, cell.top()),
            1 => pos2(cell.right(), center.y),
            2 => pos2(center.x, cell.bottom()),
            _ => pos2(cell.left(), center.y),
        };
        let mut ends = (0..4).filter(|arm| arms[*arm] > 0).map(end);
        if let (Some(from), Some(to)) = (ends.next(), ends.next()) {
            let curve = egui::epaint::QuadraticBezierShape::from_points_stroke(
                [from, center, to],
                false,
                Color32::TRANSPARENT,
                stroke,
            );
            painter.add(curve);
        }
        return;
    }
    let widths = |weight: u8| match weight {
        2 => (2.0, &[0.0][..]),
        3 => (1.0, &[-1.5, 1.5][..]),
        _ => (1.0, &[0.0][..]),
    };
    for (arm, weight) in arms.into_iter().enumerate().filter(|(_, weight)| *weight > 0) {
        let (width, offsets) = widths(weight);
        let half = width * 0.5;
        for offset in offsets {
            // How far the line goes past the middle. A double line ends at
            // the near line of a double arm on its own side, and otherwise
            // closes the corner at the far one.
            let side = match (arm % 2 == 0, *offset < 0.0) {
                (true, true) => 3,
                (true, false) => 1,
                (false, true) => 0,
                (false, false) => 2,
            };
            let reach = match weight {
                3 if arms[side] == 3 => -1.0,
                3 => 2.0,
                _ => half,
            };
            let rect = match arm {
                0 => (center.x + offset - half, cell.top(), center.x + offset + half, center.y + reach),
                2 => (center.x + offset - half, center.y - reach, center.x + offset + half, cell.bottom()),
                3 => (cell.left(), center.y + offset - half, center.x + reach, center.y + offset + half),
                _ => (center.x - reach, center.y + offset - half, cell.right(), center.y + offset + half),
            };
            let (left, top, right, bottom) = rect;
            painter.rect_filled(Rect::from_min_max(pos2(left, top), pos2(right, bottom)), 0.0, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn keys_become_terminal_keys() {
        let none = TermModifiers::default();
        let ctrl = TermModifiers { ctrl: true, ..none };
        let key = |key, modifiers| input(&pressed(key, modifiers));
        assert_eq!(key(Key::Escape, Modifiers::NONE), Some(Input::Key(TermKey::Escape, none)));
        assert_eq!(key(Key::Delete, Modifiers::NONE), Some(Input::Key(TermKey::Delete, none)));
        assert_eq!(
            key(Key::Tab, Modifiers::SHIFT),
            Some(Input::Key(TermKey::Tab, TermModifiers { shift: true, ..none }))
        );
        assert_eq!(key(Key::C, Modifiers::CTRL), Some(Input::Key(TermKey::Char('C'), ctrl)));
        assert_eq!(key(Key::Space, Modifiers::CTRL), Some(Input::Key(TermKey::Char(' '), ctrl)));
        // Letters arrive as text; Cmd belongs to the window.
        assert_eq!(key(Key::A, Modifiers::NONE), None);
        assert_eq!(key(Key::K, Modifiers::MAC_CMD | Modifiers::COMMAND), None);
        assert_eq!(input(&Event::Text("ç".into())), Some(Input::Text("ç".into())));
        assert_eq!(input(&Event::Ime(ImeEvent::Commit("é".into()))), Some(Input::Text("é".into())));
        assert_eq!(input(&Event::Paste("a\nb".into())), Some(Input::Paste("a\nb".into())));
    }

    #[test]
    fn symbols_of_ai_programs_need_no_font() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let cell = Rect::from_min_size(Pos2::ZERO, vec2(7.0, 14.0));
            for c in "─│╭╮╰╯├┤┬┴┼━┃═║╔╝█▀▄▌▐░▒▓▁▇▖▟▛⠋⣿⏺⎿✻✽✶✢✳✓✗☐☒⏵⏸❯●".chars()
            {
                assert!(draw_symbol(ui.painter(), cell, c, Color32::WHITE), "{c}");
            }
            assert!(!draw_symbol(ui.painter(), cell, 'x', Color32::WHITE));
        });
        output.textures_delta.clear();
        assert_eq!(quadrants('▟'), 14);
        assert!((eighths('▄', '▁') - 0.5).abs() < 1e-6 && (eighths('▒', '░') - 0.25).abs() < 1e-6);
        // ▌ is four eighths wide, ▏ one.
        assert!((1.0 - eighths('▌', '▉') - 0.5).abs() < 1e-6 && (1.0 - eighths('▏', '▉') - 0.125).abs() < 1e-6);
    }
}
