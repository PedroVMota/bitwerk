//! The chat with the AI.
//!
//! [`Chat`] owns the AI session (only through [`bw_agent::AgentBackend`]),
//! the conversation, the messages waiting to be sent and everything the
//! panel remembers. It knows nothing about the application: each frame it
//! gets a [`ChatContext`], and it answers with [`ChatAction`]s.
//!
//! - [`model`] is the conversation and [`queue`] the waiting messages, both
//!   without a window;
//! - [`session`] talks to the AI and decides what its events mean;
//! - [`store`] saves chats and settings on a thread of its own;
//! - [`panels`] draws the panel, with [`list`], [`cards`], [`rich`] (text),
//!   [`markdown`], [`composer`] (input) and [`look`] (colors and icons);
//! - [`demo`] opens the chat alone, with a scripted AI.
//!
//! Every frame, also while the panel or the window is hidden, call
//! [`Chat::update`]; while it is visible, also [`Chat::show`]. Before the
//! application ends, call [`Chat::close`] and then
//! [`bw_agent::finish_closing`].

mod cards;
mod composer;
pub mod demo;
mod list;
mod look;
mod markdown;
mod model;
mod panels;
mod queue;
mod rich;
mod session;
mod store;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bw_agent::{AgentState, Answer, HookPort, Profile, TerminalUse};

pub use look::ChatColors;
pub use model::{
    ChangeCard, ChangeId, Counts, Decision, ProposalCard, ProposalId, ProposalOutcome, RequestId, Status, TestCard,
    TestId,
};

use crate::term_view::TermView;
use cards::{Click, Seen};
use composer::Composer;
use list::List;
use model::{Conversation, Item, Level, Offer, Verdict, clean, expose};
use queue::Queue;
use session::Agent;
use store::{ChatSettings, Header, Store, Summary};

/// Most lines of the activity list.
const MAX_ACTIVITY: usize = 500;

/// What the AI may do in this workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Access {
    ViewOnly,
    ReviewFirst,
    #[default]
    Edit,
}

impl Access {
    pub const ALL: [Self; 3] = [Self::ViewOnly, Self::ReviewFirst, Self::Edit];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ViewOnly => "View only",
            Self::ReviewFirst => "Review first",
            Self::Edit => "Edit",
        }
    }

    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            Self::ViewOnly => "The AI can look and test, but not change anything.",
            Self::ReviewFirst => "Every change is a proposal until you accept it.",
            Self::Edit => "Changes apply at once. You can keep or undo them.",
        }
    }
}

/// Draws the pictures of changes inside cards. The chat only knows the id.
pub trait Pictures {
    /// Is there a picture? Without one, the card has no empty space.
    fn has(&mut self, change: &ChangeId) -> bool;

    /// Draws it into `area`. `painter` is already clipped and carries the
    /// opacity of the card.
    fn paint(&mut self, painter: &egui::Painter, change: &ChangeId, area: egui::Rect);
}

/// What the panel needs to know about the open circuit, for one frame.
pub struct ChatContext<'a> {
    /// Name of the project, as the user knows it.
    pub project: &'a str,
    /// Labels, or numbers such as `#42`, of the selected components.
    pub selection: &'a [String],
    pub access: Access,
    /// The user paused all changes by the AI.
    pub paused: bool,
    /// Does the open circuit have this component (`U1` or `#42`)?
    pub has_label: &'a dyn Fn(&str) -> bool,
    /// `None` uses the chat's own colors.
    pub colors: Option<ChatColors>,
    pub pictures: &'a mut dyn Pictures,
}

/// What the application must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatAction {
    /// Start an AI session: choose a session id, register it and
    /// [`Chat::hook_port`] with the server, then call [`Chat::start`].
    Start {
        /// For [`bw_agent::StartOptions::resume`].
        resume: Option<String>,
    },
    /// This session id is no longer valid; refuse its commands.
    SessionEnded {
        session: String,
    },
    /// A message of the user goes to the AI. Changes from now on belong to
    /// this request; undecided changes of earlier ones are kept.
    RequestStarted {
        request: String,
        text: String,
    },
    /// The pointer is over a component link, or left it.
    Highlight(Option<String>),
    /// Show and select this component.
    GoTo(String),
    /// The changes of one request, oldest first. Confirm with
    /// [`Chat::decided`]; until then, the buttons stay.
    Keep(Vec<ChangeId>),
    Undo(Vec<ChangeId>),
    Compare(Vec<ChangeId>),
    /// Confirm both with [`Chat::proposal_settled`].
    AcceptProposal(ProposalId),
    RejectProposal(ProposalId),
    SetAccess(Access),
    SetPaused(bool),
    /// The answer to [`Chat::ask_permission`].
    Permission {
        request: RequestId,
        answer: Answer,
    },
    /// Let the user choose a program file, then call [`Chat::set_program`].
    ChooseProgram,
}

