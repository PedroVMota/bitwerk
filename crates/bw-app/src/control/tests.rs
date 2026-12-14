//! End to end: the whole app without a window, the real `bwerk` program and
//! the scripted AI.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bw_agent::{Profile, Reaction, Script, Step};
use bw_core::{ComponentKind, GridPos};
use serde_json::Value;

use super::rounds::Outcome;
use super::*;
use crate::headless::{Headless, TempDir, led, switch};
use crate::journal::Origin;

const HALF_ADDER: &str = "\
# inputs
add switch A at 0,0
add switch B at 0,6
add xor U1 at 12,0
add and U2 at 12,6
add led S at 24,0
add led C at 24,6
connect A.out U1.in0
connect B.out U1.in1
connect A.out U2.in0
connect B.out U2.in1
connect U1.out S.in0
connect U2.out C.in0
";
const PATIENCE: Duration = Duration::from_secs(30);

/// Folder of the `bwerk` that belongs to this test run. Built here, because
/// `cargo test -p bw-app` does not build it.
fn bwerk_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        // Where cargo puts test programs below `target/debug` depends on its
        // version: `deps/bitwerk-…` or `build/bw-app/<hash>/out/bitwerk-…`.
        let test = std::env::current_exe().unwrap();
        let profile = |dir: &&Path| dir.file_name().is_some_and(|n| n == "debug" || n == "release");
        let dir = test.ancestors().find(profile).unwrap().to_owned();
        let mut build = std::process::Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "--offline", "-p", "bw-cli", "--target-dir"]).arg(dir.parent().unwrap());
        if dir.file_name().is_some_and(|n| n == "release") {
            build.arg("--release");
        }
        assert!(build.status().unwrap().success(), "bwerk was not built");
        assert!(dir.join("bwerk").is_file());
        dir
    })
    .clone()
}

/// A `bwerk` command that has ended.
#[derive(Debug)]
struct Done {
    code: i32,
    out: String,
    err: String,
}

impl Done {
    #[track_caller]
    fn ok(self) -> String {
        assert_eq!(self.code, 0, "{self:?}");
        self.out
    }

    #[track_caller]
    fn refused(self, code: i32, with: &str) -> String {
        assert!(self.code == code && self.err.contains(with), "expected {code} `{with}`: {self:?}");
        self.err
    }
}

struct World {
    h: Headless,
    dir: TempDir,
}

impl std::ops::Deref for World {
    type Target = BitwerkApp;
    fn deref(&self) -> &BitwerkApp {
        &self.h.app
    }
}

impl std::ops::DerefMut for World {
    fn deref_mut(&mut self) -> &mut BitwerkApp {
        &mut self.h.app
    }
}

