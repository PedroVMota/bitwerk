//! The chat panel and the visual diff, connected with the rest.
//!
//! The chat ([`crate::chat`]) knows nothing of the circuit, and the diff
//! ([`crate::diff_view`]) never changes it: both report what the user wants,
//! and it is carried out here. In the other direction, [`BitwerkApp::tell`]
//! passes on what happened.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bw_agent::{Answer, Profile};
use bw_control::Names;
use bw_core::{Circuit, ComponentId};
use bw_proto::{Command, ErrorInfo};

use super::workspace::{self, Workspace};
use super::{Access, Note, off_thread};
use crate::app::BitwerkApp;
use crate::chat::{
    self, Attention, ChangeCard, Chat, ChatAction, ChatConfig, ChatContext, Counts, Decision, PermissionRequest,
    ProposalCard, ProposalId, ProposalOutcome, RequestId, Status, TestCard, TestId,
};
use crate::diff_view::{After, Change, ChangeId, ChangePicture, DiffAction, DiffKind, Step};

/// Width of the panel until the user changes it, and its limits.
const WIDTH: f32 = 360.0;
const WIDTHS: std::ops::RangeInclusive<f32> = 300.0..=720.0;
/// How long parts that the AI mentions are marked.
const MENTIONED: Duration = Duration::from_secs(4);
/// While the pointer is over a link; it ends when it leaves.
const POINTED_AT: Duration = Duration::from_mins(10);
/// Cards whose pictures are kept.
const MAX_CARDS: usize = 200;

/// A change that has a card in the chat.
struct Carded {
    card: ChangeCard,
    picture: ChangePicture,
}

/// State of the panel, part of [`super::Control`].
#[derive(Default)]
pub(super) struct Panel {
    /// Made when the panel is first opened.
    chat: Option<Chat>,
    pub(super) open: bool,
    width: Option<f32>,
    /// Why the chats of this project cannot be used here.
    trouble: Option<String>,
    /// Chats of projects whose file is gone: perhaps the open one, moved.
    pub(super) lost: Vec<(String, PathBuf)>,
    cards: HashMap<chat::ChangeId, Carded>,
    /// Ids of `cards`, oldest first.
    order: std::collections::VecDeque<chat::ChangeId>,
    /// Number of cards so far.
    count: u64,
    /// The AI was working in the last pass.
    working: bool,
    /// The round that the user wants to see as it was.
    compared: Option<String>,
    /// The change that the user closed on the canvas.
    dismissed: Option<String>,
    /// Instead of the usual AI tools (tests).
    #[cfg(all(test, unix))]
    pub(super) tools: Option<Vec<Profile>>,
}

impl Panel {
    fn add_card(&mut self, id: chat::ChangeId, carded: Carded) {
        self.order.push_back(id.clone());
        self.cards.insert(id, carded);
        while self.order.len() > MAX_CARDS {
            if let Some(old) = self.order.pop_front() {
                self.cards.remove(&old);
            }
        }
    }

    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }
}

/// The pictures of the cards, for one frame.
struct Pictures<'a> {
    cards: &'a HashMap<chat::ChangeId, Carded>,
    style: bw_render::SymbolStyle,
    dark: bool,
}

impl chat::Pictures for Pictures<'_> {
    fn has(&mut self, change: &chat::ChangeId) -> bool {
        self.cards.get(change).is_some_and(|c| c.picture.is_visible())
    }

    fn paint(&mut self, painter: &egui::Painter, change: &chat::ChangeId, area: egui::Rect) {
        if let Some(c) = self.cards.get(change) {
            crate::diff_view::paint_change_thumb(painter, area, &c.picture, self.style, self.dark);
        }
    }
}

/// Id of the card of one batch: its round and its History step.
fn change_id(round: &str, state: crate::history::StateId) -> chat::ChangeId {
    chat::ChangeId(format!("{round}/{state}"))
}

/// The round that a card belongs to.
fn round_of(change: &chat::ChangeId) -> &str {
    change.0.rsplit_once('/').map_or(change.0.as_str(), |(round, _)| round)
}

