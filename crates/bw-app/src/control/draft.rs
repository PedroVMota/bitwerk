//! Proposals: changes the AI prepared on a copy, for the user to accept or
//! reject.
//!
//! While its proposal is open, the commands of a session read, change and
//! test the copy. The batches are remembered, not only their result: when
//! the real circuit changes meanwhile, they are planned again on it, off the
//! UI thread. The user therefore always sees and accepts the proposal on the
//! circuit as it is now. If it no longer fits, nothing can be applied.

use std::sync::Arc;

use bw_control::{ErrorInfo, Limits, diff::Counts};
use bw_core::{Circuit, Edit};
use bw_proto::{ErrorCode, Line};

use super::edits::Planned;
use super::gate::Ticket;
use super::requests::with_parts;
use super::{Access, Note, Task, off_thread};
use crate::app::BitwerkApp;
use crate::journal::Origin;

/// One batch of a proposal.
struct Step {
    title: String,
    ops: Arc<[Line]>,
    edits: Vec<Edit>,
    /// The copy before it.
    before: Arc<Circuit>,
}

/// The open proposal of the workspace.
pub struct Draft {
    /// Different for every proposal.
    pub number: u64,
    /// Rises whenever the copy changes.
    pub version: u64,
    pub session: String,
    /// Title of the first batch.
    pub title: String,
    /// The real circuit that the copy was made from.
    pub base: Arc<Circuit>,
    /// The copy with all changes.
    pub circuit: Arc<Circuit>,
    /// What all batches change together.
    pub counts: Counts,
    pub summary: String,
    steps: Vec<Step>,
    origin: Origin,
    /// The AI has finished: the user can decide.
    pub offered: bool,
    /// Why it does not fit the circuit any more.
    pub conflict: Option<String>,
    /// A worker thread plans it again.
    rebasing: bool,
    /// The circuit it was last planned on without success.
    tried: Option<Arc<Circuit>>,
    /// The user accepted; it is applied as soon as it is planned again.
    accepting: bool,
}

/// All batches planned again on another circuit.
struct Rebased {
    steps: Vec<Step>,
    circuit: Arc<Circuit>,
    counts: Counts,
    summary: String,
}

fn rebase(
    now: &Arc<Circuit>,
    steps: &[(String, Arc<[Line]>)],
    user: &[bw_io::library::LibEntry],
) -> Result<Rebased, ErrorInfo> {
    let mut circuit = Arc::clone(now);
    let mut new = Vec::with_capacity(steps.len());
    for (title, ops) in steps {
        let plan = with_parts(user, |p| bw_control::plan(&circuit, title, ops, &Limits::default(), p))?;
        let before = std::mem::replace(&mut circuit, Arc::new(plan.circuit));
        new.push(Step { title: title.clone(), ops: Arc::clone(ops), edits: plan.edits, before });
    }
    let all = bw_control::diff(now, &circuit);
    Ok(Rebased { steps: new, circuit, counts: all.counts, summary: all.summary })
}

impl Draft {
    pub(super) fn new(number: u64, origin: &Origin, session: &str, title: &str, base: &Arc<Circuit>) -> Self {
        Self {
            number,
            version: 0,
            session: session.into(),
            title: title.into(),
            base: Arc::clone(base),
            circuit: Arc::clone(base),
            counts: Counts::default(),
            summary: String::new(),
            steps: Vec::new(),
            origin: origin.clone(),
            offered: false,
            conflict: None,
            rebasing: false,
            tried: None,
            accepting: false,
        }
    }

    fn changed(&mut self) {
        self.version += 1;
        (self.conflict, self.tried, self.accepting) = (None, None, false);
    }

    pub(super) fn add(&mut self, ops: &Arc<[Line]>, planned: Planned) {
        let before = std::mem::replace(&mut self.circuit, planned.circuit);
        self.steps.push(Step { title: planned.title, ops: Arc::clone(ops), edits: planned.edits, before });
        (self.counts, self.summary) = (planned.counts, planned.whole);
        self.changed();
    }

