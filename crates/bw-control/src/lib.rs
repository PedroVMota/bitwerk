//! Circuit summaries, batches, checks, tests and diffs for the AI chat.
//!
//! Pure functions on a [`bw_core::Circuit`]: no egui, no sockets, no
//! threads, and no clock except for time limits. Every answer is an
//! [`Answer`]: short text for an AI to read, and the same facts as data
//! (positions and ids included, so the app can highlight them). Every
//! refusal is a [`bw_proto::ErrorInfo`] that uses the names the AI knows.
//!
//! * [`mod@names`]: `U1`, `#42`, `U1.in0` and plain pin names;
//! * [`mod@kinds`]: what can be placed, its settings, pins and size;
//! * [`mod@look`]: `status`, `show`, `describe`; [`mod@check`]: likely mistakes;
//! * [`mod@plan`]: a batch of operations, all or nothing, as edits to replay;
//! * [`mod@table`] and [`mod@bench`]: tests on a private copy; [`mod@probe`]: reading
//!   values by name;
//! * [`mod@diff`]: what changed; [`mod@behaviour`]: what changed in the truth
//!   table; [`mod@undo`]: taking back one side's changes only.
//!
//! Nothing here is quadratic in the size of the circuit, but most functions
//! look at all of it (each one states its cost): call them on a snapshot,
//! off the UI thread.

/// Appends formatted text to a string.
macro_rules! put {
    ($out:expr, $($arg:tt)*) => {{
        use std::fmt::Write as _;
        // Writing to a string cannot fail.
        let _ = write!($out, $($arg)*);
    }};
}

pub mod behaviour;
pub mod bench;
pub mod check;
pub mod diff;
mod error;
pub mod kinds;
pub mod look;
pub mod names;
pub mod plan;
pub mod probe;
mod route;
mod sim;
mod space;
pub mod table;
pub mod undo;

use serde::Serialize;

pub use behaviour::behaviour_diff;
pub use bench::bench;
pub use bw_proto::ErrorInfo;
pub use check::check;
pub use diff::{ChangeSet, diff, diff_macro};
pub use error::explain;
pub use kinds::{Part, kinds, parts};
pub use look::{describe, read, show, status};
pub use names::Names;
pub use plan::{Limits, Plan, plan};
pub use sim::TestLimits;
pub use table::table;
pub use undo::{Undo, inverse_for};

/// One answer, as text and as data.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Answer<T> {
    /// What an AI reads: at most about [`bw_proto::MAX_REPLY_TEXT`]
    /// characters.
    pub text: String,
    pub data: T,
}

impl<T: Serialize> Answer<T> {
    /// The data for [`bw_proto::Reply::result`].
    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        // Only maps with keys that are not text could fail; there are none.
        serde_json::to_value(&self.data).unwrap_or_default()
    }
}

/// `1 component`, `2 components`.
pub(crate) fn count(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// `a`, `a and b`, `a, b and c`; `a, b and 7 more` past `max` items.
pub(crate) fn listed(items: &[String], max: usize) -> String {
    let more = items.len().saturating_sub(max);
    let mut shown: Vec<String> = items.iter().take(max).cloned().collect();
    if more > 0 {
        shown.push(format!("{more} more"));
    }
    match shown.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// Cuts text on a line boundary so that it fits in `max` bytes; returns how
/// many lines were left out.
pub(crate) fn cut_lines(text: &mut String, max: usize) -> usize {
    if text.len() <= max {
        return 0;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let at = text[..end].rfind('\n').map_or(0, |i| i + 1);
    let left = text[at..].lines().count();
    text.truncate(at);
    left
}