/// Name of a proposal on the canvas and for its picture.
fn draft_id(number: u64) -> String {
    format!("draft-{number}")
}

fn proposal_id(number: u64) -> ProposalId {
    ProposalId(number.to_string())
}

fn counts(c: &bw_control::diff::Counts) -> Counts {
    Counts {
        added: c.added,
        removed: c.removed,
        changed: c.moved.saturating_add(c.changed),
        connected: c.connected,
        disconnected: c.disconnected,
    }
}

fn explained(e: &ErrorInfo) -> String {
    match e.line {
        Some(line) => format!("Line {line}: {}. Nothing was changed.", e.message),
        None => format!("{}. Nothing was changed.", e.message),
    }
}

/// A command as a line of the activity list; none if it has a card or a
/// message of its own.
fn activity(command: &Command) -> Option<String> {
    Some(match command {
        Command::Status => "Asked for the state of the project".into(),
        Command::Show(_) => "Looked at the circuit".into(),
        Command::Describe { target } => format!("Looked at {target}"),
        Command::Kinds { .. } | Command::Parts { .. } => "Looked up components".into(),
        Command::Selection => "Looked at the selection".into(),
        Command::Check => "Checked the circuit for mistakes".into(),
        Command::Events { .. } => "Asked what has changed".into(),
        Command::Undo => "Undo of its last step".into(),
        Command::DraftDiscard => "Dropped its proposal".into(),
        Command::Sim(action) => format!("Simulation: {action:?}").to_lowercase(),
        Command::Switch { target, on } => format!("Turned {target} {}", if *on { "on" } else { "off" }),
        Command::Read { targets } => format!("Read {}", targets.join(", ")),
        Command::File { action, .. } => format!("Asked for a file action: {action:?}").to_lowercase(),
        Command::Apply { title, .. } | Command::Propose { title, .. } => format!("Change: {title}"),
        Command::Table { .. } | Command::Bench { .. } => "Tested the circuit on a copy".into(),
        _ => return None,
    })
}

impl BitwerkApp {
    /// Passes something that happened on to the chat, if it belongs there.
    /// Called before the command is answered: the AI cannot end its turn
    /// before the chat knows what it did.
    pub(super) fn tell(&mut self, note: Note) {
        #[cfg(all(test, unix))]
        self.control.notes.push(note.clone());
        if let Some(mut chat) = self.control.panel.chat.take() {
            self.tell_chat(&mut chat, note);
            self.control.panel.chat = Some(chat);
        }
    }

    /// A line for the list of everything the AI did.
    pub(super) fn tell_activity(&mut self, command: &Command, external: bool) {
        if let (Some(chat), Some(text)) = (&mut self.control.panel.chat, activity(command)) {
            chat.activity(&if external { format!("From a terminal: {text}") } else { text }, true);
        }
    }