fn prepare(app: &mut BitwerkApp, dir: &Path) {
    app.control.socket_dir = Some(dir.join("s"));
    app.control.bwerk_dir = Some(bwerk_dir());
    // As after the first use of the chat.
    let ai = dir.join("data/ai");
    std::fs::create_dir_all(&ai).unwrap();
    std::fs::write(ai.join("chat.json"), r#"{"tool":"scripted","notice_seen":true}"#).unwrap();
}

impl World {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let mut h = Headless::in_dir(&dir.path().join("data"));
        prepare(&mut h.app, dir.path());
        Self { h, dir }
    }

    /// With a session, but without a chat and a program behind it.
    fn with_session(name: &str) -> (Self, String) {
        let mut w = Self::new(name);
        let ai = w.session();
        (w, ai)
    }

    fn session(&mut self) -> String {
        self.new_session("Test", None, None).unwrap().session
    }

    /// With an open chat whose AI answers the messages like this.
    fn with_ai(name: &str, turns: Vec<Reaction>) -> Self {
        let mut w = Self::new(name);
        w.script(turns);
        w
    }

    fn script(&mut self, turns: Vec<Reaction>) {
        self.control.panel.tools = Some(vec![Profile::scripted(Script { start: vec![], turns })]);
        let ctx = self.h.ctx.clone();
        self.toggle_chat(&ctx, false);
        self.h.pass(vec![]);
    }

    /// Writes a message in the chat and presses Enter.
    fn write(&mut self, text: &str) {
        self.until("the input box", |w| w.h.ctx.text_edit_focused());
        self.h.pass(vec![egui::Event::Text(text.into())]);
        self.h.key(egui::Key::Enter);
    }

    /// Id of the session behind the chat.
    fn ai(&self) -> Option<String> {
        self.control.sessions.iter().find(|s| s.name != "Test").map(|s| s.id.clone())
    }

    /// Waits until the AI has finished its turn.
    #[track_caller]
    fn until_ready(&mut self) {
        self.until("the AI", |w| w.ai().is_some() && !w.ai_is_working());
    }

    fn is_told(&self, what: impl Fn(&Note) -> bool) -> bool {
        self.control.notes.iter().any(what)
    }

    #[track_caller]
    fn until(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !ready(self) {
            self.h.pass(vec![]);
            assert!(start.elapsed() < PATIENCE, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Starts a command as the AI session would.
    fn spawn(&self, session: Option<&str>, args: &[&str], input: &str) -> Child {
        let mut command = std::process::Command::new(bwerk_dir().join("bwerk"));
        let socket = self.control.socket().unwrap_or_else(|| self.dir.path().join("none"));
        command.args(args).env("BITWERK_SOCKET", socket).env_remove("BITWERK_SESSION").current_dir(self.dir.path());
        if let Some(s) = session {
            command.env("BITWERK_SESSION", s);
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        child
    }

    /// Runs frames until a command has ended.
    #[track_caller]
    fn finish(&mut self, mut child: Child) -> Done {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            self.h.pass(vec![]);
            assert!(start.elapsed() < PATIENCE, "bwerk does not end");
            std::thread::sleep(Duration::from_millis(1));
        };
        let (mut out, mut err) = (String::new(), String::new());
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
        Done { code: status.code().unwrap_or(-1), out, err }
    }

    #[track_caller]
    fn bwerk(&mut self, session: &str, args: &[&str]) -> Done {
        self.bwerk_with(session, args, "")
    }

    #[track_caller]
    fn bwerk_with(&mut self, session: &str, args: &[&str], input: &str) -> Done {
        let child = self.spawn(Some(session), args, input);
        self.finish(child)
    }

    fn parts(&self) -> usize {
        self.circuit.component_count()
    }

    /// Frames without commands, so that everything under way settles.
    fn settle(&mut self) {
        for _ in 0..5 {
            self.h.pass(vec![]);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn work(steps: Vec<Step>) -> Reaction {
    Reaction::Work(steps)
}

fn apply_step(title: &str, input: &str) -> Step {
    Step::Bwerk { args: vec!["apply".into(), title.into()], input: input.into() }
}

#[test]
fn a_message_builds_a_half_adder_that_can_be_tested_and_undone() {
    let turn = work(vec![
        Step::bwerk(["status"]),
        Step::bwerk(["say", "I'll build it from two gates.", "--show", "U9"]),
        apply_step("Build a half adder", HALF_ADDER),
        Step::bwerk(["check"]),
        Step::bwerk(["table", "--in", "A,B", "--out", "S,C", "--expect", "0110,0001"]),
        Step::bwerk(["done", "Done. [S] is the sum."]),
    ]);
    let mut w = World::with_ai("half-adder", vec![turn]);
    led(&mut w.h.app, -20);
    w.write("Build a half adder");
    w.until("the change", |w| w.parts() == 7);
    w.until_ready();
    let ai = w.ai().unwrap();
    let step = w.history.current();
    assert_eq!(w.history.label_of(step), Some("Build a half adder"));
    let author = w.history.origin_of(step).and_then(Origin::as_ai).cloned().unwrap();
    let round = author.request.unwrap();
    assert_eq!((author.session, author.name.as_str()), (ai.clone(), "Test script"));
    assert!(w.is_told(|n| matches!(n, Note::Said { text, .. } if text.contains("two gates"))));
    assert!(w.is_told(|n| matches!(n, Note::Changed { counts, .. } if (counts.added, counts.connected) == (6, 6))));
    assert!(w.is_told(|n| matches!(n, Note::Tested { passed: 4, total: 4, .. })), "{:#?}", w.control.notes);
    assert!(w.is_told(|n| matches!(n, Note::Finished { .. })));
    // The canvas shows it, until the user decides.
    assert_eq!(w.diff_view.showing().map(|id| id.0.to_string()), Some(round.clone()));
    // The table agrees with the real circuit.
    assert!(w.bwerk(&ai, &["table", "--in", "A,B", "--out", "S,C"]).ok().contains("1 1"));
    // Undo of the whole request, and only of it.
    w.undo_round(&round);
    assert!(w.control.undo_choice.is_none());
    assert_eq!((w.parts(), w.control.round(&round).unwrap().outcome), (1, Outcome::Undone));
    w.h.pass(vec![]);
    assert!(w.diff_view.showing().is_none());
}

#[test]
fn a_failing_batch_changes_nothing() {
    let (mut w, ai) = World::with_session("failing");
    let circuit = Arc::clone(&w.circuit);
    let (step, rev) = (w.history.current(), w.journal.rev());
    let err = w
        .bwerk_with(&ai, &["apply", "Broken"], "add nand U1 at 0,0\nadd led Y at 20,0\n\nconnect U1.out Y.in7\n")
        .refused(1, "line 4");
    assert!(err.contains("in7"), "{err}");
    assert!(Arc::ptr_eq(&circuit, &w.circuit) && !w.dirty);
    assert_eq!((w.history.current(), w.journal.rev()), (step, rev));
    assert!(w.is_told(|n| matches!(n, Note::EditFailed { .. })));
    // A dry run neither.
    let text = w.bwerk_with(&ai, &["apply", "Try", "--dry-run"], HALF_ADDER).ok();
    assert!(text.contains("Dry run") && w.parts() == 0, "{text}");
}

#[test]
fn undo_takes_back_only_the_own_last_step() {
    let (mut w, ai) = World::with_session("undo");
    w.bwerk(&ai, &["undo"]).refused(1, "nothing to undo");
    w.bwerk(&ai, &["add", "nand", "--label", "U1", "--at", "0,0"]).ok();
    led(&mut w.h.app, 30);
    w.bwerk(&ai, &["undo"]).refused(1, "made by the user");
    w.undo();
    assert!(w.bwerk(&ai, &["undo"]).ok().contains("Undid"));
    assert_eq!(w.parts(), 0);
    // Numbers of undone components are not given out again.
    assert!(w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "0,0"]).ok().contains("Added 1 component"));
    assert!(w.circuit.components().all(|c| c.id.0 >= 2));
}

#[test]
fn stale_revisions_and_changes_of_the_user_are_reported() {
    let (mut w, ai) = World::with_session("stale");
    let out = w.bwerk(&ai, &["--json", "add", "led", "--label", "Y", "--at", "0,0"]).ok();
    let rev = serde_json::from_str::<Value>(&out).unwrap()["rev"].as_u64().unwrap();
    assert_eq!(rev, w.journal.rev());
    let id = w.circuit.find_label("Y").unwrap();
    w.edit_move(id, GridPos::new(10, 0));
    w.history_commit();
    let rev = rev.to_string();
    let done = w.bwerk(&ai, &["--if-rev", &rev, "move", "Y", "--to", "0,20"]);
    assert!(done.refused(5, "moved Y").contains("bwerk show"));
    assert_eq!(w.circuit.component(id).unwrap().pos, GridPos::new(10, 0));
    // Without a condition it is planned on the circuit as it is.
    w.edit_move(id, GridPos::new(11, 0));
    w.history_commit();
    let done = w.bwerk(&ai, &["color", "Y", "green"]);
    assert!(done.err.contains("the user changed the circuit once"), "{done:?}");
    assert!(w.circuit.component(id).is_some_and(|c| c.pos.x == 11 && c.color.is_some()));
    let events = w.bwerk(&ai, &["events", "--since", &rev]).ok();
    assert!(events.contains("user: moved Y") && !events.contains("No changes"), "{events}");
}

#[test]
fn events_wait_for_the_user() {
    let (mut w, ai) = World::with_session("events");
    let rev = w.journal.rev().to_string();
    let child = w.spawn(Some(&ai), &["events", "--since", &rev, "--wait", "20"], "");
    w.until("the wait", |w| !w.control.waiting.is_empty());
    let start = Instant::now();
    led(&mut w.h.app, 0);
    assert!(w.finish(child).ok().contains("user: added LED #0"));
    assert!(start.elapsed() < Duration::from_secs(10));
    let rev = w.journal.rev().to_string();
    assert!(w.bwerk(&ai, &["events", "--since", &rev]).ok().contains("No changes"));
}

#[test]
fn an_edit_waits_while_the_user_drags_and_then_gives_up() {
    let (mut w, ai) = World::with_session("busy");
    let a = led(&mut w.h.app, 0);
    let grab = crate::canvas::DragState::Component { id: a, grab: glam::Vec2::ZERO, to: GridPos::new(3, 0) };
    w.drag = Some(grab);
    let child = w.spawn(Some(&ai), &["add", "nand", "--label", "U1", "--at", "20,0"], "");
    w.until("the plan", |w| !w.control.edits.is_idle());
    w.settle();
    assert_eq!(w.parts(), 1);
    w.drag = None;
    w.finish(child).ok();
    assert_eq!(w.parts(), 2);
    w.drag = Some(grab);
    let start = Instant::now();
    w.bwerk(&ai, &["add", "nand", "--label", "U2", "--at", "20,9"]).refused(1, "moving or drawing");
    w.bwerk(&ai, &["undo"]).refused(1, "moving or drawing");
    assert!(start.elapsed() >= 2 * edits::BUSY_WAIT && w.parts() == 2);
}

#[test]
fn an_edit_of_the_user_during_a_batch_is_not_lost() {
    let (mut w, ai) = World::with_session("meanwhile");
    let y = led(&mut w.h.app, 40);
    w.edit_place(ComponentKind::Not, GridPos::new(50, 0)).unwrap();
    w.history_commit();
    for n in 0..6 {
        let child = w.spawn(Some(&ai), &["apply", "Build"], HALF_ADDER);
        // The user edits at some moment while it is planned.
        w.until("the plan", |w| !w.control.edits.is_idle() || w.parts() > 2);
        w.edit_move(y, GridPos::new(40, 10 + n));
        w.history_commit();
        w.finish(child).ok();
        assert_eq!((w.parts(), w.circuit.component(y).unwrap().pos.y), (8, 10 + n));
        w.h.app.scene.validate(&w.h.app.circuit).unwrap();
        // The user's edit came before the batch or after it.
        while w.parts() > 2 {
            w.undo();
        }
    }
}

#[test]
fn another_project_ends_the_session_and_late_commands_change_nothing() {
    let turn = work(vec![Step::Wait(Duration::from_mins(1))]);
    let mut w = World::with_ai("switch-project", vec![turn]);
    w.write("Think");
    w.until("the work", |w| w.ai_is_working());
    let ai = w.ai().unwrap();
    // A command that is under way, and a later one.
    let waiting = w.spawn(Some(&ai), &["events", "--since", "999", "--wait", "30"], "");
    w.until("the wait", |w| !w.control.waiting.is_empty());
    // Someone else keeps the server alive.
    w.set_external_control(true).unwrap();
    w.new_project();
    w.finish(waiting).refused(1, "not open any more");
    w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "0,0"]).refused(1, "not open any more");
    assert!(w.parts() == 0 && w.control.sessions.is_empty() && !w.ai_is_working());
    w.bwerk("nobody", &["status"]).refused(1, "not known");
    // External control goes on with the new project.
    let child = w.spawn(None, &["workspaces"], "");
    assert!(w.finish(child).ok().contains("untitled"));
    let child = w.spawn(None, &["add", "led", "--label", "Y", "--at", "0,0"], "");
    w.finish(child).ok();
    assert_eq!(w.parts(), 1);
    let child = w.spawn(None, &["say", "I am the AI"], "");
    w.finish(child).refused(1, "only an AI session");
    w.set_external_control(false).unwrap();
    assert!(w.control.socket().is_none());
    let child = w.spawn(None, &["status"], "");
    assert_eq!(w.finish(child).code, 3);
}

#[test]
fn a_proposal_is_prepared_on_a_copy_and_accepted_as_one_step() {
    let turn = work(vec![
        Step::Bwerk { args: vec!["propose".into(), "Half adder".into()], input: HALF_ADDER.into() },
        Step::bwerk(["table", "--in", "A,B", "--out", "S,C", "--expect", "0110,0001"]),
        Step::bwerk(["color", "S", "green"]),
        Step::bwerk(["done", "Please look at it."]),
    ]);
    let mut w = World::with_ai("proposal", vec![turn, work(vec![])]);
    w.write("Build a half adder");
    w.until("the batch", |w| w.control.draft.is_some());
    assert!(w.diff_view.showing().is_some() && !w.control.draft.as_ref().unwrap().offered);
    w.until("the proposal", |w| w.control.draft.as_ref().is_some_and(|d| d.offered));
    let ai = w.ai().unwrap();
    let steps = w.control.draft.as_ref().unwrap().steps().count();
    assert_eq!((w.parts(), steps, w.history.current()), (0, 2, 0));
    let status = w.bwerk(&ai, &["status"]).ok();
    assert!(status.contains("A proposal is open") && status.contains("6 components"), "{status}");
    assert!(w.bwerk(&ai, &["show"]).ok().contains("xor U1"));
    w.bwerk(&ai, &["read", "S"]).refused(1, "proposal is open");
    w.accept_draft();
    assert_eq!((w.parts(), w.history.current()), (6, 1));
    assert!(w.control.draft.is_none() && w.is_told(|n| matches!(n, Note::DraftAccepted { .. })));
    // The AI hears of it as the next message.
    w.until("the message", |w| w.ai_is_working());
    w.until_ready();
    w.undo();
    assert_eq!(w.parts(), 0);
}

#[test]
fn review_first_makes_every_change_a_proposal() {
    let (mut w, ai) = World::with_session("review");
    w.set_access(Access::Review);
    let out = w.bwerk_with(&ai, &["apply", "Half adder"], HALF_ADDER).ok();
    assert!(out.contains("proposal") && w.parts() == 0, "{out}");
    assert!(!w.control.draft.as_ref().unwrap().offered, "the AI is not finished");
    // A second session cannot propose, but it can look.
    let other = w.session();
    w.bwerk(&other, &["add", "led", "--label", "Y", "--at", "0,0"]).refused(1, "another chat has an open proposal");
    assert!(!w.bwerk(&other, &["show"]).ok().contains("U1"));
    w.bwerk(&other, &["draft", "discard"]).refused(1, "no open proposal");
    // `undo` works inside the proposal.
    w.bwerk(&ai, &["delete", "C"]).ok();
    assert!(w.bwerk(&ai, &["undo"]).ok().contains("out of the proposal"));
    w.reject_draft();
    assert!(w.parts() == 0 && w.control.draft.is_none());
    w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "0,0"]).ok();
    assert!(w.bwerk(&ai, &["draft", "discard"]).ok().contains("real circuit again"));
    assert!(w.control.draft.is_none());
}

