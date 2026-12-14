//! Saved chats: one file of JSON lines per chat, in the folder of the
//! workspace. All reading and writing happens on one thread (`bw-chat`).
//!
//! The first line describes the chat; after it come messages, new titles and
//! ids for resuming. A line with the id of an earlier message replaces it,
//! so nothing is ever rewritten while the user chats. A file that becomes
//! too large is shortened to its newest half. Damaged lines are skipped.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use serde::{Deserialize, Serialize};

use super::model::{Entry, short_title};

const VERSION: u32 = 1;
const EXTENSION: &str = "jsonl";
/// A file beyond this size is shortened.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// Longer lines are skipped. The longest message needs far less.
const MAX_LINE: usize = 256 * 1024;
/// Most messages of one chat in memory.
const MAX_ENTRIES: usize = 5_000;
/// Most chats in the list, newest first.
const MAX_LISTED: usize = 300;

/// The first line of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub version: u32,
    pub id: String,
    pub workspace: String,
    /// Seconds since 1970.
    pub created: u64,
    #[serde(default)]
    pub title: String,
    /// Id of the AI tool's profile.
    #[serde(default)]
    pub tool: String,
}

impl Header {
    pub fn new(workspace: &str, title: &str, tool: &str) -> Self {
        Self {
            version: VERSION,
            id: random_id(),
            workspace: workspace.into(),
            created: super::model::now(),
            title: title.into(),
            tool: tool.into(),
        }
    }
}

/// Not a secret, only different from all others.
fn random_id() -> String {
    let random = || std::hash::RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    Chat(Header),
    Resume(Option<String>),
    Entry(Entry),
}

/// A chat in the list of previous chats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub id: String,
    pub title: String,
    /// Seconds since 1970 of the last message.
    pub updated: u64,
}

#[derive(Debug)]
pub struct Saved {
    pub header: Header,
    pub resume: Option<String>,
    pub entries: Vec<Entry>,
    /// Lines that could not be read.
    pub damaged: usize,
}

#[derive(Debug)]
pub enum News {
    List(Vec<Summary>),
    Opened(Box<Saved>),
    /// In words for the user.
    Problem(String),
}

enum Job {
    Write { header: Arc<Header>, lines: Vec<Line> },
    List,
    Open(String),
    Rename(String, String),
    Delete(String),
    Settings(PathBuf, String),
    Flush(Sender<()>),
}

/// The saved chats of one workspace.
pub struct Store {
    jobs: Sender<Job>,
    news: Receiver<News>,
}

impl Store {
    /// `dir` is created when the first message is saved. `wake` is called
    /// when there is news.
    pub fn new(dir: PathBuf, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (jobs, work) = unbounded();
        let (tell, news) = unbounded();
        std::thread::Builder::new().name("bw-chat".into()).spawn(move || {
            let mut worker = Worker { dir, sizes: HashMap::new() };
            for job in work {
                if let Some(answer) = worker.run(job) {
                    let _ = tell.send(answer);
                    wake();
                }
            }
        })?;
        Ok(Self { jobs, news })
    }

    fn job(&self, job: Job) {
        // The thread only ends with the store.
        let _ = self.jobs.send(job);
    }

    pub fn news(&self) -> Option<News> {
        self.news.try_recv().ok()
    }

    /// Adds messages, or replaces those with the same ids.
    pub fn write(&self, header: &Arc<Header>, entries: Vec<Entry>) {
        let lines = entries.into_iter().map(Line::Entry).collect();
        self.job(Job::Write { header: Arc::clone(header), lines });
    }

    pub fn resume(&self, header: &Arc<Header>, id: Option<String>) {
        self.job(Job::Write { header: Arc::clone(header), lines: vec![Line::Resume(id)] });
    }

    pub fn list(&self) {
        self.job(Job::List);
    }

    pub fn open(&self, id: &str) {
        self.job(Job::Open(id.into()));
    }

