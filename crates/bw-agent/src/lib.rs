//! AI command-line tools behind one common interface.
//!
//! The chat talks to an [`AgentBackend`] and never knows which tool runs.
//! Circuit changes and chat messages are not part of this interface: every
//! tool sends them with the `bwerk` command. A backend only starts the tool,
//! passes messages to it and reports what state it is in.
//!
//! - [`Scripted`] plays a fixed script, for tests and development.
//! - [`ClaudeTerminal`] runs Claude Code in a hidden terminal.
//! - [`TerminalOnly`] runs any other program in a visible terminal.
//!
//! [`Profile`] describes a tool and creates its backend. Each running session
//! has one thread; nothing here blocks the caller. Before the application
//! exits it must drop its backends and call [`finish_closing`].

mod backend;
mod claude;
mod environment;
mod files;
mod hooks;
mod profile;
mod prompt;
mod scripted;
mod terminal_only;
mod types;

pub use backend::{AgentBackend, Backend, finish_closing};
pub use claude::{Claude, ClaudeTerminal, MINIMUM_VERSION};
pub use hooks::{HookPort, HookReply};
pub use profile::{Profile, Tool};
pub use scripted::{CommandResult, Reaction, Script, Scripted, ScriptedTool, Step};
pub use terminal_only::{CustomTool, TerminalOnly};
pub use types::{
    ActionSummary, AgentError, AgentEvent, AgentState, Answer, ApprovalId, ApprovalOutcome, Capabilities,
    FailureReason, MessageId, SendFailure, StartOptions, TerminalUse, UserMessage, Wake,
};
