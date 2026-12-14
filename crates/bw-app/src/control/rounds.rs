//! What the AI did for one message of the user, so that it can be shown,
//! compared, kept or undone as a whole.
//!
//! A round begins with the first batch after a message and remembers the
//! circuit before it. `after` is the circuit right after the last batch, so
//! that later changes of the user can be told apart from those of the AI.

use std::collections::VecDeque;
use std::sync::Arc;

use bw_core::{Circuit, Edit};
use bw_proto::ErrorInfo;

use super::gate::EXTERNAL;
use super::{Control, Note, Task, off_thread};
use crate::app::BitwerkApp;
use crate::batch::BatchError;
use crate::history::StateId;
use crate::journal::{About, Origin};

/// Rounds that can still be compared and undone as a whole. Older ones stay
/// in the History.
const MAX_ROUNDS: usize = 12;
/// How often undoing is prepared again because the circuit changed.
const MAX_TRIES: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The marks are on the canvas, the user has not decided.
    Open,
    Kept,
    Undone,
}

#[derive(Debug)]
pub struct Round {
    pub id: String,
    pub session: String,
    pub before: Arc<Circuit>,
    pub after: Arc<Circuit>,
    /// What the marks on the canvas are counted from: as `before`, until the
    /// user changes something too. Those changes must not look like the AI's.
    pub marked_from: Arc<Circuit>,
    /// History steps, oldest first.
    pub steps: Vec<StateId>,
    /// The state the first step was made from.
    start: StateId,
    /// Revisions before the first and after the last step.
    first_rev: u64,
    last_rev: u64,
    pub outcome: Outcome,
}

/// Undo of a whole round that needs a decision: the user has also changed
/// something.
#[derive(Debug)]
pub struct UndoChoice {
    pub round: String,
    /// What the user did meanwhile.
    pub changes: Vec<String>,
    /// Why the changes of the AI cannot be undone on their own.
    pub refused: Option<String>,
    /// Being prepared on a worker thread.
    pub working: bool,
}

impl Control {
    #[must_use]
    pub fn round(&self, id: &str) -> Option<&Round> {
        self.rounds.iter().find(|r| r.id == id)
    }

    fn round_mut(&mut self, id: &str) -> Option<&mut Round> {
        self.rounds.iter_mut().find(|r| r.id == id)
    }

    pub(super) fn round_count(&self) -> usize {
        self.rounds.len()
    }

    /// No round began after this one.
    pub(super) fn is_newest(&self, id: &str) -> bool {
        self.rounds.back().is_some_and(|r| r.id == id)
    }

    /// The newest round, if the user has not decided about it.
    #[must_use]
    pub fn open_round(&self) -> Option<&Round> {
        self.rounds.back().filter(|r| r.outcome == Outcome::Open)
    }
}

impl BitwerkApp {
    /// Applies edits for a session and counts them to its round. Returns the
    /// round and the new state.
    pub(super) fn apply_for_session(
        &mut self,
        session: &str,
        origin: &Origin,
        edits: Vec<Edit>,
        title: &str,
    ) -> Result<(String, StateId), BatchError> {
        self.history_commit();
        let (before, rev) = (Arc::clone(&self.circuit), self.journal.rev());
        let state = self.apply_batch(edits, title, origin)?;
        let request = origin.as_ai().and_then(|a| a.request.clone());
        // A person at a terminal sends no messages: each batch is a round.
        let id = request.unwrap_or_else(|| format!("{EXTERNAL}-{rev}"));
        let (after, last_rev) = (Arc::clone(&self.circuit), self.journal.rev());
        let start = self.history.parent_of(state).unwrap_or(state);
        let beside = self.control.round(&id).is_some_and(|r| self.changed_since(r));
        if let Some(r) = self.control.round_mut(&id).filter(|r| r.outcome != Outcome::Undone) {
            (r.after, r.last_rev, r.outcome) = (after, last_rev, Outcome::Open);
            if beside {
                r.marked_from = before;
            }
            r.steps.push(state);
        } else {
            // Going on means that the earlier changes are fine.
            for r in &mut self.control.rounds {
                if r.outcome == Outcome::Open {
                    r.outcome = Outcome::Kept;
                }
            }
            self.control.rounds.retain(|r| r.id != id);
            self.control.rounds.push_back(Round {
                id: id.clone(),
                session: session.into(),
                marked_from: Arc::clone(&before),
                before,
                after,
                steps: vec![state],
                start,
                first_rev: rev,
                last_rev,
                outcome: Outcome::Open,
            });
            while self.control.rounds.len() > MAX_ROUNDS {
                self.control.rounds.pop_front();
            }
        }
        self.control.diff_wanted = true;
        Ok((id, state))
    }

    /// Did someone else change the circuit after the last step of a round?
    pub(super) fn changed_since(&self, round: &Round) -> bool {
        let own = |o: &Origin| o.as_ai().is_some_and(|a| a.session == round.session);
        self.journal.since(round.last_rev).any(|c| c.about == About::Circuit && !own(&c.origin))
    }

    /// `bwerk undo` took back `step`.
    pub(super) fn step_taken_back(&mut self, step: StateId) {
        let (circuit, rev) = (Arc::clone(&self.circuit), self.journal.rev());
        if let Some(r) = self.control.rounds.iter_mut().find(|r| r.steps.contains(&step)) {
            r.steps.retain(|s| *s != step);
            (r.after, r.last_rev) = (circuit, rev);
            if r.steps.is_empty() {
                r.outcome = Outcome::Undone;
            }
        }
        self.control.diff_wanted = true;
    }