    #[allow(clippy::too_many_lines, reason = "one arm per kind of note")]
    fn tell_chat(&mut self, chat: &mut Chat, note: Note) {
        // Changes made from a terminal have no place in the conversation.
        let mine = |chat: &Chat, session: &str| chat.session() == Some(session);
        match note {
            Note::Said { session, text, show } if mine(chat, &session) => {
                chat.say(&text);
                if !show.is_empty() {
                    self.diff_view.highlight(&show, MENTIONED);
                }
            }
            Note::Progress { session, text } if mine(chat, &session) => chat.progress(&text),
            Note::Asked { session, text, options } if mine(chat, &session) => chat.ask(&text, &options),
            Note::Finished { session, text } if mine(chat, &session) => chat.done(&text),
            Note::Changed { session, round, state, title, counts: n, notes, raw } => {
                if !mine(chat, &session) {
                    return;
                }
                let id = change_id(&round, state);
                let before = self.history.parent_of(state).and_then(|p| self.history.circuit_of(p));
                let before = before.unwrap_or_else(|| Arc::clone(&self.circuit));
                let picture = self.diff_view.picture(&before, &self.circuit);
                let summary = notes.join("\n");
                let card = ChangeCard { id: id.clone(), title, status: Status::Done, counts: counts(&n), summary, raw };
                chat.circuit(card.clone());
                self.control.panel.add_card(id, Carded { card, picture });
            }
            Note::EditFailed { session, title, raw, error } if mine(chat, &session) => {
                let id = chat::ChangeId(format!("failed/{}", self.control.panel.next()));
                let summary = explained(&error);
                chat.circuit(ChangeCard { id, title, status: Status::Failed, counts: Counts::default(), summary, raw });
            }
            Note::TakenBack { session, step } if mine(chat, &session) => {
                let end = format!("/{step}");
                if let Some(c) = self.control.panel.cards.values_mut().find(|c| c.card.id.0.ends_with(&end)) {
                    c.card.status = Status::Failed;
                    c.card.summary = "The AI took this back.".into();
                    chat.circuit(c.card.clone());
                }
            }
            Note::Tested { session, title, passed, total, raw } if mine(chat, &session) => {
                let id = TestId(self.control.panel.next().to_string());
                let status = if passed < total { Status::Failed } else { Status::Done };
                chat.test(TestCard { id, title, status, passed, total, raw });
            }
            Note::TestFailed { session, title, error } if mine(chat, &session) => {
                let id = TestId(self.control.panel.next().to_string());
                chat.test(TestCard { id, title, status: Status::Failed, passed: 0, total: 0, raw: error.message });
            }
            Note::DraftChanged => self.tell_draft(chat),
            Note::DraftDropped { number } => {
                chat.proposal_settled(&proposal_id(number), ProposalOutcome::Withdrawn);
            }
            // The chat tells the AI, as the next message.
            Note::DraftAccepted { number } => chat.proposal_settled(&proposal_id(number), ProposalOutcome::Accepted),
            Note::DraftRejected { number } => chat.proposal_settled(&proposal_id(number), ProposalOutcome::Rejected),
            Note::DraftConflict { why } => {
                chat.error(&format!("The proposal no longer fits the circuit: {why}. Nothing was changed."));
            }
            Note::RoundKept { round } => chat.decided(&self.cards_of(&round), Decision::Kept),
            Note::RoundUndone { round } => chat.decided(&self.cards_of(&round), Decision::Undone),
            Note::FileAsked { id } => {
                let Some(f) = self.control.files.iter().find(|f| f.id == id) else { return };
                let path = f.path.as_ref().map(|p| p.display().to_string());
                let detail: Vec<String> = path.into_iter().chain(f.warnings.iter().cloned()).collect();
                let request = PermissionRequest {
                    id: RequestId(id.to_string()),
                    title: f.title.into(),
                    detail: detail.join("\n"),
                    in_chat: false,
                };
                chat.ask_permission(request);
            }
            Note::FileExpired { id } => chat.withdraw_permission(&RequestId(id.to_string())),
            _ => {}
        }
    }

    /// Shows or updates the card of the proposal once the AI is finished
    /// with it.
    fn tell_draft(&mut self, chat: &mut Chat) {
        let Some(d) = self.control.draft.as_ref().filter(|d| d.offered && chat.session() == Some(&d.session)) else {
            return;
        };
        let change = chat::ChangeId(draft_id(d.number));
        let picture = self.diff_view.picture(&d.base, &d.circuit);
        let (title, n) = (d.title.clone(), counts(&d.counts));
        let summary = d.conflict.as_ref().map_or_else(String::new, |why| format!("No longer fits the circuit: {why}"));
        chat.proposal(ProposalCard {
            id: proposal_id(d.number),
            title: title.clone(),
            counts: n,
            summary: summary.clone(),
            change: change.clone(),
            outcome: None,
        });
        let card =
            ChangeCard { id: change.clone(), title, status: Status::Done, counts: n, summary, raw: String::new() };
        self.control.panel.add_card(change, Carded { card, picture });
    }

    /// The cards of a round, also of steps that were taken back.
    fn cards_of(&self, round: &str) -> Vec<chat::ChangeId> {
        self.control.panel.order.iter().filter(|id| round_of(id) == round).cloned().collect()
    }

    // ---- opening and closing ---------------------------------------------

