//! The client: one request, its reply, and safe repeats in between.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bw_proto::{ErrorCode, MAX_REQUEST, Reply, Request};
use thiserror::Error;

use crate::line::{self, LineError};
use crate::system;

/// Longest accepted reply line, in bytes.
const MAX_REPLY: usize = 16 * 1024 * 1024;
/// Longest wait for the connection itself.
const CONNECT: Duration = Duration::from_secs(2);
/// How long to keep trying while bitwerk has too many connections.
const FULL: Duration = Duration::from_secs(5);
/// Repeats after a broken connection.
const REPEATS: usize = 2;

#[derive(Debug, Error)]
pub enum ClientError {
    /// No bitwerk listens there.
    #[error("cannot reach bitwerk: {0}")]
    Unreachable(String),
    #[error("bitwerk did not answer in time")]
    Timeout,
    #[error("the request is too large ({0} bytes, at most {MAX_REQUEST})")]
    TooLarge(usize),
    #[error("unexpected answer from bitwerk: {0}")]
    BadReply(String),
}

/// Why one attempt failed.
enum Failure {
    Final(ClientError),
    /// The connection broke: the command may have run or not.
    Cut(String),
}

/// Sends `request` to the bitwerk at `socket` and waits up to `limit`.
///
/// A broken connection is tried again with the same id, which bitwerk answers
/// from its saved replies, so nothing runs twice.
///
/// # Errors
/// bitwerk could not be reached, did not answer in time, or sent nonsense. A
/// refused command is not an error here: see [`Reply::error`].
pub fn request(socket: &Path, request: &Request, limit: Duration) -> Result<Reply, ClientError> {
    let line = serde_json::to_string(request).map_err(|e| ClientError::BadReply(e.to_string()))?;
    if line.len() > MAX_REQUEST {
        return Err(ClientError::TooLarge(line.len()));
    }
    let start = Instant::now();
    let deadline = start + limit;
    let mut pause = Duration::from_millis(20);
    let mut cuts = 0;
    loop {
        match exchange(socket, &line, deadline) {
            Ok(reply) => {
                // No id: the connection was refused before bitwerk read it.
                let full = reply.id.is_empty() && reply.error.as_ref().is_some_and(|e| e.code == ErrorCode::Busy);
                if !full || start.elapsed() >= FULL {
                    return if reply.id == request.id || reply.id.is_empty() {
                        Ok(reply)
                    } else {
                        Err(ClientError::BadReply("it belongs to another request".into()))
                    };
                }
                pause = (pause * 2).min(Duration::from_millis(300));
            }
            Err(Failure::Cut(_)) if cuts < REPEATS => cuts += 1,
            Err(Failure::Cut(e)) => return Err(ClientError::Unreachable(e)),
            Err(Failure::Final(ClientError::Unreachable(_))) if cuts > 0 => {
                return Err(ClientError::Unreachable("it closed before it answered".into()));
            }
            Err(Failure::Final(e)) => return Err(e),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ClientError::Timeout);
        }
        std::thread::sleep(pause.min(left));
    }
}

fn exchange(socket: &Path, line: &str, deadline: Instant) -> Result<Reply, Failure> {
    let left = deadline.saturating_duration_since(Instant::now());
    let stream = system::connect(socket, CONNECT.min(left).max(Duration::from_millis(1)))
        .map_err(|e| Failure::Final(ClientError::Unreachable(e.to_string())))?;
    if !system::peer_is_us(&stream) {
        // Either another user, or it already closed the connection.
        if system::peer_left(&stream) {
            return Err(Failure::Cut("it closed the connection".into()));
        }
        return Err(Failure::Final(ClientError::Unreachable("the socket belongs to another user".into())));
    }
    let failure = |e| match e {
        LineError::Slow | LineError::Stopped => Failure::Final(ClientError::Timeout),
        LineError::TooLong => Failure::Final(ClientError::BadReply("it is too long".into())),
        LineError::Io(e) => Failure::Cut(e.to_string()),
    };
    match line::write(&stream, line, deadline, || false) {
        // bitwerk may refuse before it read everything; the reply says why.
        Ok(()) | Err(LineError::Io(_)) => {}
        Err(e) => return Err(failure(e)),
    }
    let (reply, complete) = line::read(&stream, MAX_REPLY, deadline, || false).map_err(failure)?;
    if !complete {
        return Err(Failure::Cut("it closed before it answered".into()));
    }
    serde_json::from_slice(&reply).map_err(|e| Failure::Final(ClientError::BadReply(e.to_string())))
}

/// Sockets of all running bitwerk windows of this user.
#[must_use]
pub fn find_sockets() -> Vec<PathBuf> {
    system::socket_dirs().iter().flat_map(|dir| system::live_sockets(dir)).collect()
}
