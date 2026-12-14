//! Waiting for the app's reply, and saved replies for repeated requests.
//!
//! When a connection breaks, `bwerk` sends the same request id again. The
//! command must not run twice: a repeat waits for the first one if it still
//! runs, or gets its saved reply. Commands that only look are not saved, so
//! repeating an id by hand (`nc`) never shows old data.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bw_proto::{Command, ErrorCode, ErrorInfo, Reply, Request, VERSION};

/// Most saved replies, over all sessions.
const MAX_SAVED: usize = 256;
/// Most bytes of saved replies, over all sessions.
const MAX_SAVED_BYTES: usize = 8 * 1024 * 1024;

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Session and request id.
type Key = (Option<String>, String);

#[derive(Default)]
struct State {
    /// Connections waiting for this reply.
    waiting: usize,
    reply: Option<Arc<str>>,
    /// The command will not run any more; a repeat starts again.
    over: Option<Over>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    /// Nobody waited any more, or the deadline passed.
    Cancelled,
    /// The app dropped the request without an answer.
    Dropped,
}

/// Where the connections of one request meet the app's answer.
#[derive(Default)]
pub struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

pub enum Waited {
    Reply(Arc<str>),
    Over(Over),
    NotYet,
}

impl Slot {
    /// Waits with the others, unless the command will not run any more.
    fn join(&self) -> bool {
        let mut state = lock(&self.state);
        let running = state.over.is_none();
        if running {
            state.waiting += 1;
        }
        running
    }

    /// The connection stops waiting.
    pub fn leave(&self) {
        let mut state = lock(&self.state);
        state.waiting = state.waiting.saturating_sub(1);
    }

    pub fn wait(&self, limit: Duration) -> Waited {
        let state = lock(&self.state);
        let (state, _) = self
            .changed
            .wait_timeout_while(state, limit, |s| s.reply.is_none() && s.over.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        match (&state.reply, state.over) {
            (Some(reply), _) => Waited::Reply(Arc::clone(reply)),
            (None, Some(over)) => Waited::Over(over),
            (None, None) => Waited::NotYet,
        }
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.changed.notify_all();
    }
}

struct Entry {
    /// Hash of the command, to notice an id used for something else.
    command: u64,
    slot: Arc<Slot>,
}

#[derive(Default)]
struct Book {
    entries: HashMap<Key, Entry>,
    /// Entries with a saved reply, oldest first, and its size.
    saved: VecDeque<(Key, Arc<Slot>, usize)>,
    bytes: usize,
}

impl Book {
    /// Removes the entry, unless the id already belongs to a newer request.
    fn remove(&mut self, key: &Key, slot: &Arc<Slot>) {
        if self.entries.get(key).is_some_and(|e| Arc::ptr_eq(&e.slot, slot)) {
            self.entries.remove(key);
        }
    }
}

/// The requests that are running and the saved replies.
#[derive(Default)]
pub struct Replies(Mutex<Book>);

pub enum Arrival {
    New(Arc<Slot>, ReplyHandle),
    Repeat(Arc<Slot>),
    /// The id was used for another command.
    Mismatch,
}

impl Replies {
    pub fn arrive(self: &Arc<Self>, request: &Request, deadline: Instant) -> Arrival {
        let key = changes_something(&request.command).then(|| (request.session.clone(), request.id.clone()));
        let slot = Arc::new(Slot::default());
        if let Some(key) = &key {
            let command = fingerprint(request);
            let mut book = lock(&self.0);
            if let Some(entry) = book.entries.get(key) {
                if entry.command != command {
                    return Arrival::Mismatch;
                }
                if entry.slot.join() {
                    return Arrival::Repeat(Arc::clone(&entry.slot));
                }
            }
            book.entries.insert(key.clone(), Entry { command, slot: Arc::clone(&slot) });
        }
        slot.join();
        let handle = ReplyHandle {
            id: request.id.clone(),
            key,
            slot: Arc::clone(&slot),
            replies: Arc::clone(self),
            deadline,
            sent: false,
        };
        Arrival::New(slot, handle)
    }