/// How the chat is set up when the application starts.
pub struct ChatConfig {
    /// The AI tools to offer, such as [`Profile::builtin`].
    pub tools: Vec<Profile>,
    /// Where the chat keeps the user's choices, shared by all workspaces.
    pub settings_file: Option<PathBuf>,
}

/// Something that bitwerk itself needs the user's permission for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub id: RequestId,
    /// What would happen, such as `Save the project`.
    pub title: String,
    /// Exactly what it affects, such as the path of the file.
    pub detail: String,
    /// Offer **Allow in this chat** too.
    pub in_chat: bool,
}

/// Why the user should look at a closed panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attention {
    /// New messages.
    News,
    /// The AI asked something, or could not go on.
    Question,
    /// The AI is blocked until the user answers.
    Permission,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    Talk,
    /// `auto`: opened by bitwerk, and closed by itself when solved.
    Terminal {
        reason: String,
        auto: bool,
    },
    Chats,
    Activity,
    Setup,
}

/// An open question about permission.
#[derive(Debug)]
struct Permission {
    from: Asker,
    title: String,
    detail: String,
    explanation: String,
    in_chat: bool,
    /// When it appeared on the screen.
    born: Option<f64>,
    answer: Option<Answer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Asker {
    Ai(bw_agent::ApprovalId),
    Bitwerk(RequestId),
}

/// One line of the activity list.
#[derive(Debug)]
struct Activity {
    at: u64,
    text: String,
    good: bool,
}

/// A chat that is being renamed or deleted in the list.
#[derive(Debug, PartialEq, Eq)]
enum ListEdit {
    Rename { id: String, title: String, focus: bool },
    Delete { id: String },
}

/// The chat of one window.
#[allow(clippy::struct_excessive_bools, reason = "independent flags")]
pub struct Chat {
    ctx: egui::Context,
    tools: Vec<Profile>,
    settings: ChatSettings,
    settings_file: Option<PathBuf>,

    /// Id of the open workspace.
    workspace: String,
    store: Option<Store>,
    /// Describes this chat; `None` until the first message.
    header: Option<Arc<Header>>,
    /// Continues the AI's side of this chat.
    resume: Option<String>,
    conversation: Conversation,
    queue: Queue,
    permissions: Vec<Permission>,
    activity: VecDeque<Activity>,

    agent: Option<Agent>,
    /// The application was asked to start a session.
    starting: bool,
    /// The tool was not found, or is too old.
    unusable: Option<bw_agent::FailureReason>,
    /// The notice about removed variables was shown.
    told_variables: bool,
    /// Revision of the circuit, for the AI.
    revision: u64,
    actions: Vec<ChatAction>,

    view: View,
    /// The tool selected on the first-use screen.
    chosen: usize,
    composer: Composer,
    list: List,
    seen: HashMap<u64, Seen>,
    /// Entries the user has had on the screen.
    read: usize,
    hovered: Option<String>,
    term: TermView,
    focus_terminal: bool,
    chats: Option<Vec<Summary>>,
    list_edit: Option<ListEdit>,
    /// The panel was drawn since the last update.
    drawn: bool,
}

impl Chat {
    #[must_use]
    pub fn new(ctx: &egui::Context, config: ChatConfig) -> Self {
        let settings = config.settings_file.as_deref().map(ChatSettings::read).unwrap_or_default();
        let mut chat = Self {
            ctx: ctx.clone(),
            tools: config.tools,
            settings,
            settings_file: config.settings_file,
            workspace: String::new(),
            store: None,
            header: None,
            resume: None,
            conversation: Conversation::default(),
            queue: Queue::default(),
            permissions: Vec::new(),
            activity: VecDeque::new(),
            agent: None,
            starting: false,
            unusable: None,
            told_variables: false,
            revision: 0,
            actions: Vec::new(),
            view: View::Talk,
            chosen: 0,
            composer: Composer::default(),
            list: List::default(),
            seen: HashMap::new(),
            read: 0,
            hovered: None,
            term: TermView::default(),
            focus_terminal: false,
            chats: None,
            list_edit: None,
            drawn: false,
        };
        let known = chat.settings.tool.as_ref().and_then(|id| chat.tools.iter().position(|t| t.id == *id));
        chat.chosen = known.unwrap_or(0);
        if known.is_none() || !chat.settings.notice_seen {
            chat.view = View::Setup;
        }
        chat
    }

