//! Control of bitwerk by an AI session, or by a person with `bwerk`.
//!
//! * [`gate`]: which requests are let in, off the UI thread;
//! * [`requests`]: what each command does; [`edits`]: batches and undo;
//!   [`simulate`]: the visible simulation; [`files`]: saving and opening,
//!   always with the user's approval;
//! * [`draft`]: proposals; [`rounds`]: what was changed for one message;
//! * [`workspace`]: which chats belong to which project; [`sessions`]: the
//!   AI sessions that may send commands;
//! * [`panel`]: connects all this with the chat panel and the visual diff;
//!   [`links`]: web links in messages.
//!
//! Nothing runs and no socket exists until the chat is used or external
//! control is turned on. [`BitwerkApp::control_tick`] does the work of the
//! UI thread: in `App::logic`, which also runs while the window is hidden,
//! for a few milliseconds per pass.

mod draft;
mod edits;
mod files;
mod gate;
mod links;
mod panel;
mod requests;
mod rounds;
mod sessions;
mod simulate;
// Two attributes: clippy must see that these are tests.
#[cfg(test)]
#[cfg(unix)]
mod tests;
mod workspace;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_control::diff::Counts;
use bw_core::ComponentId;
use bw_ipc::Server;
use bw_proto::{Command, ErrorInfo};
use crossbeam_channel::{Receiver, Sender};

use crate::app::BitwerkApp;
use crate::history::StateId;
use draft::Draft;
use files::FileRequest;
use gate::{Gate, Ticket};
use rounds::UndoChoice;
use sessions::Session;
use workspace::{Access, OpenError, Workspace};

/// Time per pass for requests; what is left waits for the next one.
const BUDGET: Duration = Duration::from_millis(4);
/// How long to wait for AI programs when bitwerk ends.
const CLOSING: Duration = Duration::from_secs(6);

/// Something a worker thread leaves for the UI thread to do.
pub type Task = Box<dyn FnOnce(&mut BitwerkApp) + Send>;

/// Something that happened and that the chat shows: see
/// [`BitwerkApp::tell`].
#[derive(Debug, Clone)]
enum Note {
    Said {
        session: String,
        text: String,
        show: Vec<ComponentId>,
    },
    Progress {
        session: String,
        text: String,
    },
    Asked {
        session: String,
        text: String,
        options: Vec<String>,
    },
    Finished {
        session: String,
        text: String,
    },
    /// A batch was applied. `raw`: its lines, as the AI wrote them.
    Changed {
        session: String,
        round: String,
        state: StateId,
        title: String,
        counts: Counts,
        notes: Vec<String>,
        raw: String,
    },
    EditFailed {
        session: String,
        title: String,
        raw: String,
        error: ErrorInfo,
    },
    /// `bwerk undo` took a step back.
    TakenBack {
        session: String,
        step: StateId,
    },
    /// `total` is 0 if nothing was expected.
    Tested {
        session: String,
        title: String,
        passed: usize,
        total: usize,
        raw: String,
    },
    TestFailed {
        session: String,
        title: String,
        error: ErrorInfo,
    },
    /// See [`Control::draft`].
    DraftChanged,
    DraftDropped {
        number: u64,
    },
    DraftAccepted {
        number: u64,
    },
    DraftRejected {
        number: u64,
    },
    DraftConflict {
        why: String,
    },
    RoundKept {
        round: String,
    },
    RoundUndone {
        round: String,
    },
    /// See [`Control::files`].
    FileAsked {
        id: u64,
    },
    /// Nobody answered in time.
    FileExpired {
        id: u64,
    },
}

/// Runs `f` on a thread of its own. If there is none, dropping `f` (and the
/// ticket in it) answers the command.
fn off_thread(f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name("bw-ai-work".into()).spawn(f) {
        tracing::warn!("no thread for a bwerk command: {e}");
    }
}