#[test]
fn a_proposal_is_planned_again_or_shows_its_conflict() {
    let (mut w, ai) = World::with_session("conflict");
    w.bwerk(&ai, &["add", "switch", "--label", "A", "--at", "0,0"]).ok();
    w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "20,0"]).ok();
    w.set_access(Access::Review);
    w.bwerk_with(&ai, &["apply", "Wire"], "connect A.out Y.in0\n").ok();
    // Not before the AI has finished.
    w.accept_draft();
    assert!(w.control.draft.is_some() && w.circuit.segment_count() == 0);
    w.offer_draft(&ai);
    // The user adds something else: it still fits.
    led(&mut w.h.app, 60);
    w.accept_draft();
    w.until("the new plan", |w| w.control.draft.is_none());
    assert!(w.parts() == 3 && w.circuit.segment_count() > 0);
    // Now the user removes what the proposal needs.
    w.bwerk_with(&ai, &["apply", "Recolour"], "color Y green\n").ok();
    w.offer_draft(&ai);
    let y = w.circuit.find_label("Y").unwrap();
    w.edit_delete(y);
    w.history_commit();
    let (circuit, step) = (Arc::clone(&w.circuit), w.history.current());
    w.accept_draft();
    w.until("the conflict", |w| w.is_told(|n| matches!(n, Note::DraftConflict { why } if why.contains('Y'))));
    assert!(Arc::ptr_eq(&circuit, &w.circuit) && w.history.current() == step);
    assert!(w.bwerk(&ai, &["status"]).ok().contains("no longer fits"));
    // Undoing the deletion makes it fit again.
    w.undo();
    w.until("the new plan", |w| w.control.draft.as_ref().is_some_and(|d| d.conflict.is_none()));
    w.accept_draft();
    w.until("the change", |w| w.control.draft.is_none());
    assert!(w.circuit.component(y).is_some_and(|c| c.color.is_some()));
}