    /// Switches to another workspace: ends the AI session and shows an empty
    /// chat. `chats` is the folder for the chats of this workspace alone;
    /// without it, nothing is saved.
    pub fn open_workspace(&mut self, id: &str, chats: Option<&Path>) {
        self.leave_chat();
        self.workspace = id.into();
        self.activity.clear();
        self.store = chats.and_then(|dir| {
            let ctx = self.ctx.clone();
            let opened = Store::new(dir.to_owned(), move || ctx.request_repaint());
            opened.inspect_err(|e| tracing::warn!("chats are not saved: {e}")).ok()
        });
        self.chats = None;
        if let Some(store) = &self.store {
            store.list();
        }
        if self.view != View::Setup {
            self.view = View::Talk;
        }
    }

    // ---- the AI session --------------------------------------------------

    /// Entry for `bwerk hook` events, for the server. It is there from
    /// [`ChatAction::Start`] on and changes with every new session.
    #[must_use]
    pub fn hook_port(&self) -> Option<HookPort> {
        self.agent.as_ref().map(Agent::hooks)
    }

    /// Id of the running session. Pass on messages and cards only from this
    /// one.
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        self.agent.as_ref().and_then(Agent::session)
    }

    /// Name of the AI tool, such as `Claude Code`.
    #[must_use]
    pub fn tool_name(&self) -> &str {
        self.tools.get(self.chosen).map_or("AI", |tool| tool.name.as_str())
    }

    #[must_use]
    pub fn state(&self) -> AgentState {
        self.agent.as_ref().map_or(AgentState::Closed, |agent| agent.state)
    }