/// What goes on when the user has finished.
type WhenIdle = Box<dyn FnOnce(&mut BitwerkApp, Ticket)>;

/// A command that cannot be answered yet.
enum Waiting {
    Sim(simulate::SimWait),
    Events {
        until: Instant,
        since: u64,
        ticket: Ticket,
    },
    /// Until the user has finished a drag or a wire.
    Idle {
        since: Instant,
        ticket: Ticket,
        then: WhenIdle,
    },
}

/// The state of everything in this module, part of [`BitwerkApp`].
#[allow(clippy::struct_excessive_bools, reason = "independent settings")]
pub struct Control {
    /// bitwerk's data folder; `None`: nothing is stored and no AI can run.
    data: Option<PathBuf>,
    /// Directory of the socket instead of the usual one (tests).
    socket_dir: Option<PathBuf>,
    /// Folder of `bwerk` instead of the one of this program (tests).
    bwerk_dir: Option<PathBuf>,
    server: Option<Server>,
    requests: Option<Receiver<(Ticket, Command)>>,
    gate: Arc<Gate>,
    tasks: (Sender<Task>, Receiver<Task>),
    workspace: Option<Workspace>,
    /// Access of a workspace that is not open yet.
    default_access: Access,
    /// The user lets other programs use `bwerk` without an AI session.
    external: bool,
    /// The user's own parts are looked up for `bwerk` (not in tests: they
    /// must not depend on the computer).
    pub user_library: bool,
    /// The user stopped all changes.
    paused: bool,
    /// Revision each session has last heard of.
    seen: HashMap<String, u64>,
    edits: edits::Edits,
    waiting: Vec<Waiting>,
    /// File actions that wait for the user.
    files: Vec<FileRequest>,
    file_count: u64,
    draft: Option<Draft>,
    /// Number of proposals so far.
    drafts: u64,
    rounds: rounds::Rounds,
    /// A web address that the user clicked, to be confirmed.
    link: Option<String>,
    /// A question about undoing a round.
    undo_choice: Option<UndoChoice>,
    sessions: Vec<Session>,
    /// Everything that was told to the chat.
    #[cfg(all(test, unix))]
    notes: Vec<Note>,
    panel: panel::Panel,
    /// The chat shows the chats of the open workspace.
    chat_attached: bool,
    /// The canvas should show another comparison.
    diff_wanted: bool,
}

impl Control {
    pub fn new(data: Option<&Path>) -> Self {
        Self {
            data: data.map(Path::to_owned),
            socket_dir: None,
            bwerk_dir: None,
            server: None,
            requests: None,
            gate: Arc::default(),
            tasks: crossbeam_channel::unbounded(),
            workspace: None,
            default_access: Access::default(),
            external: false,
            user_library: false,
            paused: false,
            seen: HashMap::new(),
            edits: edits::Edits::default(),
            waiting: Vec::new(),
            files: Vec::new(),
            file_count: 0,
            draft: None,
            drafts: 0,
            rounds: rounds::Rounds::new(),
            link: None,
            undo_choice: None,
            sessions: Vec::new(),
            #[cfg(all(test, unix))]
            notes: Vec::new(),
            panel: panel::Panel::default(),
            chat_attached: false,
            diff_wanted: false,
        }
    }

    /// Where the workspaces are stored.
    fn projects(&self) -> Option<PathBuf> {
        self.data.as_ref().map(|d| d.join("ai").join("projects"))
    }

    /// What the AI may do here.
    #[must_use]
    pub fn access(&self) -> Access {
        self.workspace.as_ref().map_or(self.default_access, |w| w.record.access)
    }

    #[must_use]
    pub fn external(&self) -> bool {
        self.external
    }

    /// Path of the socket, while the server runs.
    #[must_use]
    pub fn socket(&self) -> Option<PathBuf> {
        self.server.as_ref().map(|s| s.path().to_owned())
    }