    /// A new list follows, also after [`Self::delete`].
    pub fn rename(&self, id: &str, title: &str) {
        self.job(Job::Rename(id.into(), short_title(title)));
    }

    pub fn delete(&self, id: &str) {
        self.job(Job::Delete(id.into()));
    }

    /// Writes the settings of the chat, outside the workspace's folder.
    pub fn settings(&self, file: PathBuf, content: String) {
        self.job(Job::Settings(file, content));
    }

    /// Waits until everything is on the disk.
    pub fn flush(&self, limit: Duration) -> bool {
        let (done, wait) = bounded(1);
        self.job(Job::Flush(done));
        wait.recv_timeout(limit).is_ok()
    }
}

struct Worker {
    dir: PathBuf,
    /// Sizes of the files written so far.
    sizes: HashMap<String, u64>,
}

impl Worker {
    fn run(&mut self, job: Job) -> Option<News> {
        match job {
            Job::Write { header, lines } => {
                self.write(&header, &lines).err().map(|e| News::Problem(format!("This chat could not be saved: {e}")))
            }
            Job::List => Some(News::List(self.list())),
            Job::Open(id) => Some(match self.read(&id) {
                Ok(saved) => News::Opened(Box::new(saved)),
                Err(e) => News::Problem(format!("The chat could not be opened: {e}")),
            }),
            Job::Rename(id, title) => {
                let done = self.read(&id).and_then(|mut saved| {
                    saved.header.title = title;
                    self.replace(&saved)
                });
                Some(self.changed("renamed", done))
            }
            Job::Delete(id) => {
                let done = self.file(&id).and_then(fs::remove_file);
                self.sizes.remove(&id);
                Some(self.changed("deleted", done))
            }
            Job::Settings(file, content) => write_whole(&file, content.as_bytes())
                .err()
                .map(|e| News::Problem(format!("The chat settings could not be saved: {e}"))),
            Job::Flush(done) => {
                let _ = done.send(());
                None
            }
        }
    }

    fn changed(&self, what: &str, done: io::Result<()>) -> News {
        match done {
            Ok(()) => News::List(self.list()),
            Err(e) => News::Problem(format!("The chat could not be {what}: {e}")),
        }
    }

