//! The Markdown of the AI's messages as simple lines, ready to be drawn.
//!
//! Nothing here can load or run anything: pictures become links, HTML stays
//! visible as text, and only `http` and `https` links can be opened.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Deeper lists and quotes are drawn at this depth.
const MAX_DEPTH: u8 = 6;
const MAX_COLUMNS: usize = 12;
const MAX_ROWS: usize = 200;
/// Longest label and pin in `[U1.out]`.
const MAX_LINK: usize = 48;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent text attributes")]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Perhaps a component: it is a link only while the circuit has it.
    Component(String),
    /// Always starts with `http://` or `https://`.
    Web(String),
}

/// A part of a text with one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub style: Style,
    pub link: Option<Link>,
}

pub type Rich = Vec<Piece>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Text(Rich),
    /// 1 is the largest.
    Heading(u8, Rich),
    Code {
        text: String,
    },
    Table {
        rows: Vec<Vec<Rich>>,
    },
    Rule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
}

/// One block with its place in lists and quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Depth in lists: 1 is the first level.
    pub indent: u8,
    pub quote: u8,
    /// Only on the first block of a list item.
    pub marker: Option<Marker>,
    pub block: Block,
}

/// Reads a whole message.
pub fn parse(text: &str) -> Vec<Line> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut reader = Reader::default();
    for event in Parser::new_ext(text, options) {
        reader.event(event);
    }
    reader.flush();
    reader.lines
}

#[derive(Default)]
struct Reader {
    lines: Vec<Line>,
    /// The next number of each open list; `None` for bullets.
    lists: Vec<Option<u64>>,
    quote: u8,
    marker: Option<Marker>,
    /// Levels of nested styles: `**a *b* c**`.
    bold: u8,
    italic: u8,
    strike: u8,
    link: Option<Link>,
    heading: Option<u8>,
    code: Option<String>,
    table: Option<Vec<Vec<Rich>>>,
    text: Rich,
}