#[test]
fn view_only_and_pause_refuse_changes_but_not_looking() {
    let (mut w, ai) = World::with_session("access");
    w.bwerk(&ai, &["add", "switch", "--label", "A", "--at", "0,0"]).ok();
    for (access, paused, with) in [(Access::View, false, "View only"), (Access::Edit, true, "paused")] {
        w.set_access(access);
        w.control.paused = paused;
        w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "20,0"]).refused(1, with);
        w.bwerk_with(&ai, &["propose", "More"], HALF_ADDER).refused(1, with);
        w.bwerk(&ai, &["undo"]).refused(1, with);
        w.bwerk(&ai, &["switch", "A", "on"]).refused(1, with);
        w.bwerk(&ai, &["sim", "run"]).refused(1, with);
        w.bwerk(&ai, &["save"]).refused(1, with);
        w.bwerk(&ai, &["table", "--in", "A", "--out", "A"]).ok();
        assert!(w.bwerk(&ai, &["status"]).ok().contains(access.name()));
    }
    assert_eq!(w.parts(), 1);
    // A pause also stops what is already prepared.
    w.control.paused = false;
    w.drag = Some(crate::canvas::DragState::Component {
        id: ComponentId(0),
        grab: glam::Vec2::ZERO,
        to: GridPos::new(1, 1),
    });
    let child = w.spawn(Some(&ai), &["add", "led", "--label", "Y", "--at", "20,0"], "");
    w.until("the plan", |w| !w.control.edits.is_idle());
    w.control.paused = true;
    w.drag = None;
    w.finish(child).refused(1, "paused");
    assert_eq!(w.parts(), 1);
}

