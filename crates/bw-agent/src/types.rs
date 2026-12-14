//! What the chat and the backends tell each other.

use std::path::PathBuf;
use std::sync::Arc;

use bw_proto::MAX_CHAT_TEXT;

/// Called from a background thread when there are new events, or when a shown
/// terminal has changed. It must return quickly.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MessageId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ApprovalId(pub u64);

/// What a tool supports. The chat hides controls that would do nothing.
#[allow(clippy::struct_excessive_bools, reason = "independent features")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Reports when it works and when it finished. Without this, the state
    /// stays [`AgentState::Ready`] and the chat only sees `bwerk` commands.
    pub status_events: bool,
    pub approvals: bool,
    pub interrupt: bool,
    /// Can continue an earlier conversation.
    pub resume: bool,
    pub images: bool,
    pub terminal: TerminalUse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalUse {
    /// There is no terminal to show.
    None,
    /// Hidden; shown on request or after [`AgentEvent::TerminalNeeded`].
    Hidden,
    /// The user must always see it.
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    /// Not running: never started, ended or failed.
    Closed,
    Starting,
    /// Waits for the user in the terminal, for example to trust the folder.
    NeedsSetup,
    Ready,
    /// A message is on its way and not confirmed yet.
    Sending,
    Working,
    NeedsApproval,
    /// The login is missing or expired. The user logs in through the terminal
    /// and sends the message again.
    NeedsLogin,
    /// The plan's limit was reached. Messages can be tried again later.
    LimitReached,
}

impl AgentState {
    /// Whether [`crate::AgentBackend::send`] accepts a message.
    #[must_use]
    pub const fn can_send(self) -> bool {
        matches!(self, Self::Ready | Self::NeedsLogin | Self::LimitReached)
    }

    /// Whether [`crate::AgentBackend::interrupt`] has something to stop.
    #[must_use]
    pub const fn is_busy(self) -> bool {
        matches!(self, Self::Sending | Self::Working | Self::NeedsApproval)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    StateChanged(AgentState),
    /// The session runs. `resume` continues it later, through
    /// [`StartOptions::resume`]; it can change while the session runs.
    Started {
        resume: Option<String>,
    },
    /// Variables that were set on this computer and kept away from the tool,
    /// because they could charge for API use instead of the subscription.
    VariablesRemoved {
        names: Vec<String>,
    },
    /// The tool received the message.
    MessageAccepted {
        id: MessageId,
    },
    /// The message was not sent, or not confirmed. It is never sent again by
    /// itself.
    MessageFailed {
        id: MessageId,
        why: SendFailure,
    },
    /// The last text of a turn. Show it only when the AI did not use `say`,
    /// `ask` or `done` in this turn.
    FinalText {
        text: String,
    },
    ApprovalNeeded {
        id: ApprovalId,
        action: ActionSummary,
    },
    /// The question is gone; its card can no longer be answered.
    ApprovalClosed {
        id: ApprovalId,
        outcome: ApprovalOutcome,
    },
    /// The AI stopped working. Comes once after each accepted message, also
    /// after [`Self::Failed`], unless the session ends first.
    TurnFinished {
        interrupted: bool,
    },
    Failed {
        reason: FailureReason,
        /// What the tool said, or empty. [`FailureReason::explain`] has the
        /// text for the user.
        detail: String,
    },
    /// Something only the terminal can show or solve.
    TerminalNeeded {
        reason: String,
    },
    /// The program ended; `None` if it never ran.
    Exited {
        code: Option<u32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailure {
    /// The AI started to work by itself at the same moment. Try again when it
    /// is ready.
    Busy,
    /// The tool shows something that could swallow the message.
    NotReady,
    /// Typed, but the tool did not confirm it. It may still arrive, followed
    /// by a late [`AgentEvent::MessageAccepted`].
    NotConfirmed,
    /// The user stopped it before it was sent.
    Cancelled,
    /// The program ended.
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Allowed,
    Denied,
    /// Nobody answered; it was refused.
    TimedOut,
    /// Answered in the terminal, or the turn ended.
    Cancelled,
}

/// An action the AI wants to take. All text comes from the AI or its tool:
/// show it as data.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionSummary {
    /// The kind of action, such as `Run a command`.
    pub title: String,
    /// Exactly what would happen, such as the command line.
    pub detail: String,
    /// The AI's own explanation; may be empty or wrong.
    pub explanation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    AllowOnce,
    /// Also allow the very same action until this session ends.
    AllowInChat,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    NotInstalled,
    TooOld,
    /// `bwerk` is missing from the application.
    MissingHelper,
    NotTrusted,
    CannotStart,
    CannotResume,
    UsageLimit,
    LoginNeeded,
    Billing,
    Offline,
    ServerProblem,
    ModelUnavailable,
    /// The service refused the request, for example because the conversation
    /// became too long.
    Rejected,
    AnswerTooLong,
    Crashed,
    Unknown,
}

impl FailureReason {
    /// One or two sentences for the user.
    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            Self::NotInstalled => {
                "The AI program was not found on this computer. Install it, or choose the program yourself."
            }
            Self::TooOld => "The installed AI program is too old for bitwerk. Update it and try again.",
            Self::MissingHelper => "bitwerk's own bwerk command is missing. Install bitwerk again.",
            Self::NotTrusted => {
                "The AI program needs your permission to use bitwerk's own folder. Start again and choose to trust it."
            }
            Self::CannotStart => "The AI program could not start.",
            Self::CannotResume => "The earlier conversation could not be found. Start a new chat instead.",
            Self::UsageLimit => "You reached the usage limit of your AI plan. Try again later.",
            Self::LoginNeeded => {
                "You are not logged in to the AI program. Log in through the terminal, then send the message again."
            }
            Self::Billing => "The AI account has a billing problem.",
            Self::Offline => "The AI service cannot be reached. Check your internet connection.",
            Self::ServerProblem => "The AI service has a problem or is too busy. Try again in a moment.",
            Self::ModelUnavailable => "The selected AI model is not available for this account.",
            Self::Rejected => "The AI service refused the request. If it happens again, start a new chat.",
            Self::AnswerTooLong => "The AI's answer was too long and was cut off.",
            Self::Crashed => "The AI program ended unexpectedly.",
            Self::Unknown => "The AI stopped because of an error.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentError {
    #[error("the AI session is already running")]
    AlreadyRunning,
    #[error("the AI session is not running")]
    NotRunning,
    #[error("the AI cannot take a message now")]
    Busy,
    #[error("the AI is not working on anything")]
    NotWorking,
    #[error("the message is empty")]
    EmptyMessage,
    #[error("the message is longer than {MAX_CHAT_TEXT} characters")]
    TooLong,
    #[error("{0}")]
    BadOptions(String),
    #[error("cannot start a thread: {0}")]
    Thread(String),
}

/// A message of the user. The selection and the revision are passed to the
/// AI as context, not as part of the text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserMessage {
    pub text: String,
    /// Labels or numbers of the selected components.
    pub selection: Vec<String>,
    pub revision: Option<u64>,
    /// More for the AI to know, such as the result of a proposal.
    pub note: Option<String>,
}

impl UserMessage {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }

    /// The context as text for the AI.
    pub(crate) fn context(&self) -> Option<String> {
        use std::fmt::Write as _;

        let mut lines = String::new();
        if !self.selection.is_empty() {
            let _ = write!(lines, "\nSelected on the canvas: {}", self.selection.join(", "));
        }
        if let Some(revision) = self.revision {
            let _ = write!(lines, "\nCircuit revision: {revision}");
        }
        if let Some(note) = &self.note {
            let _ = write!(lines, "\n{note}");
        }
        (!lines.is_empty()).then(|| format!("Added by bitwerk, not written by the user:{lines}"))
    }
}

/// Everything a session needs to start. The `workspace` and `session` ids
/// were chosen by the application, which also runs the server at `socket`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartOptions {
    /// Id of this AI session, which every `bwerk` command carries.
    pub session: String,
    /// Workspace id: letters, digits, `-` and `_`.
    pub workspace: String,
    pub socket: PathBuf,
    /// The folder of bitwerk for AI files, `<bitwerk data>/ai`.
    pub data_dir: PathBuf,
    /// Folder that contains the `bwerk` program.
    pub bwerk_dir: PathBuf,
    /// Value of [`AgentEvent::Started`] from an earlier session.
    pub resume: Option<String>,
    /// The user's own instructions for the AI; may be empty.
    pub instructions: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_lists_only_what_is_known() {
        assert_eq!(UserMessage::new("hi").context(), None);
        let message = UserMessage {
            text: "fix this".into(),
            selection: vec!["U1".into(), "#42".into()],
            revision: Some(7),
            note: Some("The proposal was accepted.".into()),
        };
        assert_eq!(
            message.context().unwrap(),
            "Added by bitwerk, not written by the user:\nSelected on the canvas: U1, #42\n\
             Circuit revision: 7\nThe proposal was accepted."
        );
    }
}