    /// Ids become file names.
    fn file(&self, id: &str) -> io::Result<PathBuf> {
        let plain = (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if plain {
            Ok(self.dir.join(format!("{id}.{EXTENSION}")))
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "the id is not valid"))
        }
    }

    fn write(&mut self, header: &Header, lines: &[Line]) -> io::Result<()> {
        let path = self.file(&header.id)?;
        create_private(&self.dir)?;
        let mut file = private().append(true).create(true).open(&path)?;
        let mut size = file.metadata()?.len();
        let mut text = Vec::new();
        if size == 0 {
            json(&mut text, &Line::Chat(header.clone()))?;
        } else if !self.sizes.contains_key(&header.id) {
            // The last line may be cut off by a crash: start a new one.
            text.push(b'\n');
        }
        for line in lines {
            json(&mut text, line)?;
        }
        file.write_all(&text)?;
        // Windows may refuse to replace a file that is open.
        drop(file);
        size += text.len() as u64;
        if size > MAX_FILE {
            self.shorten(&header.id)?;
            size = fs::metadata(&path)?.len();
        }
        self.sizes.insert(header.id.clone(), size);
        Ok(())
    }

    /// Keeps only the newest messages, half of the allowed size.
    fn shorten(&self, id: &str) -> io::Result<()> {
        let mut saved = self.read(id)?;
        let mut room = usize::try_from(MAX_FILE / 2).unwrap_or(usize::MAX);
        let from = saved.entries.iter().rposition(|entry| {
            let size = serde_json::to_vec(entry).map_or(0, |text| text.len());
            match room.checked_sub(size) {
                Some(left) => {
                    room = left;
                    false
                }
                None => true,
            }
        });
        saved.entries.drain(..from.map_or(0, |at| at + 1));
        self.replace(&saved)
    }

    fn replace(&self, saved: &Saved) -> io::Result<()> {
        let mut text = Vec::new();
        json(&mut text, &Line::Chat(saved.header.clone()))?;
        json(&mut text, &Line::Resume(saved.resume.clone()))?;
        for entry in &saved.entries {
            json(&mut text, &Line::Entry(entry.clone()))?;
        }
        write_whole(&self.file(&saved.header.id)?, &text)
    }

    fn read(&self, id: &str) -> io::Result<Saved> {
        let mut file = BufReader::new(File::open(self.file(id)?)?);
        let header = read_header(&mut file)?;
        let mut saved = Saved { header, resume: None, entries: Vec::new(), damaged: 0 };
        // Where each message is, by id.
        let mut places: HashMap<u64, usize> = HashMap::new();
        // Twice the limit: a file can be a little over it before it is cut.
        let mut left = 2 * MAX_FILE;
        while let Some((size, line)) = next_line(&mut file)? {
            left = left.saturating_sub(size);
            if left == 0 {
                break;
            }
            let Some(line) = line else {
                saved.damaged += 1;
                continue;
            };
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice(&line) {
                Ok(Line::Entry(entry)) => {
                    if let Some(old) = places.get(&entry.id).and_then(|at| saved.entries.get_mut(*at)) {
                        *old = entry;
                    } else {
                        places.insert(entry.id, saved.entries.len());
                        saved.entries.push(entry);
                    }
                }
                Ok(Line::Resume(id)) => saved.resume = id,
                Ok(Line::Chat(_)) => {}
                Err(_) => saved.damaged += 1,
            }
        }
        let extra = saved.entries.len().saturating_sub(MAX_ENTRIES);
        saved.entries.drain(..extra);
        Ok(saved)
    }

    fn list(&self) -> Vec<Summary> {
        let Ok(folder) = fs::read_dir(&self.dir) else { return Vec::new() };
        let mut files: Vec<(u64, PathBuf)> = folder
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == EXTENSION))
            .filter_map(|f| {
                let changed = f.metadata().ok()?.modified().ok()?;
                Some((changed.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()), f.path()))
            })
            .collect();
        files.sort_by(|a, b| b.cmp(a));
        files
            .into_iter()
            .take(MAX_LISTED)
            .filter_map(|(updated, path)| {
                let header = read_header(&mut BufReader::new(File::open(&path).ok()?)).ok()?;
                // Renaming a file by hand must not open another one.
                (path.file_stem()?.to_str()? == header.id).then(|| Summary {
                    id: header.id,
                    title: if header.title.trim().is_empty() {
                        "Untitled chat".into()
                    } else {
                        short_title(&header.title)
                    },
                    updated,
                })
            })
            .collect()
    }
}

fn read_header(file: &mut impl io::BufRead) -> io::Result<Header> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_owned());
    match next_line(file)?.and_then(|(_, line)| line).map(|line| serde_json::from_slice(&line)) {
        Some(Ok(Line::Chat(header))) if header.version == VERSION => Ok(header),
        Some(Ok(Line::Chat(header))) if header.version > VERSION => Err(bad("it was made by a newer bitwerk")),
        _ => Err(bad("the file is damaged")),
    }
}

/// The size of the next line and its content, or no content if it is too
/// long. `None` at the end.
#[allow(clippy::type_complexity, reason = "used in two places")]
fn next_line(file: &mut impl io::BufRead) -> io::Result<Option<(u64, Option<Vec<u8>>)>> {
    let mut line = Vec::new();
    let limit = MAX_LINE as u64;
    let mut size = file.by_ref().take(limit).read_until(b'\n', &mut line)? as u64;
    if size == 0 {
        return Ok(None);
    }
    if size == limit && line.last() != Some(&b'\n') {
        size += file.skip_until(b'\n')? as u64;
        return Ok(Some((size, None)));
    }
    Ok(Some((size, Some(line))))
}