    fn save(&self, key: Key, slot: &Arc<Slot>, size: usize) {
        let mut book = lock(&self.0);
        book.saved.push_back((key, Arc::clone(slot), size));
        book.bytes = book.bytes.saturating_add(size);
        while book.saved.len() > MAX_SAVED || book.bytes > MAX_SAVED_BYTES {
            let Some((key, slot, size)) = book.saved.pop_front() else { break };
            book.bytes = book.bytes.saturating_sub(size);
            book.remove(&key, &slot);
        }
    }
}

const fn changes_something(command: &Command) -> bool {
    !matches!(
        command,
        Command::Workspaces
            | Command::Status
            | Command::Show(_)
            | Command::Describe { .. }
            | Command::Kinds { .. }
            | Command::Parts { .. }
            | Command::Selection
            | Command::Check
            | Command::Events { .. }
            | Command::Read { .. }
            | Command::Table { .. }
            | Command::Bench { .. }
    )
}

fn fingerprint(request: &Request) -> u64 {
    let mut hasher = DefaultHasher::new();
    request.workspace.hash(&mut hasher);
    request.if_rev.hash(&mut hasher);
    serde_json::to_string(&request.command).unwrap_or_default().hash(&mut hasher);
    hasher.finish()
}

/// Where the app sends the reply to one request. Dropping it without a reply
/// tells the client that the command failed.
pub struct ReplyHandle {
    id: String,
    key: Option<Key>,
    slot: Arc<Slot>,
    replies: Arc<Replies>,
    deadline: Instant,
    sent: bool,
}

impl ReplyHandle {
    /// Should the command be skipped, because nobody waits for the reply or
    /// the deadline passed? Check it just before changing anything: after
    /// true, a repeat of the request runs as a new one.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        let mut cancelled = false;
        self.slot.set(|state| {
            if state.waiting == 0 || Instant::now() >= self.deadline {
                state.over.get_or_insert(Over::Cancelled);
            }
            cancelled = state.over.is_some();
        });
        cancelled
    }

    /// Answers the request; `v` and `id` are filled in here.
    pub fn send(mut self, reply: Reply) {
        self.sent = true;
        // Refusals that say "try again" must not come back on the next try.
        let passing = reply.error.as_ref().is_some_and(|e| matches!(e.code, ErrorCode::Busy | ErrorCode::Timeout));
        let line: Arc<str> = to_line(Reply { v: VERSION, id: self.id.clone(), ..reply }).into();
        let size = line.len();
        self.slot.set(|state| {
            state.reply = Some(line);
            state.over = None;
        });
        if let Some(key) = self.key.take() {
            if passing {
                lock(&self.replies.0).remove(&key, &self.slot);
            } else {
                self.replies.save(key, &self.slot, size);
            }
        }
    }
}

impl Drop for ReplyHandle {
    fn drop(&mut self) {
        if self.sent {
            return;
        }
        self.slot.set(|state| {
            state.over.get_or_insert(Over::Dropped);
        });
        if let Some(key) = &self.key {
            lock(&self.replies.0).remove(key, &self.slot);
        }
    }
}

