//! Hidden terminal sessions.
//!
//! A [`Terminal`] runs one program in a pseudo-terminal and keeps its screen,
//! whether anyone looks at it or not. Three threads serve it:
//!
//! - `term-read` copies the program's output into a short queue, so a flood
//!   of output slows the program down instead of filling the memory;
//! - `term-owner` owns the program, parses the output and closes everything;
//! - `term-write` sends keys and replies, so a program that does not read
//!   never blocks the caller.
//!
//! No method waits for the program, except [`Terminal::wait_closed`] and
//! [`finish_closing`]. Nothing here knows about egui or about AI tools.
//!
//! Only Unix is supported for now; elsewhere [`Terminal::spawn`] returns
//! [`TermError::Unsupported`].

mod keys;
#[cfg(unix)]
mod processes;
mod screen;
mod session;

pub use keys::{Key, Modifiers, clean_text, encode_key, encode_paste};
pub use screen::{Color, Cursor, CursorShape, Row, Run, Snapshot, Style};
pub use session::{Exit, KILL_AFTER, Signal, Size, SpawnOptions, TermError, Terminal, Wake, finish_closing};
