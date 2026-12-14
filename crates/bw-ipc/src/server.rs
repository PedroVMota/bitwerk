//! The server inside bitwerk.
//!
//! One thread accepts; each connection gets a thread of its own, at most
//! [`MAX_CONNECTIONS`]. Requests reach the app through a bounded queue and the
//! wake callback, so the UI thread never waits for a client.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bw_proto::{ErrorCode, ErrorInfo, MAX_REQUEST, Reply, Request, VERSION};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};

use crate::line::{self, LineError, SLICE};
use crate::replies::{Arrival, Over, Replies, ReplyHandle, Waited, lock, to_line};
use crate::system::{self, Listener, Stopper, Stream};

/// Most clients at once; others are told to try again.
pub const MAX_CONNECTIONS: usize = 16;
/// Requests waiting for the app. Larger than the connections, because the
/// requests of clients that left stay here until the app looks.
const QUEUE: usize = 2 * MAX_CONNECTIONS;
/// Longest request id and session id, in bytes.
const MAX_ID: usize = 128;
/// Extra time for a command that the app began just before its deadline.
const GRACE: Duration = Duration::from_secs(1);
/// Longest wait for connections to end when the server is dropped.
const CLOSING: Duration = Duration::from_millis(500);

/// One request for the app.
pub struct Incoming {
    pub request: Request,
    /// After this, do not start the command any more.
    pub deadline: Instant,
    pub reply: ReplyHandle,
}

/// How long the server waits.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// For a client to send its request, or to take the reply.
    pub transfer: Duration,
    /// Longest wait for the app, whatever [`crate::reply_limit`] says.
    pub reply: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { transfer: Duration::from_secs(5), reply: crate::LONG_WAIT }
    }
}

/// Settings of [`Server::start_with`].
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Directory of the socket instead of the usual private one. It is
    /// created when missing, and must be ours and private.
    pub dir: Option<PathBuf>,
    pub limits: Limits,
}

struct Shared {
    queue: Sender<Incoming>,
    wake: Box<dyn Fn() + Send + Sync>,
    replies: Arc<Replies>,
    limits: Limits,
    stopping: AtomicBool,
    connections: Mutex<usize>,
    connection_ended: Condvar,
}

impl Shared {
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }
}

/// The running server. Dropping it removes the socket and ends all
/// connections; clients that still wait are told that bitwerk is closing.
pub struct Server {
    path: PathBuf,
    shared: Arc<Shared>,
    stopper: Option<Stopper>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Starts listening in the user's private directory. `wake` is called
    /// from other threads after a request was queued, and when a client stops
    /// waiting for one (see [`ReplyHandle::cancelled`]).
    ///
    /// # Errors
    /// No private directory could be used, or the system refused the socket.
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> io::Result<(Self, Receiver<Incoming>)> {
        Self::start_with(Options::default(), wake)
    }

