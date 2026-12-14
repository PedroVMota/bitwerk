//! What the session of Claude Code is doing, as a pure state machine: no
//! processes, no clock. Everything that happens is an [`Input`]; everything
//! that must be done comes back as [`Effect`]s, in order.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::hook::{self, HookEvent, HookKind, Permission};
use super::screen::ScreenView;
use crate::types::{
    AgentEvent, AgentState, Answer, ApprovalId, ApprovalOutcome, FailureReason, MessageId, SendFailure,
};

/// Claude normally reports its start within half a second. After this it is
/// probably asking something that the hooks do not report.
const START_LIMIT: Duration = Duration::from_secs(15);
/// A question on the screen during the start is believed after this time.
const START_QUESTION: Duration = Duration::from_secs(2);
const CONFIRM_LIMIT: Duration = Duration::from_secs(5);
const INTERRUPT_LIMIT: Duration = Duration::from_secs(5);
/// Shortly before the hook's own limit of 600 seconds: after that, the
/// question would stay open in the hidden terminal.
const APPROVAL_LIMIT: Duration = Duration::from_secs(570);
/// A question that left the screen for this long was answered there.
const DIALOG_GONE: Duration = Duration::from_secs(2);

/// Number of one hook call, to send its answer.
pub type HookId = u64;

#[derive(Debug)]
pub enum Input {
    Send {
        id: MessageId,
        text: String,
        context: Option<String>,
    },
    /// The message was typed and Enter was pressed.
    Submitted,
    /// The message could not be typed.
    NotTyped(SendFailure),
    Interrupt,
    Answer {
        id: ApprovalId,
        answer: Answer,
    },
    Hook {
        id: HookId,
        event: HookEvent,
    },
    /// What the terminal shows. Also the passing of time.
    Screen(ScreenView),
    /// The terminal showed nothing new for a long time while working.
    Quiet,
    /// The program ended. `screen` is what it said last.
    Exited {
        code: u32,
        screen: String,
    },
    /// The session is being ended.
    Stop,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    Emit(AgentEvent),
    Reply {
        id: HookId,
        output: Value,
    },
    /// Type this message and press Enter.
    Type(String),
    /// Forget the message that is being typed.
    StopTyping,
    /// Empty Claude's input line.
    ClearInput,
    Escape,
    /// The user trusts the main folder: start the real session.
    Trusted,
    /// Claude asks about trust in a workspace folder: ask in the main one
    /// instead, which covers all of them.
    AskTrust,
}

/// Which folder Claude was started in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    /// The main folder, only to let the user accept it.
    Trust,
    Workspace {
        resumed: bool,
    },
}

struct Sending {
    id: MessageId,
    context: Option<String>,
    submitted: Option<Instant>,
    /// The user pressed Stop before the message was confirmed.
    interrupt: bool,
}

struct Approval {
    id: ApprovalId,
    hook: HookId,
    key: String,
    asked: Instant,
}

/// The question of an open approval on the screen.
enum Dialog {
    Unseen,
    Shown,
    Gone(Instant),
}

pub struct Machine {
    state: AgentState,
    launch: Launch,
    launched: Instant,
    /// The session reported its start.
    started: bool,
    asked_trust: bool,
    stopping: bool,
    /// Claude's id of the current session.
    session: String,
    /// Sessions that were replaced; their late events mean nothing.
    retired: Vec<String>,
    sending: Option<Sending>,
    /// Sent but never confirmed; the confirmation may still come.
    unconfirmed: Option<(MessageId, Option<String>)>,
    approvals: Vec<Approval>,
    last_approval: u64,
    /// Actions that the user allowed for the whole chat.
    allowed: HashSet<String>,
    interrupted: Option<Instant>,
    screen: ScreenView,
    dialog: Dialog,
    effects: Vec<Effect>,
}

impl Machine {
    pub fn new(launch: Launch, now: Instant) -> Self {
        Self {
            state: AgentState::Starting,
            launch,
            launched: now,
            started: false,
            asked_trust: launch == Launch::Trust,
            stopping: false,
            session: String::new(),
            retired: Vec::new(),
            sending: None,
            unconfirmed: None,
            approvals: Vec::new(),
            last_approval: 0,
            allowed: HashSet::new(),
            interrupted: None,
            screen: ScreenView::default(),
            dialog: Dialog::Unseen,
            effects: Vec::new(),
        }
    }