/// The reply as one line of JSON, without the line feed.
pub fn to_line(reply: Reply) -> String {
    serde_json::to_string(&reply).unwrap_or_else(|e| {
        let error = ErrorInfo::new(ErrorCode::Internal, format!("the reply could not be written: {e}"));
        serde_json::to_string(&Reply { id: reply.id, ..Reply::failure(error) }).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATER: Duration = Duration::from_mins(1);

    fn say(session: &str, id: &str, text: &str) -> Request {
        Request {
            v: VERSION,
            id: id.into(),
            session: Some(session.into()),
            workspace: None,
            if_rev: None,
            command: Command::Say { text: text.into(), show: Vec::new() },
        }
    }

    fn new(replies: &Arc<Replies>, request: &Request) -> (Arc<Slot>, ReplyHandle) {
        match replies.arrive(request, Instant::now() + LATER) {
            Arrival::New(slot, handle) => (slot, handle),
            _ => panic!("not new"),
        }
    }

    fn text(slot: &Slot) -> String {
        match slot.wait(Duration::ZERO) {
            Waited::Reply(line) => serde_json::from_str::<Reply>(&line).unwrap().text,
            _ => panic!("no reply"),
        }
    }

    #[test]
    fn a_repeat_gets_the_same_reply() {
        let replies = Arc::new(Replies::default());
        let request = say("a", "1", "hi");
        let (slot, handle) = new(&replies, &request);
        // Once while it runs, and once after.
        let Arrival::Repeat(second) = replies.arrive(&request, Instant::now()) else { panic!("ran twice") };
        handle.send(Reply::success("first"));
        let Arrival::Repeat(third) = replies.arrive(&request, Instant::now()) else { panic!("ran twice") };
        assert_eq!([text(&slot), text(&second), text(&third)], ["first", "first", "first"]);
        // The same id elsewhere is another request, with other words an error.
        new(&replies, &say("b", "1", "hi"));
        assert!(matches!(replies.arrive(&say("a", "1", "other"), Instant::now()), Arrival::Mismatch));
    }

    #[test]
    fn a_command_nobody_waits_for_is_cancelled_and_can_run_again() {
        let replies = Arc::new(Replies::default());
        let request = say("a", "1", "hi");
        let (slot, handle) = new(&replies, &request);
        assert!(!handle.cancelled());
        slot.leave();
        // A repeat in time takes over.
        let Arrival::Repeat(slot) = replies.arrive(&request, Instant::now()) else { panic!("ran twice") };
        assert!(!handle.cancelled());
        slot.leave();
        assert!(handle.cancelled());
        let (_slot, again) = new(&replies, &request);
        assert!(handle.cancelled() && !again.cancelled());
        // Dropping the old one must not remove the new one.
        drop(handle);
        assert!(matches!(replies.arrive(&request, Instant::now()), Arrival::Repeat(_)));
    }

    #[test]
    fn an_expired_command_is_cancelled() {
        let replies = Arc::new(Replies::default());
        let Arrival::New(slot, handle) = replies.arrive(&say("a", "1", "hi"), Instant::now()) else { panic!() };
        assert!(handle.cancelled());
        assert!(matches!(slot.wait(LATER), Waited::Over(Over::Cancelled)));
    }

    #[test]
    fn looking_and_busy_are_not_saved() {
        let replies = Arc::new(Replies::default());
        let status = Request { command: Command::Status, ..say("a", "1", "") };
        new(&replies, &status).1.send(Reply::success("old"));
        new(&replies, &status);
        let request = say("a", "2", "hi");
        new(&replies, &request).1.send(Reply::failure(ErrorInfo::new(ErrorCode::Busy, "dragging")));
        let (slot, handle) = new(&replies, &request);
        drop(handle);
        assert!(matches!(slot.wait(LATER), Waited::Over(Over::Dropped)));
        new(&replies, &request);
    }

    #[test]
    fn saved_replies_are_bounded() {
        let replies = Arc::new(Replies::default());
        for id in 0..3 * MAX_SAVED {
            new(&replies, &say("a", &id.to_string(), "hi")).1.send(Reply::success("x"));
        }
        assert_eq!(lock(&replies.0).entries.len(), MAX_SAVED);
        for id in 0..20 {
            new(&replies, &say("b", &id.to_string(), "hi")).1.send(Reply::success("x".repeat(1024 * 1024)));
        }
        let book = lock(&replies.0);
        assert!(book.bytes <= MAX_SAVED_BYTES && book.entries.len() == book.saved.len());
    }
}
