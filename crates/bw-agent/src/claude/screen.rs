//! What can be read from Claude's screen. Hooks are the main source; the
//! screen only helps where no hook reports anything. When a later version
//! looks different, nothing is recognized and the time limits decide.

use bw_term::Cursor;

/// The first words of the trust question, which no hook reports.
const TRUST: &str = "trust this folder";

/// What matters on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenView {
    /// The question whether the folder is trusted.
    pub trust: bool,
    /// Any question or panel that takes the keys.
    pub question: bool,
    /// Claude says that it is working.
    pub busy: bool,
}

/// Claude's input line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Composer {
    Empty,
    /// Has text in it.
    Filled,
    /// Not recognized.
    Unknown,
}

impl ScreenView {
    pub fn read(text: &str) -> Self {
        // Below the last line across the screen are the status line, or the
        // question. What the AI or the user wrote is above it.
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let below = lines.iter().rposition(|l| is_rule(l)).map_or(0, |i| i + 1);
        let below = lines.get(below..).unwrap_or_default();
        let last = below.last().map(|l| l.to_lowercase()).unwrap_or_default();
        let has = |text: &str| below.iter().any(|l| l.contains(text));
        let question =
            ["esc to cancel", "enter to confirm", "esc to close", "esc to exit"].iter().any(|hint| last.contains(hint))
                || has("❯ 1. ");
        Self { trust: has(TRUST) && question, question, busy: last.contains("esc to interrupt") }
    }
}

/// A line drawn across the screen, such as the ones around the input line.
fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.chars().take(20).filter(|c| *c == '─').count() == 20
}

impl Composer {
    /// `cursor` is where the program placed it. An empty input line can show
    /// an example, so only the cursor tells whether there is text.
    pub fn read(text: &str, cursor: Option<Cursor>) -> Self {
        let Some(cursor) = cursor else { return Self::Unknown };
        let lines: Vec<&str> = text.lines().collect();
        let row = usize::from(cursor.row);
        let Some(above) = lines.get(..=row) else { return Self::Unknown };
        // The input line starts below the nearest line across the screen.
        let Some(rule) = above.iter().rposition(|l| is_rule(l)) else { return Self::Unknown };
        match above.get(rule + 1) {
            Some(first) if first.starts_with('❯') => {
                if rule + 1 == row && cursor.col <= 2 {
                    Self::Empty
                } else {
                    Self::Filled
                }
            }
            _ => Self::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_term::CursorShape;

    const RULE: &str = "────────────────────────────────────────────────────────";

    fn at(row: u16, col: u16) -> Cursor {
        Cursor { row, col, shape: CursorShape::Block }
    }

    #[test]
    fn recognizes_the_trust_question() {
        let text = format!(
            "{RULE}\n Accessing workspace:\n\n /ai/workspaces\n\n Security guide\n\n ❯ No, exit\n   \
             Yes, I trust this folder\n\n enter to confirm · esc to cancel"
        );
        let view = ScreenView::read(&text);
        assert!(view.trust && view.question && !view.busy);
    }

    #[test]
    fn recognizes_an_approval_but_not_the_same_words_in_a_chat() {
        let question = " Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n tab to amend · esc to cancel";
        assert!(ScreenView::read(&format!("text\n{RULE}\n Bash command\n{question}")).question);
        // Written by the AI or the user, above the input line.
        let footer = format!("{RULE}\n❯\n{RULE}\n  ⏸ manual mode on · ? for shortcuts");
        let view = ScreenView::read(&format!("{question}\ntrust this folder\n{footer}"));
        assert_eq!(view, ScreenView::default());
        let typed = format!("{RULE}\n❯ first\n  esc to cancel\n{RULE}\n  ⏸ manual mode on");
        assert_eq!(ScreenView::read(&typed), ScreenView::default());
    }

    #[test]
    fn recognizes_work() {
        let text = format!("{RULE}\n❯\n{RULE}\n  ⏸ manual mode on · esc to interrupt · ← 2 agents");
        assert!(ScreenView::read(&text).busy);
        assert_eq!(ScreenView::read(""), ScreenView::default());
    }

    #[test]
    fn reads_the_input_line() {
        let empty = format!("hello\n{RULE}\n❯ Try \"fix errors\"\n{RULE}\n  footer");
        assert_eq!(Composer::read(&empty, Some(at(2, 2))), Composer::Empty);
        assert_eq!(Composer::read(&empty, Some(at(2, 5))), Composer::Filled);
        let filled = format!("hello\n{RULE}\n❯ one\n  two\n{RULE}\n  footer");
        assert_eq!(Composer::read(&filled, Some(at(3, 5))), Composer::Filled);
        assert_eq!(Composer::read(&filled, Some(at(3, 2))), Composer::Filled);
        assert_eq!(Composer::read(&format!("{RULE}\n! ls\n{RULE}"), Some(at(1, 4))), Composer::Unknown);
        assert_eq!(Composer::read(&empty, None), Composer::Unknown);
        assert_eq!(Composer::read("", Some(at(30, 2))), Composer::Unknown);
    }
}