    /// Like [`Self::start`], with other settings.
    ///
    /// # Errors
    /// No private directory could be used, or the system refused the socket.
    pub fn start_with(
        options: Options,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<(Self, Receiver<Incoming>)> {
        let (listener, stopper) = match options.dir {
            Some(dir) => system::listen(&dir)?,
            None => listen_in_first(system::socket_dirs())?,
        };
        let path = listener.path().to_owned();
        let (queue, requests) = bounded(QUEUE);
        let shared = Arc::new(Shared {
            queue,
            wake: Box::new(wake),
            replies: Arc::default(),
            limits: options.limits,
            stopping: AtomicBool::new(false),
            connections: Mutex::new(0),
            connection_ended: Condvar::new(),
        });
        let for_thread = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("bw-ipc-accept".into())
            .spawn(move || accept_clients(&listener, &for_thread))?;
        Ok((Self { path, shared, stopper: Some(stopper), thread: Some(thread) }, requests))
    }

    /// Path of the socket, for `BITWERK_SOCKET`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        self.stopper = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Bounded: a connection may be stuck in the wake callback.
        let connections = lock(&self.shared.connections);
        let _ = self
            .shared
            .connection_ended
            .wait_timeout_while(connections, CLOSING, |n| *n > 0)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

fn listen_in_first(dirs: Vec<PathBuf>) -> io::Result<(Listener, Stopper)> {
    let mut error = io::Error::new(io::ErrorKind::NotFound, "no directory for the socket");
    for dir in dirs {
        match system::listen(&dir) {
            Ok(listener) => return Ok(listener),
            Err(e) => {
                tracing::warn!("no socket in {}: {e}", dir.display());
                error = e;
            }
        }
    }
    Err(error)
}

fn accept_clients(listener: &Listener, shared: &Arc<Shared>) {
    while !shared.stopping() {
        match listener.accept() {
            Ok(Some(stream)) => admit(stream, shared),
            Ok(None) => break,
            Err(e) => {
                // Often "too many open files": wait instead of spinning.
                tracing::warn!("a bwerk connection failed: {e}");
                std::thread::sleep(SLICE);
            }
        }
    }
}

/// Counts a connection until it ends.
struct Connection(Arc<Shared>);

impl Drop for Connection {
    fn drop(&mut self) {
        let mut connections = lock(&self.0.connections);
        *connections = connections.saturating_sub(1);
        self.0.connection_ended.notify_all();
    }
}

fn admit(stream: Stream, shared: &Arc<Shared>) {
    if !system::peer_is_us(&stream) {
        refuse(&stream, ErrorInfo::new(ErrorCode::Denied, "this bitwerk belongs to another user"));
        return;
    }
    {
        let mut connections = lock(&shared.connections);
        if *connections >= MAX_CONNECTIONS {
            drop(connections);
            refuse(&stream, ErrorInfo::new(ErrorCode::Busy, "too many commands at once, try again"));
            return;
        }
        *connections += 1;
    }
    let connection = Connection(Arc::clone(shared));
    let spawned = std::thread::Builder::new().name("bw-ipc-client".into()).spawn(move || {
        let shared = &connection.0;
        if let Some(reply) = answer(&stream, shared) {
            let deadline = Instant::now() + shared.limits.transfer;
            // A client that left does not get its reply; a repeat will.
            let _ = line::write(&stream, &reply, deadline, || false);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("no thread for a bwerk connection: {e}");
    }
}

/// Answers from the accepting thread, which must not wait for the client.
fn refuse(stream: &Stream, error: ErrorInfo) {
    let _ = line::write(stream, &to_line(Reply::failure(error)), Instant::now(), || false);
}

/// Reads the request and waits for the app. None: there is nobody to answer.
fn answer(stream: &Stream, shared: &Arc<Shared>) -> Option<Arc<str>> {
    let deadline = Instant::now() + shared.limits.transfer;
    let refusal = match line::read(stream, MAX_REQUEST, deadline, || shared.stopping()) {
        // Only looked whether bitwerk is here.
        Ok((line, false)) if line.is_empty() => return None,
        Ok((line, _)) => match parse(&line) {
            Ok(request) => return ask(stream, shared, request),
            Err(refusal) => *refusal,
        },
        Err(LineError::Slow) => {
            Reply::failure(ErrorInfo::new(ErrorCode::Timeout, "the request did not arrive in time"))
        }
        Err(LineError::TooLong) => {
            let message = format!("the request is too large, at most {MAX_REQUEST} bytes");
            Reply::failure(ErrorInfo::new(ErrorCode::TooLarge, message).with_hint("split it into several batches"))
        }
        Err(LineError::Stopped) => Reply::failure(closing()),
        Err(LineError::Io(_)) => return None,
    };
    Some(to_line(refusal).into())
}

fn closing() -> ErrorInfo {
    ErrorInfo::new(ErrorCode::WorkspaceClosed, "bitwerk is closing")
}

/// Reads a request line, or says what is wrong with it.
fn parse(line: &[u8]) -> Result<Request, Box<Reply>> {
    let refuse = |id: &str, code, message: String| {
        let id = if id.len() <= MAX_ID { id.to_owned() } else { String::new() };
        Box::new(Reply { id, ..Reply::failure(ErrorInfo::new(code, message)) })
    };
    let request = match serde_json::from_slice::<Request>(line) {
        Ok(request) => request,
        Err(e) => {
            // The version and the id may still be readable.
            let value = serde_json::from_slice::<serde_json::Value>(line).unwrap_or_default();
            let id = value.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
            return match value.get("v").and_then(serde_json::Value::as_u64) {
                Some(v) if v != u64::from(VERSION) => Err(refuse(id, ErrorCode::Version, wrong_version(v))),
                _ => Err(refuse(id, ErrorCode::BadRequest, format!("not a valid request: {e}"))),
            };
        }
    };
    if request.v != VERSION {
        return Err(refuse(&request.id, ErrorCode::Version, wrong_version(request.v.into())));
    }
    if request.id.is_empty() || request.id.len() > MAX_ID {
        let message = format!("the request id must have 1 to {MAX_ID} bytes");
        return Err(refuse("", ErrorCode::BadRequest, message));
    }
    if request.session.as_ref().is_some_and(|s| s.len() > MAX_ID) {
        return Err(refuse(&request.id, ErrorCode::UnknownSession, "the session id is too long".into()));
    }
    Ok(request)
}

fn wrong_version(v: u64) -> String {
    format!("protocol version {v} is not supported, this bitwerk uses {VERSION}")
}

/// Hands the request to the app and waits for its reply.
fn ask(stream: &Stream, shared: &Arc<Shared>, request: Request) -> Option<Arc<str>> {
    let id = request.id.clone();
    let fail = |error| Some(to_line(Reply { id: id.clone(), ..Reply::failure(error) }).into());
    let deadline = Instant::now() + crate::reply_limit(&request.command).min(shared.limits.reply);
    let slot = match shared.replies.arrive(&request, deadline) {
        Arrival::Repeat(slot) => slot,
        Arrival::Mismatch => {
            let error = ErrorInfo::new(ErrorCode::BadRequest, format!("the id {id} was already used"));
            return fail(error.with_hint("give each command its own id"));
        }
        Arrival::New(slot, reply) => {
            match shared.queue.try_send(Incoming { request, deadline, reply }) {
                Ok(()) => (shared.wake)(),
                Err(TrySendError::Full(_)) => {
                    return fail(ErrorInfo::new(ErrorCode::Busy, "bitwerk is busy, perhaps a dialog is open"));
                }
                Err(TrySendError::Disconnected(_)) => return fail(closing()),
            }
            slot
        }
    };
    loop {
        match slot.wait(SLICE) {
            Waited::Reply(line) => return Some(line),
            Waited::Over(Over::Cancelled) => return fail(too_late()),
            Waited::Over(Over::Dropped) => {
                return fail(ErrorInfo::new(ErrorCode::Internal, "bitwerk gave no answer to this command"));
            }
            Waited::NotYet => {}
        }
        if shared.stopping() {
            slot.leave();
            return fail(closing());
        }
        if system::peer_left(stream) {
            slot.leave();
            (shared.wake)();
            return None;
        }
        if Instant::now() >= deadline + GRACE {
            slot.leave();
            return fail(too_late());
        }
    }
}

fn too_late() -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Timeout, "bitwerk did not answer in time")
        .with_hint("a dialog may be open in bitwerk; check with `bwerk status` before you repeat a change")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(line: &str) -> (String, ErrorCode) {
        let reply = parse(line.as_bytes()).unwrap_err();
        (reply.id, reply.error.unwrap().code)
    }

    #[test]
    fn bad_requests_are_explained() {
        assert!(parse(br#"{"v":1,"id":"1","cmd":"status"}"#).is_ok());
        assert_eq!(refusal("nonsense"), (String::new(), ErrorCode::BadRequest));
        assert_eq!(refusal(r#"{"v":1,"id":"7","cmd":"explode"}"#), ("7".into(), ErrorCode::BadRequest));
        assert_eq!(refusal(r#"{"v":2,"id":"7","cmd":"explode"}"#), ("7".into(), ErrorCode::Version));
        assert_eq!(refusal(r#"{"v":2,"id":"7","cmd":"status"}"#), ("7".into(), ErrorCode::Version));
        assert_eq!(refusal(r#"{"v":1,"id":"","cmd":"status"}"#), (String::new(), ErrorCode::BadRequest));
        let long = "x".repeat(MAX_ID + 1);
        assert_eq!(refusal(&format!(r#"{{"v":1,"id":"{long}","cmd":"status"}}"#)).1, ErrorCode::BadRequest);
        // Deep nesting must not exhaust the stack.
        assert_eq!(refusal(&"[".repeat(MAX_REQUEST)).1, ErrorCode::BadRequest);
        assert_eq!(parse(&[0xFF, 0xFE, b'{']).unwrap_err().error.map(|e| e.code), Some(ErrorCode::BadRequest));
    }
}
