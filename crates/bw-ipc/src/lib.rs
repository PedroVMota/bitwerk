//! Local socket between bitwerk and the `bwerk` command.
//!
//! [`Server`] runs inside bitwerk and hands each request to the app through a
//! bounded queue; [`request`] is the other end, used by `bwerk`. A connection
//! carries one JSON line each way (see `bw-proto`). Only programs of the same
//! user can connect: the socket is in a private directory and both ends check
//! who the other one is.
//!
//! Nothing here may panic: release builds abort, and the user would lose
//! unsaved work. The parts that depend on the system are in `unix.rs`; other
//! systems compile, but refuse to start (named pipes are possible later).

use std::time::Duration;

use bw_proto::Command;

mod client;
mod line;
mod replies;
mod server;

#[cfg(unix)]
#[path = "unix.rs"]
mod system;
#[cfg(not(unix))]
#[path = "unsupported.rs"]
mod system;

pub use client::{ClientError, find_sockets, request};
pub use replies::ReplyHandle;
pub use server::{Incoming, Limits, Options, Server};

/// Longest wait of [`Command::Hook`] and [`Command::Events`].
pub const LONG_WAIT: Duration = Duration::from_mins(10);
/// File commands wait for the user's approval, but end before the 120 s after
/// which AI tools usually stop a command.
pub const FILE_WAIT: Duration = Duration::from_secs(110);
/// All other commands.
pub const SHORT_WAIT: Duration = Duration::from_secs(10);

/// How long bitwerk may take to answer `command`.
#[must_use]
pub fn reply_limit(command: &Command) -> Duration {
    match command {
        Command::Hook { .. } => LONG_WAIT,
        Command::Events { wait_secs, .. } => {
            LONG_WAIT.min(SHORT_WAIT.saturating_add(Duration::from_secs(u64::from(*wait_secs))))
        }
        Command::File { .. } => FILE_WAIT,
        _ => SHORT_WAIT,
    }
}
