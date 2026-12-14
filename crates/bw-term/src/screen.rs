//! What is on the screen, ready to be drawn: rows of text runs with a style.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions as _;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Term, TermMode, point_to_viewport};
use alacritty_terminal::vte::ansi::{self, NamedColor};

/// One picture of the terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub cols: u16,
    /// One entry per screen line, from top to bottom.
    pub rows: Vec<Row>,
    /// `None` while the program hides it or it is scrolled out of view.
    pub cursor: Option<Cursor>,
    /// Lines scrolled back from the newest output.
    pub scrolled: usize,
    /// Lines that can be scrolled back to.
    pub history: usize,
}

/// One screen line. Empty cells at the end are left out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    pub runs: Vec<Run>,
}

/// Neighbouring cells with the same style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// First column.
    pub col: u16,
    /// Width in columns.
    pub width: u16,
    /// One character two columns wide, which always has a run of its own:
    /// the text after it then starts at the right column in any font.
    pub wide: bool,
    pub text: String,
    pub style: Style,
}

#[allow(clippy::struct_excessive_bools, reason = "independent text attributes")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    /// Inverse text has its colors already swapped.
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            fg: Color::Foreground,
            bg: Color::Background,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikeout: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    /// The view's normal text color.
    Foreground,
    /// The view's normal background.
    Background,
    /// 0 to 15 are the named colors, the rest the usual 256-color table.
    Indexed(u8),
    Rgb([u8; 3]),
}

/// Colors 0 to 15, readable on a dark background.
const NAMED: [[u8; 3]; 16] = [
    [0x1e, 0x1e, 0x1e],
    [0xe0, 0x5f, 0x5f],
    [0x7f, 0xb8, 0x6a],
    [0xd9, 0xb0, 0x5c],
    [0x6a, 0x9f, 0xd8],
    [0xb4, 0x84, 0xd0],
    [0x5f, 0xb7, 0xb7],
    [0xc8, 0xc8, 0xc8],
    [0x80, 0x80, 0x80],
    [0xff, 0x7b, 0x72],
    [0x9a, 0xd6, 0x82],
    [0xf2, 0xcc, 0x78],
    [0x8a, 0xb8, 0xf0],
    [0xd0, 0xa0, 0xec],
    [0x7a, 0xd4, 0xd4],
    [0xff, 0xff, 0xff],
];

impl Color {
    /// The final color, with the view's own text and background colors.
    #[must_use]
    pub fn rgb(self, foreground: [u8; 3], background: [u8; 3]) -> [u8; 3] {
        match self {
            Self::Foreground => foreground,
            Self::Background => background,
            Self::Rgb(rgb) => rgb,
            Self::Indexed(i) => indexed(i),
        }
    }
}