    /// Removes the last batch and returns its title.
    fn take_back(&mut self) -> String {
        self.changed();
        self.steps.pop().map_or_else(String::new, |s| {
            self.circuit = s.before;
            s.title
        })
    }

    /// Titles of the batches, each with the copy after it.
    pub fn steps(&self) -> impl Iterator<Item = (&str, Arc<Circuit>)> {
        let after = self.steps.iter().skip(1).map(|s| &s.before).chain([&self.circuit]);
        self.steps.iter().zip(after).map(|(s, c)| (s.title.as_str(), Arc::clone(c)))
    }
}

impl BitwerkApp {
    /// The turn of a session ended: its proposal is ready for the user.
    pub(super) fn offer_draft(&mut self, session: &str) {
        if let Some(d) = self.control.draft.as_mut().filter(|d| d.session == session && !d.offered) {
            d.offered = true;
            self.draft_changed();
        }
    }

    /// The copy is another one now.
    pub(super) fn draft_changed(&mut self) {
        self.control.diff_wanted = true;
        self.tell(Note::DraftChanged);
    }

    /// The proposal is gone without a decision of the user.
    pub(super) fn drop_draft(&mut self) {
        if let Some(d) = self.control.draft.take() {
            self.control.diff_wanted = true;
            self.tell(Note::DraftDropped { number: d.number });
        }
    }

    /// Keeps the proposal up to date with the real circuit. Called in every
    /// pass.
    pub(super) fn tend_draft(&mut self) {
        let busy = self.user_is_busy();
        let Some(d) = &mut self.control.draft else { return };
        // The proposal holds the circuit it was made from, so every change
        // made a new one.
        let is_now = |c: &Arc<Circuit>| Arc::ptr_eq(c, &self.circuit);
        if is_now(&d.base) && d.conflict.is_some() && !d.rebasing {
            // The change that did not fit was undone.
            (d.conflict, d.tried) = (None, None);
            return self.draft_changed();
        }
        if d.rebasing || busy || is_now(&d.base) || d.tried.as_ref().is_some_and(is_now) {
            return;
        }
        d.rebasing = true;
        let (number, version) = (d.number, d.version);
        let steps: Vec<_> = d.steps.iter().map(|s| (s.title.clone(), Arc::clone(&s.ops))).collect();
        let (now, user, post) = (Arc::clone(&self.circuit), self.parts.user_parts(), self.postbox());
        off_thread(move || {
            let result = rebase(&now, &steps, &user);
            let task: Task = Box::new(move |app| app.draft_rebased(number, version, now, result));
            post(task);
        });
    }

    fn draft_rebased(&mut self, number: u64, version: u64, now: Arc<Circuit>, result: Result<Rebased, ErrorInfo>) {
        let Some(d) = self.control.draft.as_mut().filter(|d| d.number == number) else { return };
        d.rebasing = false;
        if d.version != version {
            return;
        }
        match result {
            Ok(new) => {
                let accepting = d.accepting;
                d.changed();
                (d.base, d.circuit, d.steps) = (now, new.circuit, new.steps);
                (d.counts, d.summary) = (new.counts, new.summary);
                self.draft_changed();
                if accepting {
                    self.accept_draft();
                }
            }
            Err(e) => {
                d.tried = Some(now);
                d.conflict = Some(e.message);
                let accepting = std::mem::take(&mut d.accepting);
                self.draft_changed();
                if accepting {
                    self.tell_conflict();
                }
            }
        }
    }

    fn tell_conflict(&mut self) {
        let Some(why) = self.control.draft.as_ref().and_then(|d| d.conflict.clone()) else { return };
        self.status = format!("The proposal no longer fits: {why}");
        self.tell(Note::DraftConflict { why });
    }