impl Reader {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => match &mut self.code {
                Some(code) => code.push_str(&text),
                None => self.push(&text, false),
            },
            Event::Code(text) => self.push(&text, true),
            Event::SoftBreak => self.push(" ", false),
            Event::HardBreak => self.push("\n", false),
            Event::Rule => {
                self.flush();
                self.line(Block::Rule);
            }
            Event::TaskListMarker(checked) => self.marker = Some(Marker::Task(checked)),
            // Not enabled.
            Event::FootnoteReference(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.push(&text, false);
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Strong => self.bold = self.bold.saturating_add(1),
            Tag::Emphasis => self.italic = self.italic.saturating_add(1),
            Tag::Strikethrough => self.strike = self.strike.saturating_add(1),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.link = is_web(&dest_url).then(|| Link::Web(dest_url.to_string()));
            }
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    _ => 3,
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let _ = match kind {
                    CodeBlockKind::Fenced(_) | CodeBlockKind::Indented => self.code.insert(String::new()),
                };
            }
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush();
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let marker = Marker::Number(*n);
                        *n = n.saturating_add(1);
                        marker
                    }
                    _ => Marker::Bullet,
                });
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_add(1);
            }
            Tag::Table(_) => {
                self.flush();
                self.table = Some(Vec::new());
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(rows) = &mut self.table {
                    rows.push(Vec::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link | TagEnd::Image => self.link = None,
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::HtmlBlock => self.flush(),
            TagEnd::Item => {
                self.flush();
                // An item without text still has its mark.
                if self.marker.is_some() {
                    self.line(Block::Text(Rich::new()));
                }
            }
            TagEnd::CodeBlock => {
                if let Some(mut text) = self.code.take() {
                    text.truncate(text.trim_end().len());
                    self.line(Block::Code { text });
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::TableCell => {
                let cell = self.take_text();
                if let Some(row) = self.table.as_mut().and_then(|rows| rows.last_mut())
                    && row.len() < MAX_COLUMNS
                {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(mut rows) = self.table.take() {
                    rows.truncate(MAX_ROWS);
                    self.line(Block::Table { rows });
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, text: &str, code: bool) {
        let heading = self.heading.is_some();
        let style = Style { bold: self.bold > 0 || heading, italic: self.italic > 0, code, strike: self.strike > 0 };
        match self.text.last_mut() {
            // The parser splits `[U1]` into three texts.
            Some(last) if last.style == style && last.link == self.link => last.text.push_str(text),
            _ => self.text.push(Piece { text: text.into(), style, link: self.link.clone() }),
        }
    }

    fn take_text(&mut self) -> Rich {
        let text = std::mem::take(&mut self.text);
        text.into_iter().flat_map(split_components).collect()
    }

    /// Ends the current paragraph, heading or list item.
    fn flush(&mut self) {
        let heading = self.heading.take();
        let mut text = self.take_text();
        if let Some(last) = text.last_mut() {
            last.text.truncate(last.text.trim_end().len());
        }
        if text.iter().all(|p| p.text.is_empty()) {
            return;
        }
        self.line(match heading {
            Some(level) => Block::Heading(level, text),
            None => Block::Text(text),
        });
    }

    fn line(&mut self, block: Block) {
        let depth = u8::try_from(self.lists.len()).unwrap_or(MAX_DEPTH);
        self.lines.push(Line {
            indent: depth.min(MAX_DEPTH),
            quote: self.quote.min(MAX_DEPTH),
            marker: self.marker.take(),
            block,
        });
    }
}

/// Only these links can be opened.
pub fn is_web(url: &str) -> bool {
    let scheme = url.split("://").next().unwrap_or_default();
    url.len() > scheme.len() + 3
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Cuts `[U1]` and `[U1.out]` out of plain text.
fn split_components(piece: Piece) -> Vec<Piece> {
    if piece.link.is_some() || piece.style.code || !piece.text.contains('[') {
        return vec![piece];
    }
    let mut out = Vec::new();
    let mut done = 0;
    for Range { start, end } in component_ranges(&piece.text) {
        // `start` and `end` are at `[` and after `]`.
        let (Some(before), Some(inside)) = (piece.text.get(done..start), piece.text.get(start + 1..end - 1)) else {
            continue;
        };
        if !before.is_empty() {
            out.push(Piece { text: before.into(), style: piece.style, link: None });
        }
        let link = Some(Link::Component(inside.into()));
        out.push(Piece { text: inside.into(), style: piece.style, link });
        done = end;
    }
    if let Some(rest) = piece.text.get(done..).filter(|r| !r.is_empty()) {
        out.push(Piece { text: rest.into(), style: piece.style, link: None });
    }
    out
}

fn component_ranges(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut open = None;
    for (at, c) in text.char_indices() {
        match c {
            '[' => open = Some(at),
            ']' => {
                if let Some(start) = open.take()
                    && (2..=MAX_LINK).contains(&(at - start))
                {
                    found.push(start..at + 1);
                }
            }
            c if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '#') => {}
            _ => open = None,
        }
    }
    found
}

/// The component of a link such as `U1.out`.
pub fn component_of(link: &str) -> &str {
    link.split('.').next().unwrap_or(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rich: &[Piece]) -> String {
        rich.iter().map(|p| p.text.as_str()).collect()
    }

    fn only(source: &str) -> Rich {
        let lines = parse(source);
        let [Line { block: Block::Text(rich), .. }] = lines.as_slice() else { panic!("{lines:?}") };
        rich.clone()
    }

    #[test]
    fn styles_and_links() {
        let rich = only("A **bold *both*** and `code` ~~gone~~ [site](https://a.b/c).");
        let bold = Style { bold: true, ..Style::default() };
        assert_eq!((rich[1].text.as_str(), rich[1].style), ("bold ", bold));
        assert_eq!(rich[2].style, Style { italic: true, ..bold });
        assert!(rich[4].style.code && rich[6].style.strike);
        assert_eq!(rich[8].link, Some(Link::Web("https://a.b/c".into())));
        assert_eq!(text(&rich), "A bold both and code gone site.");
    }

    #[test]
    fn components_in_brackets() {
        let rich = only("[S] is the sum, **[my_led.out]** too, `[U1]` and [not this] are not, [] either.");
        let links: Vec<_> = rich.iter().filter_map(|p| p.link.clone()).collect();
        assert_eq!(links, [Link::Component("S".into()), Link::Component("my_led.out".into())]);
        assert_eq!(text(&rich), "S is the sum, my_led.out too, [U1] and [not this] are not, [] either.");
        assert_eq!(component_of("my_led.out"), "my_led");
        assert_eq!(component_of("#42"), "#42");
    }

    #[test]
    fn dangerous_links_and_html_are_only_text() {
        for source in
            ["[x](javascript:alert(1))", "[x](file:///etc/passwd)", "![x](data:image/png;base64,AAAA)", "[x](https://)"]
        {
            assert!(only(source).iter().all(|p| p.link.is_none()), "{source}");
        }
        assert_eq!(text(&only("a <b onclick=x>b</b>")), "a <b onclick=x>b</b>");
        assert_eq!(text(&only("<script>alert(1)</script>")), "<script>alert(1)</script>");
        // A picture is never loaded: it is a link with its description.
        assert_eq!(only("![plan](https://a.b/p.png)")[0].link, Some(Link::Web("https://a.b/p.png".into())));
    }

    #[test]
    fn blocks() {
        let lines = parse(
            "# Title\n\n1. one\n   - inner\n2. two\n\n   more\n\n> quoted\n\n- [x] task\n\n```sh\nbwerk status\n```\n\
             \n|A|B|\n|-|-|\n|0|[U1]|\n\n---\nend",
        );
        let shape: Vec<_> = lines.iter().map(|l| (l.indent, l.quote, l.marker.clone())).collect();
        assert_eq!(
            shape,
            [
                (0, 0, None),
                (1, 0, Some(Marker::Number(1))),
                (2, 0, Some(Marker::Bullet)),
                (1, 0, Some(Marker::Number(2))),
                (1, 0, None),
                (0, 1, None),
                (1, 0, Some(Marker::Task(true))),
                (0, 0, None),
                (0, 0, None),
                (0, 0, None),
                (0, 0, None),
            ]
        );
        assert!(matches!(&lines[0].block, Block::Heading(1, t) if t[0].style.bold));
        assert!(matches!(&lines[7].block, Block::Code { text } if text == "bwerk status"));
        let Block::Table { rows } = &lines[8].block else { panic!() };
        assert_eq!((rows.len(), rows[1].len()), (2, 2));
        assert!(matches!(rows[1][1][0].link, Some(Link::Component(_))));
        assert_eq!(lines[9].block, Block::Rule);
    }

    #[test]
    fn odd_input_is_harmless() {
        for source in ["", "   ", "```", "|", "**", "[", "]", "[[U1]]", "- ", "1. ", "&#0;", "\u{0}"] {
            let _ = parse(source);
        }
        let deep = "> ".repeat(500) + "x\n" + &"  ".repeat(50) + "- y";
        assert!(parse(&deep).iter().all(|l| l.quote <= MAX_DEPTH && l.indent <= MAX_DEPTH));
        let wide = format!("|{}\n|{}\n", "a|".repeat(200), "-|".repeat(200));
        let Block::Table { rows } = &parse(&wide)[0].block else { panic!() };
        assert_eq!(rows[0].len(), MAX_COLUMNS);
    }
}
