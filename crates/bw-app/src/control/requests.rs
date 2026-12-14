//! What each `bwerk` command does.
//!
//! Commands that look at the circuit or test it work on a snapshot, each on
//! a thread of its own (there are at most 16 at once), and answer from
//! there. Those that change something come back to the UI thread for it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_control::{Answer, Names, TestLimits, kinds::Part};
use bw_core::Circuit;
use bw_io::library::LibEntry;
use bw_proto::{Command, ErrorCode, ErrorInfo, MAX_CHAT_TEXT, Reply};
use bw_sim::RunState;
use serde::Serialize;
use serde_json::json;

use super::edits::EditJob;
use super::gate::{Ticket, workspace_closed};
use super::{Note, Task, Waiting, off_thread};
use crate::app::BitwerkApp;
use crate::journal::{Change, Origin};

/// Selected components that are listed.
const MAX_SELECTED: usize = 100;
/// Changes that are listed.
const MAX_EVENTS: usize = 200;
/// Longest labels and options of a question.
const MAX_OPTION: usize = 200;
const MAX_OPTIONS: usize = 12;

/// Parts that `add` can place, besides the macros of the project.
pub(super) fn with_parts<T>(user: &[LibEntry], f: impl FnOnce(&[Part<'_>]) -> T) -> T {
    let all = bw_io::library::builtin().iter().chain(user);
    let parts: Vec<Part<'_>> = all.map(|e| Part { key: &e.key, table: &e.file.table, root: e.file.root }).collect();
    f(&parts)
}

/// Data for a reply; only maps with keys that are not text could fail.
pub(super) fn to_data<T: Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or_default()
}

fn reply<T: Serialize>(result: Result<Answer<T>, ErrorInfo>) -> Reply {
    match result {
        Ok(a) => Reply { result: a.json(), ..Reply::success(a.text) },
        Err(e) => Reply::failure(e),
    }
}

/// `user: moved U1`.
fn change_line(c: &Change) -> String {
    let who = c.origin.as_ai().map_or("user", |a| a.name.as_str());
    format!("{} {who}: {}", c.rev, c.text)
}

impl BitwerkApp {
    /// How a worker thread gives something back to the UI thread.
    pub(super) fn postbox(&self) -> impl Fn(Task) + Clone + Send + 'static {
        let (tasks, ctx) = (self.control.tasks.0.clone(), self.egui_ctx.clone());
        move |task| {
            if tasks.send(task).is_ok() {
                ctx.request_repaint();
            }
        }
    }

    /// Notes in a ticket the state that its reply talks about, and what the
    /// user changed since the last command of the same session.
    pub(super) fn stamp(&mut self, ticket: &mut Ticket) {
        let rev = self.journal.rev();
        if let Some(seen) = self.control.seen.insert(ticket.session.clone(), rev) {
            let n = u32::try_from(self.journal.user_changes_since(seen)).unwrap_or(u32::MAX);
            ticket.user_changes = ticket.user_changes.saturating_add(n);
        }
        ticket.rev = rev;
    }

    /// The circuit a session works on: its draft while one is open.
    pub(super) fn circuit_for(&self, session: &str) -> Arc<Circuit> {
        let draft = self.control.draft.as_ref().filter(|d| d.session == session);
        draft.map_or_else(|| Arc::clone(&self.circuit), |d| Arc::clone(&d.circuit))
    }

    /// The circuit changed since `if_rev`?
    pub(super) fn stale(&self, if_rev: Option<u64>) -> Option<ErrorInfo> {
        let rev = if_rev.filter(|r| *r != self.journal.rev())?;
        let mut what: Vec<String> = self.journal.since(rev).take(6).map(change_line).collect();
        if what.len() > 5 {
            what.truncate(5);
            what.push("…".into());
        }
        let what = if what.is_empty() { String::new() } else { format!(": {}", what.join("; ")) };
        Some(
            ErrorInfo::new(ErrorCode::Stale, format!("the circuit is not at revision {rev} any more{what}"))
                .with_hint("look again with `bwerk show` before you repeat the change"),
        )
    }

    /// Answers with `f` of the session's circuit, from a worker thread.
    fn look<T: Serialize>(
        &self,
        ticket: Ticket,
        f: impl FnOnce(&Circuit) -> Result<Answer<T>, ErrorInfo> + Send + 'static,
    ) {
        let circuit = self.circuit_for(&ticket.session);
        off_thread(move || ticket.send(reply(f(&circuit))));
    }

    /// One command that was let in.
    #[allow(clippy::too_many_lines, reason = "one arm per command")]
    pub(super) fn control_request(&mut self, mut ticket: Ticket, command: Command) {
        if ticket.cancelled() {
            return;
        }
        if self.control.workspace.as_ref().is_none_or(|w| w.id != ticket.workspace) {
            return ticket.refuse(workspace_closed());
        }
        self.stamp(&mut ticket);
        self.tell_activity(&command, ticket.is_external());
        match command {
            Command::Workspaces => self.list_workspaces(ticket),
            Command::Status => self.status_request(ticket),
            Command::Show(args) => self.look(ticket, move |c| bw_control::show(c, &args)),
            Command::Describe { target } => self.when_values_are_known(ticket, move |ticket, circuit, live| {
                ticket.send(reply(bw_control::describe(&circuit, &target, live)));
            }),
            Command::Kinds { names } => {
                let (circuit, user) = (self.circuit_for(&ticket.session), self.parts.user_parts());
                off_thread(move || {
                    ticket.send(reply(with_parts(&user, |p| bw_control::kinds(&circuit, p, &names))));
                });
            }
            Command::Parts { search } => {
                let user = self.parts.user_parts();
                off_thread(move || {
                    let answer = with_parts(&user, |p| bw_control::parts(p, search.as_deref()));
                    ticket.send(reply(Ok(answer)));
                });
            }
            Command::Selection => self.selection_request(ticket),
            Command::Check => self.look(ticket, |c| Ok(bw_control::check(c))),
            Command::Events { since, wait_secs } => {
                let until = Instant::now() + Duration::from_secs(u64::from(wait_secs));
                self.control.waiting.push(Waiting::Events { until, since, ticket });
            }
            Command::Apply { title, ops, dry_run } => {
                self.edit_request(EditJob::new(ticket, title, ops, dry_run, false));
            }
            Command::Propose { title, ops } => self.edit_request(EditJob::new(ticket, title, ops, false, true)),
            Command::DraftDiscard => self.discard_request(ticket),
            Command::Undo => self.when_idle(ticket, Self::undo_request),
            Command::Sim(action) => self.sim_request(ticket, action),
            Command::Switch { target, on } => {
                self.when_idle(ticket, move |app, ticket| app.switch_request(ticket, &target, on));
            }
            Command::Read { targets } => self.read_request(ticket, targets),
            Command::Table { inputs, outputs, expect } => {
                let circuit = self.circuit_for(&ticket.session);
                let what = format!("{} → {}", inputs.join(", "), outputs.join(", "));
                self.test(ticket, what, move || {
                    let t = bw_control::table(&circuit, &inputs, &outputs, expect.as_deref(), &TestLimits::default())?;
                    let total = if t.data.passed.is_some() { t.data.rows } else { 0 };
                    Ok(Tested { passed: total - wrong_rows(&t.data), total, result: t.json(), text: t.text })
                });
            }
            Command::Bench { steps } => {
                let circuit = self.circuit_for(&ticket.session);
                let what = format!("{} step{}", steps.len(), if steps.len() == 1 { "" } else { "s" });
                self.test(ticket, what, move || {
                    let b = bw_control::bench(&circuit, &steps, &TestLimits::default())?;
                    let (total, wrong) = (b.data.checked, b.data.wrong.len());
                    Ok(Tested { passed: total.saturating_sub(wrong), total, result: b.json(), text: b.text })
                });
            }
            Command::File { action, path } => self.file_request(ticket, action, path.as_deref()),
            Command::Say { text, show } => {
                let Some((ticket, text)) = self.spoken(ticket, &text) else { return };
                let (ids, unknown) = self.components_named(&ticket.session, &show);
                let session = ticket.session.clone();
                self.tell(Note::Said { session, text, show: ids });
                let unknown = unknown.join(", ");
                ticket.ok(if unknown.is_empty() { String::new() } else { format!("sent; not found: {unknown}") });
            }
            Command::Progress { text } => {
                let Some((ticket, text)) = self.spoken(ticket, &text) else { return };
                self.tell(Note::Progress { session: ticket.session.clone(), text });
                ticket.ok("");
            }
            Command::Ask { text, options } => {
                let Some((ticket, text)) = self.spoken(ticket, &text) else { return };
                let options: Vec<String> =
                    options.iter().take(MAX_OPTIONS).map(|o| o.chars().take(MAX_OPTION).collect()).collect();
                self.tell(Note::Asked { session: ticket.session.clone(), text, options });
                ticket.ok("sent; end your turn now, the answer arrives as the next message");
            }
            Command::Done { text } => {
                let Some((ticket, text)) = self.spoken(ticket, &text) else { return };
                self.tell(Note::Finished { session: ticket.session.clone(), text });
                ticket.ok("");
            }
            // Delivered by the `bw-control` thread.
            Command::Hook { .. } => ticket.ok(""),
        }
    }

    /// A text for the chat, if this is a session that has one.
    fn spoken(&self, ticket: Ticket, text: &str) -> Option<(Ticket, String)> {
        if !self.control.sessions.iter().any(|s| s.id == ticket.session) {
            ticket.refuse(
                ErrorInfo::new(ErrorCode::Denied, "only an AI session of bitwerk can write in the chat")
                    .with_hint("commands that look at or change the circuit work without one"),
            );
            return None;
        }
        if text.chars().count() > MAX_CHAT_TEXT {
            let message = format!("the message is too long, at most {MAX_CHAT_TEXT} characters");
            ticket.refuse(ErrorInfo::new(ErrorCode::TooLarge, message).with_hint("split it into several messages"));
            return None;
        }
        let text = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        Some((ticket, text))
    }

    /// Components of the session's circuit by name, and the unknown names.
    fn components_named(&self, session: &str, names: &[String]) -> (Vec<bw_core::ComponentId>, Vec<String>) {
        let circuit = self.circuit_for(session);
        let lookup = Names::new(&circuit);
        let (mut ids, mut unknown) = (Vec::new(), Vec::new());
        for name in names.iter().take(MAX_SELECTED) {
            match lookup.component(name) {
                Ok(id) => ids.push(id),
                Err(_) => unknown.push(name.chars().take(40).collect()),
            }
        }
        (ids, unknown)
    }

    fn list_workspaces(&self, ticket: Ticket) {
        let file = self.path.as_ref().map(|p| p.display().to_string());
        let id = ticket.workspace.clone();
        let at = file.as_deref().unwrap_or("not saved yet");
        ticket.answer(format!("{} ({id}): {at}", self.name), json!([{ "id": id, "name": self.name, "file": file }]));
    }

    fn status_request(&self, ticket: Ticket) {
        use std::fmt::Write as _;
        let circuit = self.circuit_for(&ticket.session);
        let snap = self.sim.snapshot();
        let state = super::simulate::state_text(&self.circuit, &snap);
        let access = self.control.access();
        let mut text = format!(
            "Project {}{}\nFile: {}\nWorkspace {}, revision {}\n",
            self.name,
            if self.dirty { " (unsaved changes)" } else { "" },
            self.path.as_ref().map_or_else(|| "not saved yet".into(), |p| p.display().to_string()),
            ticket.workspace,
            ticket.rev,
        );
        let _ = writeln!(
            text,
            "Access: {}{}",
            access.name(),
            if self.control.paused { ", paused by the user" } else { "" }
        );
        let _ = writeln!(text, "Simulation: {state}");
        let draft = self.control.draft.as_ref();
        let own = draft.filter(|d| d.session == ticket.session);
        if let Some(d) = own {
            let _ = writeln!(
                text,
                "A proposal is open: `{}` ({}; {}). Your commands read, change and test it, not the real circuit; `bwerk draft discard` drops it.",
                d.title,
                d.summary,
                if d.offered { "waiting for the user" } else { "the user decides when your turn ends" },
            );
            if let Some(why) = &d.conflict {
                let _ = writeln!(text, "It no longer fits the real circuit, which the user changed: {why}");
            }
        } else if draft.is_some() {
            text.push_str("Another chat has an open proposal.\n");
        }
        let inside = self.current_def().and_then(|id| self.circuit.macros().def(id)).map(|d| d.name.clone());
        if let Some(name) = &inside {
            let _ = writeln!(text, "The user is looking inside the macro {name}.");
        }
        let extra = json!({
            "project": self.name,
            "file": self.path.as_ref().map(|p| p.display().to_string()),
            "unsaved": self.dirty,
            "access": access,
            "paused": self.control.paused,
            "state": state,
            "tick": snap.tick,
            "running": snap.state == RunState::Running,
            "draft": own.map(|d| d.title.clone()),
            "inside_macro": inside,
        });
        off_thread(move || {
            let a = bw_control::status(&circuit);
            text.push_str(&a.text);
            let mut result = extra;
            result["circuit"] = a.json();
            ticket.answer(text, result);
        });
    }

    fn selection_request(&self, ticket: Ticket) {
        let shown = self.shown();
        let names = Names::inside(shown, self.circuit.macros());
        let ids = self.selected_ids();
        let mut lines: Vec<String> = Vec::new();
        let mut listed = Vec::new();
        for id in ids.iter().take(MAX_SELECTED) {
            let Some(c) = shown.component(*id) else { continue };
            lines.push(format!("{} ({} at {},{})", names.of(*id), names.word(&c.kind), c.pos.x, c.pos.y));
            listed.push(json!({ "name": names.of(*id), "type": names.word(&c.kind), "at": [c.pos.x, c.pos.y] }));
        }
        if ids.len() > MAX_SELECTED {
            lines.push(format!("... and {} more", ids.len() - MAX_SELECTED));
        }
        if let Some((a, b)) = self.selected_segment.and_then(|s| shown.segment_ends(s)) {
            lines.push(format!("a wire from {},{} to {},{}", a.x, a.y, b.x, b.y));
        }
        let inside = self.current_def().and_then(|id| self.circuit.macros().def(id)).map(|d| d.name.clone());
        let mut text = if lines.is_empty() { "Nothing is selected.".into() } else { lines.join("\n") };
        if let Some(name) = inside {
            text = format!("Inside the macro {name}, not in the main circuit:\n{text}");
        }
        ticket.answer(text, json!(listed));
    }

    /// Changes after `since`, if there is one to report (or at the end of
    /// the wait). Gives the ticket back if not.
    pub(super) fn events_ready(&mut self, mut ticket: Ticket, since: u64, until: Instant) -> Option<Ticket> {
        let others = |c: &Change| c.origin.as_ai().is_none_or(|a| a.session != ticket.session);
        if Instant::now() < until && !self.journal.since(since).any(others) {
            return Some(ticket);
        }
        self.stamp(&mut ticket);
        // The reply lists them, there is no need to point to them.
        ticket.user_changes = 0;
        let changes: Vec<&Change> = self.journal.since(since).take(MAX_EVENTS + 1).collect();
        let mut text: Vec<String> = changes.iter().take(MAX_EVENTS).map(|c| change_line(c)).collect();
        if !self.journal.complete_since(since) {
            text.insert(0, "Older changes are no longer listed; look again with `bwerk show`.".into());
        }
        if text.is_empty() {
            text.push(format!("No changes since {since}."));
        }
        if changes.len() > MAX_EVENTS {
            let last = changes.get(MAX_EVENTS - 1).map_or(since, |c| c.rev);
            text.push(format!("More: `bwerk events --since {last}`"));
        }
        let result = changes
            .iter()
            .take(MAX_EVENTS)
            .map(|c| json!({ "rev": c.rev, "by": c.origin.as_ai().map(|a| a.name.clone()), "text": c.text }))
            .collect();
        ticket.answer(text.join("\n"), serde_json::Value::Array(result));
        None
    }

    /// Runs a test off the UI thread, shows its card in the chat and then
    /// answers: the AI must not end its turn before the chat knows it.
    fn test(&self, ticket: Ticket, what: String, f: impl FnOnce() -> Result<Tested, ErrorInfo> + Send + 'static) {
        let post = self.postbox();
        off_thread(move || {
            let result = f();
            post(Box::new(move |app| {
                if app.control.workspace.as_ref().is_none_or(|w| w.id != ticket.workspace) {
                    return ticket.refuse(workspace_closed());
                }
                let session = ticket.session.clone();
                match result {
                    Ok(t) => {
                        let (passed, total, raw) = (t.passed, t.total, t.text.clone());
                        app.tell(Note::Tested { session, title: what, passed, total, raw });
                        ticket.answer(t.text, t.result);
                    }
                    Err(error) => {
                        app.tell(Note::TestFailed { session, title: what, error: error.clone() });
                        ticket.refuse(error);
                    }
                }
            }));
        });
    }

    /// Origin of the changes of a session.
    pub(super) fn origin_of_session(&self, session: &str) -> Origin {
        let s = self.control.sessions.iter().find(|s| s.id == session);
        Origin::ai(session, s.map_or("External control", |s| &s.name), s.and_then(|s| s.request.as_deref()))
    }
}

/// Result of a test, for the reply and for the chat.
struct Tested {
    passed: usize,
    /// 0: nothing was expected.
    total: usize,
    text: String,
    result: serde_json::Value,
}

/// Rows of a truth table with at least one wrong value.
fn wrong_rows(t: &bw_control::table::Table) -> usize {
    let rows: std::collections::BTreeSet<&str> = t.wrong.iter().map(|w| w.inputs.as_str()).collect();
    // Only the first wrong values are listed.
    let unlisted = t.wrong_count.saturating_sub(t.wrong.len());
    (rows.len() + unlisted).min(t.rows)
}
