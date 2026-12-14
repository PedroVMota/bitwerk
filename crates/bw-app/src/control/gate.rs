//! Between the server and the UI thread: who may send what.
//!
//! The `bw-control` thread takes every request from the server. It answers
//! what needs no circuit (an unknown session, a closed project, too many
//! commands at once) and passes the status events of the AI tool straight to
//! the session: its hook gives up after 3 seconds, and the UI thread may be
//! blocked by a file dialog. Everything else goes to the UI thread as a
//! [`Ticket`] with its command.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use bw_agent::{HookPort, HookReply};
use bw_ipc::{Incoming, ReplyHandle};
use bw_proto::{Command, ErrorCode, ErrorInfo, Reply};
use crossbeam_channel::{Receiver, Sender};

/// Commands of one workspace that may be under way at once.
const MAX_PER_WORKSPACE: usize = 8;
/// Closed sessions that are remembered, to say why they are refused.
const MAX_CLOSED: usize = 500;

/// Id of the author when a person uses `bwerk` from a terminal of their own.
pub const EXTERNAL: &str = "external";

/// A session as the server sees it.
struct Known {
    workspace: String,
    hooks: Option<HookPort>,
    open: bool,
    /// Order of creation, to forget the oldest.
    number: u64,
}

#[derive(Default)]
struct State {
    /// The workspace that is open: its id and the name of the project.
    workspace: Option<(String, String)>,
    /// Commands without a session are accepted.
    external: bool,
    sessions: HashMap<String, Known>,
    count: u64,
    busy: HashMap<String, usize>,
    /// A file dialog blocks the UI thread.
    dialog: bool,
}

/// What the dispatcher knows about sessions and workspaces. Shared with the
/// UI thread, which keeps it up to date.
#[derive(Default)]
pub struct Gate(Mutex<State>);

/// Counts a command of a workspace until it is answered.
struct Busy {
    gate: Arc<Gate>,
    workspace: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        if let Some(n) = state.busy.get_mut(&self.workspace) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                state.busy.remove(&self.workspace);
            }
        }
    }
}

/// A request that was let in, waiting for its reply. Dropping it without one
/// tells the client that the command failed.
pub struct Ticket {
    reply: ReplyHandle,
    pub deadline: Instant,
    /// The AI session, or [`EXTERNAL`].
    pub session: String,
    pub workspace: String,
    pub if_rev: Option<u64>,
    /// Revision and changes of the user that the reply reports.
    pub rev: u64,
    pub user_changes: u32,
    _busy: Busy,
}

impl Ticket {
    /// Nobody waits any more or it is too late: the command must not run.
    /// To be asked just before anything is changed.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.reply.cancelled()
    }

    #[must_use]
    pub fn is_external(&self) -> bool {
        self.session == EXTERNAL
    }

    pub fn send(self, reply: Reply) {
        self.reply.send(Reply {
            workspace: Some(self.workspace),
            rev: Some(self.rev),
            user_changes: self.user_changes,
            ..reply
        });
    }

    pub fn ok(self, text: impl Into<String>) {
        self.send(Reply::success(text));
    }

    /// Text for people, and the same as data.
    pub fn answer(self, text: impl Into<String>, result: serde_json::Value) {
        self.send(Reply { result, ..Reply::success(text) });
    }

    pub fn refuse(self, error: ErrorInfo) {
        self.send(Reply::failure(error));
    }
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ticket({} in {})", self.session, self.workspace)
    }
}