    pub const fn is_working(&self) -> bool {
        matches!(self.state, AgentState::Working)
    }

    /// Whether the screen matters now; otherwise it need not be read.
    pub const fn watches_screen(&self) -> bool {
        !self.started
            || self.interrupted.is_some()
            || matches!(self.state, AgentState::NeedsApproval | AgentState::Sending)
    }

    /// Claude was started again, after [`Effect::Trusted`] or
    /// [`Effect::AskTrust`].
    pub fn relaunched(&mut self, launch: Launch, now: Instant) -> Vec<Effect> {
        self.launch = launch;
        self.launched = now;
        self.started = false;
        self.screen = ScreenView::default();
        self.set_state(AgentState::Starting);
        std::mem::take(&mut self.effects)
    }

    pub fn step(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        match input {
            Input::Send { id, text, context } => self.send(id, text, context),
            Input::Submitted => {
                if let Some(sending) = &mut self.sending {
                    sending.submitted = Some(now);
                }
            }
            Input::NotTyped(why) => {
                if self.fail_sending(why) {
                    if why == SendFailure::NotReady {
                        self.need_terminal(
                            "The AI program shows something that bitwerk does not understand. \
                             Your message was not sent.",
                        );
                    }
                    self.set_state(AgentState::Ready);
                }
            }
            Input::Interrupt => self.interrupt(now),
            Input::Answer { id, answer } => self.answer(id, answer),
            Input::Hook { id, event } => self.hook(id, event, now),
            Input::Screen(screen) => {
                self.screen = screen;
                self.check_limits(now);
            }
            Input::Quiet => {
                if self.state == AgentState::Working {
                    self.silent();
                }
            }
            Input::Exited { code, screen } if !self.stopping => self.exited(code, &screen),
            Input::Exited { .. } => {}
            Input::Stop => self.stop(),
        }
        std::mem::take(&mut self.effects)
    }

    fn emit(&mut self, event: AgentEvent) {
        self.effects.push(Effect::Emit(event));
    }

    fn reply(&mut self, id: HookId, output: Value) {
        self.effects.push(Effect::Reply { id, output });
    }

    fn set_state(&mut self, state: AgentState) {
        if self.state != state {
            self.state = state;
            self.emit(AgentEvent::StateChanged(state));
        }
    }

    fn need_terminal(&mut self, reason: &str) {
        self.emit(AgentEvent::TerminalNeeded { reason: reason.into() });
    }

    fn send(&mut self, id: MessageId, text: String, context: Option<String>) {
        if !self.state.can_send() {
            self.emit(AgentEvent::MessageFailed { id, why: SendFailure::Busy });
            // The caller already assumes that it is being sent.
            self.emit(AgentEvent::StateChanged(self.state));
            return;
        }
        self.unconfirmed = None;
        self.sending = Some(Sending { id, context, submitted: None, interrupt: false });
        self.set_state(AgentState::Sending);
        self.effects.push(Effect::Type(text));
    }

    /// Gives up on the message that is being sent. False if there is none.
    fn fail_sending(&mut self, why: SendFailure) -> bool {
        let Some(sending) = self.sending.take() else { return false };
        if sending.submitted.is_none() {
            self.effects.push(Effect::StopTyping);
        }
        self.emit(AgentEvent::MessageFailed { id: sending.id, why });
        true
    }

    fn interrupt(&mut self, now: Instant) {
        match self.state {
            AgentState::Sending => match &mut self.sending {
                // Escape would do nothing, or cancel the typing halfway.
                Some(sending) if sending.submitted.is_some() => sending.interrupt = true,
                _ => {
                    self.fail_sending(SendFailure::Cancelled);
                    self.set_state(AgentState::Ready);
                }
            },
            AgentState::Working => self.escape(now),
            AgentState::NeedsApproval => {
                self.close_approvals(ApprovalOutcome::Denied, |_| {
                    hook::deny("The user stopped the work in bitwerk.", true)
                });
                self.interrupted = Some(now);
                self.set_state(AgentState::Working);
            }
            _ => {}
        }
    }

    fn escape(&mut self, now: Instant) {
        self.effects.push(Effect::Escape);
        self.interrupted = Some(now);
    }

    fn close_approvals(&mut self, outcome: ApprovalOutcome, answer: impl Fn(&Approval) -> Value) {
        for approval in std::mem::take(&mut self.approvals) {
            let output = answer(&approval);
            self.reply(approval.hook, output);
            self.emit(AgentEvent::ApprovalClosed { id: approval.id, outcome });
        }
        self.dialog = Dialog::Unseen;
    }