fn indexed(i: u8) -> [u8; 3] {
    match i {
        0..=15 => NAMED[usize::from(i)],
        // A cube of 6 x 6 x 6 colors.
        16..=231 => {
            let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let n = i - 16;
            [level(n / 36), level(n / 6 % 6), level(n % 6)]
        }
        232..=255 => [8 + 10 * (i - 232); 3],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
}

impl Snapshot {
    pub(crate) fn take<L: EventListener>(term: &Term<L>) -> Self {
        let content = term.renderable_content();
        let mut rows = vec![Row::default(); term.screen_lines()];
        for indexed in content.display_iter {
            let Some(at) = point_to_viewport(content.display_offset, indexed.point) else {
                continue;
            };
            if let Some(row) = rows.get_mut(at.line) {
                row.push(column(at.column), indexed.cell, content.colors);
            }
        }
        for row in &mut rows {
            row.trim();
        }
        let shape = match content.cursor.shape {
            ansi::CursorShape::Underline => Some(CursorShape::Underline),
            ansi::CursorShape::Beam => Some(CursorShape::Beam),
            ansi::CursorShape::Hidden => None,
            ansi::CursorShape::Block | ansi::CursorShape::HollowBlock => Some(CursorShape::Block),
        };
        let cursor = shape.filter(|_| content.mode.contains(TermMode::SHOW_CURSOR)).and_then(|shape| {
            let at = point_to_viewport(content.display_offset, content.cursor.point)?;
            let row = u16::try_from(at.line).ok().filter(|r| usize::from(*r) < rows.len())?;
            Some(Cursor { row, col: column(at.column), shape })
        });
        Self {
            cols: column(Column(term.columns())),
            rows,
            cursor,
            scrolled: content.display_offset,
            history: term.history_size(),
        }
    }
}

/// The text of the newest screen, whatever the user scrolled to: one line per
/// screen line, so that lines can be compared with the cursor.
pub(crate) fn text<L: EventListener>(term: &Term<L>) -> String {
    let mut text = String::new();
    for line in 0..i32::try_from(term.screen_lines()).unwrap_or(i32::MAX) {
        let cells = &term.grid()[Line(line)];
        let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        for cell in cells.into_iter().filter(|c| !c.flags.intersects(spacer)) {
            text.push(if cell.c.is_control() { ' ' } else { cell.c });
            text.extend(cell.zerowidth().unwrap_or_default());
        }
        text.truncate(text.trim_end_matches(' ').len());
        text.push('\n');
    }
    text.truncate(text.trim_end().len());
    text
}

fn column(column: Column) -> u16 {
    u16::try_from(column.0).unwrap_or(u16::MAX)
}

impl Row {
    fn push(&mut self, col: u16, cell: &Cell, colors: &Colors) {
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return;
        }
        let wide = cell.flags.contains(Flags::WIDE_CHAR);
        let style = style(cell, colors);
        let width = if wide { 2 } else { 1 };
        let c = if cell.flags.contains(Flags::HIDDEN) || cell.c.is_control() { ' ' } else { cell.c };
        let more = cell.zerowidth().unwrap_or_default();
        if let Some(run) = self.runs.last_mut()
            && !wide
            && !run.wide
            && run.style == style
            && run.col.checked_add(run.width) == Some(col)
        {
            run.width += width;
            run.text.push(c);
            run.text.extend(more);
        } else {
            let mut text = String::from(c);
            text.extend(more);
            self.runs.push(Run { col, width, wide, text, style });
        }
    }

    /// Drops empty cells at the end.
    fn trim(&mut self) {
        while let Some(run) = self.runs.last_mut() {
            if run.style.bg != Color::Background || run.style.underline || run.style.strikeout {
                return;
            }
            let kept = run.text.trim_end_matches(' ').len();
            let cut = run.text.len() - kept;
            if kept > 0 {
                run.text.truncate(kept);
                run.width = run.width.saturating_sub(u16::try_from(cut).unwrap_or(u16::MAX));
                return;
            }
            self.runs.pop();
        }
    }
}

