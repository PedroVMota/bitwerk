//! Talks to the AI: starts it, sends messages when it is ready and turns its
//! events into something to show.

use std::collections::HashMap;
use std::sync::Arc;

use bw_agent::{
    AgentBackend, AgentError, AgentEvent, AgentState, Answer, ApprovalOutcome, Capabilities, FailureReason, HookPort,
    MessageId, StartOptions, TerminalUse, UserMessage,
};

use super::cards::Seen;
use super::model::{Conversation, Delivery, Item, Level, Offer, Verdict, expose, offer_for, short_title};
use super::queue::{Hold, Queued};
use super::store::{Header, News};
use super::{Asker, Chat, ChatAction, Permission, View};

/// One AI session.
pub struct Agent {
    backend: Box<dyn AgentBackend>,
    /// As far as its events were read.
    pub state: AgentState,
    session: Option<String>,
    /// Messages that are not confirmed yet, and their entries.
    sent: HashMap<MessageId, u64>,
    /// A failure was reported, so the end of the program needs no notice.
    explained: bool,
    terminal_shown: bool,
}

impl Agent {
    pub fn hooks(&self) -> HookPort {
        self.backend.hooks()
    }

    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub fn capabilities(&self) -> Capabilities {
        self.backend.capabilities()
    }

    pub fn terminal(&self) -> Option<Arc<bw_term::Terminal>> {
        self.backend.terminal()
    }
}

impl Chat {
    /// Answers [`ChatAction::Start`]: the session is registered and can
    /// begin. Problems appear in the chat.
    pub fn start(&mut self, options: StartOptions) {
        self.starting = false;
        let Some(agent) = &mut self.agent else { return };
        let session = options.session.clone();
        agent.explained = false;
        match agent.backend.start(options) {
            Ok(()) => {
                agent.session = Some(session);
                agent.state = AgentState::Starting;
            }
            Err(e) => {
                self.conversation.notice(Level::Error, format!("The AI could not start: {e}."), "", Offer::Restart);
                self.queue.hold(Hold::Failed);
            }
        }
        self.ctx.request_repaint();
    }

    /// The application cannot start a session, for example because the same
    /// project is open in another window. `why` is for the user.
    pub fn cannot_start(&mut self, why: &str) {
        self.starting = false;
        self.conversation.notice(Level::Error, why, "", Offer::Restart);
        self.queue.hold(Hold::Failed);
    }

    /// Asks the application for a session, once.
    pub(super) fn request_start(&mut self) {
        if self.starting || self.state() != AgentState::Closed || self.view == View::Setup {
            return;
        }
        let Some(tool) = self.tool() else { return };
        self.end_agent();
        let ctx = self.ctx.clone();
        let backend = tool.create(Arc::new(move || ctx.request_repaint()));
        self.agent = Some(Agent {
            backend,
            state: AgentState::Closed,
            session: None,
            sent: HashMap::new(),
            explained: false,
            terminal_shown: false,
        });
        self.starting = true;
        self.unusable = None;
        // Only the tool that had the conversation can go on with it.
        let resume = self.resume.clone().filter(|_| self.header.as_ref().is_some_and(|h| h.tool == tool.id));
        self.actions.push(ChatAction::Start { resume });
    }

    pub(super) fn end_agent(&mut self) {
        self.starting = false;
        self.term.forget();
        let Some(agent) = self.agent.take() else { return };
        if let Some(session) = agent.session.clone() {
            self.actions.push(ChatAction::SessionEnded { session });
        }
        // Dropping it ends the program in the background.
        drop(agent);
        self.conversation.lose_unconfirmed();
        self.conversation.turn_finished();
        self.close_permissions();
    }

    fn close_permissions(&mut self) {
        let asked: Vec<Asker> =
            self.permissions.iter().map(|p| p.from.clone()).filter(|from| matches!(from, Asker::Ai(_))).collect();
        for from in asked {
            self.settle_permission(&from, Verdict::Cancelled);
        }
    }

    // ---- every frame -----------------------------------------------------

    pub(super) fn poll(&mut self) {
        self.poll_agent();
        while let Some(news) = self.store.as_ref().and_then(super::Store::news) {
            match news {
                News::List(chats) => self.chats = Some(chats),
                News::Opened(saved) => self.show_saved(*saved),
                News::Problem(text) => self.conversation.notice(Level::Warning, text, "", Offer::Nothing),
            }
        }
        self.send_waiting();
        self.save();
    }