    /// Opens or closes the panel, as the menu and the toolbar do. With the
    /// keyboard, an open panel first gets the input.
    pub(crate) fn toggle_chat(&mut self, ctx: &egui::Context, by_key: bool) {
        let open = self.control.panel.open;
        if open && by_key && !ctx.egui_wants_keyboard_input() {
            if let Some(chat) = &mut self.control.panel.chat {
                chat.focus_input();
            }
            return;
        }
        self.show_chat(!open);
    }

    fn show_chat(&mut self, open: bool) {
        self.control.panel.open = open;
        if open {
            self.attach_chat();
            if let Some(chat) = &mut self.control.panel.chat {
                chat.focus_input();
            }
        }
        self.remember_panel();
    }

    /// The panel is open (for the toolbar).
    pub(crate) const fn chat_is_open(&self) -> bool {
        self.control.panel.open
    }

    /// Something waits for the user in the closed panel.
    pub(crate) fn chat_attention(&self) -> Option<Attention> {
        self.control.panel.chat.as_ref().filter(|_| !self.control.panel.open).and_then(Chat::attention)
    }

    /// An AI works, or waits for an answer of the user.
    pub(crate) fn ai_is_working(&self) -> bool {
        self.control.panel.chat.as_ref().is_some_and(Chat::is_busy)
    }

    fn make_chat(&self) -> Chat {
        let tools = Profile::builtin();
        #[cfg(debug_assertions)]
        let tools = tools.into_iter().chain([Profile::scripted(bw_agent::Script::demo())]).collect();
        #[cfg(all(test, unix))]
        let tools = self.control.panel.tools.clone().unwrap_or(tools);
        let settings_file = self.control.data.as_ref().map(|d| d.join("ai").join("chat.json"));
        Chat::new(&self.egui_ctx, ChatConfig { tools, settings_file })
    }

    /// Shows the chats of the open project in the panel, unless another
    /// window uses them.
    pub(super) fn attach_chat(&mut self) {
        if self.control.panel.chat.is_none() {
            self.control.panel.chat = Some(self.make_chat());
        }
        if self.control.workspace.is_some() && self.control.panel.trouble.is_none() && self.control.chat_attached {
            return;
        }
        match self.claim_workspace() {
            Ok(()) => {
                let workspace = self.control.workspace.as_ref();
                let place = workspace.map(|w| (w.id.clone(), w.folder().map(|f| f.join("chats"))));
                if let (Some(chat), Some((id, chats))) = (&mut self.control.panel.chat, place) {
                    chat.open_workspace(&id, chats.as_deref());
                }
                (self.control.panel.trouble, self.control.chat_attached) = (None, true);
                self.look_for_lost_chats();
                // Cards for questions that came before the chat was there.
                let waiting: Vec<u64> = self.control.files.iter().map(|f| f.id).collect();
                for id in waiting {
                    self.tell(Note::FileAsked { id });
                }
            }
            Err(e) => self.control.panel.trouble = Some(e),
        }
    }

    /// Looks for chats that may belong to a project file that was moved.
    fn look_for_lost_chats(&mut self) {
        let fresh = self.control.workspace.as_ref().is_some_and(|w| w.fresh && w.record.path.is_some());
        let (Some(projects), post) = (self.control.projects(), self.postbox()) else { return };
        off_thread(move || {
            workspace::tidy(&projects);
            if fresh {
                let lost = workspace::moved(&projects);
                post(Box::new(move |app| app.control.panel.lost = lost));
            }
        });
    }

    /// Goes on with the chats of a project that is now at another place.
    pub(super) fn adopt_chats(&mut self, id: &str) {
        let Some(projects) = self.control.projects().filter(|_| self.control.sessions.is_empty()) else { return };
        self.leave_chat();
        if let Some(empty) = self.control.workspace.take() {
            empty.discard();
        }
        match Workspace::adopt(&projects, id, self.path.as_deref()) {
            Ok(w) => self.control.workspace = Some(w),
            Err(e) => self.status = e.to_string(),
        }
        self.name_workspace();
        self.attach_chat();
    }