fn style(cell: &Cell, colors: &Colors) -> Style {
    let has = |flag| cell.flags.intersects(flag);
    let (mut fg, fg_dim) = color(cell.fg, colors);
    let (mut bg, _) = color(cell.bg, colors);
    if has(Flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    Style {
        fg,
        bg,
        bold: has(Flags::BOLD),
        dim: has(Flags::DIM) || fg_dim,
        italic: has(Flags::ITALIC),
        underline: has(Flags::ALL_UNDERLINES),
        strikeout: has(Flags::STRIKEOUT),
    }
}

/// The color, and whether it is a dim variant. `colors` holds what the
/// program redefined.
fn color(color: ansi::Color, colors: &Colors) -> (Color, bool) {
    let changed = |i: usize| colors[i].map(|c| Color::Rgb([c.r, c.g, c.b]));
    match color {
        ansi::Color::Spec(c) => (Color::Rgb([c.r, c.g, c.b]), false),
        ansi::Color::Indexed(i) => (changed(i.into()).unwrap_or(Color::Indexed(i)), false),
        ansi::Color::Named(name) => {
            let (base, dim) = match name {
                NamedColor::DimBlack => (0, true),
                NamedColor::DimRed => (1, true),
                NamedColor::DimGreen => (2, true),
                NamedColor::DimYellow => (3, true),
                NamedColor::DimBlue => (4, true),
                NamedColor::DimMagenta => (5, true),
                NamedColor::DimCyan => (6, true),
                NamedColor::DimWhite => (7, true),
                NamedColor::Background => return (Color::Background, false),
                NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => {
                    return (Color::Foreground, false);
                }
                NamedColor::DimForeground => return (Color::Foreground, true),
                // The first 16 names are in the order of the table.
                name => (u8::try_from(name as usize).unwrap_or(7), false),
            };
            (changed(base.into()).unwrap_or(Color::Indexed(base)), dim)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::Processor;

    struct Size(usize, usize);

    impl alacritty_terminal::grid::Dimensions for Size {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    fn after(output: &str) -> Term<VoidListener> {
        let config = Config { scrolling_history: 5, ..Config::default() };
        let mut term = Term::new(config, &Size(20, 3), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, output.as_bytes());
        term
    }

    #[test]
    fn rows_are_split_by_style() {
        let shot = Snapshot::take(&after("ab\x1b[1;31mcd\x1b[0m e  \r\n\x1b[7minv\x1b[0m"));
        let row = &shot.rows[0];
        let texts: Vec<_> = row.runs.iter().map(|r| (r.col, r.width, r.text.as_str())).collect();
        assert_eq!(texts, [(0, 2, "ab"), (2, 2, "cd"), (4, 2, " e")]);
        assert_eq!(row.runs[0].style, Style::default());
        assert!(row.runs[1].style.bold);
        assert_eq!(row.runs[1].style.fg, Color::Indexed(1));
        let inverse = shot.rows[1].runs[0].style;
        assert_eq!((inverse.fg, inverse.bg), (Color::Background, Color::Foreground));
        assert!(shot.rows[2].runs.is_empty());
        assert_eq!(shot.cursor, Some(Cursor { row: 1, col: 3, shape: CursorShape::Block }));
    }

    #[test]
    fn wide_characters_keep_the_columns() {
        let shot = Snapshot::take(&after("a日本b e\u{301}"));
        let runs: Vec<_> = shot.rows[0].runs.iter().map(|r| (r.col, r.width, r.wide, r.text.as_str())).collect();
        assert_eq!(runs, [(0, 1, false, "a"), (1, 2, true, "日"), (3, 2, true, "本"), (5, 3, false, "b e\u{301}")]);
    }

    #[test]
    fn colors_are_resolved() {
        let shot = Snapshot::take(&after(
            "\x1b[38;2;1;2;3mr\x1b[38;5;200mi\x1b[0m\x1b[2md\x1b[0m\x1b]4;1;rgb:0a/0b/0c\x07\x1b[31mc",
        ));
        let styles: Vec<_> = shot.rows[0].runs.iter().map(|r| r.style).collect();
        assert_eq!(styles[0].fg, Color::Rgb([1, 2, 3]));
        assert_eq!(styles[1].fg, Color::Indexed(200));
        assert!(styles[2].dim && !styles[0].dim && !styles[3].dim);
        assert_eq!(styles[3].fg, Color::Rgb([10, 11, 12]));
        assert_eq!(Color::Indexed(16).rgb([1; 3], [2; 3]), [0; 3]);
        assert_eq!(Color::Indexed(231).rgb([1; 3], [2; 3]), [255; 3]);
        assert_eq!(Color::Indexed(255).rgb([1; 3], [2; 3]), [238; 3]);
        assert_eq!(Color::Foreground.rgb([1; 3], [2; 3]), [1; 3]);
    }

    #[test]
    fn scrollback_is_limited_and_text_ignores_it() {
        let mut term =
            after(&(0..20).map(|i| format!("line {i}")).chain([String::new()]).collect::<Vec<_>>().join("\r\n"));
        term.scroll_display(alacritty_terminal::grid::Scroll::Delta(100));
        let shot = Snapshot::take(&term);
        assert_eq!((shot.history, shot.scrolled), (5, 5));
        assert_eq!(shot.rows[0].runs[0].text, "line 13");
        assert_eq!(shot.cursor, None);
        assert_eq!(text(&term), "line 18\nline 19");
        assert_eq!(text(&after("\r\nx 日b")), "\nx 日b");
    }
}