    /// Would closing the project now interrupt the AI?
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.state().is_busy()
    }

    /// Why the user should open the panel; `None` when there is nothing new.
    #[must_use]
    pub fn attention(&self) -> Option<Attention> {
        if !self.permissions.is_empty() {
            return Some(Attention::Permission);
        }
        let state = self.state();
        let stuck = matches!(state, AgentState::NeedsSetup | AgentState::NeedsLogin | AgentState::LimitReached);
        let new = self.conversation.entries().get(self.read..).unwrap_or_default();
        let question = |item: &Item| {
            matches!(item, Item::Ask { answer: None, .. } | Item::Proposal(_))
                || matches!(item, Item::Notice { level, .. } if *level != Level::Info)
        };
        if stuck || new.iter().any(|e| question(&e.item)) {
            Some(Attention::Question)
        } else if new.iter().any(|e| matches!(e.item, Item::Ai { .. })) {
            Some(Attention::News)
        } else {
            None
        }
    }

    /// Reads events and sends waiting messages. Call it every frame, also
    /// while nothing is visible. `revision` is the circuit's.
    pub fn update(&mut self, revision: u64) -> Vec<ChatAction> {
        self.revision = revision;
        self.poll();
        if !std::mem::take(&mut self.drawn) {
            self.show_terminal(false);
        }
        std::mem::take(&mut self.actions)
    }

    /// Ends the session and waits a moment for the files. Call it before the
    /// application ends.
    pub fn close(&mut self) {
        self.end_agent();
        self.save();
        if let Some(store) = self.store.take() {
            store.flush(Duration::from_secs(2));
        }
    }

    /// The user chose this file for the selected AI tool.
    pub fn set_program(&mut self, program: &Path) {
        if let Some(tool) = self.tools.get(self.chosen) {
            self.settings.programs.insert(tool.id.clone(), program.to_owned());
            self.unusable = None;
            self.save_settings();
        }
    }

    /// Puts the keyboard into the input box.
    pub fn focus_input(&mut self) {
        if !matches!(self.view, View::Setup | View::Terminal { .. }) {
            self.view = View::Talk;
            self.composer.focus = true;
        }
    }

    // ---- from the server -------------------------------------------------
    //
    // Reply to a command only after passing it on: the AI then cannot end
    // its turn before the chat knows what it said.

    /// `bwerk say`.
    pub fn say(&mut self, text: &str) {
        self.feed(|chat| chat.say(text));
    }

    /// `bwerk progress`.
    pub fn progress(&mut self, text: &str) {
        let text = clean(text.trim(), 200).replace('\n', " ");
        self.feed(|chat| chat.progress = (!text.is_empty()).then_some(text));
    }

    /// `bwerk ask`.
    pub fn ask(&mut self, text: &str, options: &[String]) {
        self.feed(|chat| chat.ask(text, options));
    }

    /// `bwerk done`.
    pub fn done(&mut self, text: &str) {
        self.feed(|chat| chat.done(text));
    }

    /// Adds the card of a change, or updates the one with the same id.
    pub fn circuit(&mut self, card: ChangeCard) {
        self.feed(|chat| chat.circuit(card));
    }

    /// Adds the card of a test, or updates the one with the same id.
    pub fn test(&mut self, card: TestCard) {
        self.feed(|chat| chat.test(card));
    }

    /// Adds the card of a proposal, or updates the one with the same id.
    pub fn proposal(&mut self, card: ProposalCard) {
        self.feed(|chat| chat.proposal(card));
    }

    /// A problem in bitwerk's own words.
    pub fn error(&mut self, text: &str) {
        self.feed(|chat| chat.notice(Level::Error, text, "", Offer::Nothing));
    }

    /// One line for the activity list, such as `Looked at the circuit`.
    pub fn activity(&mut self, text: &str, good: bool) {
        if self.activity.len() >= MAX_ACTIVITY {
            self.activity.pop_front();
        }
        self.activity.push_back(Activity { at: model::now(), text: clean(text, 300), good });
    }

    /// Asks the user, until [`ChatAction::Permission`] or
    /// [`Self::withdraw_permission`].
    pub fn ask_permission(&mut self, request: PermissionRequest) {
        self.permissions.push(Permission {
            from: Asker::Bitwerk(request.id),
            title: expose(&request.title),
            detail: expose(&request.detail),
            explanation: String::new(),
            in_chat: request.in_chat,
            born: None,
            answer: None,
        });
        self.ctx.request_repaint();
    }

    /// The question is no longer open, for example after a time limit.
    pub fn withdraw_permission(&mut self, request: &RequestId) {
        self.settle_permission(&Asker::Bitwerk(request.clone()), Verdict::TimedOut);
    }

    /// What became of changes, whoever decided it.
    pub fn decided(&mut self, changes: &[ChangeId], decision: Decision) {
        self.conversation.settle(|open| open.iter().any(|id| changes.contains(id)), decision);
        self.ctx.request_repaint();
    }

    /// What became of a proposal. The AI learns it as the next message.
    pub fn proposal_settled(&mut self, proposal: &ProposalId, outcome: ProposalOutcome) {
        let Some(title) = self.conversation.proposal_settled(proposal, outcome) else { return };
        let text = match outcome {
            ProposalOutcome::Accepted => format!("I accepted the proposal “{title}”."),
            ProposalOutcome::Rejected => format!("I rejected the proposal “{title}”."),
            ProposalOutcome::Withdrawn => return,
        };
        self.submit(text, Vec::new(), None);
    }

    /// The user wants another version of a proposal: the next message is
    /// about it.
    pub fn ask_for_changes(&mut self, proposal: &ProposalId) {
        self.view = View::Talk;
        self.clicked(Click::Discuss(proposal.clone()));
    }

    /// Passes something on from the AI, in the right order with its events.
    fn feed(&mut self, add: impl FnOnce(&mut Conversation)) {
        self.poll_agent();
        add(&mut self.conversation);
        self.ctx.request_repaint();
    }

    // ---- settings --------------------------------------------------------

    fn save_settings(&self) {
        let Some(file) = self.settings_file.clone() else { return };
        let content = self.settings.to_json();
        match &self.store {
            Some(store) => store.settings(file, content),
            None => store::save_now(&file, &content),
        }
    }

    /// The selected tool, with the program the user chose for it.
    fn tool(&self) -> Option<Profile> {
        let mut tool = self.tools.get(self.chosen)?.clone();
        if let Some(program) = self.settings.programs.get(&tool.id) {
            match &mut tool.tool {
                bw_agent::Tool::Claude(settings) => settings.program = Some(program.clone()),
                bw_agent::Tool::Custom(custom) => custom.program.clone_from(program),
                bw_agent::Tool::Scripted(_) => {}
            }
        }
        Some(tool)
    }

    fn terminal_use(&self) -> TerminalUse {
        self.agent.as_ref().map_or(TerminalUse::None, |agent| agent.capabilities().terminal)
    }
}