    fn answer(&mut self, id: ApprovalId, answer: Answer) {
        let Some(at) = self.approvals.iter().position(|a| a.id == id) else { return };
        let approval = self.approvals.remove(at);
        let (output, outcome) = match answer {
            Answer::AllowOnce => (hook::allow(), ApprovalOutcome::Allowed),
            Answer::AllowInChat => {
                self.allowed.insert(approval.key);
                (hook::allow(), ApprovalOutcome::Allowed)
            }
            Answer::Deny => (hook::deny("The user pressed Deny in bitwerk.", false), ApprovalOutcome::Denied),
        };
        self.reply(approval.hook, output);
        self.emit(AgentEvent::ApprovalClosed { id, outcome });
        self.after_approval();
    }

    fn after_approval(&mut self) {
        self.dialog = Dialog::Unseen;
        if self.approvals.is_empty() {
            self.set_state(AgentState::Working);
        }
    }

    fn hook(&mut self, id: HookId, event: HookEvent, now: Instant) {
        let HookEvent { session, kind } = event;
        let current = session == self.session || self.session.is_empty();
        if self.stopping || self.retired.contains(&session) || (!current && kind != HookKind::SessionStart) {
            self.reply(id, Value::Null);
            return;
        }
        match kind {
            HookKind::SessionStart => {
                self.reply(id, Value::Null);
                self.session_start(session);
            }
            HookKind::Prompt { text } => self.prompt(id, &text, now),
            HookKind::Permission(permission) => self.permission(id, permission, now),
            HookKind::Stop { text } => {
                self.reply(id, Value::Null);
                if !text.trim().is_empty() {
                    self.emit(AgentEvent::FinalText { text });
                }
                self.turn_finished(false, AgentState::Ready);
            }
            HookKind::StopFailure { reason, detail } => {
                self.reply(id, Value::Null);
                self.emit(AgentEvent::Failed { reason, detail });
                let state = match reason {
                    FailureReason::LoginNeeded => {
                        self.need_terminal(reason.explain());
                        AgentState::NeedsLogin
                    }
                    FailureReason::UsageLimit => AgentState::LimitReached,
                    _ => AgentState::Ready,
                };
                self.turn_finished(false, state);
            }
            HookKind::Interrupt => {
                self.reply(id, Value::Null);
                self.turn_finished(true, AgentState::Ready);
            }
            HookKind::Other => self.reply(id, Value::Null),
        }
    }

    fn session_start(&mut self, session: String) {
        if self.launch == Launch::Trust {
            self.retired.push(session);
            self.effects.push(Effect::Trusted);
            return;
        }
        if !self.started || self.session != session {
            self.emit(AgentEvent::Started { resume: Some(session.clone()) });
        }
        self.session = session;
        self.started = true;
        if matches!(self.state, AgentState::Starting | AgentState::NeedsSetup) {
            self.set_state(AgentState::Ready);
        }
    }

    fn prompt(&mut self, id: HookId, text: &str, now: Instant) {
        let ours = text.contains(super::input::FIRST_LINE);
        let mut interrupt = false;
        let confirmed = match self.sending.take() {
            Some(sending) if ours && sending.submitted.is_some() => {
                interrupt = sending.interrupt;
                Some((sending.id, sending.context))
            }
            // The user typed into the terminal at the same time.
            Some(sending) => {
                self.sending = Some(sending);
                self.fail_sending(SendFailure::Busy);
                None
            }
            None if ours => self.unconfirmed.take(),
            None => None,
        };
        let (message, context) = confirmed.unzip();
        self.reply(id, context.flatten().map_or(Value::Null, |c| hook::context(&c)));
        if let Some(id) = message {
            self.emit(AgentEvent::MessageAccepted { id });
        }
        self.set_state(AgentState::Working);
        if interrupt {
            self.escape(now);
        }
    }

