//! The interface of every AI tool, and the part that all of them share: one
//! thread per session, its commands, events and shutdown.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bw_proto::MAX_CHAT_TEXT;
use bw_term::Terminal;
use crossbeam_channel::{Receiver, Sender, unbounded};
use serde_json::Value;

use crate::hooks::{HookPort, HookReply};
use crate::types::{
    AgentError, AgentEvent, AgentState, Answer, ApprovalId, Capabilities, MessageId, StartOptions, UserMessage, Wake,
};

/// One AI tool for one chat. No method waits for the tool; results arrive as
/// events.
pub trait AgentBackend: Send {
    fn capabilities(&self) -> Capabilities;

    /// The newest state, possibly before its event was read.
    fn state(&self) -> AgentState;

    /// Starts the tool, also again after it ended.
    ///
    /// # Errors
    /// When it runs already or the options are unusable. Problems of the tool
    /// itself arrive as [`AgentEvent::Failed`].
    fn start(&mut self, options: StartOptions) -> Result<(), AgentError>;

    /// Sends a message. There is no queue here: keep further messages until
    /// the state allows them, see [`AgentState::can_send`].
    ///
    /// # Errors
    /// When the tool cannot take a message now.
    fn send(&mut self, message: UserMessage) -> Result<MessageId, AgentError>;

    /// Stops the current work, not the session.
    ///
    /// # Errors
    /// When there is no work to stop.
    fn interrupt(&mut self) -> Result<(), AgentError>;

    /// Answers [`AgentEvent::ApprovalNeeded`]. An answer to a question that
    /// is already closed does nothing.
    ///
    /// # Errors
    /// When the session does not run.
    fn answer(&mut self, request: ApprovalId, answer: Answer) -> Result<(), AgentError>;

    /// Ends the session in the background; [`AgentEvent::Exited`] follows.
    /// Dropping the backend does the same.
    fn stop(&mut self);

    /// New events, in order. Never blocks when used with `try_recv`.
    fn events(&self) -> &Receiver<AgentEvent>;

    /// Entry for the tool's hook events, for the server.
    fn hooks(&self) -> HookPort;

    /// The terminal of the running session, if it has one. A session can
    /// replace it while it starts, so ask again for every frame.
    fn terminal(&self) -> Option<Arc<Terminal>>;

    /// While shown, the terminal's output also calls the wake function.
    fn set_terminal_shown(&self, shown: bool);
}

/// What a session thread is told.
pub enum Command {
    Send {
        id: MessageId,
        message: UserMessage,
    },
    Interrupt,
    Answer {
        id: ApprovalId,
        answer: Answer,
    },
    Hook {
        event: Value,
        reply: HookReply,
    },
    /// Only wakes the thread up: the terminal has news.
    Look,
    Stop,
}

/// The connection from a session thread to the chat.
pub struct Link {
    events: Sender<AgentEvent>,
    wake: Wake,
    state: Mutex<AgentState>,
    terminal: Mutex<Option<Arc<Terminal>>>,
    shown: AtomicBool,
    /// Set by `stop`, to cut short work that does not read commands.
    stopping: AtomicBool,
}

impl Link {
    pub fn emit(&self, event: AgentEvent) {
        if let AgentEvent::StateChanged(state) = event {
            *lock(&self.state) = state;
        }
        let _ = self.events.send(event);
        (self.wake)();
    }

    pub fn set_terminal(&self, terminal: Option<Arc<Terminal>>) {
        *lock(&self.terminal) = terminal;
        (self.wake)();
    }

    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    /// Wake function for a terminal: `news` decides what the session thread
    /// wants to know.
    pub fn terminal_wake(
        self: &Arc<Self>,
        commands: Sender<Command>,
        news: impl Fn(bw_term::Signal) -> bool + Send + Sync + 'static,
    ) -> bw_term::Wake {
        let link = Arc::clone(self);
        Arc::new(move |signal| {
            if news(signal) {
                let _ = commands.send(Command::Look);
            }
            if link.shown.load(Ordering::Acquire) {
                (link.wake)();
            }
        })
    }
}

/// What differs between tools.
pub trait Driver: Clone + Send + 'static {
    fn capabilities(&self) -> Capabilities;

    /// Runs one session until it ended or was stopped, and returns the exit
    /// code of its program.
    fn run(self, session: Session) -> Option<u32>;
}

/// What a session thread works with.
pub struct Session {
    pub options: StartOptions,
    pub link: Arc<Link>,
    pub commands: Receiver<Command>,
    /// To send itself [`Command::Look`].
    pub own: Sender<Command>,
}

/// A tool as an [`AgentBackend`].
pub struct Backend<D: Driver> {
    driver: D,
    link: Arc<Link>,
    events: Receiver<AgentEvent>,
    port: HookPort,
    messages: u64,
}

impl<D: Driver> Backend<D> {
    /// A tool that is not running yet. `wake` is called when there is
    /// something to see.
    pub fn new(driver: D, wake: Wake) -> Self {
        let (sender, events) = unbounded();
        let link = Link {
            events: sender,
            wake,
            state: Mutex::new(AgentState::Closed),
            terminal: Mutex::new(None),
            shown: AtomicBool::new(driver.capabilities().terminal == crate::TerminalUse::Always),
            stopping: AtomicBool::new(false),
        };
        Self { driver, link: Arc::new(link), events, port: HookPort(Arc::new(Mutex::new(None))), messages: 0 }
    }