/// The project of this session is not open any more.
pub fn workspace_closed() -> ErrorInfo {
    ErrorInfo::new(ErrorCode::WorkspaceClosed, "the project of this chat is not open any more")
        .with_hint("nothing was changed; end your turn")
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_workspace(&self, workspace: Option<(String, String)>) {
        self.lock().workspace = workspace;
    }

    pub fn set_external(&self, on: bool) {
        self.lock().external = on;
    }

    /// While set, commands are refused at once instead of waiting in vain.
    pub fn set_dialog(&self, open: bool) {
        self.lock().dialog = open;
    }

    pub fn open_session(&self, id: &str, workspace: &str, hooks: Option<HookPort>) {
        let mut state = self.lock();
        state.count += 1;
        let number = state.count;
        state.sessions.insert(id.into(), Known { workspace: workspace.into(), hooks, open: true, number });
        while state.sessions.len() > MAX_CLOSED {
            let oldest = state.sessions.iter().filter(|(_, s)| !s.open).min_by_key(|(_, s)| s.number);
            let Some(id) = oldest.map(|(id, _)| id.clone()) else { break };
            state.sessions.remove(&id);
        }
    }

    pub fn close_session(&self, id: &str) {
        if let Some(s) = self.lock().sessions.get_mut(id) {
            (s.open, s.hooks) = (false, None);
        }
    }

    fn hooks(&self, session: Option<&str>) -> Option<HookPort> {
        self.lock().sessions.get(session?)?.hooks.clone()
    }

    /// Decides about one request: the session determines the workspace,
    /// never the request.
    fn admit(self: &Arc<Self>, incoming: Incoming) -> Option<(Ticket, Command)> {
        let Incoming { request, deadline, reply } = incoming;
        match self.check(request.session.as_deref(), request.workspace.as_deref(), &request.command) {
            Ok((session, workspace)) => {
                let busy = Busy { gate: Arc::clone(self), workspace: workspace.clone() };
                let ticket = Ticket {
                    reply,
                    deadline,
                    session,
                    workspace,
                    if_rev: request.if_rev,
                    rev: 0,
                    user_changes: 0,
                    _busy: busy,
                };
                Some((ticket, request.command))
            }
            Err(error) => {
                reply.send(Reply::failure(error));
                None
            }
        }
    }

    fn check(
        &self,
        session: Option<&str>,
        wanted: Option<&str>,
        command: &Command,
    ) -> Result<(String, String), ErrorInfo> {
        let refuse = |code, message: &str| Err(ErrorInfo::new(code, message));
        let mut state = self.lock();
        let open = state.workspace.clone();
        let (session, workspace) = if let Some(id) = session {
            let Some(known) = state.sessions.get(id) else {
                return refuse(ErrorCode::UnknownSession, "this AI session is not known to bitwerk");
            };
            if wanted.is_some() || *command == Command::Workspaces {
                return refuse(ErrorCode::Denied, "an AI session works only with its own workspace");
            }
            if !known.open || open.as_ref().is_none_or(|(id, _)| *id != known.workspace) {
                return Err(workspace_closed());
            }
            (id.to_owned(), known.workspace.clone())
        } else {
            if !state.external {
                return Err(ErrorInfo::new(ErrorCode::Denied, "external control is off in this bitwerk window")
                    .with_hint("the user can turn it on in the menu of the chat panel"));
            }
            let Some((id, name)) = open else { return Err(workspace_closed()) };
            if let Some(wanted) = wanted.filter(|w| *w != id && *w != name) {
                return Err(ErrorInfo::new(ErrorCode::NotFound, format!("no open project is called `{wanted}`"))
                    .with_hint(format!("open here: {name} ({id})")));
            }
            (EXTERNAL.to_owned(), id)
        };
        if state.dialog {
            return Err(ErrorInfo::new(ErrorCode::Busy, "a file dialog is open in bitwerk")
                .with_hint("the user has to close it first; try again in a moment"));
        }
        let busy = state.busy.entry(workspace.clone()).or_default();
        if *busy >= MAX_PER_WORKSPACE {
            return refuse(ErrorCode::Busy, "too many commands at once for this project, try again");
        }
        *busy += 1;
        Ok((session, workspace))
    }
}

/// Starts the dispatcher. It ends when the server stops (which closes
/// `requests`).
pub fn spawn(
    gate: Arc<Gate>,
    requests: Receiver<Incoming>,
    to_ui: Sender<(Ticket, Command)>,
    wake: impl Fn() + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("bw-control".into())
        .spawn(move || {
            for incoming in requests {
                if matches!(incoming.request.command, Command::Hook { .. }) {
                    deliver_hook(&gate, incoming);
                } else if let Some(admitted) = gate.admit(incoming) {
                    if to_ui.send(admitted).is_err() {
                        return;
                    }
                    wake();
                }
            }
        })
        .map(drop)
}

/// The tool waits for its hooks: they always get an answer, and quickly.
fn deliver_hook(gate: &Gate, incoming: Incoming) {
    let port = gate.hooks(incoming.request.session.as_deref());
    let reply = incoming.reply;
    let answer = HookReply::new(move |result| reply.send(Reply { result, ..Reply::success("") }));
    // Without a session, dropping the answer sends an empty one.
    if let (Some(port), Command::Hook { event }) = (port, incoming.request.command) {
        port.deliver(event, answer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_decides_the_workspace() {
        let gate = Arc::new(Gate::default());
        let check = |s: Option<&str>, w: Option<&str>| gate.check(s, w, &Command::Status).map_err(|e| e.code);
        gate.set_workspace(Some(("w1".into(), "adder".into())));
        gate.open_session("s1", "w1", None);
        gate.open_session("old", "w0", None);
        assert_eq!(check(Some("s1"), None), Ok(("s1".into(), "w1".into())));
        assert_eq!(check(Some("s1"), Some("w1")), Err(ErrorCode::Denied));
        assert_eq!(check(Some("old"), None), Err(ErrorCode::WorkspaceClosed));
        assert_eq!(check(Some("nobody"), None), Err(ErrorCode::UnknownSession));
        assert_eq!(check(None, None), Err(ErrorCode::Denied));
        gate.set_external(true);
        assert_eq!(check(None, Some("adder")), Ok((EXTERNAL.into(), "w1".into())));
        assert_eq!(check(None, Some("other")), Err(ErrorCode::NotFound));
        gate.set_dialog(true);
        assert_eq!(check(Some("s1"), None), Err(ErrorCode::Busy));
        gate.set_dialog(false);
        gate.close_session("s1");
        assert_eq!(check(Some("s1"), None), Err(ErrorCode::WorkspaceClosed));
        gate.set_workspace(None);
        assert_eq!(check(None, None), Err(ErrorCode::WorkspaceClosed));
    }

    #[test]
    fn a_workspace_has_eight_commands_at_once() {
        let gate = Arc::new(Gate::default());
        gate.set_workspace(Some(("w1".into(), "adder".into())));
        gate.open_session("s1", "w1", None);
        let check = || gate.check(Some("s1"), None, &Command::Status);
        for _ in 0..MAX_PER_WORKSPACE {
            check().unwrap();
        }
        assert_eq!(check().unwrap_err().code, ErrorCode::Busy);
        drop(Busy { gate: Arc::clone(&gate), workspace: "w1".into() });
        check().unwrap();
    }
}
