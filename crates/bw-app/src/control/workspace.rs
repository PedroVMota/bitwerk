//! Workspaces: which chats belong to which project.
//!
//! Every project file that was used with the AI has a folder
//! `<data>/ai/projects/<id>` with a random id, so that a copied project does
//! not bring the chats of the original along. It holds `workspace.json` (the
//! path of the project and the settings of its chat), the chats, and `lock`,
//! which the process that uses the chats keeps locked: the same file open in
//! two windows must not have two AIs that know nothing of each other. The
//! system releases the lock however a process ends.
//!
//! An unsaved project has a folder without a path. It is kept at the first
//! save, and removed when the project is given up.

use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

const RECORD: &str = "workspace.json";
const LOCK: &str = "lock";
/// Locked while the paths of several workspaces are changed or compared.
const INDEX_LOCK: &str = "index.lock";
/// Longest wait for another window that changes them.
const INDEX_WAIT: Duration = Duration::from_millis(500);
/// Longest wait for the lock of a workspace.
const LOCK_WAIT: Duration = Duration::from_millis(150);
/// Folders of unsaved projects that a crash left behind are removed later.
const LEFTOVER_AGE: Duration = Duration::from_hours(14 * 24);
/// Largest record that is read.
const MAX_RECORD: u64 = 64 * 1024;
/// Most files copied to the original of a Save As, and how deep.
const MAX_COPIED: usize = 5_000;
const MAX_DEPTH: usize = 4;

/// What the AI may do, chosen by the user for each workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Look, and test on private copies.
    View,
    /// Every change is a proposal.
    Review,
    #[default]
    Edit,
}

impl Access {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::View => "View only",
            Self::Review => "Review first",
            Self::Edit => "Edit",
        }
    }
}

/// What is remembered about a workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// The project file; `None` if it was never saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Where it was before another project was saved over it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub was: Option<PathBuf>,
    pub access: Access,
    /// The chat panel is open, and its width.
    pub chat_open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_width: Option<f32>,
}

/// Why the chats of a project cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    #[error(
        "This project is also open in another bitwerk window, which uses its AI chats. Close it there to use them here."
    )]
    InUse,
    #[error("The chats of this project cannot be stored: {0}")]
    Io(String),
}

impl From<std::io::Error> for OpenError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// The workspace of the open project, locked by this process.
#[derive(Debug)]
pub struct Workspace {
    pub id: String,
    pub record: Record,
    /// `None`: there is no data folder, nothing is stored.
    folder: Option<PathBuf>,
    /// Nothing is remembered yet.
    pub fresh: bool,
    /// Holds the lock.
    _held: Option<File>,
}

/// Random, and usable as a folder name.
#[must_use]
pub fn new_id(prefix: &str) -> String {
    // The only source of randomness in the standard library.
    let random = || RandomState::new().build_hasher().finish();
    format!("{prefix}{:016x}{:016x}", random(), random())
}