    fn permission(&mut self, hook: HookId, permission: Permission, now: Instant) {
        if self.interrupted.is_some() {
            self.reply(hook, hook::deny("The user stopped the work in bitwerk.", true));
            return;
        }
        // Claude can wake up by itself, for example when a background command
        // ends. Typing now could answer the question on the screen.
        self.fail_sending(SendFailure::Busy);
        if self.allowed.contains(&permission.key) {
            self.reply(hook, hook::allow());
            if self.approvals.is_empty() {
                self.set_state(AgentState::Working);
            }
            return;
        }
        self.last_approval += 1;
        let id = ApprovalId(self.last_approval);
        self.approvals.push(Approval { id, hook, key: permission.key, asked: now });
        self.emit(AgentEvent::ApprovalNeeded { id, action: permission.action });
        self.set_state(AgentState::NeedsApproval);
    }

    fn turn_finished(&mut self, interrupted: bool, state: AgentState) {
        self.close_approvals(ApprovalOutcome::Cancelled, |_| Value::Null);
        self.interrupted = None;
        self.emit(AgentEvent::TurnFinished { interrupted });
        if interrupted && self.sending.is_none() {
            // Claude puts a message that it had not started on back into its
            // input line.
            self.effects.push(Effect::ClearInput);
        }
        // Claude can finish work of its own while a message is being typed.
        if self.sending.is_none() {
            self.set_state(state);
        }
    }

    fn check_limits(&mut self, now: Instant) {
        if !self.started {
            self.check_start(now);
            return;
        }
        let since = |at: Instant| now.saturating_duration_since(at);
        if self.sending.as_ref().is_some_and(|s| s.submitted.is_some_and(|at| since(at) >= CONFIRM_LIMIT)) {
            self.unconfirmed = self.sending.take().map(|s| (s.id, s.context));
            if let Some((id, _)) = self.unconfirmed {
                self.emit(AgentEvent::MessageFailed { id, why: SendFailure::NotConfirmed });
            }
            self.need_terminal("The AI program did not confirm your message.");
            if !self.screen.question {
                self.effects.push(Effect::ClearInput);
            }
            self.set_state(AgentState::Ready);
        }
        if self.interrupted.is_some_and(|at| since(at) >= INTERRUPT_LIMIT) {
            self.silent();
        }
        if self.approvals.first().is_some_and(|a| since(a.asked) >= APPROVAL_LIMIT) {
            let approval = self.approvals.remove(0);
            let message = "Nobody answered in time, so bitwerk refused it. Do not try it again; \
                           tell the user with bwerk.";
            self.reply(approval.hook, hook::deny(message, false));
            self.emit(AgentEvent::ApprovalClosed { id: approval.id, outcome: ApprovalOutcome::TimedOut });
            self.after_approval();
        }
        self.check_dialog(now);
    }

    /// Notices a question that was answered in the terminal.
    fn check_dialog(&mut self, now: Instant) {
        if self.approvals.is_empty() {
            return;
        }
        match self.dialog {
            _ if self.screen.question => self.dialog = Dialog::Shown,
            Dialog::Unseen => {}
            Dialog::Shown => self.dialog = Dialog::Gone(now),
            Dialog::Gone(since) => {
                if now.saturating_duration_since(since) >= DIALOG_GONE {
                    self.close_approvals(ApprovalOutcome::Cancelled, |_| Value::Null);
                    self.set_state(AgentState::Working);
                }
            }
        }
    }

    fn check_start(&mut self, now: Instant) {
        if self.state != AgentState::Starting {
            return;
        }
        let waited = now.saturating_duration_since(self.launched);
        if self.screen.trust {
            if self.asked_trust {
                self.set_state(AgentState::NeedsSetup);
                self.need_terminal(
                    "Claude Code asks whether you trust bitwerk's own folder for AI chats. \
                     Choose Yes to continue. This is needed only once.",
                );
            } else {
                self.asked_trust = true;
                self.effects.push(Effect::AskTrust);
            }
        } else if waited >= START_LIMIT || (self.screen.question && waited >= START_QUESTION) {
            self.set_state(AgentState::NeedsSetup);
            self.need_terminal("Claude Code needs your attention before it can start.");
        }
    }

    /// Nothing was reported although something should have been.
    fn silent(&mut self) {
        let interrupted = self.interrupted.take().is_some();
        if self.screen.busy || self.screen.question {
            self.need_terminal("The AI program has not reported anything for a while.");
        } else {
            tracing::warn!("the end of a turn was not reported");
            self.turn_finished(interrupted, AgentState::Ready);
        }
    }

