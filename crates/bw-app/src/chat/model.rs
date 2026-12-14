//! What a chat consists of, and the rules that need no window: which text
//! belongs to which request, and that nothing is shown twice.

use bw_agent::{ApprovalOutcome, FailureReason, SendFailure};
use bw_proto::MAX_CHAT_TEXT;
use serde::{Deserialize, Serialize};

/// Longest raw output kept with a card, in characters.
const MAX_RAW: usize = 4_000;

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident),+) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub struct $name(pub String);
    )+};
}

ids!(
    /// A change of the circuit, as the application names it. The chat only
    /// gives it back.
    ChangeId,
    /// A draft that waits for the user.
    ProposalId,
    /// A test run.
    TestId,
    /// Something bitwerk itself asks the user, such as saving a file.
    RequestId
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Done,
    Failed,
}

/// How much a change touched. The numbers come from the circuit, never from
/// what the AI says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    #[serde(default)]
    pub added: usize,
    #[serde(default)]
    pub removed: usize,
    #[serde(default)]
    pub changed: usize,
    /// New connections between pins.
    #[serde(default)]
    pub connected: usize,
    #[serde(default)]
    pub disconnected: usize,
}

impl Counts {
    /// `Added 6 components, connected 2 pins`, or `None` when nothing did.
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        self.words(["added", "removed", "changed", "made"])
    }

    /// The same for something that did not happen yet: `Adds 6 components`.
    #[must_use]
    pub fn describe_plan(&self) -> Option<String> {
        self.words(["adds", "removes", "changes", "makes"])
    }

    fn words(&self, [added, removed, changed, made]: [&str; 4]) -> Option<String> {
        let parts = |n: usize| format!("{n} component{}", if n == 1 { "" } else { "s" });
        let links = |n: usize| format!("{n} connection{}", if n == 1 { "" } else { "s" });
        let mut text = [
            (added, self.added, parts(self.added)),
            (removed, self.removed, parts(self.removed)),
            (changed, self.changed, parts(self.changed)),
            (made, self.connected, links(self.connected)),
            (removed, self.disconnected, links(self.disconnected)),
        ]
        .into_iter()
        .filter(|(_, n, _)| *n > 0)
        .map(|(verb, _, what)| format!("{verb} {what}"))
        .collect::<Vec<_>>()
        .join(", ");
        text.get_mut(..1)?.make_ascii_uppercase();
        Some(text)
    }
}

/// A change of the circuit. Sending one with the same id again updates its
/// card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeCard {
    pub id: ChangeId,
    /// The AI's short title, such as `Add carry output`.
    pub title: String,
    pub status: Status,
    #[serde(default)]
    pub counts: Counts,
    /// Plain words from bitwerk: what happened, or why it was refused.
    #[serde(default)]
    pub summary: String,
    /// The command and its result, shown when the card is opened.
    #[serde(default)]
    pub raw: String,
}

/// A test on a private copy of the circuit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCard {
    pub id: TestId,
    /// What was tested, such as `A, B → S, C`.
    pub title: String,
    pub status: Status,
    #[serde(default)]
    pub passed: usize,
    /// Zero when the test only listed results and expected nothing.
    #[serde(default)]
    pub total: usize,
    /// The table or the steps that failed.
    #[serde(default)]
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalCard {
    pub id: ProposalId,
    pub title: String,
    #[serde(default)]
    pub counts: Counts,
    #[serde(default)]
    pub summary: String,
    /// For the picture.
    pub change: ChangeId,
    #[serde(default)]
    pub outcome: Option<ProposalOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOutcome {
    Accepted,
    Rejected,
    /// It no longer fits the circuit, or the AI took it back.
    Withdrawn,
}

/// What became of the changes of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Kept,
    Undone,
}

/// Where a message of the user is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Sending,
    Sent,
    /// Not sent, or not confirmed.
    Lost(Loss),
}

/// [`SendFailure`], in a form that can be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Loss {
    Busy,
    NotReady,
    NotConfirmed,
    Cancelled,
    Ended,
}

impl From<SendFailure> for Loss {
    fn from(why: SendFailure) -> Self {
        match why {
            SendFailure::Busy => Self::Busy,
            SendFailure::NotReady => Self::NotReady,
            SendFailure::NotConfirmed => Self::NotConfirmed,
            SendFailure::Cancelled => Self::Cancelled,
            SendFailure::Ended => Self::Ended,
        }
    }
}