#[test]
fn files_need_the_user() {
    let (mut w, ai) = World::with_session("files");
    w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "0,0"]).ok();
    w.bwerk(&ai, &["save"]).refused(1, "no file yet");
    w.bwerk(&ai, &["new"]).refused(1, "unsaved changes");
    let file = w.dir.path().join("lamp.bitwerk");
    let ask = |w: &mut World, args: &[&str], allow: bool| {
        let child = w.spawn(Some(&ai), args, "");
        w.until("the question", |w| !w.control.files.is_empty());
        w.settle();
        let f = w.control.files.first().unwrap();
        let (id, path, warnings) = (f.id, f.path.clone(), f.warnings.len());
        w.answer_file(id, allow);
        (w.finish(child), path, warnings)
    };
    let (done, path, _) = ask(&mut w, &["save", "lamp"], false);
    done.refused(1, "refused");
    assert!(!file.exists() && path.unwrap().ends_with("lamp.bitwerk"));
    assert!(ask(&mut w, &["save", "lamp"], true).0.ok().contains("Saved"));
    assert!(file.exists() && !w.dirty && w.name == "lamp");
    // The workspace is kept with the file.
    let id = w.control.workspace.as_ref().unwrap().id.clone();
    assert!(w.bwerk(&ai, &["status"]).ok().contains(&id));
    // A folder of someone else is pointed out.
    let elsewhere = w.dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let (done, _, warnings) = ask(&mut w, &["export", "elsewhere/../elsewhere/lamp.dwm"], true);
    assert!(done.ok().contains("Exported") && warnings == 0, "below the project's folder");
    let outside = TempDir::new("files-outside");
    let target = outside.path().join("x.dwm");
    assert_eq!(ask(&mut w, &["export", target.to_str().unwrap()], false).2, 1);
    w.bwerk(&ai, &["open", "missing"]).refused(1, "no file");
    // Opening ends the chat; the answer still arrives.
    assert!(ask(&mut w, &["open", "lamp.bitwerk"], true).0.ok().contains("closed"));
    assert!(w.control.sessions.is_empty() && w.parts() == 1);
    assert!(elsewhere.join("lamp.dwm").exists());
}

