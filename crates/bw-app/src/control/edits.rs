//! Batches of the AI: planned on a worker thread, applied on the UI thread.
//!
//! A batch is planned on a snapshot. It is applied only if nothing changed
//! in the meantime; otherwise it is planned again on the new circuit, so an
//! edit of the user is never lost. One batch is under way at a time, in the
//! order in which they came. While the user drags something or draws a wire,
//! a finished plan waits for a moment.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_control::{ErrorInfo, Limits, diff::Counts, plan::PlanInfo};
use bw_core::{Circuit, Edit};
use bw_io::library::LibEntry;
use bw_proto::{ErrorCode, Line};

use super::draft::Draft;
use super::gate::{Ticket, workspace_closed};
use super::requests::{to_data, with_parts};
use super::{Access, Note, Task, Waiting, off_thread};
use crate::app::BitwerkApp;
use crate::journal::Origin;

/// How often a batch is planned again because the circuit changed.
const MAX_TRIES: u32 = 5;
/// Longest wait for the user to finish a drag or a wire.
pub(super) const BUSY_WAIT: Duration = Duration::from_secs(2);
/// How often to look whether the user has finished.
pub(super) const BUSY_LOOK: Duration = Duration::from_millis(30);

/// One batch on its way.
pub(super) struct EditJob {
    ticket: Ticket,
    title: String,
    ops: Arc<[Line]>,
    dry_run: bool,
    propose: bool,
    tries: u32,
}

impl EditJob {
    pub(super) fn new(ticket: Ticket, title: String, ops: Vec<Line>, dry_run: bool, propose: bool) -> Self {
        Self { ticket, title, ops: ops.into(), dry_run, propose, tries: 0 }
    }
}

/// A batch that can be applied, without the copy it was tried on.
pub(super) struct Planned {
    pub title: String,
    pub edits: Vec<Edit>,
    /// The circuit afterwards, for a proposal.
    pub circuit: Arc<Circuit>,
    pub text: String,
    pub info: PlanInfo,
    /// What changed compared with the real circuit: for a proposal, all its
    /// batches together.
    pub counts: Counts,
    pub whole: String,
}

/// Plans a batch on `circuit`. `real` is where the changes are counted from.
fn plan(circuit: &Circuit, real: &Circuit, title: &str, ops: &[Line], user: &[LibEntry]) -> Result<Planned, ErrorInfo> {
    let p = with_parts(user, |parts| bw_control::plan(circuit, title, ops, &Limits::default(), parts))?;
    let answer = p.answer();
    let all = bw_control::diff(real, &p.circuit);
    Ok(Planned {
        title: p.title,
        edits: p.edits,
        circuit: Arc::new(p.circuit),
        text: answer.text,
        info: answer.data,
        counts: all.counts,
        whole: all.summary,
    })
}

/// What a plan was made on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Base {
    /// The real circuit at this revision.
    Circuit(u64),
    /// The open proposal with this number and version.
    Draft(u64, u64),
    /// A new proposal.
    NewDraft,
}

/// A plan that is there but not applied yet.
struct Ready {
    job: EditJob,
    base: Base,
    /// The circuit the plan was made on.
    circuit: Arc<Circuit>,
    result: Result<Planned, ErrorInfo>,
    since: Instant,
}

#[derive(Default)]
pub(super) struct Edits {
    queue: VecDeque<EditJob>,
    /// A worker thread plans the first one.
    planning: bool,
    ready: Option<Box<Ready>>,
}

impl Edits {
    /// No batch is on its way.
    #[cfg(all(test, unix))]
    pub(super) fn is_idle(&self) -> bool {
        !self.planning && self.ready.is_none() && self.queue.is_empty()
    }

    /// Answers everything that has not been applied.
    pub(super) fn refuse_all(&mut self, error: &ErrorInfo) {
        let ready = self.ready.take().map(|r| r.job);
        for job in ready.into_iter().chain(self.queue.drain(..)) {
            job.ticket.refuse(error.clone());
        }
    }
}

pub(super) fn busy() -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Busy, "the user is moving or drawing something right now")
        .with_hint("nothing was changed; try again in a moment")
}

/// A change or a proposal that the user must first allow.
fn denied(message: &str, hint: &str) -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Denied, message).with_hint(hint)
}

impl BitwerkApp {
    /// Why this session may not change anything now, if so.
    pub(super) fn may_change(&self, _session: &str) -> Option<ErrorInfo> {
        if self.control.paused {
            return Some(denied("the user paused the AI", "nothing was changed; end your turn and wait for the user"));
        }
        (self.control.access() == Access::View).then(|| {
            denied(
                "the user allows only looking (View only)",
                "`bwerk table` and `bwerk bench` still work; tell the user what you would change",
            )
        })
    }

