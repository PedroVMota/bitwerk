//! Recovery copy of unsaved AI edits.
//!
//! An AI session can change a lot in a short time without the user pressing
//! Save, so while there are such edits a copy of the project is kept in
//! `<data folder>/recovery` ([`crate::paths`]). It is started by
//! [`BitwerkApp::recovery_note_ai_edit`], brought up to date at most every
//! [`INTERVAL`] while the document keeps changing, and removed after a save,
//! when the document is replaced and on a clean exit. Serializing and
//! writing happen on the `bw-recovery` thread. The user's own project file
//! is never touched.
//!
//! **Several bitwerk processes.** Each one writes its own pair of files:
//!
//! * `<name>.lock`: created first and locked (an OS file lock) for as long
//!   as the process lives; contains the path of the project file, if any;
//! * `<name>.bitwerk`: the copy, an ordinary project file, replaced
//!   atomically.
//!
//! The system releases the lock however a process ends, so a copy whose lock
//! is free was left behind by one that crashed. At start-up bitwerk takes
//! over the locks of such copies (a second process started meanwhile does
//! not see them) and offers them; "Later" releases them untouched.
//! Recovered work opens as a new unsaved document, so that Save asks where
//! to put it, and its copy is kept until then.

use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use bw_core::Circuit;
use crossbeam_channel::{Receiver, Sender};
use egui::Color32;

use crate::app::{BitwerkApp, PROJECT_EXT};

/// Least time between two copies.
const INTERVAL: Duration = Duration::from_secs(20);
const LOCK_EXT: &str = "lock";
/// Most bytes read of a lock file (a path).
const MAX_ORIGIN: u64 = 16 * 1024;
/// Most copies offered at one start.
const MAX_OFFERS: usize = 20;

/// The temporary file of a copy that was being written
/// ([`bw_io::save_to_path`]).
fn unfinished(slot_file: &Path) -> PathBuf {
    slot_file.with_extension(format!("{PROJECT_EXT}.tmp"))
}

/// The pair of files of one document, held by this process.
#[derive(Debug)]
struct Slot {
    /// `<name>.bitwerk`
    copy: PathBuf,
    /// `<name>.lock`, locked while this exists.
    lock: PathBuf,
    held: File,
    /// Path written in the lock file.
    origin: String,
}

impl Slot {
    /// Makes and locks a new slot in `dir` (created if missing).
    fn create(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        for n in 0..100u32 {
            let name = format!("{}-{now}-{n}", std::process::id());
            let lock = dir.join(format!("{name}.{LOCK_EXT}"));
            let held = match OpenOptions::new().read(true).write(true).create_new(true).open(&lock) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            // Another process tidying up (`scan`) may have locked or removed
            // the new file before this one could lock it.
            if held.try_lock().is_ok() && lock.exists() {
                let copy = dir.join(format!("{name}.{PROJECT_EXT}"));
                return Ok(Self { copy, lock, held, origin: String::new() });
            }
        }
        Err(std::io::Error::other("no free name for the recovery file"))
    }

    /// Takes over the slot of a process that is gone. `None`: it is in use.
    fn take_over(copy: PathBuf) -> Option<Self> {
        let lock = copy.with_extension(LOCK_EXT);
        // Also without a lock file (it was deleted): the copy still counts.
        let held = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock).ok()?;
        held.try_lock().ok()?;
        let mut origin = String::new();
        if (&held).take(MAX_ORIGIN).read_to_string(&mut origin).is_err() {
            origin.clear();
        }
        let slot = Self { copy, lock, held, origin };
        // Its owner may have finished between the listing and the lock.
        if slot.copy.exists() {
            Some(slot)
        } else {
            slot.remove();
            None
        }
    }

    /// Replaces the copy; `origin` is the project file it belongs to.
    fn write(&mut self, project: &bw_io::Project, origin: Option<&Path>) -> Result<(), String> {
        let origin = origin.map_or_else(String::new, |p| p.to_string_lossy().into_owned());
        if origin != self.origin {
            self.held
                .set_len(0)
                .and_then(|()| self.held.rewind())
                .and_then(|()| self.held.write_all(origin.as_bytes()))
                .map_err(|e| e.to_string())?;
            self.origin = origin;
        }
        bw_io::save_to_path(project, &self.copy).map_err(|e| e.to_string())
    }

    /// Deletes both files; the lock last, so that nobody sees an unowned
    /// copy.
    fn remove(self) {
        for p in [&unfinished(&self.copy), &self.copy, &self.lock] {
            if let Err(e) = std::fs::remove_file(p)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!("could not remove {}: {e}", p.display());
            }
        }
    }
}