#[test]
fn a_relative_path_of_the_ai_means_the_folder_of_the_project() {
    let mut w = World::new("ai-paths");
    let file = w.dir.path().join("a.bitwerk");
    w.save_to(file).unwrap();
    let ai = w.session();
    let id = w.control.workspace.as_ref().unwrap().id.clone();
    let hidden = w.dir.path().join("data/ai/workspaces").join(id).join("b.bitwerk");
    let child = w.spawn(Some(&ai), &["save", hidden.to_str().unwrap()], "");
    w.until("the question", |w| !w.control.files.is_empty());
    let f = w.control.files.first().unwrap();
    let wanted = std::fs::canonicalize(w.dir.path()).unwrap().join("b.bitwerk");
    assert_eq!(f.path.as_ref(), Some(&wanted));
    let id = f.id;
    w.answer_file(id, true);
    w.finish(child).ok();
    // Save As: the chat goes on with the new file.
    assert!(wanted.exists() && w.control.sessions.len() == 1);
    assert_eq!(w.control.workspace.as_ref().unwrap().record.path.as_ref(), Some(&wanted));
}

#[test]
fn the_simulation_answers_when_it_has_done_it() {
    let (mut w, ai) = World::with_session("simulation");
    w.bwerk_with(&ai, &["apply", "Half adder"], HALF_ADDER).ok();
    w.bwerk(&ai, &["read", "S"]).refused(1, "stopped");
    assert!(w.bwerk(&ai, &["sim", "speed", "50"]).ok().contains("50 ticks"));
    w.bwerk(&ai, &["sim", "run"]).ok();
    for (a, b, sum, carry) in [("on", "off", 1, 0), ("on", "on", 0, 1), ("off", "on", 1, 0)] {
        w.bwerk(&ai, &["switch", "A", a]).ok();
        w.bwerk(&ai, &["switch", "B", b]).ok();
        w.bwerk(&ai, &["sim", "pause"]).ok();
        w.bwerk(&ai, &["sim", "step", "4"]).ok();
        let values = w.bwerk(&ai, &["--json", "read", "S", "C"]).ok();
        let values = serde_json::from_str::<Value>(&values).unwrap()["result"].clone();
        assert_eq!((&values[0]["value"], &values[1]["value"]), (&sum.to_string().into(), &carry.to_string().into()));
        w.bwerk(&ai, &["sim", "run"]).ok();
    }
    w.bwerk(&ai, &["sim", "step"]).refused(1, "running");
    w.bwerk(&ai, &["switch", "S", "on"]).refused(1, "not a switch");
    assert!(w.bwerk(&ai, &["describe", "S"]).ok().contains('S'));
    // A loop stops it, and the reply says where.
    let oscillator = "add switch R at 40,0\nadd nand N1 at 50,0\nconnect R.out N1.in0\nconnect N1.out N1.in1\n";
    w.bwerk_with(&ai, &["apply", "Loop"], oscillator).ok();
    let out = w.bwerk(&ai, &["switch", "R", "on"]).ok();
    assert!(out.contains("never settles") && out.contains("N1"), "{out}");
    w.bwerk(&ai, &["read", "S"]).refused(1, "never settles");
}

#[test]
fn values_of_the_main_circuit_are_read_while_the_user_is_inside_a_macro() {
    let (mut w, ai) = World::with_session("inside");
    let a = switch(&mut w.h.app, 0);
    w.selection = Some(a);
    w.create_macro_from_selection("M");
    w.history_commit();
    let inst = w.selection.unwrap();
    w.bwerk(&ai, &["add", "switch", "--label", "B", "--at", "0,20"]).ok();
    w.bwerk(&ai, &["add", "led", "--label", "Y", "--at", "20,20"]).ok();
    w.enter_instance(inst);
    w.settle();
    // Editing goes to the main circuit, not to what is on the canvas.
    w.bwerk(&ai, &["connect", "B.out", "Y.in0"]).ok();
    assert!(w.view_path() == Some(vec![inst]) && w.shown().component_count() == 1);
    w.bwerk(&ai, &["sim", "run"]).ok();
    w.bwerk(&ai, &["switch", "B", "on"]).ok();
    w.bwerk(&ai, &["sim", "pause"]).ok();
    w.bwerk(&ai, &["sim", "step", "3"]).ok();
    assert!(w.bwerk(&ai, &["read", "Y"]).ok().contains('1'));
    w.until("the inside view", |w| w.sim.snapshot().view.as_deref() == Some(&[inst]));
    let status = w.bwerk(&ai, &["status"]).ok();
    assert!(status.contains("inside the macro M"), "{status}");
    assert!(w.bwerk(&ai, &["selection"]).ok().contains("Inside the macro M"));
}