    /// Above the chat of a project without chats, if there are some whose
    /// project file is gone.
    fn lost_chats(&mut self, ui: &mut egui::Ui) {
        if self.control.panel.lost.is_empty() || !self.control.sessions.is_empty() {
            return;
        }
        let (mut found, mut hide) = (None, false);
        egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.menu_button("Find previous chats…", |ui| {
                    ui.weak("Was this project at another place before?");
                    for (id, path) in &self.control.panel.lost {
                        if ui.button(path.display().to_string()).clicked() {
                            found = Some(id.clone());
                        }
                    }
                });
                hide = ui.small_button("Hide").clicked();
            });
        });
        if let Some(id) = found {
            self.adopt_chats(&id);
        } else if hide {
            self.control.panel.lost.clear();
        }
    }

    /// Another project is open now: the panel follows what is remembered
    /// about it.
    pub(super) fn enter_chat(&mut self) {
        let known = self.control.projects().zip(self.path.as_ref());
        if let Some(record) = known.and_then(|(projects, path)| workspace::remembered(&projects, path)) {
            self.control.panel.open = record.chat_open;
            self.control.panel.width = record.chat_width.or(self.control.panel.width);
            self.control.default_access = record.access;
        }
        if self.control.panel.open {
            self.attach_chat();
        }
    }

    /// The project closes: ends the AI, writes the chat and forgets it.
    pub(super) fn leave_chat(&mut self) {
        self.control.chat_attached = false;
        let panel = &mut self.control.panel;
        if let Some(chat) = &mut panel.chat {
            chat.close();
            chat.open_workspace("", None);
            // Only about the session that has ended.
            drop(chat.update(0));
        }
        panel.lost.clear();
        panel.cards.clear();
        panel.order.clear();
        (panel.compared, panel.dismissed, panel.trouble, panel.working) = (None, None, None, false);
    }

    fn remember_panel(&mut self) {
        let panel = &self.control.panel;
        let (open, width) = (panel.open, panel.width);
        if let Some(w) = &mut self.control.workspace
            && (w.record.chat_open, w.record.chat_width) != (open, width)
        {
            (w.record.chat_open, w.record.chat_width) = (open, width);
            if let Err(e) = w.store() {
                tracing::warn!("the chat panel was not remembered: {e}");
            }
        }
    }

    // ---- every pass ------------------------------------------------------

    /// Reads what the AI reports and does what the chat asks for.
    pub(super) fn chat_tick(&mut self) {
        let rev = self.journal.rev();
        let Some(chat) = &mut self.control.panel.chat else { return };
        let actions = chat.update(rev);
        let (busy, session) = (chat.is_busy(), chat.session().map(str::to_owned));
        self.carry_out(actions);
        if std::mem::replace(&mut self.control.panel.working, busy) != busy {
            self.control.diff_wanted = true;
        }
        if let Some(session) = session.filter(|_| !busy) {
            self.offer_draft(&session);
        }
    }

    fn carry_out(&mut self, actions: Vec<ChatAction>) {
        for action in actions {
            match action {
                ChatAction::Start { resume } => self.start_ai(resume),
                ChatAction::SessionEnded { session } => self.end_session(&session),
                ChatAction::RequestStarted { request, .. } => {
                    let session = self.control.panel.chat.as_ref().and_then(Chat::session).map(str::to_owned);
                    if let Some(session) = session {
                        self.control.begin_request(&session, request);
                    }
                    self.settle_rounds();
                    (self.control.panel.compared, self.control.panel.dismissed) = (None, None);
                }
                ChatAction::Highlight(name) => {
                    let id = name.and_then(|n| self.named(&n));
                    self.diff_view.highlight(id.as_slice(), POINTED_AT);
                }
                ChatAction::GoTo(name) => self.go_to_named(&name),
                ChatAction::Keep(changes) => self.decide(&changes, Self::keep_round, Decision::Kept),
                ChatAction::Undo(changes) => {
                    if let Some(round) = changes.first().map(|c| round_of(c).to_owned()) {
                        if self.control.round(&round).is_some() {
                            self.undo_round(&round);
                        } else {
                            self.status = "These changes are too old to undo at once; use the History".into();
                        }
                    }
                }
                ChatAction::Compare(changes) => self.compare(&changes),
                ChatAction::AcceptProposal(id) => {
                    if self.is_open_proposal(&id) {
                        self.accept_draft();
                    }
                }
                ChatAction::RejectProposal(id) => {
                    if self.is_open_proposal(&id) {
                        self.reject_draft();
                    }
                }
                ChatAction::SetAccess(access) => self.set_access(match access {
                    chat::Access::ViewOnly => Access::View,
                    chat::Access::ReviewFirst => Access::Review,
                    chat::Access::Edit => Access::Edit,
                }),
                ChatAction::SetPaused(paused) => self.control.paused = paused,
                ChatAction::Permission { request, answer } => {
                    if let Ok(id) = request.0.parse() {
                        self.answer_file(id, answer != Answer::Deny);
                    }
                }
                ChatAction::ChooseProgram => {
                    let dialog = || rfd::FileDialog::new().set_title("Choose the AI program").pick_file();
                    let program = self.control.while_blocked(dialog);
                    if let (Some(program), Some(chat)) = (program, &mut self.control.panel.chat) {
                        chat.set_program(&program);
                    }
                }
            }
        }
    }

    fn start_ai(&mut self, resume: Option<String>) {
        let Some(chat) = &self.control.panel.chat else { return };
        let (name, hooks) = (chat.tool_name().to_owned(), chat.hook_port());
        let options = self.new_session(&name, hooks, resume);
        let Some(chat) = &mut self.control.panel.chat else { return };
        match options {
            Ok(options) => chat.start(options),
            Err(why) => chat.cannot_start(&why),
        }
    }

    fn is_open_proposal(&self, id: &ProposalId) -> bool {
        self.control.draft.as_ref().is_some_and(|d| proposal_id(d.number) == *id)
    }

    /// Decides about the round of these cards, if it is still known.
    fn decide(&mut self, changes: &[chat::ChangeId], act: impl Fn(&mut Self, &str), else_: Decision) {
        let Some(round) = changes.first().map(|c| round_of(c).to_owned()) else { return };
        if self.control.round(&round).is_some() {
            act(self, &round);
        } else if let Some(chat) = &mut self.control.panel.chat {
            chat.decided(changes, else_);
        }
    }

    /// The component that a message calls `name`: in the main circuit, or
    /// else in the proposal.
    fn named(&self, name: &str) -> Option<ComponentId> {
        let find = |c: &Circuit| {
            let number = || name.strip_prefix('#').and_then(|n| n.parse().ok()).map(ComponentId);
            c.find_label(name).or_else(number).filter(|id| c.component(*id).is_some())
        };
        find(&self.circuit).or_else(|| self.control.draft.as_ref().and_then(|d| find(&d.circuit)))
    }

    fn go_to_named(&mut self, name: &str) {
        let Some(id) = self.named(name) else {
            self.status = format!("There is no component {name} any more");
            return;
        };
        if self.circuit.component(id).is_some() {
            self.go_to_depth(0);
            self.clear_selection();
            self.selection = Some(id);
        }
        self.diff_view.go_to(id);
    }

    // ---- the visual diff -------------------------------------------------

    fn compare(&mut self, changes: &[chat::ChangeId]) {
        let Some(first) = changes.first() else { return };
        self.control.panel.dismissed = None;
        let round = round_of(first).to_owned();
        if self.control.draft.as_ref().is_some_and(|d| draft_id(d.number) == round) {
            self.control.panel.compared = None;
        } else if self.control.round(&round).is_some() {
            self.control.panel.compared = Some(round);
        } else {
            self.status = "These changes are too old to compare; use the History".into();
        }
        self.control.diff_wanted = true;
    }

    /// What the canvas should show: the proposal, what the user wants to
    /// compare, or the newest changes of the AI.
    fn wanted_change(&self) -> Option<Change> {
        let panel = &self.control.panel;
        let shown = |id: &str| panel.dismissed.as_deref() != Some(id);
        if let Some(d) = &self.control.draft
            && panel.compared.is_none()
            && shown(&draft_id(d.number))
        {
            return Some(Change {
                id: ChangeId(draft_id(d.number).into()),
                title: d.title.clone(),
                kind: DiffKind::Proposal,
                before: Arc::clone(&d.base),
                after: After::Snapshot(Arc::clone(&d.circuit)),
                steps: d.steps().map(|(title, after)| Step { title: title.into(), after }).collect(),
                working: !d.offered,
            });
        }
        let compared = panel.compared.as_ref().and_then(|id| self.control.round(id));
        let r = compared.or_else(|| self.control.open_round().filter(|r| shown(&r.id)))?;
        // Later work of the user is not marked as if it were the AI's.
        let moved_on = self.changed_since(r) || !self.control.is_newest(&r.id);
        if moved_on && compared.is_none() {
            return None;
        }
        let states = r.steps.iter().map(|s| Some((self.history.label_of(*s)?, self.history.circuit_of(*s)?)));
        let steps: Option<Vec<Step>> =
            states.map(|s| s.map(|(title, after)| Step { title: title.into(), after })).collect();
        let (before, whole) = match compared {
            Some(_) => (&r.before, true),
            None => (&r.marked_from, Arc::ptr_eq(&r.before, &r.marked_from)),
        };
        Some(Change {
            id: ChangeId(r.id.as_str().into()),
            title: steps
                .as_ref()
                .and_then(|s| s.last())
                .map_or_else(|| "Changes of the AI".into(), |s| s.title.clone()),
            kind: DiffKind::Applied,
            before: Arc::clone(before),
            after: if moved_on { After::Snapshot(Arc::clone(&r.after)) } else { After::Live },
            steps: steps.filter(|_| whole).unwrap_or_default(),
            working: self.ai_is_working() && self.control.is_newest(&r.id),
        })
    }

    /// Carries out the buttons of the compare bar and brings the canvas up
    /// to date.
    pub(super) fn diff_tick(&mut self) {
        if self.control.draft.is_none() && self.control.round_count() == 0 && !self.control.diff_wanted {
            return;
        }
        for action in self.diff_view.take_actions() {
            self.control.diff_wanted = true;
            match action {
                DiffAction::Keep(id) => {
                    self.control.panel.compared = None;
                    self.keep_round(&id.0);
                }
                DiffAction::Undo(id) => {
                    self.control.panel.compared = None;
                    self.undo_round(&id.0);
                }
                DiffAction::Accept(_) => self.accept_draft(),
                DiffAction::Reject(_) => self.reject_draft(),
                DiffAction::AskForChanges(_) => self.ask_for_changes(),
                DiffAction::Closed(id) => {
                    self.control.panel.compared = None;
                    self.control.panel.dismissed = Some(id.0.to_string());
                }
            }
        }
        // The user went on working: the marks of the AI go.
        let outdated = self.control.open_round().is_some_and(|r| {
            let shown = self.diff_view.showing().is_some_and(|id| *id.0 == *r.id);
            shown && self.control.panel.compared.is_none() && self.changed_since(r)
        });
        if std::mem::take(&mut self.control.diff_wanted) || outdated {
            match self.wanted_change() {
                Some(change) => self.diff_view.show(change),
                None if self.diff_view.showing().is_some() => self.diff_view.close(),
                None => {}
            }
        }
    }

    /// The user wants another version of the proposal and writes what.
    fn ask_for_changes(&mut self) {
        let chat = self.control.panel.chat.as_ref().and_then(Chat::session);
        let Some(d) = self.control.draft.as_ref().filter(|d| chat == Some(&d.session)) else {
            self.status = "This proposal was not made in the chat: accept or reject it".into();
            return;
        };
        let id = proposal_id(d.number);
        self.show_chat(true);
        if let Some(chat) = &mut self.control.panel.chat {
            chat.ask_for_changes(&id);
        }
    }

    // ---- drawing ---------------------------------------------------------

    /// The panel at the right edge of the window.
    pub(crate) fn chat_panel(&mut self, ui: &mut egui::Ui) {
        if !self.control.panel.open {
            return;
        }
        let width = self.control.panel.width.unwrap_or(WIDTH).clamp(*WIDTHS.start(), *WIDTHS.end());
        let panel = egui::Panel::right("chat").resizable(true).default_size(width).size_range(WIDTHS);
        let frame = egui::Frame::side_top_panel(ui.style()).inner_margin(0.0);
        let shown = panel.frame(frame).show(ui, |ui| {
            if let Some(why) = self.control.panel.trouble.clone() {
                return self.chat_trouble(ui, &why);
            }
            self.lost_chats(ui);
            let Some(mut chat) = self.control.panel.chat.take() else { return };
            let actions = self.draw_chat(&mut chat, ui);
            self.control.panel.chat = Some(chat);
            self.carry_out(actions);
        });
        let width = shown.response.rect.width().round();
        if !ui.input(|i| i.pointer.any_down()) && self.control.panel.width != Some(width) {
            self.control.panel.width = Some(width);
            self.remember_panel();
        }
    }

    fn draw_chat(&self, chat: &mut Chat, ui: &mut egui::Ui) -> Vec<ChatAction> {
        let names = Names::inside(self.shown(), self.circuit.macros());
        let inside = self.current_def().and_then(|id| self.circuit.macros().def(id)).map(|d| d.name.clone());
        let selection: Vec<String> = self
            .selected_ids()
            .iter()
            .take(50)
            .map(|id| match &inside {
                Some(name) => format!("{} inside the macro {name}", names.of(*id)),
                None => names.of(*id),
            })
            .collect();
        let has_label = |name: &str| self.named(name).is_some();
        let mut pictures =
            Pictures { cards: &self.control.panel.cards, style: self.style, dark: ui.visuals().dark_mode };
        let access = match self.control.access() {
            Access::View => chat::Access::ViewOnly,
            Access::Review => chat::Access::ReviewFirst,
            Access::Edit => chat::Access::Edit,
        };
        let mut cx = ChatContext {
            project: &self.name,
            selection: &selection,
            access,
            paused: self.control.paused,
            has_label: &has_label,
            colors: None,
            pictures: &mut pictures,
        };
        chat.show(ui, &mut cx)
    }

    /// Instead of the chat when it cannot be used.
    fn chat_trouble(&mut self, ui: &mut egui::Ui, why: &str) {
        egui::Frame::new().inner_margin(18.0).show(ui, |ui| {
            ui.heading("Chat");
            ui.label(why);
            ui.add_space(6.0);
            if ui.button("Try again").clicked() {
                self.attach_chat();
            }
        });
    }

    /// Asks how to undo the AI's changes when the user has changed something
    /// too.
    pub(crate) fn undo_choice_window(&mut self, ctx: &egui::Context) {
        /// Changes of the user that are listed.
        const MAX_LISTED: usize = 5;
        let Some(choice) = &self.control.undo_choice else { return };
        let (mut only, mut all, mut cancel) = (false, false, false);
        let running = self.sim.snapshot().state != bw_sim::RunState::Stopped;
        egui::Window::new("Undo the changes of the AI")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.label("The circuit has also changed in other ways since then:");
                for text in choice.changes.iter().take(MAX_LISTED) {
                    ui.weak(format!("• {text}"));
                }
                if choice.changes.len() > MAX_LISTED {
                    ui.weak(format!("and {} more", choice.changes.len() - MAX_LISTED));
                }
                ui.add_space(4.0);
                if let Some(why) = &choice.refused {
                    ui.colored_label(ui.visuals().warn_fg_color, why);
                }
                ui.weak(
                    "If you go back to before the request, these changes go too. They stay in the History as another branch.",
                );
                if running {
                    ui.weak("The simulation starts again: flip-flops are reset.");
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let possible = choice.refused.is_none() && !choice.working;
                    only = ui.add_enabled(possible, egui::Button::new("Undo only the AI's changes")).clicked();
                    all = ui.add_enabled(!choice.working, egui::Button::new("Go back to before the request")).clicked();
                    cancel = ui.button("Cancel").clicked();
                    if choice.working {
                        ui.spinner();
                    }
                });
            });
        let round = choice.round.clone();
        if only {
            self.undo_only_ai(&round);
        } else if all {
            self.return_before_round(&round);
        } else if cancel {
            self.control.undo_choice = None;
        }
    }
}