/// The same file must always have the same path.
fn settled(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn create_private(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn open_lock(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

/// Locks a workspace, or says that another window has it. A program that is
/// just being started shares our open files for an instant, also the lock of
/// a workspace that was closed, so one refusal is not enough.
fn lock_now(file: &File) -> Result<(), OpenError> {
    let start = std::time::Instant::now();
    while file.try_lock().is_err() {
        if start.elapsed() > LOCK_WAIT {
            return Err(OpenError::InUse);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// Waits a little for the other windows.
fn lock_index(projects: &Path) -> std::io::Result<File> {
    create_private(projects)?;
    let file = open_lock(&projects.join(INDEX_LOCK))?;
    let start = std::time::Instant::now();
    while file.try_lock().is_err() {
        if start.elapsed() > INDEX_WAIT {
            return Err(std::io::Error::other("another bitwerk window is using the list of projects"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(file)
}

fn read_record(folder: &Path) -> Option<Record> {
    use std::io::Read as _;
    let mut text = String::new();
    File::open(folder.join(RECORD)).ok()?.take(MAX_RECORD).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_record(folder: &Path, record: &Record) -> Result<(), OpenError> {
    let text = serde_json::to_string_pretty(record).map_err(|e| OpenError::Io(e.to_string()))?;
    bw_io::write_atomic(&text, &folder.join(RECORD)).map_err(|e| OpenError::Io(e.to_string()))
}

/// Every stored workspace: its folder and its record.
fn all(projects: &Path) -> Vec<(PathBuf, Record)> {
    let Ok(entries) = std::fs::read_dir(projects) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| read_record(&e.path()).map(|r| (e.path(), r)))
        .collect()
}

fn find(projects: &Path, path: &Path) -> Option<(PathBuf, Record)> {
    let path = settled(path);
    all(projects).into_iter().find(|(_, r)| r.path.as_ref().is_some_and(|p| *p == path))
}

/// What is remembered about a project, without using its chats.
#[must_use]
pub fn remembered(projects: &Path, path: &Path) -> Option<Record> {
    find(projects, path).map(|(_, r)| r)
}

/// Makes an empty workspace and locks it.
fn create(projects: &Path, record: Record) -> Result<Workspace, OpenError> {
    let id = new_id("w");
    let folder = projects.join(&id);
    create_private(&folder)?;
    let held = open_lock(&folder.join(LOCK))?;
    lock_now(&held)?;
    write_record(&folder, &record)?;
    Ok(Workspace { id, record, folder: Some(folder), fresh: true, _held: Some(held) })
}

fn take(folder: PathBuf, record: Record) -> Result<Workspace, OpenError> {
    let held = open_lock(&folder.join(LOCK))?;
    lock_now(&held)?;
    let id = folder.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    Ok(Workspace { id, record, folder: Some(folder), fresh: false, _held: Some(held) })
}

/// Project files that are gone, with the folders of their chats: perhaps the
/// open project is one of them, at another place. Newest first.
#[must_use]
pub fn moved(projects: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<_> = all(projects)
        .into_iter()
        .filter_map(|(folder, r)| {
            let gone = match r.path {
                Some(p) if !p.exists() => p,
                Some(_) => return None,
                None => r.was?,
            };
            let used = std::fs::metadata(folder.join(RECORD)).and_then(|m| m.modified()).ok();
            Some((used, folder.file_name()?.to_string_lossy().into_owned(), gone))
        })
        .collect();
    found.sort_by_key(|(used, ..)| std::cmp::Reverse(*used));
    found.into_iter().map(|(_, id, path)| (id, path)).collect()
}

/// Removes the folders of unsaved projects whose process is gone for long.
pub fn tidy(projects: &Path) {
    let Ok(_index) = lock_index(projects) else { return };
    for (folder, record) in all(projects) {
        let old = std::fs::metadata(folder.join(RECORD))
            .and_then(|m| m.modified())
            .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > LEFTOVER_AGE));
        if record.path.is_some() || record.was.is_some() || !old {
            continue;
        }
        if open_lock(&folder.join(LOCK)).is_ok_and(|f| f.try_lock().is_ok()) {
            remove(&folder);
        }
    }
}

/// Removes a workspace, and what the AI tool left for it: its instructions
/// and its working folder, unless something was put there.
fn remove(folder: &Path) {
    if let Err(e) = std::fs::remove_dir_all(folder) {
        tracing::warn!("could not remove {}: {e}", folder.display());
    }
    if let (Some(ai), Some(id)) = (folder.parent().and_then(Path::parent), folder.file_name()) {
        let _ = std::fs::remove_dir(ai.join("workspaces").join(id));
        let _ = std::fs::remove_file(ai.join("prompts").join(id).with_extension("md"));
    }
}

/// Copies the chats, but not the lock and the record.
fn copy_chats(from: &Path, to: &Path) {
    let mut left = MAX_COPIED;
    let mut stack = vec![(from.to_owned(), to.to_owned(), 0)];
    while let Some((from, to, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&from) else { continue };
        for e in entries.flatten() {
            let (name, Ok(kind)) = (e.file_name(), e.file_type()) else { continue };
            if depth == 0 && (name == LOCK || name == RECORD) {
                continue;
            }
            let target = to.join(&name);
            if kind.is_dir() && depth < MAX_DEPTH {
                if create_private(&target).is_ok() {
                    stack.push((e.path(), target, depth + 1));
                }
            } else if kind.is_file() && left > 0 {
                left -= 1;
                if let Err(e) = std::fs::copy(e.path(), &target) {
                    tracing::warn!("a chat could not be copied: {e}");
                }
            }
        }
    }
}

impl Workspace {
    /// The workspace of the project at `path` (`None`: not saved yet), from
    /// now on only for this process. `projects` is `<data>/ai/projects`.
    ///
    /// # Errors
    /// Another window uses it, or it cannot be stored.
    pub fn open(projects: Option<&Path>, path: Option<&Path>) -> Result<Self, OpenError> {
        let path = path.map(settled);
        let Some(projects) = projects else {
            return Ok(Self {
                id: new_id("w"),
                record: Record { path, ..Record::default() },
                folder: None,
                fresh: true,
                _held: None,
            });
        };
        let _index = lock_index(projects)?;
        match path.as_deref().and_then(|p| find(projects, p)) {
            Some((folder, record)) => take(folder, record),
            None => create(projects, Record { path, ..Record::default() }),
        }
    }

    /// Goes on with the chats of a project that was moved to `path`.
    ///
    /// # Errors
    /// Another window uses them, or they cannot be stored.
    pub fn adopt(projects: &Path, id: &str, path: Option<&Path>) -> Result<Self, OpenError> {
        let _index = lock_index(projects)?;
        let known = all(projects).into_iter().find(|(f, _)| f.file_name().is_some_and(|n| n == id));
        let (folder, record) = known.ok_or_else(|| OpenError::Io("these chats are gone".into()))?;
        let mut found = take(folder, record)?;
        (found.record.path, found.record.was) = (path.map(settled), None);
        found.store()?;
        Ok(found)
    }

    /// Where the chats are stored.
    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// Stores the record.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn store(&self) -> Result<(), OpenError> {
        self.folder.as_ref().map_or(Ok(()), |f| write_record(f, &self.record))
    }

    /// The project was saved at `path`. With Save As, the chats go on with
    /// the new file and the original keeps a copy of those it had.
    ///
    /// # Errors
    /// The file at `path` is open in another window with its own chats, or
    /// the record cannot be stored: then these chats are not kept for it.
    pub fn saved_at(&mut self, path: &Path) -> Result<(), OpenError> {
        let path = settled(path);
        if self.record.path.as_ref() == Some(&path) {
            return Ok(());
        }
        let Some((folder, projects)) = self.folder.as_deref().and_then(|f| Some((f, f.parent()?))) else {
            self.record.path = Some(path);
            return Ok(());
        };
        let _index = lock_index(projects)?;
        if let Some((other, record)) = find(projects, &path) {
            // Its project was just replaced. The chats can still be found.
            let replaced = take(other, record)?;
            let record = Record { path: None, was: Some(path.clone()), ..replaced.record.clone() };
            Self { record, ..replaced }.store()?;
        }
        let original = self.record.path.replace(path);
        self.record.was = None;
        self.store()?;
        if let Some(original) = original.filter(|p| p.exists()) {
            let copy = create(projects, Record { path: Some(original), chat_open: false, ..self.record.clone() })?;
            if let Some(to) = &copy.folder {
                copy_chats(folder, to);
            }
        }
        Ok(())
    }

    /// Gives up an empty workspace, for one that is found again.
    pub fn discard(self) {
        let Self { folder, _held: held, .. } = self;
        // Windows may keep a folder while a file in it is open.
        drop(held);
        if let Some(folder) = folder {
            remove(&folder);
        }
    }

    /// The project is closed. The chats of one that was never saved go with
    /// it.
    pub fn close(self) {
        if self.record.path.is_none() && self.record.was.is_none() {
            self.discard();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::TempDir;

    fn project(dir: &TempDir, name: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, name).unwrap();
        path
    }

    #[test]
    fn a_project_keeps_its_workspace_and_a_copy_gets_its_own() {
        let dir = TempDir::new("workspaces");
        let projects = dir.path().join("ai/projects");
        let (a, copy) = (project(&dir, "a.bitwerk"), project(&dir, "copy.bitwerk"));
        let mut w = Workspace::open(Some(&projects), Some(&a)).unwrap();
        let id = w.id.clone();
        (w.record.access, w.record.chat_open) = (Access::Review, true);
        w.store().unwrap();
        // The same file again, even by another name, while it is in use.
        let detour = dir.path().join("ai/../a.bitwerk");
        assert_eq!(Workspace::open(Some(&projects), Some(&detour)).unwrap_err(), OpenError::InUse);
        w.close();
        let again = Workspace::open(Some(&projects), Some(&detour)).unwrap();
        assert_eq!((&again.id, again.record.access), (&id, Access::Review));
        assert!(remembered(&projects, &a).unwrap().chat_open && remembered(&projects, &copy).is_none());
        assert_ne!(Workspace::open(Some(&projects), Some(&copy)).unwrap().id, id);
    }

    #[test]
    fn a_first_save_keeps_the_chats_and_giving_up_removes_them() {
        let dir = TempDir::new("first-save");
        let projects = dir.path().join("projects");
        let mut w = Workspace::open(Some(&projects), None).unwrap();
        let id = w.id.clone();
        std::fs::write(w.folder().unwrap().join("chat.json"), "hello").unwrap();
        let a = project(&dir, "a.bitwerk");
        w.saved_at(&a).unwrap();
        w.close();
        let w = Workspace::open(Some(&projects), Some(&a)).unwrap();
        assert!(w.id == id && w.folder().unwrap().join("chat.json").exists());
        let lost = Workspace::open(Some(&projects), None).unwrap();
        let folder = lost.folder().unwrap().to_owned();
        lost.close();
        assert!(!folder.exists());
    }

    #[test]
    fn save_as_moves_on_with_the_new_file_and_leaves_a_copy() {
        let dir = TempDir::new("save-as");
        let projects = dir.path().join("projects");
        let (a, b) = (project(&dir, "a.bitwerk"), project(&dir, "b.bitwerk"));
        let old = Workspace::open(Some(&projects), Some(&b)).unwrap();
        let old_id = old.id.clone();
        old.close();
        let mut w = Workspace::open(Some(&projects), Some(&a)).unwrap();
        let id = w.id.clone();
        std::fs::create_dir_all(w.folder().unwrap().join("chats")).unwrap();
        std::fs::write(w.folder().unwrap().join("chats/1.json"), "hello").unwrap();
        w.saved_at(&b).unwrap();
        w.close();
        let now = Workspace::open(Some(&projects), Some(&b)).unwrap();
        let original = Workspace::open(Some(&projects), Some(&a)).unwrap();
        assert_eq!(now.id, id);
        assert!(original.id != id && original.folder().unwrap().join("chats/1.json").exists());
        // The chats of the file that was replaced can still be found.
        assert_eq!(moved(&projects), [(old_id.clone(), settled(&b))]);
        let c = project(&dir, "c.bitwerk");
        let found = Workspace::adopt(&projects, &old_id, Some(&c)).unwrap();
        assert_eq!(found.id, old_id);
        drop(found);
        assert!(moved(&projects).is_empty());
        std::fs::remove_file(&c).unwrap();
        assert_eq!(moved(&projects).len(), 1);
    }

    #[test]
    fn a_file_open_elsewhere_keeps_its_chats_when_it_is_replaced() {
        let dir = TempDir::new("save-over");
        let projects = dir.path().join("projects");
        let b = project(&dir, "b.bitwerk");
        let elsewhere = Workspace::open(Some(&projects), Some(&b)).unwrap();
        let mut w = Workspace::open(Some(&projects), None).unwrap();
        assert_eq!(w.saved_at(&b), Err(OpenError::InUse));
        assert_eq!(w.record.path, None);
        assert_eq!(remembered(&projects, &b), Some(elsewhere.record.clone()));
        let nowhere = Workspace::open(None, Some(&b)).unwrap();
        assert!(nowhere.folder().is_none() && nowhere.store().is_ok());
        nowhere.close();
        tidy(&projects);
        assert!(w.folder().unwrap().exists());
    }
}