#[test]
fn undo_of_a_request_keeps_the_work_of_the_user() {
    let mut w = World::with_ai("undo-choice", vec![work(vec![apply_step("Half adder", HALF_ADDER)])]);
    w.write("Build");
    w.until("the change", |w| w.parts() == 6);
    w.until_ready();
    let round = w.control.open_round().unwrap().id.clone();
    // Trying it out is not a change that needs a question.
    let a = w.circuit.find_label("A").unwrap();
    w.toggle_root_switch(a, true, bw_core::SwitchMode::Toggle).unwrap();
    w.h.pass(vec![]);
    assert!(w.diff_view.showing().is_some());
    let mine = led(&mut w.h.app, 60);
    w.h.pass(vec![]);
    assert!(w.diff_view.showing().is_none(), "marks would claim the user's part for the AI");
    w.undo_round(&round);
    let choice = w.control.undo_choice.as_ref().unwrap();
    assert_eq!(choice.changes, ["you added LED #6"]);
    w.undo_only_ai(&round);
    w.until("the undo", |w| w.control.undo_choice.as_ref().is_none_or(|c| !c.working));
    if let Some(choice) = &w.control.undo_choice {
        // The switch was changed by the user: not on its own.
        assert!(choice.refused.as_ref().unwrap().contains('A'), "{choice:?}");
        w.return_before_round(&round);
        assert_eq!(w.parts(), 0);
    } else {
        assert!(w.parts() == 1 && w.circuit.component(mine).is_some());
    }
    assert_eq!(w.control.round(&round).unwrap().outcome, Outcome::Undone);
}

#[test]
fn hooks_are_answered_while_the_window_is_blocked() {
    let mut w = World::with_ai("hooks", vec![work(vec![])]);
    w.write("Hi");
    w.until_ready();
    let ai = w.ai().unwrap();
    // No frames from here on, as behind a file dialog.
    let start = Instant::now();
    for session in [ai.as_str(), "nobody"] {
        let mut child = w.spawn(Some(session), &["hook"], r#"{"hook_event_name":"Stop"}"#);
        assert!(child.wait().unwrap().success());
    }
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    // Other commands are told why they have to wait.
    let done = w.control.while_blocked(|| w.spawn(Some(&ai), &["status"], "").wait_with_output().unwrap());
    assert!(String::from_utf8_lossy(&done.stderr).contains("a file dialog is open"), "{done:?}");
}

#[test]
fn a_proposal_outlives_the_session_that_made_it() {
    let propose = Step::Bwerk { args: vec!["propose".into(), "Half adder".into()], input: HALF_ADDER.into() };
    let mut w = World::with_ai("outlive", vec![work(vec![propose, Step::Exit(1)])]);
    w.write("Build");
    w.until("the end", |w| w.control.draft.as_ref().is_some_and(|d| d.offered) && w.control.sessions.is_empty());
    let ai = w.session();
    assert!(w.bwerk(&ai, &["status"]).ok().contains("A proposal is open"));
    w.accept_draft();
    assert_eq!(w.parts(), 6);
}

#[test]
fn eight_commands_at_once_per_workspace() {
    let (mut w, ai) = World::with_session("many");
    let waiting: Vec<Child> =
        (0..8).map(|_| w.spawn(Some(&ai), &["events", "--since", "999", "--wait", "3"], "")).collect();
    w.until("the waits", |w| w.control.waiting.len() == 8);
    w.bwerk(&ai, &["status"]).refused(1, "too many commands");
    for child in waiting {
        w.finish(child).ok();
    }
    w.bwerk(&ai, &["status"]).ok();
}

#[test]
fn quitting_ends_the_sessions_and_keeps_a_recovery_copy() {
    let turn = work(vec![apply_step("Half adder", HALF_ADDER), Step::Wait(Duration::from_mins(1))]);
    let mut w = World::with_ai("quit", vec![turn]);
    w.write("Build");
    w.until("the change", |w| w.parts() == 6);
    w.dirty = false;
    w.guarded_quit();
    assert!(w.asks_before_closing(), "the AI still works");
    let socket = w.control.socket().unwrap();
    let start = Instant::now();
    w.control_finish();
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert!(w.control.sessions.is_empty() && !socket.exists());
    assert_eq!(w.parts(), 6);
}

#[test]
fn the_same_file_in_two_windows_has_one_ai() {
    let mut a = World::new("two-windows");
    let file = a.dir.path().join("a.bitwerk");
    a.save_to(file.clone()).unwrap();
    a.open_workspace().unwrap();
    let mut other = Headless::in_dir(&a.dir.path().join("data"));
    prepare(&mut other.app, a.dir.path());
    let project = bw_io::load_from_path(&file).unwrap();
    other.app.show_project(project.clone(), file.clone());
    let refused = other.app.open_workspace().unwrap_err();
    assert!(refused.contains("another bitwerk window"), "{refused}");
    a.new_project();
    other.app.open_workspace().unwrap();
    // Two windows have two sockets.
    a.open_workspace().unwrap();
    assert_ne!(a.control.socket(), other.app.control.socket());
}

#[test]
fn chats_of_a_moved_project_are_found_again() {
    let mut w = World::with_ai("moved", vec![work(vec![Step::bwerk(["done", "Hello."])])]);
    let (old, new) = (w.dir.path().join("old.bitwerk"), w.dir.path().join("new.bitwerk"));
    w.save_to(old.clone()).unwrap();
    w.write("Hi");
    w.until("the answer", |w| w.is_told(|n| matches!(n, Note::Finished { .. })));
    w.until_ready();
    let id = w.control.workspace.as_ref().unwrap().id.clone();
    w.new_project();
    std::fs::rename(&old, &new).unwrap();
    let project = bw_io::load_from_path(&new).unwrap();
    w.show_project(project, new.clone());
    w.until("the search", |w| !w.control.panel.lost.is_empty());
    let found = w.control.panel.lost.clone();
    assert!(found.len() == 1 && found[0].0 == id && found[0].1.ends_with("old.bitwerk"), "{found:?}");
    w.adopt_chats(&id);
    let now = w.control.workspace.as_ref().unwrap();
    assert!(now.id == id && now.record.path.as_ref().is_some_and(|p| p.ends_with("new.bitwerk")));
    assert_eq!(std::fs::read_dir(now.folder().unwrap().join("chats")).unwrap().count(), 1);
    assert!(w.control.panel.lost.is_empty());
}

#[test]
fn a_huge_circuit_is_changed_without_long_pauses() {
    let (mut w, _) = World::with_session("huge");
    let circuit = crate::stress::generate(if cfg!(debug_assertions) { 10_000 } else { 100_000 }).unwrap();
    w.replace_circuit(circuit, "huge".into(), None);
    w.h.settle();
    let ai = w.session();
    let parts = w.parts();
    let text = w.bwerk(&ai, &["show"]).ok();
    assert!(text.len() < 40_000, "{}", text.len());
    let child = w.spawn(Some(&ai), &["apply", "Half adder"], &HALF_ADDER.replace("at ", "at 9000"));
    let mut worst = Duration::ZERO;
    let start = Instant::now();
    let mut child = child;
    while child.try_wait().unwrap().is_none() {
        let t = Instant::now();
        w.h.hidden_pass();
        worst = worst.max(t.elapsed());
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(1));
    }
    println!("longest pass: {worst:?}");
    assert_eq!(w.finish(child).code, 0);
    assert_eq!(w.parts(), parts + 6);
}