    /// The user accepts: everything becomes one step of the History, or
    /// nothing is applied and the conflict is shown.
    pub fn accept_draft(&mut self) {
        self.history_commit();
        let Some(d) = &mut self.control.draft else { return };
        if !d.offered {
            self.status = "The AI is still working on this proposal".into();
            return;
        }
        if !Arc::ptr_eq(&d.base, &self.circuit) {
            if d.tried.as_ref().is_some_and(|c| Arc::ptr_eq(c, &self.circuit)) {
                return self.tell_conflict();
            }
            d.accepting = true;
            return self.tend_draft();
        }
        let Some(d) = self.control.draft.take() else { return };
        self.control.diff_wanted = true;
        let edits: Vec<Edit> = d.steps.iter().flat_map(|s| s.edits.iter().cloned()).collect();
        if !edits.is_empty() {
            match self.apply_for_session(&d.session, &d.origin, edits, &d.title) {
                // The user has just looked at it: no marks and questions
                // again. It can still be undone.
                Ok((round, _)) => self.keep_round(&round),
                Err(e) => {
                    tracing::error!("an accepted proposal was refused: {e}");
                    self.control.draft = Some(Draft { conflict: Some(e.to_string()), ..d });
                    return self.tell_conflict();
                }
            }
        }
        self.status = format!("Accepted: {}", d.title);
        self.tell(Note::DraftAccepted { number: d.number });
    }

    /// The user rejects the proposal.
    pub fn reject_draft(&mut self) {
        let Some(d) = self.control.draft.take() else { return };
        self.control.diff_wanted = true;
        self.journal.record_talk(&Origin::User, format!("rejected the proposal '{}'", d.title));
        self.tell(Note::DraftRejected { number: d.number });
    }

    /// `bwerk undo` while a proposal is open: takes its last batch back.
    pub(super) fn undo_in_draft(&mut self, mut ticket: Ticket) {
        let origin = self.origin_of_session(&ticket.session);
        let Some(d) = &mut self.control.draft else { return };
        let title = d.take_back();
        if d.steps.is_empty() {
            self.drop_draft();
        } else {
            let (base, circuit) = (Arc::clone(&d.base), Arc::clone(&d.circuit));
            let (number, version, post) = (d.number, d.version, self.postbox());
            // Only the numbers on the card have to be worked out again.
            off_thread(move || {
                let all = bw_control::diff(&base, &circuit);
                post(Box::new(move |app| {
                    if let Some(d) = app.control.draft.as_mut().filter(|d| (d.number, d.version) == (number, version)) {
                        (d.counts, d.summary) = (all.counts, all.summary);
                        app.draft_changed();
                    }
                }));
            });
            self.draft_changed();
        }
        self.journal.record_talk(&origin, format!("took '{title}' out of the proposal"));
        self.stamp(&mut ticket);
        ticket.ok(format!("Took `{title}` out of the proposal."));
    }

    /// `bwerk draft discard`.
    pub(super) fn discard_request(&mut self, mut ticket: Ticket) {
        let Some(title) = self.control.draft.as_ref().filter(|d| d.session == ticket.session).map(|d| d.title.clone())
        else {
            let error = ErrorInfo::new(ErrorCode::NotFound, "you have no open proposal");
            return ticket.refuse(error.with_hint("your commands work on the real circuit"));
        };
        if ticket.cancelled() {
            return;
        }
        let origin = self.origin_of_session(&ticket.session);
        self.journal.record_talk(&origin, format!("dropped the proposal '{title}'"));
        self.drop_draft();
        self.stamp(&mut ticket);
        ticket.ok("The proposal is gone. Your commands work on the real circuit again.");
    }

    /// Changes what the AI may do in this workspace.
    pub fn set_access(&mut self, access: Access) {
        self.control.default_access = access;
        if let Some(w) = &mut self.control.workspace {
            w.record.access = access;
            if let Err(e) = w.store() {
                tracing::warn!("the access level was not stored: {e}");
            }
        }
    }
}
