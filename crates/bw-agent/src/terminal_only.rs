//! Any other program in a visible terminal. bitwerk gives it instructions in
//! a file and the environment for `bwerk`, and knows nothing about its state.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bw_term::{Signal, Size, SpawnOptions, TermError, Terminal, clean_text};
use crossbeam_channel::RecvTimeoutError;

use crate::backend::{Backend, Command, Driver, Session};
use crate::environment::{self, Environment};
use crate::types::{
    AgentEvent, AgentState, Capabilities, FailureReason, MessageId, SendFailure, TerminalUse, UserMessage,
};
use crate::{files, prompt};

const SIZE: Size = Size { cols: 100, rows: 30 };
const SCROLLBACK: usize = 5000;
/// Pause between the text and Enter, so that Enter is not part of the text.
const ENTER_PAUSE: Duration = Duration::from_millis(300);
const CLOSE_LIMIT: Duration = Duration::from_secs(6);

/// A program chosen by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomTool {
    /// Full path, or a name to search for.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// File in the working folder where the program looks for instructions.
    pub instructions_file: String,
}

impl CustomTool {
    /// A program that follows the common `AGENTS.md` convention.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self { program: program.into(), args: Vec::new(), instructions_file: "AGENTS.md".to_owned() }
    }
}

/// The backend for programs without a module of their own.
pub type TerminalOnly = Backend<CustomTool>;

impl Driver for CustomTool {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status_events: false,
            approvals: false,
            interrupt: false,
            resume: false,
            images: false,
            terminal: TerminalUse::Always,
        }
    }

    fn run(self, session: Session) -> Option<u32> {
        let link = &session.link;
        let terminal = match self.launch(&session) {
            Ok(terminal) => std::sync::Arc::new(terminal),
            Err((reason, detail)) => {
                link.emit(AgentEvent::Failed { reason, detail });
                return None;
            }
        };
        link.set_terminal(Some(std::sync::Arc::clone(&terminal)));
        link.emit(AgentEvent::Started { resume: None });
        link.emit(AgentEvent::TerminalNeeded {
            reason: "bitwerk does not know this program, so its terminal stays visible.".into(),
        });
        link.emit(AgentEvent::StateChanged(AgentState::Ready));
        // The message that was written, and when to press Enter.
        let mut typed: Option<(MessageId, Instant)> = None;
        while terminal.exit().is_none() {
            let wait = typed.map_or(Duration::from_hours(1), |(_, at)| at.saturating_duration_since(Instant::now()));
            match session.commands.recv_timeout(wait) {
                Ok(Command::Send { id, message }) => {
                    link.emit(AgentEvent::StateChanged(AgentState::Sending));
                    if terminal.paste(&text(&message)).is_ok() {
                        typed = Some((id, Instant::now() + ENTER_PAUSE));
                    } else {
                        link.emit(AgentEvent::MessageFailed { id, why: SendFailure::NotReady });
                        link.emit(AgentEvent::StateChanged(AgentState::Ready));
                    }
                }
                Ok(Command::Stop) => terminal.close(),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    if let Some((id, _)) = typed.take() {
                        // There is no confirmation, so this only means typed.
                        link.emit(match terminal.write(b"\r".to_vec()) {
                            Ok(()) => AgentEvent::MessageAccepted { id },
                            Err(_) => AgentEvent::MessageFailed { id, why: SendFailure::NotReady },
                        });
                        link.emit(AgentEvent::StateChanged(AgentState::Ready));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        if let Some((id, _)) = typed {
            link.emit(AgentEvent::MessageFailed { id, why: SendFailure::Ended });
        }
        terminal.close();
        if !terminal.wait_closed(CLOSE_LIMIT) {
            tracing::warn!("a terminal did not close in time");
        }
        terminal.exit().map(|exit| exit.code)
    }
}

impl CustomTool {
    fn launch(&self, session: &Session) -> Result<Terminal, (FailureReason, String)> {
        let options = &session.options;
        if environment::find("bwerk", options.bwerk_dir.as_os_str()).is_none() {
            return Err((FailureReason::MissingHelper, String::new()));
        }
        let name = self.program.to_string_lossy();
        let stopped = || session.link.stopping();
        let path = environment::search_path(&options.bwerk_dir, &name, &stopped);
        let program = if self.program.is_absolute() {
            Some(self.program.clone()).filter(|p| environment::is_program(p))
        } else {
            environment::find(&name, &path)
        };
        let program = program.ok_or_else(|| (FailureReason::NotInstalled, name.into_owned()))?;
        let failed = |e: &dyn std::fmt::Display| (FailureReason::CannotStart, e.to_string());
        // Only a plain name: the file must stay in our own folder.
        if Path::new(&self.instructions_file).file_name().is_none_or(|f| f != &*self.instructions_file) {
            return Err(failed(&"the name of the instructions file is not valid"));
        }
        let folder = options.data_dir.join("workspaces").join(&options.workspace);
        files::create_folder(&folder).map_err(|e| failed(&e))?;
        files::write(&folder.join(&self.instructions_file), &prompt::general(&options.instructions))
            .map_err(|e| failed(&e))?;
        let environment = Environment::new(std::env::vars_os(), &path, options);
        if !environment.removed.is_empty() {
            session.link.emit(AgentEvent::VariablesRemoved { names: environment.removed });
        }
        let spawn = SpawnOptions {
            program,
            args: self.args.iter().map(Into::into).collect(),
            env: environment.variables,
            cwd: folder,
            size: SIZE,
            scrollback: SCROLLBACK,
        };
        let wake = session.link.terminal_wake(session.own.clone(), |signal| signal == Signal::Exited);
        Terminal::spawn(&spawn, wake).map_err(|e| match e {
            TermError::Io(e) => failed(&e),
            e => failed(&e),
        })
    }
}

/// The message with its context. A trailing line end would send it early.
fn text(message: &UserMessage) -> String {
    let mut text = format!("{}\n{}", crate::claude::FIRST_LINE, clean_text(&message.text).trim_end());
    if let Some(context) = message.context() {
        text.push_str("\n\n");
        text.push_str(&context);
    }
    text
}