/// `BW_UI_PNG=<dir> cargo test -p bw-app control_pictures` renders the whole
/// window at the main moments of working with the AI. Does nothing unless
/// `BW_UI_PNG` is set.
#[test]
fn control_pictures() {
    let Some(out) = std::env::var_os("BW_UI_PNG").map(PathBuf::from) else { return };
    let dir = TempDir::new("control-pictures");
    let Some(mut h) = Headless::with_gpu(&dir.path().join("data")) else { return };
    prepare(&mut h.app, dir.path());
    let carry = "add switch Cin at 0,16\nadd xor U3 at 24,12\nadd led Co at 36,12\nconnect Cin.out U3.in1\n\
                 connect U2.out U3.in0\nconnect U3.out Co.in0\ndelete C\n";
    let mut w = World { h, dir };
    w.script(vec![
        work(vec![
            Step::bwerk(["say", "I'll build a half adder from two gates."]),
            Step::bwerk(["status"]),
            apply_step("Build a half adder", HALF_ADDER),
            Step::bwerk(["table", "--in", "A,B", "--out", "S,C", "--expect", "0110,0001"]),
            Step::bwerk(["done", "Done. [S] is the sum and [C] the carry. All four cases are right."]),
        ]),
        work(vec![
            Step::bwerk(["say", "This replaces [C], so I'll propose it first."]),
            Step::Bwerk { args: vec!["propose".into(), "Add a carry input".into()], input: carry.into() },
            Step::bwerk(["done", "Please look at the proposal."]),
        ]),
        // What the AI does when it hears that the proposal was accepted.
        work(vec![]),
        work(vec![Step::bwerk(["save", "half-adder"])]),
    ]);
    let shot = |w: &mut World, name: &str| w.h.picture(&out.join(format!("ai-{name}.png")));
    shot(&mut w, "1-empty");
    w.write("Build a half adder");
    w.until("the change", |w| w.parts() == 6);
    w.until_ready();
    w.h.app.fit_view();
    shot(&mut w, "2-built");
    w.write("Add a carry input");
    w.until("the proposal", |w| w.control.draft.as_ref().is_some_and(|d| d.offered));
    w.h.app.fit_view();
    shot(&mut w, "3-proposal");
    led(&mut w.h.app, 60);
    let round = w.control.open_round().map(|r| r.id.clone());
    w.accept_draft();
    w.until("the change", |w| w.control.draft.is_none());
    w.until_ready();
    shot(&mut w, "4-accepted");
    w.write("Save it");
    w.until("the question", |w| !w.control.files.is_empty());
    w.h.app.fit_view();
    shot(&mut w, "5-permission");
    let id = w.control.files[0].id;
    w.answer_file(id, false);
    if let Some(round) = round {
        w.undo_round(&round);
    }
    let first = w.control.rounds.front().unwrap().id.clone();
    w.undo_round(&first);
    shot(&mut w, "6-undo-choice");
    w.control.undo_choice = None;
    w.guarded_quit();
    shot(&mut w, "7-quit");
}