impl Loss {
    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            Self::Busy => "Not sent: the AI was busy.",
            Self::NotReady => "Not sent: the AI program is showing a question.",
            Self::NotConfirmed => "The AI did not confirm this message.",
            Self::Cancelled => "Stopped before it was sent.",
            Self::Ended => "Not sent: the AI program closed.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// The button below a notice of bitwerk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Offer {
    #[default]
    Nothing,
    /// Sends the last message again.
    Retry,
    /// Shows the terminal, for example to log in.
    Terminal,
    /// Starts the AI again.
    Restart,
    /// Starts an empty chat.
    NewChat,
    /// Opens the choice of the AI program.
    Setup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Allowed,
    AllowedInChat,
    Denied,
    TimedOut,
    Cancelled,
}

impl From<ApprovalOutcome> for Verdict {
    fn from(outcome: ApprovalOutcome) -> Self {
        match outcome {
            ApprovalOutcome::Allowed => Self::Allowed,
            ApprovalOutcome::Denied => Self::Denied,
            ApprovalOutcome::TimedOut => Self::TimedOut,
            ApprovalOutcome::Cancelled => Self::Cancelled,
        }
    }
}

/// One thing in the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    User {
        text: String,
        #[serde(default)]
        selection: Vec<String>,
        delivery: Delivery,
    },
    /// Written by the AI. Always drawn as plain text without a frame, so
    /// that it cannot imitate the cards below.
    Ai {
        text: String,
        /// The text the AI tool ended with; the AI did not use `bwerk`.
        #[serde(default)]
        fallback: bool,
    },
    Ask {
        text: String,
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        answer: Option<String>,
    },
    Change(ChangeCard),
    Test(TestCard),
    Proposal(ProposalCard),
    /// Keep, Undo or Compare for everything one request changed.
    Review {
        changes: Vec<ChangeId>,
        #[serde(default)]
        decision: Option<Decision>,
    },
    /// An answered permission. Open ones are never in the list.
    Permission {
        title: String,
        detail: String,
        verdict: Verdict,
    },
    /// Written by bitwerk.
    Notice {
        level: Level,
        text: String,
        /// What the AI tool said, if anything.
        #[serde(default)]
        detail: String,
        #[serde(default)]
        offer: Offer,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    /// Seconds since 1970.
    pub at: u64,
    /// Number of the request it belongs to; 0 before the first one.
    #[serde(default)]
    pub request: u64,
    pub item: Item,
    /// Rises with every change, so that the window knows what to lay out
    /// again.
    #[serde(skip)]
    pub version: u32,
}