    /// A new message without a decision about the changes so far: they stay.
    pub(super) fn settle_rounds(&mut self) {
        let open = self.control.rounds.iter().filter(|r| r.outcome == Outcome::Open).map(|r| r.id.clone());
        for id in open.collect::<Vec<_>>() {
            self.keep_round(&id);
        }
    }

    /// The user is happy with a round: its marks go.
    pub fn keep_round(&mut self, id: &str) {
        if let Some(r) = self.control.round_mut(id).filter(|r| r.outcome == Outcome::Open) {
            r.outcome = Outcome::Kept;
            self.tell(Note::RoundKept { round: id.into() });
        }
        self.control.diff_wanted = true;
    }

    /// What others changed since a round began, in words.
    fn changes_beside(&self, round: &Round) -> Vec<String> {
        let own = |o: &Origin| o.as_ai().is_some_and(|a| a.session == round.session);
        self.journal
            .since(round.first_rev)
            // Trying the circuit out does not count as work on it.
            .filter(|c| c.about == About::Circuit && (!own(&c.origin) || c.rev > round.last_rev))
            .map(|c| if c.origin == Origin::User { format!("you {}", c.text) } else { format!("the AI: {}", c.text) })
            .collect()
    }

    /// Undoes a whole round, or asks how if the user changed something too.
    pub fn undo_round(&mut self, id: &str) {
        self.history_commit();
        let Some(r) = self.control.round(id).filter(|r| r.outcome != Outcome::Undone) else { return };
        let changes = self.changes_beside(r);
        let complete = self.journal.complete_since(r.first_rev);
        if changes.is_empty() && complete && self.history.circuit_of(r.start).is_some() {
            self.return_before_round(id);
        } else {
            let (round, working) = (id.to_owned(), false);
            self.control.undo_choice = Some(UndoChoice { round, changes, refused: None, working });
        }
    }

    /// Goes back to the state before a round. What came after it stays in
    /// the History as a branch.
    pub fn return_before_round(&mut self, id: &str) {
        self.control.undo_choice = None;
        let Some((start, before)) = self.control.round(id).map(|r| (r.start, Arc::clone(&r.before))) else { return };
        let there = self.history.circuit_of(start).is_some_and(|c| c.content_eq(&before));
        if there && (self.history.current() == start || self.history_goto(start, &Origin::User)) {
            self.round_undone(id);
            let running = self.sim.snapshot().state != bw_sim::RunState::Stopped;
            let again = if running { "; the simulation started again" } else { "" };
            self.status = format!("Undid the changes of the AI{again}");
        } else {
            self.status = "That state is no longer in the History".into();
        }
    }

    fn round_undone(&mut self, id: &str) {
        if let Some(r) = self.control.round_mut(id) {
            r.outcome = Outcome::Undone;
        }
        self.tell(Note::RoundUndone { round: id.into() });
        self.control.diff_wanted = true;
    }

    /// Undoes only what the AI changed, and keeps the work of the user.
    pub fn undo_only_ai(&mut self, id: &str) {
        self.undo_only_ai_try(id.to_owned(), 0);
    }

    fn undo_only_ai_try(&mut self, id: String, tries: u32) {
        self.history_commit();
        let Some(r) = self.control.round(&id) else { return };
        let (before, after, now) = (Arc::clone(&r.before), Arc::clone(&r.after), Arc::clone(&self.circuit));
        if let Some(choice) = &mut self.control.undo_choice {
            choice.working = true;
        }
        let post = self.postbox();
        off_thread(move || {
            let result = bw_control::inverse_for(&before, &after, &now);
            let task: Task = Box::new(move |app| app.undo_prepared(id, &now, result, tries));
            post(task);
        });
    }

    fn undo_prepared(
        &mut self,
        id: String,
        base: &Arc<Circuit>,
        result: Result<bw_control::Undo, ErrorInfo>,
        tries: u32,
    ) {
        self.history_commit();
        if self.control.round(&id).is_none() {
            self.control.undo_choice = None;
            return;
        }
        // While a snapshot is held, every change makes a new circuit.
        if !Arc::ptr_eq(base, &self.circuit) && tries < MAX_TRIES {
            return self.undo_only_ai_try(id, tries + 1);
        }
        let applied = result.map_err(|e| e.message).and_then(|undo| {
            if undo.edits.is_empty() {
                return Ok(undo.notes);
            }
            let label = "Undo the AI's changes";
            self.apply_batch(undo.edits, label, &Origin::User).map(|_| undo.notes).map_err(|e| e.to_string())
        });
        match applied {
            Ok(notes) => {
                self.control.undo_choice = None;
                self.round_undone(&id);
                self.status = if notes.is_empty() {
                    "Undid only the changes of the AI".into()
                } else {
                    format!("Undid only the changes of the AI ({})", notes.join("; "))
                };
            }
            Err(e) => match &mut self.control.undo_choice {
                Some(choice) => (choice.refused, choice.working) = (Some(e), false),
                None => self.status = format!("Could not undo: {e}"),
            },
        }
    }
}

/// Newest last.
pub type Rounds = VecDeque<Round>;