    /// Where a batch goes, or why it may not.
    fn base_of(&self, job: &EditJob) -> Result<Base, ErrorInfo> {
        if !job.dry_run
            && let Some(e) = self.may_change(&job.ticket.session)
        {
            return Err(e);
        }
        let propose = job.propose || (self.control.access() == Access::Review && !job.dry_run);
        match &self.control.draft {
            Some(d) if d.session == job.ticket.session => Ok(Base::Draft(d.number, d.version)),
            Some(_) if propose => Err(denied(
                "another chat has an open proposal, and a project has only one",
                "wait until the user has decided about it",
            )),
            _ if propose => Ok(Base::NewDraft),
            _ => Ok(Base::Circuit(self.journal.rev())),
        }
    }

    pub(super) fn edit_request(&mut self, job: EditJob) {
        self.control.edits.queue.push_back(job);
        self.plan_next();
    }

    /// Has a worker thread plan the next batch, if none is under way.
    fn plan_next(&mut self) {
        while !self.control.edits.planning && self.control.edits.ready.is_none() {
            let Some(job) = self.control.edits.queue.pop_front() else { return };
            if job.ticket.cancelled() {
                continue;
            }
            let base = match (self.stale(job.ticket.if_rev), self.base_of(&job)) {
                (Some(e), _) | (None, Err(e)) => {
                    self.refuse_edit(job, e);
                    continue;
                }
                (None, Ok(base)) => base,
            };
            let circuit = self.circuit_for(&job.ticket.session);
            let real = match (&self.control.draft, base) {
                (Some(d), Base::Draft(..)) => Arc::clone(&d.base),
                _ => Arc::clone(&circuit),
            };
            let user = self.parts.user_parts();
            let post = self.postbox();
            self.control.edits.planning = true;
            let (title, ops) = (job.title.clone(), Arc::clone(&job.ops));
            // The job stays with the task: if there is no thread, dropping
            // it answers the command and planning goes on.
            let done = PlanDone { post: Some(post) };
            off_thread(move || {
                let result = plan(&circuit, &real, &title, &ops, &user);
                // Freeing it can take a moment: not on the UI thread.
                drop(real);
                done.send(Box::new(move |app: &mut Self| {
                    app.control.edits.planning = false;
                    let ready = Ready { job, base, circuit, result, since: Instant::now() };
                    app.control.edits.ready = Some(Box::new(ready));
                    app.finish_edit();
                }));
            });
        }
    }

    fn refuse_edit(&mut self, job: EditJob, error: ErrorInfo) {
        let (session, title) = (job.ticket.session.clone(), job.title);
        self.tell(Note::EditFailed { session, title, raw: raw(&job.ops), error: error.clone() });
        job.ticket.refuse(error);
    }

    /// Applies the plan that is ready, unless the user must finish first.
    /// Called again in every pass until it is gone.
    pub(super) fn finish_edit(&mut self) {
        let Some(ready) = self.control.edits.ready.take() else { return };
        if let Some(ready) = self.settle_edit(*ready) {
            self.control.edits.ready = Some(Box::new(ready));
            self.egui_ctx.request_repaint_after(BUSY_LOOK);
        }
        self.plan_next();
    }

    /// Gives the plan back if it has to wait.
    fn settle_edit(&mut self, mut ready: Ready) -> Option<Ready> {
        let ticket = &ready.job.ticket;
        if ticket.cancelled() {
            return None;
        }
        if self.control.workspace.as_ref().is_none_or(|w| w.id != ticket.workspace) {
            ready.job.ticket.refuse(workspace_closed());
            return None;
        }
        // The user may have changed the access, or decided about a proposal.
        let now = match self.base_of(&ready.job) {
            Ok(now) => now,
            Err(e) => {
                self.refuse_edit(ready.job, e);
                return None;
            }
        };
        if now != ready.base {
            if let Some(e) = self.stale(ready.job.ticket.if_rev) {
                self.refuse_edit(ready.job, e);
            } else if ready.job.tries >= MAX_TRIES {
                let error = ErrorInfo::new(ErrorCode::Busy, "the circuit keeps changing while this is prepared");
                ready.job.ticket.refuse(error.with_hint("nothing was changed; try again in a moment"));
            } else {
                ready.job.tries += 1;
                self.control.edits.queue.push_front(ready.job);
            }
            return None;
        }
        let planned = match ready.result {
            Ok(p) => p,
            Err(e) => {
                self.refuse_edit(ready.job, e);
                return None;
            }
        };
        if ready.job.dry_run {
            let text = format!("Dry run, nothing was changed. {}", planned.text);
            ready.job.ticket.answer(text, to_data(&planned.info));
            return None;
        }
        if planned.edits.is_empty() {
            ready.job.ticket.answer(planned.text, to_data(&planned.info));
            return None;
        }
        if matches!(now, Base::Circuit(_)) {
            if self.user_is_busy() {
                if ready.since.elapsed() >= BUSY_WAIT {
                    ready.job.ticket.refuse(busy());
                    return None;
                }
                ready.result = Ok(planned);
                return Some(ready);
            }
            self.apply_planned(ready.job.ticket, &ready.job.ops, planned);
        } else {
            self.add_to_draft(ready.job.ticket, &ready.circuit, &ready.job.ops, planned);
        }
        None
    }

