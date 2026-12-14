//! Status events of the tool, received by the application's server as
//! `Command::Hook` and answered by the backend.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use serde_json::Value;

use crate::backend::{Command, lock};

/// Where the answer of one hook goes. Called exactly once: without an answer
/// it passes null, which means that the hook prints nothing.
pub struct HookReply(Option<Box<dyn FnOnce(Value) + Send>>);

impl HookReply {
    pub fn new(reply: impl FnOnce(Value) + Send + 'static) -> Self {
        Self(Some(Box::new(reply)))
    }

    pub(crate) fn send(mut self, output: Value) {
        if let Some(reply) = self.0.take() {
            reply(output);
        }
    }
}

impl Drop for HookReply {
    fn drop(&mut self) {
        if let Some(reply) = self.0.take() {
            reply(Value::Null);
        }
    }
}

impl std::fmt::Debug for HookReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HookReply")
    }
}

/// Passes hook events to one backend, from any thread. The server keeps one
/// per session id and uses it without going through the UI thread, which may
/// be blocked by a file dialog. It stays valid when the session restarts.
#[derive(Clone)]
pub struct HookPort(pub(crate) Arc<Mutex<Option<Sender<Command>>>>);

impl HookPort {
    /// Returns at once. The answer is normally ready within a few
    /// milliseconds, but an approval waits for the user, up to ten minutes.
    pub fn deliver(&self, event: Value, reply: HookReply) {
        let port = lock(&self.0).clone();
        if let Some(port) = port {
            // When the session ended, dropping the reply answers it.
            let _ = port.send(Command::Hook { event, reply });
        }
    }

    /// Waits for the answer: the value for `Reply::result`. Null after
    /// `limit`, when the session ended or when there is nothing to print.
    #[must_use]
    pub fn ask(&self, event: Value, limit: Duration) -> Value {
        let (answer, answered) = crossbeam_channel::bounded(1);
        self.deliver(
            event,
            HookReply::new(move |output| {
                let _ = answer.send(output);
            }),
        );
        answered.recv_timeout(limit).unwrap_or_default()
    }
}