/// The messages and cards of one chat.
#[derive(Debug, Default)]
pub struct Conversation {
    entries: Vec<Entry>,
    next: u64,
    request: u64,
    /// The AI wrote something itself in this turn.
    spoke: bool,
    final_text: Option<String>,
    /// What the AI says it is doing now.
    pub progress: Option<String>,
    /// Entries before this id come from an earlier session: their buttons
    /// would act on things that no longer exist.
    live_from: u64,
    /// Entries to save.
    dirty: Vec<u64>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Conversation {
    /// A chat read from its file.
    pub fn restore(mut entries: Vec<Entry>) -> Self {
        entries.sort_by_key(|e| e.id);
        entries.dedup_by_key(|e| e.id);
        for entry in &mut entries {
            match &mut entry.item {
                Item::User { delivery, .. } if *delivery == Delivery::Sending => {
                    *delivery = Delivery::Lost(Loss::Ended);
                }
                Item::Change(ChangeCard { status, .. }) | Item::Test(TestCard { status, .. })
                    if *status == Status::Running =>
                {
                    *status = Status::Failed;
                }
                _ => {}
            }
        }
        // An id at the very end of the range must not stop new messages.
        entries.retain(|e| e.id < u64::MAX / 2);
        let next = entries.last().map_or(0, |e| e.id + 1);
        let request = entries.iter().map(|e| e.request).max().unwrap_or(0).min(u64::MAX / 2);
        Self { entries, next, request, live_from: next, ..Self::default() }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_live(&self, entry: &Entry) -> bool {
        entry.id >= self.live_from
    }

    /// Number of the newest request.
    pub const fn request(&self) -> u64 {
        self.request
    }

    /// Entries that changed since the last call.
    pub fn take_dirty(&mut self) -> Vec<Entry> {
        let dirty = std::mem::take(&mut self.dirty);
        dirty.iter().filter_map(|id| self.entry(*id).cloned()).collect()
    }

    pub fn entry(&self, id: u64) -> Option<&Entry> {
        let at = self.entries.binary_search_by_key(&id, |e| e.id).ok()?;
        self.entries.get(at)
    }

    /// Changes an entry; the window and the file follow.
    pub fn change(&mut self, id: u64, change: impl FnOnce(&mut Item)) {
        if let Ok(at) = self.entries.binary_search_by_key(&id, |e| e.id)
            && let Some(entry) = self.entries.get_mut(at)
        {
            change(&mut entry.item);
            entry.version = entry.version.wrapping_add(1);
            self.touch(id);
        }
    }

    fn touch(&mut self, id: u64) {
        if !self.dirty.contains(&id) {
            self.dirty.push(id);
        }
    }

    pub fn push(&mut self, item: Item) -> u64 {
        let id = self.next;
        self.next += 1;
        self.entries.push(Entry { id, at: now(), request: self.request, item, version: 0 });
        self.touch(id);
        id
    }

    /// Finds the newest live entry that `wanted` accepts.
    fn find(&self, wanted: impl Fn(&Item) -> bool) -> Option<u64> {
        self.entries.iter().rev().take_while(|e| self.is_live(e)).find(|e| wanted(&e.item)).map(|e| e.id)
    }

    pub fn notice(&mut self, level: Level, text: impl Into<String>, detail: &str, offer: Offer) {
        let item = Item::Notice { level, text: text.into(), detail: clean(detail.trim(), MAX_RAW), offer };
        // Repeating the same notice would only push the conversation away.
        if self.entries.last().is_none_or(|last| last.item != item) {
            self.push(item);
        }
    }

    // ---- requests ------------------------------------------------------

    /// A message of the user goes out: a new request begins.
    pub fn send(&mut self, text: String, selection: Vec<String>) -> u64 {
        self.request += 1;
        self.begin_turn();
        // Going on without a decision means that the changes stay.
        self.settle(|_| true, Decision::Kept);
        let open = self.find(|i| matches!(i, Item::Ask { answer: None, .. }));
        if let Some(open) = open {
            let answer = text.clone();
            self.change(open, |item| {
                if let Item::Ask { answer: slot, .. } = item {
                    *slot = Some(answer);
                }
            });
        }
        self.push(Item::User { text, selection, delivery: Delivery::Sending })
    }

    /// The same message goes out once more.
    pub fn send_again(&mut self, id: u64) {
        self.begin_turn();
        self.deliver(id, Delivery::Sending);
    }

    fn begin_turn(&mut self) {
        self.spoke = false;
        self.final_text = None;
        self.progress = None;
    }

    pub fn deliver(&mut self, id: u64, to: Delivery) {
        self.change(id, |item| {
            if let Item::User { delivery, .. } = item {
                *delivery = to;
            }
        });
    }

    /// The program ended before it confirmed these messages.
    pub fn lose_unconfirmed(&mut self) {
        let open = |i: &Item| matches!(i, Item::User { delivery: Delivery::Sending, .. });
        while let Some(id) = self.find(open) {
            self.deliver(id, Delivery::Lost(Loss::Ended));
        }
    }

    /// Is there a question the user has not answered?
    pub fn open_question(&self) -> bool {
        self.find(|i| matches!(i, Item::Ask { answer: None, .. } | Item::User { .. }))
            .and_then(|id| self.entry(id))
            .is_some_and(|e| matches!(e.item, Item::Ask { .. }))
    }

    // ---- from the AI ---------------------------------------------------

    pub fn say(&mut self, text: &str) {
        let text = clean(text.trim(), MAX_CHAT_TEXT);
        if text.is_empty() {
            return;
        }
        self.spoke = true;
        self.final_text = None;
        // A late `say` with the text that already came as the final text.
        if let Some(last) = self.entries.last()
            && let Item::Ai { text: shown, fallback: true } = &last.item
            && same_text(shown, &text)
        {
            return;
        }
        self.push(Item::Ai { text, fallback: false });
    }

    pub fn ask(&mut self, text: &str, options: &[String]) {
        self.spoke = true;
        self.final_text = None;
        let options = options.iter().map(|o| clean(o.trim(), 200)).filter(|o| !o.is_empty()).take(12).collect();
        self.push(Item::Ask { text: clean(text.trim(), MAX_CHAT_TEXT), options, answer: None });
    }

    pub fn done(&mut self, text: &str) {
        self.say(text);
        self.progress = None;
        self.review();
    }

    pub fn final_text(&mut self, text: &str) {
        if !self.spoke {
            self.final_text = Some(clean(text.trim(), MAX_CHAT_TEXT));
        }
    }

    /// The AI stopped working.
    pub fn turn_finished(&mut self) {
        if let Some(text) = self.final_text.take()
            && !self.spoke
            && !text.is_empty()
        {
            self.push(Item::Ai { text, fallback: true });
        }
        self.begin_turn();
        // A card that never ended belongs to a command that was stopped.
        let running: Vec<u64> = self
            .entries
            .iter()
            .rev()
            .take_while(|e| self.is_live(e))
            .filter(|e| {
                matches!(
                    e.item,
                    Item::Change(ChangeCard { status: Status::Running, .. })
                        | Item::Test(TestCard { status: Status::Running, .. })
                )
            })
            .map(|e| e.id)
            .collect();
        for id in running {
            self.change(id, |item| {
                if let Item::Change(ChangeCard { status, .. }) | Item::Test(TestCard { status, .. }) = item {
                    *status = Status::Failed;
                }
            });
        }
        self.review();
    }

    pub fn circuit(&mut self, mut card: ChangeCard) {
        card.raw = clean(&card.raw, MAX_RAW);
        card.title = clean(&card.title, 200).replace('\n', " ");
        match self.find(|i| matches!(i, Item::Change(c) if c.id == card.id)) {
            Some(id) => self.change(id, |item| *item = Item::Change(card)),
            None => _ = self.push(Item::Change(card)),
        }
    }

    pub fn test(&mut self, mut card: TestCard) {
        card.raw = clean(&card.raw, MAX_RAW);
        card.title = clean(&card.title, 200).replace('\n', " ");
        match self.find(|i| matches!(i, Item::Test(t) if t.id == card.id)) {
            Some(id) => self.change(id, |item| *item = Item::Test(card)),
            None => _ = self.push(Item::Test(card)),
        }
    }

    pub fn proposal(&mut self, mut card: ProposalCard) {
        card.title = clean(&card.title, 200).replace('\n', " ");
        match self.find(|i| matches!(i, Item::Proposal(p) if p.id == card.id)) {
            Some(id) => self.change(id, |item| *item = Item::Proposal(card)),
            None => _ = self.push(Item::Proposal(card)),
        }
    }

    /// Records what became of a proposal; its title, if it was still open.
    pub fn proposal_settled(&mut self, proposal: &ProposalId, outcome: ProposalOutcome) -> Option<String> {
        let id = self.find(|i| matches!(i, Item::Proposal(p) if p.id == *proposal && p.outcome.is_none()))?;
        let mut title = None;
        self.change(id, |item| {
            if let Item::Proposal(card) = item {
                card.outcome = Some(outcome);
                title = Some(card.title.clone());
            }
        });
        title
    }

    // ---- the decision about changes --------------------------------------

    /// Offers Keep, Undo and Compare for all changes of this request.
    fn review(&mut self) {
        let request = self.request;
        let changes: Vec<ChangeId> = self
            .entries
            .iter()
            .filter(|e| e.request == request && self.is_live(e))
            .filter_map(|e| match &e.item {
                Item::Change(card) if card.status == Status::Done => Some(card.id.clone()),
                _ => None,
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        let shown = self
            .entries
            .iter()
            .filter(|e| e.request == request)
            .find_map(|e| if let Item::Review { changes, .. } = &e.item { Some((e.id, changes)) } else { None });
        match shown {
            Some((_, old)) if *old == changes => {}
            Some((id, _)) => self.change(id, |item| *item = Item::Review { changes, decision: None }),
            None => _ = self.push(Item::Review { changes, decision: None }),
        }
    }

    /// Records a decision for every open review that `wanted` accepts.
    pub fn settle(&mut self, wanted: impl Fn(&[ChangeId]) -> bool, to: Decision) {
        let open: Vec<u64> = self
            .entries
            .iter()
            .filter(|e| matches!(&e.item, Item::Review { changes, decision: None } if wanted(changes)))
            .map(|e| e.id)
            .collect();
        for id in open {
            self.change(id, |item| {
                if let Item::Review { decision, .. } = item {
                    *decision = Some(to);
                }
            });
        }
    }

    /// The newest message of the user.
    pub fn last_message(&self) -> Option<u64> {
        self.entries.iter().rev().find(|e| matches!(e.item, Item::User { .. })).map(|e| e.id)
    }

    /// The newest finished change of the current request.
    pub fn newest_change(&self) -> Option<u64> {
        let recent = self.entries.iter().rev().take_while(|e| e.request == self.request);
        recent.filter(|e| matches!(&e.item, Item::Change(c) if c.status == Status::Done)).map(|e| e.id).next()
    }
}

/// For the list of previous chats: the first message on one line.
pub fn short_title(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let line = clean(&words.join(" "), usize::MAX);
    if line.chars().count() <= 60 {
        return line;
    }
    let mut short: String = line.chars().take(58).collect();
    if let Some(space) = short.rfind(' ').filter(|at| *at > 30) {
        short.truncate(space);
    }
    short + "…"
}

fn same_text(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// Characters that change the direction or order of text around them, or
/// that cannot be seen. They could make an action look like another one.
pub const fn is_deceptive(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// Text from outside, ready to be shown: no control characters, and not
/// longer than `limit` characters.
pub fn clean(text: &str, limit: usize) -> String {
    let mut out: String = bw_term::clean_text(text).chars().filter(|c| !is_deceptive(*c)).take(limit).collect();
    if text.chars().nth(limit).is_some() {
        out.push('…');
    }
    out
}

/// An action that the user must judge: nothing is removed, hidden
/// characters become visible.
pub fn expose(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let hidden = (c.is_control() && c != '\n') || is_deceptive(c);
            let escape = hidden.then(|| c.escape_unicode());
            escape.into_iter().flatten().chain((!hidden).then_some(c))
        })
        .collect()
}

/// What to say about a failure, and which button helps.
pub const fn offer_for(reason: FailureReason) -> (Level, Offer) {
    use FailureReason as F;
    match reason {
        F::UsageLimit | F::Offline | F::ServerProblem | F::AnswerTooLong => (Level::Warning, Offer::Retry),
        F::LoginNeeded => (Level::Warning, Offer::Terminal),
        F::NotInstalled | F::TooOld => (Level::Error, Offer::Setup),
        F::CannotResume | F::Rejected => (Level::Error, Offer::NewChat),
        F::NotTrusted | F::CannotStart | F::Crashed => (Level::Error, Offer::Restart),
        F::MissingHelper | F::Billing | F::ModelUnavailable | F::Unknown => (Level::Error, Offer::Nothing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(id: &str, status: Status) -> ChangeCard {
        ChangeCard {
            id: ChangeId(id.into()),
            title: "Add gates".into(),
            status,
            counts: Counts { added: 2, ..Counts::default() },
            summary: String::new(),
            raw: String::new(),
        }
    }

    fn kinds(chat: &Conversation) -> Vec<&'static str> {
        chat.entries()
            .iter()
            .map(|e| match &e.item {
                Item::User { .. } => "user",
                Item::Ai { fallback: false, .. } => "ai",
                Item::Ai { fallback: true, .. } => "final",
                Item::Ask { .. } => "ask",
                Item::Change(_) => "change",
                Item::Test(_) => "test",
                Item::Proposal(_) => "proposal",
                Item::Review { .. } => "review",
                Item::Permission { .. } => "permission",
                Item::Notice { .. } => "notice",
            })
            .collect()
    }

    #[test]
    fn the_final_text_is_shown_only_when_the_ai_said_nothing() {
        let mut chat = Conversation::default();
        chat.send("hi".into(), vec![]);
        chat.final_text("Hello.");
        assert_eq!(kinds(&chat), ["user"], "not before the turn ended");
        chat.turn_finished();
        assert_eq!(kinds(&chat), ["user", "final"]);

        chat.send("again".into(), vec![]);
        chat.say("Hello again.");
        chat.final_text("OK");
        chat.turn_finished();
        assert_eq!(kinds(&chat), ["user", "final", "user", "ai"]);

        // The command arrives after the fallback was shown.
        chat.send("third".into(), vec![]);
        chat.final_text("All  done.");
        chat.turn_finished();
        chat.done("All done.");
        assert_eq!(kinds(&chat)[4..], ["user", "final"]);
        // Empty texts are never shown.
        chat.send("fourth".into(), vec![]);
        chat.final_text("  ");
        chat.say(" \n");
        chat.turn_finished();
        assert_eq!(kinds(&chat)[6..], ["user"]);
    }

    #[test]
    fn one_review_covers_a_request_and_follows_late_changes() {
        let mut chat = Conversation::default();
        chat.send("build".into(), vec![]);
        chat.circuit(change("c1", Status::Running));
        chat.circuit(change("c1", Status::Done));
        chat.circuit(change("bad", Status::Failed));
        chat.done("Done.");
        chat.circuit(change("c2", Status::Done));
        chat.turn_finished();
        assert_eq!(kinds(&chat), ["user", "change", "change", "ai", "review", "change"]);
        let Item::Review { changes, decision: None } = &chat.entries()[4].item else { panic!() };
        assert_eq!(changes, &[ChangeId("c1".into()), ChangeId("c2".into())]);
        // The next message keeps them, without asking again.
        chat.send("more".into(), vec![]);
        assert!(matches!(chat.entries()[4].item, Item::Review { decision: Some(Decision::Kept), .. }));
        chat.turn_finished();
        assert_eq!(kinds(&chat).len(), 7, "a request without changes has no review");
    }

    #[test]
    fn running_cards_end_with_the_turn() {
        let mut chat = Conversation::default();
        chat.send("build".into(), vec![]);
        chat.circuit(change("c1", Status::Running));
        chat.turn_finished();
        assert!(matches!(&chat.entries()[1].item, Item::Change(c) if c.status == Status::Failed));
        assert_eq!(kinds(&chat), ["user", "change"]);
    }

    #[test]
    fn a_question_is_answered_by_the_next_message() {
        let mut chat = Conversation::default();
        chat.send("count".into(), vec![]);
        chat.ask("To 9 or 15?", &["9".into(), " ".into(), "15".into()]);
        chat.turn_finished();
        assert!(chat.open_question());
        chat.send("9".into(), vec![]);
        assert!(!chat.open_question());
        let Item::Ask { options, answer, .. } = &chat.entries()[1].item else { panic!() };
        assert_eq!((options.len(), answer.as_deref()), (2, Some("9")));
    }

    #[test]
    fn a_restored_chat_has_no_live_buttons() {
        let mut chat = Conversation::default();
        chat.send("build".into(), vec!["U1".into()]);
        chat.circuit(change("c1", Status::Running));
        let saved: Vec<String> = chat.entries().iter().map(|e| serde_json::to_string(e).unwrap()).collect();
        let read = saved.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
        let mut chat = Conversation::restore(read);
        assert!(matches!(chat.entries()[0].item, Item::User { delivery: Delivery::Lost(Loss::Ended), .. }));
        assert!(chat.entries().iter().all(|e| !chat.is_live(e)));
        // The same change id again is a new card.
        chat.circuit(change("c1", Status::Done));
        assert_eq!(kinds(&chat), ["user", "change", "change"]);
        assert!(chat.is_live(&chat.entries()[2]) && chat.entries()[2].id > chat.entries()[1].id);
    }

    #[test]
    fn counts_in_words() {
        let counts = Counts { added: 6, connected: 1, ..Counts::default() };
        assert_eq!(counts.describe().unwrap(), "Added 6 components, made 1 connection");
        assert_eq!(Counts::default().describe(), None);
        assert_eq!(counts.describe_plan().unwrap(), "Adds 6 components, makes 1 connection");
        let counts = Counts { changed: 1, disconnected: 2, ..Counts::default() };
        assert_eq!(counts.describe().unwrap(), "Changed 1 component, removed 2 connections");
    }

    #[test]
    fn hidden_characters_are_removed_or_made_visible() {
        assert_eq!(clean("a\x1b[31mb\u{202e}c\u{200b}\r\nd", 99), "a[31mbc\nd");
        assert_eq!(clean("abcdef", 3), "abc…");
        assert_eq!(expose("rm \u{202e}x\n\x07"), "rm \\u{202e}x\n\\u{7}");
        assert_eq!(short_title("  Build\n a   half adder "), "Build a half adder");
        let long = short_title(&"words ".repeat(40));
        assert!(long.chars().count() <= 60 && long.ends_with("words…"), "{long}");
    }
}