/// Work left behind by a process that is gone.
#[derive(Debug)]
struct Lost {
    slot: Slot,
    saved_at: Option<SystemTime>,
    /// Why it could not be opened.
    error: Option<String>,
}

impl Lost {
    /// What it is a copy of, for the user.
    fn source(&self) -> String {
        if self.slot.origin.is_empty() { "a project that was never saved".into() } else { self.slot.origin.clone() }
    }
}

/// Takes over every copy in `dir` whose process is gone, newest first, and
/// removes leftovers without a copy.
fn scan(dir: &Path) -> Vec<Lost> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let (mut copies, mut locks) = (Vec::new(), Vec::new());
    for path in entries.flatten().map(|e| e.path()) {
        match path.extension().and_then(|e| e.to_str()) {
            Some(PROJECT_EXT) => copies.push(path),
            Some(LOCK_EXT) => locks.push(path),
            _ => {}
        }
    }
    for lock in locks {
        // A process that ended before its first copy was written. One that
        // has just started holds the lock (see `Slot::create`).
        if !lock.with_extension(PROJECT_EXT).exists()
            && let Ok(f) = File::open(&lock)
            && f.try_lock().is_ok()
            && !lock.with_extension(PROJECT_EXT).exists()
        {
            let _ = std::fs::remove_file(unfinished(&lock));
            let _ = std::fs::remove_file(&lock);
        }
    }
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    copies.sort_by_key(|p| std::cmp::Reverse(modified(p)));
    copies
        .into_iter()
        .filter_map(|copy| {
            let saved_at = modified(&copy);
            Slot::take_over(copy).map(|slot| Lost { slot, saved_at, error: None })
        })
        .take(MAX_OFFERS)
        .collect()
}