    fn exited(&mut self, code: u32, screen: &str) {
        self.fail_sending(SendFailure::Ended);
        self.close_approvals(ApprovalOutcome::Cancelled, |_| Value::Null);
        let reason = if self.started {
            // Ending by itself while idle is what `/exit` does.
            (code != 0 || self.state.is_busy()).then_some(FailureReason::Crashed)
        } else if screen.contains("isn't trusted") || self.launch == Launch::Trust {
            Some(FailureReason::NotTrusted)
        } else if self.launch == (Launch::Workspace { resumed: true }) && screen.contains("No conversation found") {
            Some(FailureReason::CannotResume)
        } else {
            Some(FailureReason::CannotStart)
        };
        if let Some(reason) = reason {
            let mut last: Vec<&str> = screen.lines().map(str::trim).filter(|l| !l.is_empty()).rev().take(4).collect();
            last.reverse();
            self.emit(AgentEvent::Failed { reason, detail: hook::shorten(&last.join("\n")) });
        }
    }

    /// The user ends the session: nothing that still happens is news.
    fn stop(&mut self) {
        self.stopping = true;
        self.fail_sending(SendFailure::Ended);
        self.close_approvals(ApprovalOutcome::Cancelled, |_| Value::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ActionSummary;
    use AgentState::{
        LimitReached, NeedsApproval, NeedsLogin, NeedsSetup, Ready, Sending as Typing, Starting, Working,
    };

    /// A machine with its own clock.
    struct Rig {
        machine: Machine,
        now: Instant,
        hooks: HookId,
    }

    const QUESTION: ScreenView = ScreenView { trust: false, question: true, busy: false };
    const TRUST: ScreenView = ScreenView { trust: true, question: true, busy: false };
    const BUSY: ScreenView = ScreenView { trust: false, question: false, busy: true };
    const PLAIN: ScreenView = ScreenView { trust: false, question: false, busy: false };

    fn state(state: AgentState) -> Effect {
        Effect::Emit(AgentEvent::StateChanged(state))
    }

    fn finished(interrupted: bool) -> Effect {
        Effect::Emit(AgentEvent::TurnFinished { interrupted })
    }

    fn failed(id: u64, why: SendFailure) -> Effect {
        Effect::Emit(AgentEvent::MessageFailed { id: MessageId(id), why })
    }

    fn closed(id: u64, outcome: ApprovalOutcome) -> Effect {
        Effect::Emit(AgentEvent::ApprovalClosed { id: ApprovalId(id), outcome })
    }

    fn nothing(id: HookId) -> Effect {
        Effect::Reply { id, output: Value::Null }
    }

    fn wants_terminal(effects: &[Effect]) -> bool {
        effects.iter().any(|e| matches!(e, Effect::Emit(AgentEvent::TerminalNeeded { .. })))
    }

    fn permission(command: &str) -> HookKind {
        let action = ActionSummary { detail: command.into(), ..ActionSummary::default() };
        HookKind::Permission(Permission { action, key: command.into() })
    }

    impl Rig {
        fn new(launch: Launch) -> Self {
            let now = Instant::now();
            Self { machine: Machine::new(launch, now), now, hooks: 0 }
        }

        fn ready() -> Self {
            let mut rig = Self::new(Launch::Workspace { resumed: false });
            rig.hook("s", HookKind::SessionStart);
            assert_eq!(rig.machine.state, Ready);
            rig
        }

        /// Ready, with one message accepted.
        fn working() -> Self {
            let mut rig = Self::ready();
            rig.send(1);
            rig.step(Input::Submitted);
            rig.hook("s", prompt("hi"));
            assert_eq!(rig.machine.state, Working);
            rig
        }

        fn step(&mut self, input: Input) -> Vec<Effect> {
            self.machine.step(input, self.now)
        }

        fn after(&mut self, seconds: u64, screen: ScreenView) -> Vec<Effect> {
            self.now += Duration::from_secs(seconds);
            self.step(Input::Screen(screen))
        }

        fn hook(&mut self, session: &str, kind: HookKind) -> Vec<Effect> {
            self.hooks += 1;
            let event = HookEvent { session: session.into(), kind };
            self.step(Input::Hook { id: self.hooks, event })
        }

        fn send(&mut self, id: u64) -> Vec<Effect> {
            let context = Some("rev 7".into());
            self.step(Input::Send { id: MessageId(id), text: "hi".into(), context })
        }
    }

    fn prompt(text: &str) -> HookKind {
        HookKind::Prompt { text: format!("{}\n{text}", super::super::FIRST_LINE) }
    }

    fn stop(text: &str) -> HookKind {
        HookKind::Stop { text: text.into() }
    }

    #[test]
    fn a_normal_turn() {
        let mut rig = Rig::ready();
        assert_eq!(rig.send(1), [state(Typing), Effect::Type("hi".into())]);
        assert_eq!(rig.step(Input::Submitted), []);
        assert_eq!(
            rig.hook("s", prompt("hi")),
            [
                Effect::Reply { id: 2, output: hook::context("rev 7") },
                Effect::Emit(AgentEvent::MessageAccepted { id: MessageId(1) }),
                state(Working),
            ]
        );
        assert_eq!(
            rig.hook("s", stop("OK")),
            [nothing(3), Effect::Emit(AgentEvent::FinalText { text: "OK".into() }), finished(false), state(Ready),]
        );
        assert_eq!(rig.after(3600, PLAIN), []);
    }

    #[test]
    fn trust_is_asked_in_the_main_folder_and_never_answered() {
        let mut rig = Rig::new(Launch::Workspace { resumed: false });
        // Trust was taken back: ask for all workspaces at once.
        assert_eq!(rig.after(0, TRUST), [Effect::AskTrust]);
        assert_eq!(rig.machine.relaunched(Launch::Trust, rig.now), []);
        let effects = rig.after(0, TRUST);
        assert_eq!(effects[0], state(NeedsSetup));
        assert!(wants_terminal(&effects));
        assert_eq!(rig.after(600, TRUST), []);
        // The user accepted.
        assert_eq!(rig.hook("main", HookKind::SessionStart), [nothing(1), Effect::Trusted]);
        let launch = Launch::Workspace { resumed: false };
        assert_eq!(rig.machine.relaunched(launch, rig.now), [state(Starting)]);
        // The first session says goodbye.
        assert_eq!(rig.hook("main", stop("x")), [nothing(2)]);
        assert_eq!(
            rig.hook("real", HookKind::SessionStart),
            [nothing(3), Effect::Emit(AgentEvent::Started { resume: Some("real".into()) }), state(Ready)]
        );
    }

    #[test]
    fn a_silent_start_needs_the_user() {
        let mut rig = Rig::new(Launch::Workspace { resumed: false });
        assert_eq!(rig.after(14, PLAIN), []);
        assert!(wants_terminal(&rig.after(1, PLAIN)));
        assert_eq!(rig.machine.state, NeedsSetup);
        rig.hook("s", HookKind::SessionStart);
        assert_eq!(rig.machine.state, Ready);

        // A question, such as the login, is noticed earlier.
        let mut rig = Rig::new(Launch::Workspace { resumed: false });
        assert_eq!(rig.after(1, QUESTION), []);
        assert!(wants_terminal(&rig.after(1, QUESTION)));
    }

    #[test]
    fn an_unconfirmed_message_is_not_sent_again() {
        let mut rig = Rig::ready();
        rig.send(1);
        rig.step(Input::Submitted);
        assert_eq!(rig.after(4, PLAIN), []);
        let effects = rig.after(1, PLAIN);
        assert_eq!(effects[0], failed(1, SendFailure::NotConfirmed));
        assert!(wants_terminal(&effects) && effects.contains(&Effect::ClearInput));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Type(_))));
        assert_eq!(rig.machine.state, Ready);
        // It arrives after all.
        let effects = rig.hook("s", prompt("hi"));
        assert!(effects.contains(&Effect::Emit(AgentEvent::MessageAccepted { id: MessageId(1) })));
        assert_eq!(rig.machine.state, Working);
    }

    #[test]
    fn no_keys_go_to_a_question_that_covers_the_input() {
        let mut rig = Rig::ready();
        rig.send(1);
        rig.step(Input::Submitted);
        assert!(!rig.after(5, QUESTION).contains(&Effect::ClearInput));

        rig.send(2);
        let effects = rig.step(Input::NotTyped(SendFailure::NotReady));
        assert!(effects.contains(&failed(2, SendFailure::NotReady)) && wants_terminal(&effects));
    }

    #[test]
    fn approvals_are_answered_once() {
        let mut rig = Rig::working();
        let effects = rig.hook("s", permission("touch a"));
        assert!(matches!(&effects[0], Effect::Emit(AgentEvent::ApprovalNeeded { id, action })
            if id.0 == 1 && action.detail == "touch a"));
        assert_eq!(effects[1..], [state(NeedsApproval)]);
        let answer = |answer| Input::Answer { id: ApprovalId(1), answer };
        assert_eq!(
            rig.step(answer(Answer::AllowOnce)),
            [Effect::Reply { id: 3, output: hook::allow() }, closed(1, ApprovalOutcome::Allowed), state(Working),]
        );
        assert_eq!(rig.step(answer(Answer::Deny)), []);
        // "Once" means once.
        rig.hook("s", permission("touch a"));
        assert_eq!(rig.machine.state, NeedsApproval);
    }

    #[test]
    fn allowing_in_the_chat_covers_only_the_same_action() {
        let mut rig = Rig::working();
        rig.hook("s", permission("touch a"));
        rig.step(Input::Answer { id: ApprovalId(1), answer: Answer::AllowInChat });
        assert_eq!(rig.hook("s", permission("touch a")), [Effect::Reply { id: 4, output: hook::allow() }]);
        rig.hook("s", permission("touch b"));
        assert_eq!(rig.machine.state, NeedsApproval);
    }

    #[test]
    fn several_approvals_wait_together() {
        let mut rig = Rig::working();
        rig.hook("s", permission("a"));
        rig.hook("s", permission("b"));
        rig.step(Input::Answer { id: ApprovalId(2), answer: Answer::Deny });
        assert_eq!(rig.machine.state, NeedsApproval);
        rig.step(Input::Answer { id: ApprovalId(1), answer: Answer::Deny });
        assert_eq!(rig.machine.state, Working);
    }

    #[test]
    fn an_approval_is_refused_before_claude_gives_up() {
        let mut rig = Rig::working();
        rig.hook("s", permission("a"));
        assert_eq!(rig.after(569, QUESTION), []);
        let effects = rig.after(1, QUESTION);
        let Effect::Reply { id: 3, output } = &effects[0] else { panic!("{effects:?}") };
        assert_eq!(output["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert_eq!(effects[1..], [closed(1, ApprovalOutcome::TimedOut), state(Working)]);
    }

    #[test]
    fn an_answer_in_the_terminal_closes_the_card() {
        let mut rig = Rig::working();
        rig.hook("s", permission("a"));
        // Not drawn yet.
        assert_eq!(rig.after(10, PLAIN), []);
        rig.after(1, QUESTION);
        assert_eq!(rig.after(1, PLAIN), []);
        assert_eq!(rig.after(2, PLAIN), [nothing(3), closed(1, ApprovalOutcome::Cancelled), state(Working)]);
    }

    #[test]
    fn stopping_the_work() {
        let mut rig = Rig::working();
        assert_eq!(rig.step(Input::Interrupt), [Effect::Escape]);
        // Claude may have put the message back.
        assert_eq!(rig.hook("s", HookKind::Interrupt), [nothing(3), finished(true), Effect::ClearInput, state(Ready)]);
        assert_eq!(rig.step(Input::Interrupt), []);
    }

    #[test]
    fn stopping_waits_until_the_message_arrived() {
        let mut rig = Rig::ready();
        rig.send(1);
        // Still typing: simply do not send it.
        assert_eq!(rig.step(Input::Interrupt), [Effect::StopTyping, failed(1, SendFailure::Cancelled), state(Ready)]);
        rig.send(2);
        rig.step(Input::Submitted);
        assert_eq!(rig.step(Input::Interrupt), []);
        assert_eq!(rig.hook("s", prompt("hi")).last(), Some(&Effect::Escape));
    }

    #[test]
    fn stopping_at_an_approval_refuses_it() {
        let mut rig = Rig::working();
        rig.hook("s", permission("a"));
        let effects = rig.step(Input::Interrupt);
        let Effect::Reply { output, .. } = &effects[0] else { panic!("{effects:?}") };
        assert_eq!(output["hookSpecificOutput"]["decision"]["interrupt"], true);
        // Escape could hit the next question instead.
        assert!(!effects.contains(&Effect::Escape));
        // Nothing more is asked until the turn ends.
        let effects = rig.hook("s", permission("b"));
        assert!(matches!(effects[..], [Effect::Reply { .. }]));
        rig.hook("s", HookKind::Interrupt);
        assert_eq!(rig.machine.state, Ready);
    }

    #[test]
    fn a_stop_that_is_not_confirmed() {
        let mut rig = Rig::working();
        rig.step(Input::Interrupt);
        assert!(wants_terminal(&rig.after(5, BUSY)));
        assert_eq!(rig.machine.state, Working);
        rig.step(Input::Interrupt);
        assert!(rig.after(5, PLAIN).contains(&finished(true)));
        assert_eq!(rig.machine.state, Ready);
    }

    #[test]
    fn a_lost_end_of_a_turn_is_noticed() {
        let mut rig = Rig::working();
        rig.after(0, BUSY);
        assert!(wants_terminal(&rig.step(Input::Quiet)));
        rig.after(0, PLAIN);
        assert_eq!(rig.step(Input::Quiet), [finished(false), state(Ready)]);
    }

    #[test]
    fn failures_decide_what_comes_next() {
        for (reason, next) in [
            (FailureReason::UsageLimit, LimitReached),
            (FailureReason::LoginNeeded, NeedsLogin),
            (FailureReason::Offline, Ready),
        ] {
            let mut rig = Rig::working();
            let effects = rig.hook("s", HookKind::StopFailure { reason, detail: "why".into() });
            assert_eq!(effects[1], Effect::Emit(AgentEvent::Failed { reason, detail: "why".into() }));
            assert!(effects.contains(&finished(false)));
            assert_eq!(rig.machine.state, next);
            // Each of them can be tried again.
            assert_eq!(rig.send(2)[0], state(Typing));
        }
    }

    #[test]
    fn claude_can_wake_up_by_itself() {
        let mut rig = Rig::ready();
        rig.send(1);
        let effects = rig.hook("s", permission("a"));
        assert_eq!(effects[..2], [Effect::StopTyping, failed(1, SendFailure::Busy)]);
        assert_eq!(rig.machine.state, NeedsApproval);
        // A message that was sent before the caller knew.
        assert_eq!(rig.send(2), [failed(2, SendFailure::Busy), state(NeedsApproval)]);
        // The end of other work does not end the sending of a message.
        let mut rig = Rig::ready();
        rig.send(1);
        rig.hook("s", stop("background"));
        assert_eq!(rig.machine.state, Typing);
    }

    #[test]
    fn text_typed_in_the_terminal_is_not_our_message() {
        let mut rig = Rig::ready();
        let effects = rig.hook("s", HookKind::Prompt { text: "hello".into() });
        assert_eq!(effects, [nothing(2), state(Working)]);
        rig.hook("s", stop("hi"));
        rig.send(1);
        rig.step(Input::Submitted);
        let effects = rig.hook("s", HookKind::Prompt { text: "hello".into() });
        assert!(effects.contains(&failed(1, SendFailure::Busy)));
    }

    #[test]
    fn a_new_session_id_is_followed() {
        let mut rig = Rig::ready();
        let effects = rig.hook("s2", HookKind::SessionStart);
        let started = AgentEvent::Started { resume: Some("s2".into()) };
        assert_eq!(effects, [nothing(2), Effect::Emit(started)]);
        assert_eq!(rig.hook("s", stop("old")), [nothing(3)]);
    }

    #[test]
    fn the_end_of_the_program_is_explained() {
        let reason = |rig: &mut Rig, code, screen: &str| {
            let effects = rig.step(Input::Exited { code, screen: screen.into() });
            effects.into_iter().find_map(|e| match e {
                Effect::Emit(AgentEvent::Failed { reason, .. }) => Some(reason),
                _ => None,
            })
        };
        let starting = |resumed| Rig::new(Launch::Workspace { resumed });
        let text = "No conversation found with session ID: x";
        assert_eq!(reason(&mut starting(true), 1, text), Some(FailureReason::CannotResume));
        assert_eq!(reason(&mut starting(false), 1, "?"), Some(FailureReason::CannotStart));
        let mut trust = Rig::new(Launch::Trust);
        assert_eq!(reason(&mut trust, 1, ""), Some(FailureReason::NotTrusted));
        assert_eq!(reason(&mut Rig::ready(), 0, ""), None);
        assert_eq!(reason(&mut Rig::working(), 0, ""), Some(FailureReason::Crashed));

        // Open questions are answered, and nothing is reported after a stop.
        let mut rig = Rig::working();
        rig.hook("s", permission("a"));
        assert_eq!(rig.step(Input::Stop), [nothing(3), closed(1, ApprovalOutcome::Cancelled)]);
        assert_eq!(rig.hook("s", stop("x")), [nothing(4)]);
        assert_eq!(reason(&mut rig, 143, ""), None);
    }
}