    pub(super) fn poll_agent(&mut self) {
        while let Some(event) = self.agent.as_ref().and_then(|agent| agent.backend.events().try_recv().ok()) {
            self.event(event);
        }
    }

    fn event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::StateChanged(state) => self.state_changed(state),
            AgentEvent::Started { resume } => {
                self.resume.clone_from(&resume);
                if let (Some(store), Some(header)) = (&self.store, &self.header) {
                    store.resume(header, resume);
                }
            }
            AgentEvent::VariablesRemoved { names } => {
                if !std::mem::replace(&mut self.told_variables, true) {
                    let text = format!(
                        "{} set on this computer. bitwerk did not pass {} on, so the AI uses your own \
                         login and not pay-per-use access.",
                        if names.len() == 1 {
                            format!("{} is", names.join(""))
                        } else {
                            format!("{} are", names.join(", "))
                        },
                        if names.len() == 1 { "it" } else { "them" },
                    );
                    self.conversation.notice(Level::Info, text, "", Offer::Nothing);
                }
            }
            AgentEvent::MessageAccepted { id } => self.delivered(id, Delivery::Sent),
            AgentEvent::MessageFailed { id, why } => {
                self.delivered(id, Delivery::Lost(why.into()));
                self.queue.hold(Hold::Failed);
            }
            AgentEvent::FinalText { text } => self.conversation.final_text(&text),
            AgentEvent::ApprovalNeeded { id, action } => self.permissions.push(Permission {
                from: Asker::Ai(id),
                title: expose(&action.title),
                detail: expose(&action.detail),
                explanation: super::model::clean(&action.explanation, 600),
                in_chat: true,
                born: None,
                answer: None,
            }),
            AgentEvent::ApprovalClosed { id, outcome } => self.approval_closed(id, outcome),
            AgentEvent::TurnFinished { interrupted } => {
                self.conversation.turn_finished();
                if interrupted {
                    let text = "You stopped the AI. Changes it already made stay.";
                    self.conversation.notice(Level::Info, text, "", Offer::Nothing);
                    self.queue.hold(Hold::Stopped);
                } else if self.conversation.open_question() {
                    self.queue.hold(Hold::Question);
                }
            }
            AgentEvent::Failed { reason, detail } => self.failed(reason, &detail),
            AgentEvent::TerminalNeeded { reason } => {
                if self.terminal_use() == TerminalUse::Hidden {
                    self.view = View::Terminal { reason, auto: true };
                    self.focus_terminal = true;
                }
            }
            AgentEvent::Exited { code } => self.exited(code),
        }
    }

    fn state_changed(&mut self, state: AgentState) {
        if let Some(agent) = &mut self.agent {
            agent.state = state;
        }
        let solved = matches!(state, AgentState::Ready | AgentState::Sending | AgentState::Working);
        if solved && matches!(self.view, View::Terminal { auto: true, .. }) {
            self.view = View::Talk;
            self.composer.focus = true;
        }
    }

    #[cfg(test)]
    pub(super) fn state_changed_for_test(&mut self, state: AgentState) {
        self.state_changed(state);
    }

    fn delivered(&mut self, id: MessageId, to: Delivery) {
        let Some(agent) = &mut self.agent else { return };
        // Kept after a failure: the confirmation can still come late.
        let entry = agent.sent.get(&id).copied();
        if to == Delivery::Sent {
            agent.sent.remove(&id);
        }
        if let Some(entry) = entry {
            self.conversation.deliver(entry, to);
        }
    }

    fn failed(&mut self, reason: FailureReason, detail: &str) {
        if let Some(agent) = &mut self.agent {
            agent.explained = true;
        }
        self.queue.hold(Hold::Failed);
        if matches!(reason, FailureReason::NotInstalled | FailureReason::TooOld) {
            self.unusable = Some(reason);
            self.view = View::Setup;
            return;
        }
        if reason == FailureReason::CannotResume {
            self.resume = None;
        }
        let (level, offer) = offer_for(reason);
        self.conversation.notice(level, reason.explain(), detail, offer);
    }

    #[cfg(test)]
    pub(super) fn failed_for_test(&mut self, reason: FailureReason) {
        self.failed(reason, "");
    }

    fn exited(&mut self, code: Option<u32>) {
        let explained = self.agent.as_ref().is_none_or(|agent| agent.explained);
        self.end_agent();
        if matches!(self.view, View::Terminal { .. }) {
            self.view = View::Talk;
        }
        if !explained {
            let text = match code {
                Some(0) | None => "The AI program closed. Your next message starts it again.".to_owned(),
                Some(code) => {
                    format!("The AI program closed unexpectedly (code {code}). Your next message starts it again.")
                }
            };
            self.conversation.notice(Level::Warning, text, "", Offer::Restart);
            self.queue.hold(Hold::Failed);
        }
    }

    // ---- messages --------------------------------------------------------

    /// The user sends something: now, or as soon as the AI can take it.
    pub(super) fn submit(&mut self, text: String, selection: Vec<String>, note: Option<String>) {
        let message = Queued { text, selection, note, ..Queued::default() };
        self.deliver_or_wait(message);
    }

    fn deliver_or_wait(&mut self, message: Queued) {
        // Writing something new is an answer to whatever held the others.
        let held = self.queue.hold.take().is_some();
        let first = held || self.queue.is_empty();
        if first && self.state().can_send() {
            self.send(message);
        } else if held {
            self.queue.push_front(message);
        } else {
            self.queue.push(message);
        }
        self.list.go_to_end();
        self.send_waiting();
    }

    /// Sends the last message, or this one, once more.
    pub(super) fn retry(&mut self, entry: Option<u64>) {
        let Some(id) = entry.or_else(|| self.conversation.last_message()) else { return };
        let Some(Item::User { text, selection, .. }) = self.conversation.entry(id).map(|e| e.item.clone()) else {
            return;
        };
        if self.queue.items().any(|q| q.again == Some(id)) {
            return;
        }
        let message = Queued { text, selection, again: Some(id), ..Queued::default() };
        self.queue.hold = None;
        if self.state().can_send() {
            self.send(message);
        } else {
            self.queue.push_front(message);
        }
        self.send_waiting();
    }

    /// Goes on with the messages that were held back.
    pub(super) fn release(&mut self) {
        self.queue.hold = None;
        if self.state().can_send()
            && let Some(message) = self.queue.take()
        {
            self.send(message);
        }
        self.send_waiting();
    }

    fn send_waiting(&mut self) {
        if self.queue.is_empty() || self.queue.hold.is_some() {
            return;
        }
        match self.state() {
            AgentState::Closed => self.request_start(),
            AgentState::Ready => {
                if let Some(message) = self.queue.take() {
                    self.send(message);
                }
            }
            _ => {}
        }
    }

    fn send(&mut self, message: Queued) {
        let Some(agent) = &mut self.agent else {
            self.queue.push_front(message);
            return;
        };
        let content = UserMessage {
            text: message.text.clone(),
            selection: message.selection.clone(),
            revision: Some(self.revision),
            note: message.note.clone(),
        };
        match agent.backend.send(content) {
            Ok(id) => {
                agent.state = AgentState::Sending;
                agent.explained = false;
                self.name_chat(&message.text);
                let text = message.text.clone();
                let entry = if let Some(entry) = message.again {
                    self.conversation.send_again(entry);
                    entry
                } else {
                    let entry = self.conversation.send(message.text, message.selection);
                    self.actions.push(ChatAction::RequestStarted { request: self.request_name(), text });
                    entry
                };
                if let Some(agent) = &mut self.agent {
                    agent.sent.insert(id, entry);
                }
            }
            // Its state is newer than the events read so far.
            Err(AgentError::Busy | AgentError::NotRunning) => self.queue.push_front(message),
            Err(e) => {
                self.conversation.notice(Level::Error, format!("The message was not sent: {e}."), "", Offer::Nothing);
            }
        }
    }

    /// Unique among all chats: the same request in another chat differs.
    fn request_name(&self) -> String {
        let chat = self.header.as_ref().map_or("new", |h| h.id.as_str());
        format!("{chat}-{}", self.conversation.request())
    }

    pub(super) fn stop(&mut self) {
        if let Some(agent) = &mut self.agent {
            // It may have finished at the same moment.
            let _ = agent.backend.interrupt();
        }
    }

    // ---- permissions -----------------------------------------------------

    pub(super) fn answer(&mut self, from: &Asker, answer: Answer) {
        let Some(permission) = self.permissions.iter_mut().find(|p| p.from == *from) else { return };
        if permission.answer.replace(answer).is_some() {
            return;
        }
        match from {
            // `ApprovalClosed` follows and closes the card.
            Asker::Ai(id) => {
                let sent = self.agent.as_mut().map(|agent| agent.backend.answer(*id, answer));
                if !matches!(sent, Some(Ok(()))) {
                    self.settle_permission(from, Verdict::Cancelled);
                }
            }
            Asker::Bitwerk(request) => {
                self.actions.push(ChatAction::Permission { request: request.clone(), answer });
                let verdict = match answer {
                    Answer::AllowOnce => Verdict::Allowed,
                    Answer::AllowInChat => Verdict::AllowedInChat,
                    Answer::Deny => Verdict::Denied,
                };
                self.settle_permission(from, verdict);
            }
        }
    }

    fn approval_closed(&mut self, id: bw_agent::ApprovalId, outcome: ApprovalOutcome) {
        let from = Asker::Ai(id);
        let in_chat = self.permissions.iter().any(|p| p.from == from && p.answer == Some(Answer::AllowInChat));
        let verdict =
            if in_chat && outcome == ApprovalOutcome::Allowed { Verdict::AllowedInChat } else { outcome.into() };
        self.settle_permission(&from, verdict);
    }

    /// Closes the card and leaves a short line in the conversation.
    pub(super) fn settle_permission(&mut self, from: &Asker, verdict: Verdict) {
        let Some(at) = self.permissions.iter().position(|p| p.from == *from) else { return };
        let Permission { title, detail, .. } = self.permissions.remove(at);
        self.conversation.push(Item::Permission { title, detail, verdict });
        self.ctx.request_repaint();
    }

    // ---- saved chats -----------------------------------------------------

    /// Ends this chat and shows an empty one.
    pub(super) fn leave_chat(&mut self) {
        self.end_agent();
        self.save();
        self.conversation = Conversation::default();
        self.queue.clear();
        // Questions of bitwerk belong to the session that just ended.
        for permission in std::mem::take(&mut self.permissions) {
            if let Asker::Bitwerk(request) = permission.from {
                self.actions.push(ChatAction::Permission { request, answer: Answer::Deny });
            }
        }
        self.header = None;
        self.resume = None;
        self.seen.clear();
        self.list.reset();
        self.read = 0;
        self.composer.note = None;
    }

    fn show_saved(&mut self, saved: super::store::Saved) {
        self.leave_chat();
        self.resume = saved.resume;
        self.header = Some(Arc::new(saved.header));
        self.conversation = Conversation::restore(saved.entries);
        self.seen = self.conversation.entries().iter().map(|e| (e.id, Seen::old())).collect();
        self.read = self.conversation.entries().len();
        if saved.damaged > 0 {
            let text = format!("Some parts of this chat were damaged and are missing ({}).", saved.damaged);
            self.conversation.notice(Level::Warning, text, "", Offer::Nothing);
        }
        self.view = View::Talk;
        self.composer.focus = true;
    }

    /// Writes what changed. A chat without a message of the user is not
    /// worth a file; its notices are written with the first one.
    pub(super) fn save(&mut self) {
        let (Some(store), Some(header)) = (&self.store, &self.header) else { return };
        let dirty = self.conversation.take_dirty();
        if !dirty.is_empty() {
            store.write(header, dirty);
        }
    }

    /// The first message names the chat.
    fn name_chat(&mut self, text: &str) {
        if self.header.is_some() {
            return;
        }
        let tool = self.tools.get(self.chosen).map_or("", |t| t.id.as_str());
        let header = Arc::new(Header::new(&self.workspace, &short_title(text), tool));
        if let Some(store) = self.store.as_ref().filter(|_| self.resume.is_some()) {
            store.resume(&header, self.resume.clone());
        }
        self.header = Some(header);
    }

    // ---- terminal --------------------------------------------------------

    pub(super) fn show_terminal(&mut self, shown: bool) {
        if let Some(agent) = &mut self.agent
            && agent.terminal_shown != shown
        {
            agent.terminal_shown = shown;
            agent.backend.set_terminal_shown(shown);
        }
    }
}
