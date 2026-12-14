//! Typing a message into Claude's input line.
//!
//! The text is typed as a person would, not pasted: Claude wraps pasted text
//! of several lines in extra tags. The fixed first line keeps messages such
//! as `/help`, `!ls` or `exit` from being commands of Claude Code.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bw_term::{Terminal, clean_text};

use super::screen::{Composer, ScreenView};
use crate::types::SendFailure;

/// Goes before every message; the prompt explains it to the AI.
pub const FIRST_LINE: &str = "Message from the bitwerk chat:";

/// Claude treats longer pieces that arrive at once as pasted text.
const MAX_PIECE: usize = 200;
/// Pause after each piece, so that they arrive one by one.
const PIECE_PAUSE: Duration = Duration::from_millis(25);
/// Pause before Enter, so that it is not part of the text.
const ENTER_PAUSE: Duration = Duration::from_millis(300);
/// `Ctrl+U` deletes one line on the screen. More at once look like pasted
/// text, which loses them.
const DELETE_KEYS: usize = 16;
/// Enough for 3000 lines. After that, the screen is not what it seems.
const DELETE_ROUNDS: u32 = 400;
/// Time for an unknown input line to become a known one.
const UNKNOWN_LIMIT: Duration = Duration::from_millis(600);

/// The message as pieces to type, without the final Enter.
fn pieces(text: &str) -> VecDeque<String> {
    let text = clean_text(text).replace('\t', "    ");
    let mut text = format!("{FIRST_LINE}\n{}", text.trim_end());
    // A backslash before Enter makes a new line instead of sending.
    if text.ends_with('\\') {
        text.push(' ');
    }
    let mut pieces = VecDeque::new();
    for line in text.split_inclusive('\n') {
        let mut piece = String::new();
        for (i, c) in line.chars().enumerate() {
            if i > 0 && i % MAX_PIECE == 0 {
                pieces.push_back(std::mem::take(&mut piece));
            }
            piece.push(c);
        }
        pieces.push_back(piece);
    }
    pieces
}

enum Stage {
    /// Emptying the input line. A message that was stopped early is put back
    /// there by Claude.
    Clear {
        rounds: u32,
        unknown_since: Option<Instant>,
    },
    Write,
    Enter,
}

/// A message on its way into the terminal, in small steps that never block.
pub struct Typing {
    stage: Stage,
    pieces: VecDeque<String>,
    /// Only empties the input line.
    only_clear: bool,
    next: Instant,
}

/// What [`Typing::step`] has achieved.
#[derive(Debug, PartialEq, Eq)]
pub enum Progress {
    /// Call again at [`Typing::next`].
    More,
    /// Enter was pressed.
    Submitted,
    Cleared,
}

impl Typing {
    pub fn message(text: &str, now: Instant) -> Self {
        let stage = Stage::Clear { rounds: 0, unknown_since: None };
        Self { stage, pieces: pieces(text), only_clear: false, next: now }
    }

    pub fn clear(now: Instant) -> Self {
        let stage = Stage::Clear { rounds: 0, unknown_since: None };
        // Claude may still be redrawing.
        Self { stage, pieces: VecDeque::new(), only_clear: true, next: now + ENTER_PAUSE }
    }

    pub const fn next(&self) -> Instant {
        self.next
    }

    /// Does the next step when its time has come.
    pub fn step(&mut self, terminal: &Terminal, now: Instant) -> Result<Progress, SendFailure> {
        if now < self.next {
            return Ok(Progress::More);
        }
        let text = terminal.text();
        // Keys would answer the question instead.
        if ScreenView::read(&text).question {
            return Err(SendFailure::NotReady);
        }
        let write = |bytes: Vec<u8>| terminal.write(bytes).map_err(|_| SendFailure::NotReady);
        match &mut self.stage {
            Stage::Clear { rounds, unknown_since } => {
                let mut shot = terminal.snapshot();
                if shot.scrolled > 0 {
                    // The cursor is only known for the newest lines.
                    terminal.scroll_to_bottom();
                    shot = terminal.snapshot();
                }
                match Composer::read(&text, shot.cursor) {
                    Composer::Empty => self.stage = Stage::Write,
                    Composer::Filled if *rounds < DELETE_ROUNDS => {
                        *rounds += 1;
                        write(vec![0x15; DELETE_KEYS])?;
                        self.next = now + PIECE_PAUSE;
                    }
                    Composer::Filled => return Err(SendFailure::NotReady),
                    Composer::Unknown => {
                        let since = *unknown_since.get_or_insert(now);
                        if now.saturating_duration_since(since) >= UNKNOWN_LIMIT {
                            // A later version may look different. Nothing on
                            // the screen looks like a question, and the
                            // missing confirmation would be noticed.
                            self.stage = Stage::Write;
                        }
                        self.next = now + PIECE_PAUSE;
                    }
                }
                if matches!(self.stage, Stage::Write) && self.only_clear {
                    return Ok(Progress::Cleared);
                }
            }
            Stage::Write => {
                if let Some(piece) = self.pieces.pop_front() {
                    write(piece.into_bytes())?;
                }
                self.next = now + PIECE_PAUSE;
                if self.pieces.is_empty() {
                    self.next = now + ENTER_PAUSE;
                    self.stage = Stage::Enter;
                }
            }
            Stage::Enter => {
                write(b"\r".to_vec())?;
                return Ok(Progress::Submitted);
            }
        }
        Ok(Progress::More)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Vec<String> {
        pieces(text).into()
    }

    #[test]
    fn every_line_is_a_piece_after_the_fixed_one() {
        let first = format!("{FIRST_LINE}\n");
        assert_eq!(typed("/help"), [&first, "/help"]);
        assert_eq!(typed("a\r\n\n  b\n\n"), [&first, "a\n", "\n", "  b"]);
    }

    #[test]
    fn nothing_in_a_message_can_act_as_a_key() {
        assert_eq!(typed("a\x1b\x03\rb\tc\u{85}")[1..], ["a\n", "b    c"]);
        assert_eq!(typed("ends with \\")[1..], ["ends with \\ "]);
        assert_eq!(typed("ends with \\\n")[1..], ["ends with \\ "]);
    }

    #[test]
    fn long_lines_are_split_between_characters() {
        let text = "é".repeat(450);
        let pieces = typed(&text);
        assert_eq!(pieces.iter().skip(1).map(|p| p.chars().count()).collect::<Vec<_>>(), [200, 200, 50]);
        assert_eq!(pieces[1..].concat(), text);
    }
}