fn json(out: &mut Vec<u8>, line: &Line) -> io::Result<()> {
    serde_json::to_writer(&mut *out, line)?;
    out.push(b'\n');
    Ok(())
}

/// Files and folders that only the user can read.
fn private() -> OpenOptions {
    #[allow(unused_mut, reason = "only changed on Unix")]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

fn create_private(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Writes a file in one go: after a crash it is the old or the new one.
fn write_whole(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        create_private(dir)?;
    }
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    let written = private().write(true).create(true).truncate(true).open(&temporary).and_then(|mut file| {
        file.write_all(content)?;
        file.sync_all()
    });
    written.and_then(|()| fs::rename(&temporary, path)).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Saves a small file at once, while there is no thread to do it.
pub fn save_now(file: &Path, content: &str) {
    if let Err(e) = write_whole(file, content.as_bytes()) {
        tracing::warn!("the chat settings could not be saved: {e}");
    }
}

/// What the user chose for the chat, the same for all workspaces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatSettings {
    /// Id of the chosen AI tool; `None` before the first use.
    pub tool: Option<String>,
    /// The program the user chose for each tool.
    pub programs: std::collections::BTreeMap<String, PathBuf>,
    /// The user knows that circuit data goes to the AI's provider.
    pub notice_seen: bool,
    pub reduce_motion: bool,
}

impl ChatSettings {
    /// Reads a small file; anything unusable gives the defaults.
    pub fn read(file: &Path) -> Self {
        let mut text = String::new();
        File::open(file)
            .and_then(|f| f.take(64 * 1024).read_to_string(&mut text))
            .ok()
            .and_then(|_| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{Conversation, Delivery, Item};
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("bw-chat-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn worker(&self) -> Worker {
            Worker { dir: self.0.clone(), sizes: HashMap::new() }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entries(texts: &[&str]) -> Vec<Entry> {
        let mut chat = Conversation::default();
        for text in texts {
            chat.send((*text).into(), vec![]);
        }
        chat.take_dirty()
    }

    fn lines(entries: &[Entry]) -> Vec<Line> {
        entries.iter().cloned().map(Line::Entry).collect()
    }

    #[test]
    fn later_lines_replace_earlier_ones_and_damage_is_skipped() {
        let folder = Folder::new("damage");
        let header = Header::new("w1", "First", "claude");
        let mut saved = entries(&["one", "two"]);
        folder.worker().write(&header, &lines(&saved)).unwrap();
        // A crash in the middle of a line, then another start of bitwerk.
        let path = folder.worker().file(&header.id).unwrap();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"entry\":{\"id\":7,\"at\":1,\"ki").unwrap();
        let Item::User { delivery, .. } = &mut saved[0].item else { panic!() };
        *delivery = Delivery::Sent;
        let mut worker = folder.worker();
        worker.write(&header, &lines(&saved[..1])).unwrap();
        worker.write(&header, &[Line::Resume(Some("r1".into()))]).unwrap();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&vec![b'x'; 2 * MAX_LINE]).unwrap();
        file.write_all(b"\n\xff\xfe\n{\"entry\":{\"id\":9,\"at\":1,\"item\":{\"kind\":\"later\"}}}\n").unwrap();

        let read = folder.worker().read(&header.id).unwrap();
        assert_eq!((read.entries, read.damaged, read.resume.as_deref()), (saved, 4, Some("r1")));
        assert_eq!(read.header, header);
    }

    #[test]
    fn large_chats_keep_their_newest_messages() {
        let folder = Folder::new("large");
        let header = Header::new("w1", "Large", "claude");
        let text = "x".repeat(8_000);
        let many = entries(&vec![text.as_str(); 700]);
        let mut worker = folder.worker();
        for part in many.chunks(50) {
            worker.write(&header, &lines(part)).unwrap();
        }
        let size = fs::metadata(worker.file(&header.id).unwrap()).unwrap().len();
        assert!(size <= MAX_FILE, "{size}");
        let read = worker.read(&header.id).unwrap();
        assert!(read.entries.len() > 200 && read.entries.len() < 700, "{}", read.entries.len());
        assert_eq!(read.entries.last(), many.last());
    }

    #[test]
    fn chats_are_listed_renamed_and_deleted() {
        let folder = Folder::new("list");
        assert!(folder.worker().list().is_empty(), "no folder yet");
        let store = Store::new(folder.0.clone(), || {}).unwrap();
        let first = Arc::new(Header::new("w1", "Half adder", "claude"));
        let second = Arc::new(Header::new("w1", "", "claude"));
        store.write(&first, entries(&["one"]));
        store.write(&second, entries(&["two"]));
        assert!(store.flush(Duration::from_secs(10)));
        fs::write(folder.0.join("notes.jsonl"), "hello").unwrap();
        fs::copy(folder.0.join(format!("{}.jsonl", first.id)), folder.0.join("copy.jsonl")).unwrap();
        let list = |store: &Store| {
            assert!(store.flush(Duration::from_secs(10)));
            let mut titles = None;
            while let Some(news) = store.news() {
                let News::List(list) = news else { panic!("{news:?}") };
                titles = Some(list.into_iter().map(|s| s.title).collect::<Vec<_>>());
            }
            let mut titles = titles.unwrap();
            titles.sort();
            titles
        };
        store.list();
        assert_eq!(list(&store), ["Half adder", "Untitled chat"]);
        store.rename(&second.id, " Counter\n");
        assert_eq!(list(&store), ["Counter", "Half adder"]);
        store.delete(&first.id);
        assert_eq!(list(&store), ["Counter"]);
        store.open("../../etc/passwd");
        assert!(store.flush(Duration::from_secs(10)));
        assert!(matches!(store.news(), Some(News::Problem(_))));
        store.open(&second.id);
        assert!(store.flush(Duration::from_secs(10)));
        let Some(News::Opened(saved)) = store.news() else { panic!() };
        assert_eq!((saved.header.title.as_str(), saved.entries.len()), ("Counter", 1));
    }

    #[test]
    fn a_newer_file_is_left_alone() {
        let folder = Folder::new("newer");
        let header = Header { version: VERSION + 1, ..Header::new("w1", "Later", "claude") };
        let mut worker = folder.worker();
        worker.write(&header, &[]).unwrap();
        assert!(worker.list().is_empty());
        assert!(worker.read(&header.id).unwrap_err().to_string().contains("newer"));
        assert!(matches!(worker.run(Job::Rename(header.id, "x".into())), Some(News::Problem(_))));
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = Folder::new("private");
        let header = Header::new("w1", "", "claude");
        let mut worker = folder.worker();
        worker.write(&header, &lines(&entries(&["one"]))).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&folder.0), mode(&worker.file(&header.id).unwrap())), (0o700, 0o600));
    }

    #[test]
    fn settings_survive_unknown_content() {
        let folder = Folder::new("settings");
        let file = folder.0.join("chat.json");
        assert_eq!(ChatSettings::read(&file), ChatSettings::default());
        let settings = ChatSettings { tool: Some("claude".into()), notice_seen: true, ..ChatSettings::default() };
        write_whole(&file, settings.to_json().as_bytes()).unwrap();
        assert_eq!(ChatSettings::read(&file), settings);
        fs::write(&file, r#"{"notice_seen":true,"later":1}"#).unwrap();
        assert!(ChatSettings::read(&file).notice_seen);
        fs::write(&file, "{").unwrap();
        assert_eq!(ChatSettings::read(&file), ChatSettings::default());
    }
}
