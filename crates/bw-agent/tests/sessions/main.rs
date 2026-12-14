//! Whole sessions: a backend, a real server and real programs. The AI is a
//! script or a small imitation of Claude Code, except in `real.rs`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers")]

mod claude;
mod custom;
mod real;
mod rig;
mod scripted;