    /// Runs something that blocks the UI thread, such as a file dialog.
    /// Commands that arrive meanwhile are told so.
    pub fn while_blocked<T>(&self, f: impl FnOnce() -> T) -> T {
        self.gate.set_dialog(true);
        let result = f();
        self.gate.set_dialog(false);
        result
    }

    fn start_server(&mut self, ctx: &egui::Context) -> std::io::Result<()> {
        if self.server.is_some() {
            return Ok(());
        }
        let wake = ctx.clone();
        let options = bw_ipc::Options { dir: self.socket_dir.clone(), ..Default::default() };
        let (server, incoming) = Server::start_with(options, move || wake.request_repaint())?;
        let (to_ui, requests) = crossbeam_channel::unbounded();
        let wake = ctx.clone();
        gate::spawn(Arc::clone(&self.gate), incoming, to_ui, move || wake.request_repaint())?;
        tracing::info!(socket = %server.path().display(), "control server started");
        (self.server, self.requests) = (Some(server), Some(requests));
        Ok(())
    }

    /// Stops the server when nobody may use it any more.
    fn stop_server_if_unused(&mut self) {
        if self.external || !self.sessions.is_empty() {
            return;
        }
        self.requests = None;
        if let Some(server) = self.server.take() {
            // Waits for its connections for a moment.
            let stop = std::thread::Builder::new().name("bw-control-stop".into());
            if let Err(e) = stop.spawn(move || drop(server)) {
                tracing::warn!("the control server was stopped here: {e}");
            }
        }
    }
}

impl BitwerkApp {
    /// Makes the open project a workspace of this window, so that its chats
    /// can be read and written.
    ///
    /// # Errors
    /// A text for the user.
    fn claim_workspace(&mut self) -> Result<(), String> {
        if self.control.workspace.is_none() {
            let projects = self.control.projects();
            let opened = Workspace::open(projects.as_deref(), self.path.as_deref()).map_err(|e| e.to_string())?;
            self.control.workspace = Some(opened);
            self.name_workspace();
        }
        Ok(())
    }

    /// [`Self::claim_workspace`], and starts the server.
    ///
    /// # Errors
    /// A text for the user.
    fn open_workspace(&mut self) -> Result<(), String> {
        self.claim_workspace()?;
        if std::mem::take(&mut self.control.user_library) && !self.parts.is_scanned() {
            let post = self.postbox();
            off_thread(move || {
                let Some((user, bad)) = bw_io::library::user_dir().map(|d| bw_io::library::scan(&d)) else { return };
                post(Box::new(move |app| app.parts.found(user, bad)));
            });
        }
        let ctx = self.egui_ctx.clone();
        self.control.start_server(&ctx).map_err(|e| format!("The local control socket could not be opened: {e}"))
    }

    /// Tells the gate which project is open.
    fn name_workspace(&self) {
        self.control.gate.set_workspace(self.control.workspace.as_ref().map(|w| (w.id.clone(), self.name.clone())));
    }

    /// Lets other programs of the user use `bwerk`, or not any more.
    ///
    /// # Errors
    /// A text for the user.
    pub fn set_external_control(&mut self, on: bool) -> Result<(), String> {
        if on {
            self.open_workspace()?;
        }
        self.control.external = on;
        self.control.gate.set_external(on);
        self.control.stop_server_if_unused();
        Ok(())
    }

    /// The document was written to `path`.
    pub(crate) fn control_saved(&mut self, path: &Path) {
        if let Some(w) = &mut self.control.workspace
            && let Err(e) = w.saved_at(path)
        {
            tracing::warn!("the chats are not kept for {}: {e}", path.display());
            self.status = match e {
                OpenError::InUse => {
                    "Saved. Another window uses the chats of that file, so this chat is not kept for it".into()
                }
                OpenError::Io(e) => format!("Saved, but the chats could not be stored with it: {e}"),
            };
        }
        self.name_workspace();
    }