    /// Applies a plan made on the circuit as it is now.
    fn apply_planned(&mut self, mut ticket: Ticket, ops: &[Line], planned: Planned) {
        let origin = self.origin_of_session(&ticket.session);
        // Changes of the user that the planning took into account.
        self.stamp(&mut ticket);
        match self.apply_for_session(&ticket.session, &origin, planned.edits, &planned.title) {
            Ok((round, state)) => {
                self.tell(Note::Changed {
                    session: ticket.session.clone(),
                    round,
                    state,
                    title: planned.title,
                    counts: planned.counts,
                    notes: planned.info.notes.clone(),
                    raw: raw(ops),
                });
                ticket.rev = self.journal.rev();
                self.control.seen.insert(ticket.session.clone(), ticket.rev);
                ticket.answer(planned.text, to_data(&planned.info));
            }
            Err(e) => {
                tracing::error!("a planned batch was refused: {e}");
                let message = format!("the circuit refused the change: {e}");
                ticket.refuse(ErrorInfo::new(ErrorCode::Internal, message).with_hint("nothing was changed"));
            }
        }
    }

    fn add_to_draft(&mut self, mut ticket: Ticket, base: &Arc<Circuit>, ops: &Arc<[Line]>, planned: Planned) {
        let origin = self.origin_of_session(&ticket.session);
        let title = planned.title.clone();
        let (text, info) = (planned.text.clone(), to_data(&planned.info));
        if self.control.draft.is_none() {
            self.control.drafts += 1;
            let draft = Draft::new(self.control.drafts, &origin, &ticket.session, &title, base);
            self.control.draft = Some(draft);
        }
        // A person at a terminal has no turn that could end.
        let offered = ticket.is_external();
        if let Some(draft) = &mut self.control.draft {
            draft.add(ops, planned);
            draft.offered = offered;
        }
        self.journal.record_talk(&origin, format!("proposed '{title}'"));
        self.draft_changed();
        self.stamp(&mut ticket);
        ticket.answer(
            format!(
                "{text}This is in a proposal; the real circuit is unchanged. The user decides when your turn ends.\n"
            ),
            info,
        );
    }

    /// Calls `then` as soon as the user is not in the middle of something,
    /// or refuses after a moment.
    pub(super) fn when_idle(&mut self, ticket: Ticket, then: impl FnOnce(&mut Self, Ticket) + 'static) {
        if self.user_is_busy() {
            self.control.waiting.push(Waiting::Idle { since: Instant::now(), ticket, then: Box::new(then) });
        } else {
            then(self, ticket);
        }
    }

    /// `bwerk undo`: takes back the last step, if this session made it.
    pub(super) fn undo_request(&mut self, mut ticket: Ticket) {
        if let Some(e) = self.may_change(&ticket.session) {
            return ticket.refuse(e);
        }
        if let Some(e) = self.stale(ticket.if_rev) {
            return ticket.refuse(e);
        }
        if ticket.cancelled() {
            return;
        }
        if self.control.draft.as_ref().is_some_and(|d| d.session == ticket.session) {
            return self.undo_in_draft(ticket);
        }
        let origin = self.origin_of_session(&ticket.session);
        let step = self.history.current();
        let author = self.history.origin_of(step).cloned().unwrap_or_default();
        let title = self.history.label_of(step).unwrap_or_default().to_owned();
        if author.as_ai().is_none_or(|a| a.session != ticket.session) {
            let who = match &author {
                Origin::User if self.history.parent_of(step).is_none() => return ticket.refuse(nothing_to_undo()),
                Origin::User => "the user",
                Origin::Ai(_) => "another chat",
            };
            let message = format!("the last step, `{title}`, was made by {who}");
            return ticket.refuse(denied(&message, "only your own last step can be undone"));
        }
        if !self.undo_as(&origin) {
            return ticket.refuse(nothing_to_undo());
        }
        self.step_taken_back(step);
        self.tell(Note::TakenBack { session: ticket.session.clone(), step });
        ticket.rev = self.journal.rev();
        self.control.seen.insert(ticket.session.clone(), ticket.rev);
        ticket.ok(format!("Undid `{title}`."));
    }
}

/// The batch as the AI wrote it, for the opened card.
fn raw(ops: &[Line]) -> String {
    ops.iter().map(|l| l.op.to_string()).collect::<Vec<_>>().join("\n")
}

fn nothing_to_undo() -> ErrorInfo {
    ErrorInfo::new(ErrorCode::NotFound, "there is nothing to undo")
}

/// Makes sure that planning goes on whatever happens to the worker thread.
struct PlanDone<P: Fn(Task)> {
    post: Option<P>,
}

impl<P: Fn(Task)> PlanDone<P> {
    fn send(mut self, task: Task) {
        if let Some(post) = self.post.take() {
            post(task);
        }
    }
}

impl<P: Fn(Task)> Drop for PlanDone<P> {
    fn drop(&mut self) {
        if let Some(post) = self.post.take() {
            post(Box::new(|app| {
                app.control.edits.planning = false;
                app.plan_next();
            }));
        }
    }
}