    pub const fn tool(&self) -> &D {
        &self.driver
    }

    fn command(&self, command: Command) -> Result<(), AgentError> {
        let port = lock(&self.port.0);
        let port = port.as_ref().ok_or(AgentError::NotRunning)?;
        port.send(command).map_err(|_| AgentError::NotRunning)
    }
}

impl<D: Driver> AgentBackend for Backend<D> {
    fn capabilities(&self) -> Capabilities {
        self.driver.capabilities()
    }

    fn state(&self) -> AgentState {
        *lock(&self.link.state)
    }

    fn start(&mut self, options: StartOptions) -> Result<(), AgentError> {
        check(&options)?;
        let mut port = lock(&self.port.0);
        if port.is_some() {
            return Err(AgentError::AlreadyRunning);
        }
        let (own, commands) = unbounded();
        self.link.stopping.store(false, Ordering::Release);
        *lock(&self.link.state) = AgentState::Starting;
        let session = Session { options, link: Arc::clone(&self.link), commands, own: own.clone() };
        let driver = self.driver.clone();
        let ended = Arc::clone(&self.port.0);
        lock(&RUNNING).0 += 1;
        let thread = std::thread::Builder::new().name("agent".into()).spawn(move || {
            let link = Arc::clone(&session.link);
            link.emit(AgentEvent::StateChanged(AgentState::Starting));
            let code = driver.run(session);
            // Late hook events are answered with nothing from here on, and
            // the session can start again.
            *lock(&ended) = None;
            link.set_terminal(None);
            link.emit(AgentEvent::StateChanged(AgentState::Closed));
            link.emit(AgentEvent::Exited { code });
            ended_one();
        });
        if let Err(e) = thread {
            *lock(&self.link.state) = AgentState::Closed;
            ended_one();
            return Err(AgentError::Thread(e.to_string()));
        }
        *port = Some(own);
        Ok(())
    }

    fn send(&mut self, message: UserMessage) -> Result<MessageId, AgentError> {
        if message.text.trim().is_empty() {
            return Err(AgentError::EmptyMessage);
        }
        if message.text.chars().count() > MAX_CHAT_TEXT {
            return Err(AgentError::TooLong);
        }
        {
            // Set here already, so that a second message is refused before
            // the thread has seen the first one.
            let mut state = lock(&self.link.state);
            match *state {
                AgentState::Closed => return Err(AgentError::NotRunning),
                s if !s.can_send() => return Err(AgentError::Busy),
                _ => *state = AgentState::Sending,
            }
        }
        self.messages += 1;
        let id = MessageId(self.messages);
        self.command(Command::Send { id, message })?;
        Ok(id)
    }

    fn interrupt(&mut self) -> Result<(), AgentError> {
        if !self.state().is_busy() {
            return Err(AgentError::NotWorking);
        }
        self.command(Command::Interrupt)
    }

    fn answer(&mut self, request: ApprovalId, answer: Answer) -> Result<(), AgentError> {
        self.command(Command::Answer { id: request, answer })
    }

    fn stop(&mut self) {
        self.link.stopping.store(true, Ordering::Release);
        let _ = self.command(Command::Stop);
    }

    fn events(&self) -> &Receiver<AgentEvent> {
        &self.events
    }

    fn hooks(&self) -> HookPort {
        self.port.clone()
    }

    fn terminal(&self) -> Option<Arc<Terminal>> {
        lock(&self.link.terminal).clone()
    }

    fn set_terminal_shown(&self, shown: bool) {
        self.link.shown.store(shown, Ordering::Release);
    }
}

impl<D: Driver> Drop for Backend<D> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ids become folder names and environment variables.
fn check(options: &StartOptions) -> Result<(), AgentError> {
    let plain = |id: &str| {
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if !plain(&options.workspace) || !plain(&options.session) {
        return Err(AgentError::BadOptions("the workspace or session id is not valid".into()));
    }
    if !options.data_dir.is_absolute() || !options.bwerk_dir.is_absolute() {
        return Err(AgentError::BadOptions("the folders must be full paths".into()));
    }
    Ok(())
}

/// A poisoned lock means that a thread panicked, which ends the application
/// in release builds; the data is still the best there is.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Session threads that have not ended.
struct Running(usize);

static RUNNING: Mutex<Running> = Mutex::new(Running(0));
static RUNNING_CHANGED: Condvar = Condvar::new();

fn ended_one() {
    let mut running = lock(&RUNNING);
    running.0 = running.0.saturating_sub(1);
    RUNNING_CHANGED.notify_all();
}

/// Waits until every session has ended, with all the programs it started.
/// Stop or drop the backends first. Six seconds are enough; returns false
/// when the time ran out.
pub fn finish_closing(limit: Duration) -> bool {
    let guard = lock(&RUNNING);
    let (guard, _) = RUNNING_CHANGED
        .wait_timeout_while(guard, limit, |running| running.0 > 0)
        .unwrap_or_else(PoisonError::into_inner);
    guard.0 == 0
}