    /// Another project takes the place of this one: its sessions end, and
    /// commands that still arrive are refused.
    pub(crate) fn control_close_workspace(&mut self) {
        // Ends the AI and stores the chat while its folder is still ours.
        self.leave_chat();
        let closed = gate::workspace_closed();
        let sessions: Vec<String> = self.control.sessions.iter().map(|s| s.id.clone()).collect();
        for id in sessions {
            self.end_session(&id);
        }
        self.control.edits.refuse_all(&closed);
        for wait in std::mem::take(&mut self.control.waiting) {
            match wait {
                Waiting::Sim(_) => {}
                Waiting::Events { ticket, .. } | Waiting::Idle { ticket, .. } => ticket.refuse(closed.clone()),
            }
        }
        for f in std::mem::take(&mut self.control.files) {
            f.ticket.refuse(closed.clone());
        }
        let c = &mut self.control;
        (c.draft, c.undo_choice, c.paused) = (None, None, false);
        c.default_access = Access::default();
        c.rounds.clear();
        c.seen.clear();
        if let Some(w) = c.workspace.take() {
            w.close();
        }
        self.name_workspace();
    }

    /// After another project was opened.
    pub(crate) fn control_project_opened(&mut self) {
        if self.control.external
            && let Err(e) = self.open_workspace()
        {
            self.status = e;
            self.control.external = false;
            self.control.gate.set_external(false);
        }
        self.control.stop_server_if_unused();
        self.enter_chat();
    }

    /// Work for AI sessions and `bwerk`: called from `App::logic` once the
    /// changes of the user are in the History.
    pub(crate) fn control_tick(&mut self) {
        let end = Instant::now() + BUDGET;
        self.chat_tick();
        loop {
            if let Ok(task) = self.control.tasks.1.try_recv() {
                task(self);
            } else if let Some(Ok((ticket, command))) = self.control.requests.as_ref().map(Receiver::try_recv) {
                self.control_request(ticket, command);
            } else {
                break;
            }
            if Instant::now() >= end {
                self.egui_ctx.request_repaint();
                break;
            }
        }
        self.finish_edit();
        self.look_at_waiting();
        self.drop_expired_files();
        self.tend_draft();
        self.diff_tick();
    }

    /// Carries on with commands whose time has come.
    fn look_at_waiting(&mut self) {
        for wait in std::mem::take(&mut self.control.waiting) {
            let wait = match wait {
                Waiting::Sim(w) if w.is_over() => None,
                Waiting::Sim(w) => self.sim_ready(w).map(Waiting::Sim),
                Waiting::Events { ticket, .. } | Waiting::Idle { ticket, .. } if ticket.cancelled() => None,
                Waiting::Events { until, since, ticket } => {
                    let ticket = self.events_ready(ticket, since, until);
                    self.egui_ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
                    ticket.map(|ticket| Waiting::Events { until, since, ticket })
                }
                Waiting::Idle { since, ticket, then } => {
                    if !self.user_is_busy() {
                        then(self, ticket);
                        None
                    } else if since.elapsed() >= edits::BUSY_WAIT {
                        ticket.refuse(edits::busy());
                        None
                    } else {
                        self.egui_ctx.request_repaint_after(edits::BUSY_LOOK);
                        Some(Waiting::Idle { since, ticket, then })
                    }
                }
            };
            // In front of what was added meanwhile.
            self.control.waiting.extend(wait);
        }
    }

    /// bitwerk ends: nothing may change the circuit from here on, and no
    /// program of an AI is left behind.
    pub(crate) fn control_finish(&mut self) {
        // Kept until the commands under way have their answers, and then
        // stopped here: a thread of its own would end with the process and
        // leave the socket behind.
        let server = self.control.server.take();
        self.control_close_workspace();
        self.control.external = false;
        self.control.requests = None;
        drop(server);
        if !bw_agent::finish_closing(CLOSING) {
            tracing::warn!("an AI program did not end in time");
        }
    }
}