/// `5 minutes ago`.
fn ago(t: Duration) -> String {
    let (n, unit) = match t.as_secs() {
        0..60 => return "less than a minute ago".into(),
        s @ 60..3_600 => (s / 60, "minute"),
        s @ 3_600..86_400 => (s / 3_600, "hour"),
        s => (s / 86_400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

enum Job {
    Write {
        circuit: Arc<Circuit>,
        name: String,
        origin: Option<PathBuf>,
    },
    /// The copy is no longer needed.
    Clear,
    /// Go on with the slot of recovered work instead of a new one.
    Adopt(Slot),
}

struct Writer {
    tx: Sender<Job>,
    /// One result per [`Job::Write`].
    done: Receiver<Result<(), String>>,
    thread: JoinHandle<()>,
}

impl Writer {
    fn spawn(dir: PathBuf, wake: egui::Context) -> std::io::Result<Self> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let (done_tx, done) = crossbeam_channel::unbounded();
        let thread = std::thread::Builder::new().name("bw-recovery".into()).spawn(move || {
            let mut slot: Option<Slot> = None;
            while let Ok(job) = rx.recv() {
                match job {
                    Job::Write { circuit, name, origin } => {
                        let project = bw_io::Project { name, circuit: Arc::unwrap_or_clone(circuit) };
                        let r = write(&mut slot, &dir, &project, origin.as_deref());
                        if done_tx.send(r).is_err() {
                            return;
                        }
                        wake.request_repaint();
                    }
                    Job::Clear => {
                        if let Some(s) = slot.take() {
                            s.remove();
                        }
                    }
                    Job::Adopt(s) => {
                        if let Some(old) = slot.replace(s) {
                            old.remove();
                        }
                    }
                }
            }
        })?;
        Ok(Self { tx, done, thread })
    }
}

/// Writes a copy, in a new slot if there is none yet.
fn write(slot: &mut Option<Slot>, dir: &Path, project: &bw_io::Project, origin: Option<&Path>) -> Result<(), String> {
    let mut s = match slot.take() {
        Some(s) => s,
        None => Slot::create(dir).map_err(|e| e.to_string())?,
    };
    let r = s.write(project, origin);
    *slot = Some(s);
    r
}

/// When to write the next copy.
#[derive(Debug, Default, PartialEq)]
struct Schedule {
    /// The document has unsaved AI edits.
    active: bool,
    /// Change counter of the document in the last copy, and when it was
    /// requested.
    last: Option<(u64, Instant)>,
}

#[derive(Debug, PartialEq)]
enum Due {
    No,
    Now,
    In(Duration),
}

impl Schedule {
    fn due(&self, dirty: bool, rev: u64, now: Instant) -> Due {
        match self.last {
            _ if !self.active || !dirty => Due::No,
            None => Due::Now,
            Some((r, _)) if r == rev => Due::No,
            Some((_, at)) => match INTERVAL.checked_sub(now.saturating_duration_since(at)) {
                Some(d) if !d.is_zero() => Due::In(d),
                _ => Due::Now,
            },
        }
    }
}

/// The recovery copy of the open document, and lost work on offer.
pub struct Recovery {
    /// `None`: nowhere to write (no data folder), recovery is off.
    dir: Option<PathBuf>,
    ctx: egui::Context,
    schedule: Schedule,
    writer: Option<Writer>,
    /// A copy is being written.
    writing: bool,
    /// The user was told that copies fail.
    warned: bool,
    offers: Vec<Lost>,
}

impl Recovery {
    pub fn new(dir: Option<PathBuf>, ctx: &egui::Context) -> Self {
        Self {
            dir,
            ctx: ctx.clone(),
            schedule: Schedule::default(),
            writer: None,
            writing: false,
            warned: false,
            offers: Vec::new(),
        }
    }

    /// Looks for work a crashed process left behind (at start-up).
    pub fn look_for_lost_work(&mut self) {
        if let Some(dir) = &self.dir {
            self.offers = scan(dir);
        }
    }

    /// The document was saved or replaced: removes its copy.
    pub fn clear(&mut self) {
        self.schedule = Schedule::default();
        // Without a writer there is no copy.
        if self.writer.is_some() {
            self.send(Job::Clear);
        }
    }

    /// Hands a job to the writer, started by the first one.
    fn send(&mut self, job: Job) -> bool {
        let Some(dir) = &self.dir else { return false };
        if self.writer.is_none() {
            match Writer::spawn(dir.clone(), self.ctx.clone()) {
                Ok(w) => self.writer = Some(w),
                Err(e) => tracing::warn!("no recovery copies: {e}"),
            }
        }
        self.writer.as_ref().is_some_and(|w| w.tx.send(job).is_ok())
    }
}

impl BitwerkApp {
    /// An AI session is about to change the document, or just did: from now
    /// on a recovery copy is kept until the document is saved. Unsaved work
    /// that is already there is copied at once. Called by `apply_batch`.
    pub fn recovery_note_ai_edit(&mut self) {
        self.recovery.schedule.active = true;
        self.recovery_tick();
    }

    /// Writes the recovery copy when it is due (called from `logic`).
    pub(crate) fn recovery_tick(&mut self) {
        let rec = &mut self.recovery;
        if let Some(Ok(result)) = rec.writer.as_ref().map(|w| w.done.try_recv()) {
            rec.writing = false;
            if let Err(e) = result {
                tracing::warn!("recovery copy not written: {e}");
                if !std::mem::replace(&mut rec.warned, true) {
                    self.status = format!("No recovery copy of the unsaved AI edits could be written: {e}");
                }
            }
        }
        match self.recovery.schedule.due(self.dirty, self.journal.rev(), Instant::now()) {
            // The result of the copy being written wakes `logic`.
            Due::Now if !self.recovery.writing => self.write_recovery_copy(),
            Due::Now | Due::No => {}
            Due::In(wait) => self.egui_ctx.request_repaint_after(wait),
        }
    }

    fn write_recovery_copy(&mut self) {
        self.recovery.schedule.last = Some((self.journal.rev(), Instant::now()));
        let job = Job::Write { circuit: Arc::clone(&self.circuit), name: self.name.clone(), origin: self.path.clone() };
        self.recovery.writing = self.recovery.send(job);
    }

    /// The app ends. `settled`: nothing is left to recover; otherwise the
    /// copy is brought up to date and stays for the next start.
    pub(crate) fn recovery_finish(&mut self, settled: bool) {
        if settled {
            self.recovery.clear();
        } else if self.recovery.schedule.due(true, self.journal.rev(), Instant::now()) != Due::No {
            self.write_recovery_copy();
        }
        if let Some(w) = self.recovery.writer.take() {
            drop(w.tx);
            if w.thread.join().is_err() {
                tracing::warn!("the recovery thread failed");
            }
        }
    }

    /// Opens the lost work on offer as a new unsaved document.
    pub(crate) fn recover_offered(&mut self) {
        let Some(lost) = self.recovery.offers.first_mut() else { return };
        let project = match bw_io::load_from_path(&lost.slot.copy) {
            Ok(p) => p,
            Err(e) => {
                lost.error = Some(e.to_string());
                return;
            }
        };
        let lost = self.recovery.offers.remove(0);
        self.status = format!("Recovered unsaved work from {} — Save asks where to put it", lost.source());
        self.replace_circuit(project.circuit, project.name, None);
        self.mark_dirty();
        // The copy goes on as the one of this document.
        self.recovery.schedule = Schedule { active: true, last: Some((self.journal.rev(), Instant::now())) };
        self.recovery.send(Job::Adopt(lost.slot));
    }

    fn discard_offered(&mut self) {
        if !self.recovery.offers.is_empty() {
            self.recovery.offers.remove(0).slot.remove();
        }
    }
}

/// Offers work found by [`Recovery::look_for_lost_work`], one at a time.
pub fn offer_dialog(app: &mut BitwerkApp, ctx: &egui::Context) {
    let Some(lost) = app.recovery.offers.first() else { return };
    let when = lost.saved_at.and_then(|t| t.elapsed().ok()).map(ago);
    let more = app.recovery.offers.len() - 1;
    let (mut recover, mut discard, mut later) = (false, false, false);
    egui::Window::new("Recover unsaved work")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(format!("Recover unsaved work from {}?", lost.source()));
            ui.weak(format!(
                "bitwerk ended unexpectedly while it had unsaved changes{}.",
                when.map_or_else(String::new, |w| format!(" ({w})"))
            ));
            ui.weak("It opens as a new document; the original file is not changed.");
            if let Some(e) = &lost.error {
                ui.colored_label(Color32::LIGHT_RED, format!("It could not be opened: {e}"));
            }
            if more > 0 {
                ui.weak(format!("{more} more to look at after this one."));
            }
            ui.horizontal(|ui| {
                recover = ui.button("Recover").clicked();
                discard = ui.button("Discard").on_hover_text("Deletes this copy for good").clicked();
                later = ui.button("Later").on_hover_text("Ask again the next time bitwerk starts").clicked();
            });
        });
    if recover {
        app.request_recover();
    } else if discard {
        app.discard_offered();
    } else if later {
        // Dropping them releases the locks; the files stay.
        app.recovery.offers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;

    use crate::headless::{Headless, TempDir, led};
    use crate::journal::Origin;
    use crate::paths::Paths;
    use bw_core::{ComponentId, ComponentKind, Edit, GridPos, Rotation};

    fn files(dir: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
    }

    fn ai_led(h: &mut Headless, x: i32) {
        let kind = ComponentKind::Led;
        let edit = Edit::AddComponent { kind, pos: GridPos::new(x, 0), rotation: Rotation::R0 };
        h.app.apply_batch(vec![edit], "Add an LED", &Origin::ai("s", "Assistant", None)).expect("valid");
    }

    /// Waits for the copy of the latest state.
    fn copied(h: &mut Headless) {
        h.until("the recovery copy", |app| app.recovery.schedule.last.is_some() && !app.recovery.writing);
    }

    #[test]
    fn copies_are_spaced_and_stop_when_nothing_is_unsaved() {
        let t = Instant::now();
        let s = Schedule { active: true, last: None };
        assert_eq!(s.due(true, 5, t), Due::Now);
        assert_eq!(s.due(false, 5, t), Due::No, "saved");
        assert_eq!(Schedule::default().due(true, 5, t), Due::No, "only the user's edits");
        let s = Schedule { active: true, last: Some((5, t)) };
        assert_eq!(s.due(true, 5, t + INTERVAL * 2), Due::No, "nothing new");
        assert_eq!(s.due(true, 6, t + Duration::from_secs(5)), Due::In(Duration::from_secs(15)));
        assert_eq!(s.due(true, 6, t + INTERVAL), Due::Now);
    }

    #[test]
    fn times_are_readable() {
        let s = |n| ago(Duration::from_secs(n));
        assert_eq!(
            [s(5), s(60), s(7_300), s(200_000)],
            ["less than a minute ago", "1 minute ago", "2 hours ago", "2 days ago"]
        );
    }

    #[test]
    fn a_crash_leaves_a_copy_that_the_next_start_recovers() {
        let tmp = TempDir::new("crash");
        let dir = Paths::at(tmp.path()).recovery();
        let mut h = Headless::in_dir(tmp.path());
        let file = tmp.path().join("mine.bitwerk");
        h.app.path = Some(file.clone());
        led(&mut h.app, 0);
        h.pass(vec![]);
        assert!(files(&dir).is_empty(), "the user's own edits are not copied");
        ai_led(&mut h, 10);
        copied(&mut h);
        assert_eq!(files(&dir).len(), 2);
        // A second process does not see the work of the one still running.
        let mut other = Headless::in_dir(tmp.path());
        other.app.recovery.look_for_lost_work();
        assert!(other.app.recovery.offers.is_empty());
        // Brought up to date before the end that was not a clean exit.
        ai_led(&mut h, 20);
        h.app.recovery_finish(false);
        drop(h);

        other.app.recovery.look_for_lost_work();
        assert_eq!(other.app.recovery.offers.len(), 1);
        // Being offered here, it is not offered twice.
        assert!(scan(&dir).is_empty());
        other.pass(vec![]);
        other.app.recover_offered();
        assert_eq!(other.app.circuit.component_count(), 3);
        assert!(other.app.dirty && other.app.path.is_none(), "never saved over the original by itself");
        assert!(other.app.status.contains(&file.display().to_string()), "{}", other.app.status);
        assert!(!file.exists());
        other.pass(vec![]);
        assert_eq!(files(&dir).len(), 2, "kept until the recovered work is saved");
        other.app.path = Some(file.clone());
        other.app.save(false);
        assert!(!other.app.dirty && file.exists());
        other.app.on_exit();
        assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    }

    #[test]
    fn a_clean_exit_or_a_new_document_removes_the_copy() {
        let tmp = TempDir::new("clean");
        let dir = Paths::at(tmp.path()).recovery();
        let mut h = Headless::in_dir(tmp.path());
        ai_led(&mut h, 0);
        copied(&mut h);
        h.app.replace_circuit(Circuit::new(), "new".into(), None);
        ai_led(&mut h, 0);
        h.until("the second copy", |app| app.recovery.schedule.last.is_some() && !app.recovery.writing);
        assert_eq!(files(&dir).len(), 2, "one document, one copy: {:?}", files(&dir));
        // Unsaved, and the user did not choose to drop it: the system is
        // closing the app.
        h.app.on_exit();
        assert_eq!(files(&dir).len(), 2);
        // Dropping it was chosen in the "Unsaved changes" question.
        h.app.recovery.look_for_lost_work();
        assert_eq!(h.app.recovery.offers.len(), 1);
        h.app.discard_offered();
        h.app.dirty = false;
        ai_led(&mut h, 10);
        h.app.dirty = false;
        h.app.on_exit();
        assert!(files(&dir).is_empty());
    }

    #[test]
    fn unreadable_and_unwanted_copies() {
        let tmp = TempDir::new("bad");
        let dir = Paths::at(tmp.path()).recovery();
        std::fs::create_dir_all(&dir).expect("made");
        // Damaged, without a lock file; and a lock without a copy.
        std::fs::write(dir.join("1-2-0.bitwerk"), "not a project").expect("written");
        std::fs::write(dir.join("3-4-0.lock"), "").expect("written");
        std::fs::write(dir.join("3-4-0.bitwerk.tmp"), "half").expect("written");
        let mut h = Headless::in_dir(tmp.path());
        led(&mut h.app, 0);
        h.app.recovery.look_for_lost_work();
        h.app.recover_offered();
        assert!(h.app.recovery.offers[0].error.is_some(), "it stays on offer and says why");
        assert_eq!(h.app.circuit.component_count(), 1, "the open document is untouched");
        h.pass(vec![]);
        // Later: the files stay for the next time.
        h.app.recovery.offers.clear();
        h.app.recovery.look_for_lost_work();
        assert_eq!(h.app.recovery.offers.len(), 1);
        h.app.discard_offered();
        assert!(h.app.recovery.offers.is_empty() && files(&dir).is_empty(), "{:?}", files(&dir));
        assert_eq!(h.app.circuit.component(ComponentId(0)).map(|c| c.kind), Some(ComponentKind::Led));
    }
}
