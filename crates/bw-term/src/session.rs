//! One terminal: the program, its screen and the threads between them.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::Rgb;
use crossbeam_channel::{Sender, TrySendError};

use crate::keys::{Key, Modifiers, encode_key, encode_paste};
use crate::screen::{self, Color, Snapshot};

/// Time a program gets to end by itself after being asked to.
pub const KILL_AFTER: Duration = Duration::from_secs(3);

/// Why a [`Wake`] was called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// The screen changed. Sent at most about 60 times a second.
    Output,
    /// The program ended.
    Exited,
}

/// Called from a terminal thread when something happened. It must return
/// quickly and must not call the terminal.
pub type Wake = Arc<dyn Fn(Signal) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Size {
    /// Sizes that programs and the screen can handle.
    fn clamped(self) -> Self {
        Self { cols: self.cols.clamp(10, 1000), rows: self.rows.clamp(2, 500) }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows.into()
    }
    fn screen_lines(&self) -> usize {
        self.rows.into()
    }
    fn columns(&self) -> usize {
        self.cols.into()
    }
}

/// What to run. Nothing is taken from bitwerk's own environment.
#[derive(Debug, Clone)]
pub struct SpawnOptions {
    /// Full path of the program.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// The complete environment.
    pub env: Vec<(OsString, OsString)>,
    /// Must exist.
    pub cwd: PathBuf,
    pub size: Size,
    /// Lines kept after they leave the screen.
    pub scrollback: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum TermError {
    #[error("terminals are not supported on this system yet")]
    Unsupported,
    #[error("cannot start {program}: {reason}")]
    Spawn { program: String, reason: String },
    #[error("the folder {0} does not exist")]
    NoFolder(String),
    #[error("the program is not reading its input")]
    InputFull,
    #[error("the terminal is closed")]
    Closed,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// How the program ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub code: u32,
    /// Name of the signal that ended it, if any.
    pub signal: Option<String>,
}

/// A running terminal. Dropping it closes it without waiting; see
/// [`finish_closing`].
pub struct Terminal {
    shared: Arc<Shared>,
    pid: Option<u32>,
}

/// What the threads and the callers share.
pub(crate) struct Shared {
    pub(crate) term: FairMutex<Term<Listener>>,
    /// Changes with the screen.
    generation: AtomicU64,
    /// The last picture and its generation.
    cache: Mutex<Option<(u64, Arc<Snapshot>)>>,
    pub(crate) status: Mutex<Status>,
    /// Signalled when `status` gets an exit or is closed.
    pub(crate) changed: Condvar,
    input: Sender<Vec<u8>>,
    /// Tells the owner thread to look at `status`.
    poke: Sender<()>,
}

#[derive(Default)]
pub(crate) struct Status {
    pub(crate) exit: Option<Exit>,
    /// New size that the owner has not applied yet.
    pub(crate) resize: Option<Size>,
    pub(crate) close: bool,
    /// Everything ended; no thread will touch the program again.
    pub(crate) closed: bool,
}

/// A poisoned lock means that a thread panicked, which ends the application
/// in release builds; the data is still the best there is.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Terminals that were told to close and have not finished.
struct Closing(usize);

static CLOSING: Mutex<Closing> = Mutex::new(Closing(0));
static CLOSING_CHANGED: Condvar = Condvar::new();

/// Waits until every terminal told to close, or dropped, has ended its
/// programs. Call it before the application exits, after dropping the
/// terminals: [`KILL_AFTER`] plus two seconds is always enough. Returns
/// false when the time ran out.
pub fn finish_closing(limit: Duration) -> bool {
    let guard = lock(&CLOSING);
    let (guard, _) = CLOSING_CHANGED
        .wait_timeout_while(guard, limit, |closing| closing.0 > 0)
        .unwrap_or_else(PoisonError::into_inner);
    guard.0 == 0
}

/// Answers the questions that programs ask the terminal.
#[derive(Clone)]
pub(crate) struct Listener {
    pub(crate) input: Sender<Vec<u8>>,
    pub(crate) size: Arc<Mutex<Size>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let answer = match event {
            Event::PtyWrite(text) => text,
            Event::ColorRequest(index, format) => {
                // 256 to 258 ask for the text, background and cursor colors.
                let color = match u8::try_from(index) {
                    Ok(i) => Color::Indexed(i),
                    Err(_) if index == 257 => Color::Background,
                    Err(_) => Color::Foreground,
                };
                let [r, g, b] = color.rgb([0xd8; 3], [0x1e; 3]);
                format(Rgb { r, g, b })
            }
            Event::TextAreaSizeRequest(format) => {
                let size = *lock(&self.size);
                format(WindowSize { num_lines: size.rows, num_cols: size.cols, cell_width: 8, cell_height: 16 })
            }
            // Includes both clipboard events: programs must not reach it.
            _ => return,
        };
        // Called with the screen locked, so it must not wait.
        let _ = self.input.try_send(answer.into_bytes());
    }
}

impl Shared {
    pub(crate) fn screen_changed(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn close(&self) {
        let mut status = lock(&self.status);
        if status.close || status.closed {
            return;
        }
        status.close = true;
        lock(&CLOSING).0 += 1;
        drop(status);
        let _ = self.poke.try_send(());
    }

    /// Called once, when the owner thread ends.
    #[cfg(unix)]
    pub(crate) fn finished(&self) {
        let mut status = lock(&self.status);
        status.closed = true;
        if status.close {
            let mut closing = lock(&CLOSING);
            closing.0 = closing.0.saturating_sub(1);
            CLOSING_CHANGED.notify_all();
        }
        self.changed.notify_all();
    }
}

impl Terminal {
    /// Starts a program. `wake` is called from the terminal's threads.
    ///
    /// # Errors
    /// When the program or the threads cannot be started.
    pub fn spawn(options: &SpawnOptions, wake: Wake) -> Result<Self, TermError> {
        if !options.cwd.is_dir() {
            return Err(TermError::NoFolder(options.cwd.display().to_string()));
        }
        let (shared, pid) = run::start(options, options.size.clamped(), wake)?;
        Ok(Self { shared, pid })
    }

    /// Process id of the program.
    #[must_use]
    pub const fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Sends bytes to the program. Never waits.
    ///
    /// # Errors
    /// When the program ended, or does not read and the queue is full.
    pub fn write(&self, bytes: Vec<u8>) -> Result<(), TermError> {
        if lock(&self.shared.status).exit.is_some() {
            return Err(TermError::Closed);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        self.shared.input.try_send(bytes).map_err(|e| match e {
            TrySendError::Full(_) => TermError::InputFull,
            TrySendError::Disconnected(_) => TermError::Closed,
        })
    }

    /// Sends one key. Keys without a terminal code are ignored.
    ///
    /// # Errors
    /// As [`Self::write`].
    pub fn key(&self, key: Key, mods: Modifiers) -> Result<(), TermError> {
        let app_cursor = self.mode().contains(TermMode::APP_CURSOR);
        encode_key(key, mods, app_cursor).map_or(Ok(()), |bytes| self.write(bytes))
    }

    /// Sends pasted text without its control characters.
    ///
    /// # Errors
    /// As [`Self::write`].
    pub fn paste(&self, text: &str) -> Result<(), TermError> {
        self.write(encode_paste(text, self.mode().contains(TermMode::BRACKETED_PASTE)))
    }

    fn mode(&self) -> TermMode {
        *self.shared.term.lock().mode()
    }

    pub fn resize(&self, size: Size) {
        lock(&self.shared.status).resize = Some(size.clamped());
        let _ = self.shared.poke.try_send(());
    }

    /// Scrolls the view: positive goes back in time. The next key does not
    /// scroll down by itself; use [`Self::scroll_to_bottom`].
    pub fn scroll(&self, lines: i32) {
        self.shared.term.lock().scroll_display(Scroll::Delta(lines));
        self.shared.screen_changed();
    }

    pub fn scroll_to_bottom(&self) {
        self.shared.term.lock().scroll_display(Scroll::Bottom);
        self.shared.screen_changed();
    }

    /// Changes whenever the screen does.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// The screen as rows of styled text. Cheap to call on every frame: it
    /// is only rebuilt after a change.
    #[must_use]
    pub fn snapshot(&self) -> Arc<Snapshot> {
        // Read first: a change in between only causes one more rebuild.
        let generation = self.generation();
        let mut cache = lock(&self.shared.cache);
        if let Some((at, shot)) = cache.as_ref()
            && *at == generation
        {
            return Arc::clone(shot);
        }
        let shot = Arc::new(Snapshot::take(&self.shared.term.lock()));
        *cache = Some((generation, Arc::clone(&shot)));
        shot
    }

    /// The text on the screen, whatever the view is scrolled to: one line for
    /// each screen line, without the empty ones at the end.
    #[must_use]
    pub fn text(&self) -> String {
        screen::text(&self.shared.term.lock())
    }

    /// `None` while the program runs.
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        lock(&self.shared.status).exit.clone()
    }

    /// Asks the program to end and returns at once. After [`KILL_AFTER`] it
    /// is forced, together with everything it started.
    pub fn close(&self) {
        self.shared.close();
    }

    /// Waits for a closed terminal to finish. Returns false when the time
    /// ran out.
    #[must_use]
    pub fn wait_closed(&self, limit: Duration) -> bool {
        self.wait(limit, |status| status.closed)
    }

    /// Waits for the program to end by itself.
    #[must_use]
    pub fn wait_exit(&self, limit: Duration) -> Option<Exit> {
        self.wait(limit, |status| status.exit.is_some() || status.closed);
        self.exit()
    }

    fn wait(&self, limit: Duration, done: impl Fn(&Status) -> bool) -> bool {
        let guard = lock(&self.shared.status);
        let (guard, _) = self
            .shared
            .changed
            .wait_timeout_while(guard, limit, |status| !done(status))
            .unwrap_or_else(PoisonError::into_inner);
        done(&guard)
    }
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal").field("pid", &self.pid).finish_non_exhaustive()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(not(unix))]
mod run {
    use super::{Arc, Shared, Size, SpawnOptions, TermError, Wake};

    pub fn start(_: &SpawnOptions, _: Size, _: Wake) -> Result<(Arc<Shared>, Option<u32>), TermError> {
        Err(TermError::Unsupported)
    }
}

#[cfg(unix)]
mod run {
    use std::io::{Read, Write};
    use std::thread;
    use std::time::Instant;

    use alacritty_terminal::term::{Config, Osc52};
    use alacritty_terminal::vte::ansi::Processor;
    use crossbeam_channel::{Receiver, Sender, bounded, select};
    use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
    use rustix::process::Signal as Kill;

    use super::{
        Arc, AtomicU64, Condvar, Duration, Exit, FairMutex, KILL_AFTER, Listener, Mutex, Shared, Signal, Size,
        SpawnOptions, Status, Term, TermError, Wake, lock,
    };
    use crate::processes::{self, Tree};

    const READ_SIZE: usize = 64 * 1024;
    /// Pieces of input waiting for a program that does not read.
    const INPUT_QUEUE: usize = 256;
    /// Blocks of output waiting to be parsed.
    const OUTPUT_QUEUE: usize = 8;
    /// Shortest time between two wakes for output.
    const WAKE_INTERVAL: Duration = Duration::from_millis(16);
    /// How often to look whether the program ended, when nothing else
    /// happens. Normally the end of its output tells first.
    const IDLE_TICK: Duration = Duration::from_millis(250);
    const BUSY_TICK: Duration = Duration::from_millis(20);
    /// How often to record the programs started by an active program.
    const RECORD_INTERVAL: Duration = Duration::from_secs(10);
    const CLOSING_RECORD_INTERVAL: Duration = Duration::from_millis(250);
    /// Time that left-over processes get before they are forced.
    const LEFTOVER_GRACE: Duration = Duration::from_millis(500);
    /// After this, give up on processes that cannot even be forced.
    const LEFTOVER_LIMIT: Duration = Duration::from_millis(1500);
    const LEFTOVER_CHECK: Duration = Duration::from_millis(50);

    impl Size {
        const fn pty(self) -> PtySize {
            PtySize { rows: self.rows, cols: self.cols, pixel_width: 0, pixel_height: 0 }
        }
    }

    pub fn start(options: &SpawnOptions, size: Size, wake: Wake) -> Result<(Arc<Shared>, Option<u32>), TermError> {
        let failed = |e: &dyn std::fmt::Display| TermError::Spawn {
            program: options.program.display().to_string(),
            reason: e.to_string(),
        };
        let pair = native_pty_system().openpty(size.pty()).map_err(|e| failed(&e))?;
        let mut command = CommandBuilder::new(&options.program);
        command.args(&options.args);
        command.env_clear();
        for (name, value) in &options.env {
            command.env(name, value);
        }
        command.cwd(&options.cwd);
        let reader = pair.master.try_clone_reader().map_err(|e| failed(&e))?;
        let writer = pair.master.take_writer().map_err(|e| failed(&e))?;

        let (input, input_rx) = bounded(INPUT_QUEUE);
        let (poke, poke_rx) = bounded(1);
        let (output, output_rx) = bounded(OUTPUT_QUEUE);
        let shared_size = Arc::new(Mutex::new(size));
        let config = Config { scrolling_history: options.scrollback, osc52: Osc52::Disabled, ..Config::default() };
        let listener = Listener { input: input.clone(), size: Arc::clone(&shared_size) };
        let shared = Arc::new(Shared {
            term: FairMutex::new(Term::new(config, &size, listener)),
            generation: AtomicU64::new(1),
            cache: Mutex::new(None),
            status: Mutex::new(Status::default()),
            changed: Condvar::new(),
            input,
            poke,
        });

        // The helper threads first: if one cannot start, no program runs yet.
        let name = |name: &str| thread::Builder::new().name(name.into());
        name("term-read").spawn(move || read(reader, &output))?;
        name("term-write").spawn(move || write(writer, &input_rx))?;
        let child = pair.slave.spawn_command(command).map_err(|e| failed(&e))?;
        // Otherwise the reader never sees the end of the output.
        drop(pair.slave);
        let pid = child.process_id();
        let root = pid.and_then(|pid| i32::try_from(pid).ok()).unwrap_or(0);
        let now = Instant::now();
        let owner = Owner {
            tree: Tree::new(root, pair.master.tty_name().as_deref()),
            shared: Arc::clone(&shared),
            size: shared_size,
            master: pair.master,
            child,
            root,
            parser: Processor::new(),
            wake,
            last_wake: now.checked_sub(WAKE_INTERVAL).unwrap_or(now),
            wake_pending: false,
            exited: false,
            recorded: now,
            active: true,
            phase: Phase::Running,
        };
        if let Err(e) = name("term-owner").spawn(move || owner.run(output_rx, &poke_rx)) {
            // The closure, and with it the terminal, is gone: the program
            // receives a hangup.
            processes::send(root, Kill::KILL);
            return Err(e.into());
        }
        Ok((shared, pid))
    }

    fn read(mut reader: Box<dyn Read + Send>, output: &Sender<Vec<u8>>) {
        let mut buffer = vec![0; READ_SIZE];
        while let Ok(n) = reader.read(&mut buffer) {
            let Some(bytes) = buffer.get(..n).filter(|b| !b.is_empty()) else { return };
            if output.send(bytes.to_vec()).is_err() {
                return;
            }
        }
    }

    fn write(mut writer: Box<dyn Write + Send>, input: &Receiver<Vec<u8>>) {
        while let Ok(bytes) = input.recv() {
            // An empty piece is the end: the screen holds a sender too, so
            // the queue never disconnects by itself.
            if bytes.is_empty() || writer.write_all(&bytes).and_then(|()| writer.flush()).is_err() {
                return;
            }
        }
    }

    enum Phase {
        Running,
        /// Asked to end, at this time.
        Asked(Instant),
        /// The program ended; what it left behind was asked to end too.
        Leftovers(Instant),
        Ended,
    }

    struct Owner {
        shared: Arc<Shared>,
        size: Arc<Mutex<Size>>,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
        root: i32,
        tree: Tree,
        parser: Processor,
        wake: Wake,
        last_wake: Instant,
        wake_pending: bool,
        exited: bool,
        /// Last time that `tree` was updated, and output since then.
        recorded: Instant,
        active: bool,
        phase: Phase,
    }

    impl Owner {
        fn run(mut self, mut output: Receiver<Vec<u8>>, poke: &Receiver<()>) {
            let mut ended = false;
            loop {
                select! {
                    recv(output) -> bytes => if let Ok(bytes) = bytes {
                        self.parser.advance(&mut *self.shared.term.lock(), &bytes);
                        self.active = true;
                        self.screen_changed();
                    } else {
                        output = crossbeam_channel::never();
                        ended = true;
                    },
                    recv(poke) -> _ => {}
                    default(self.tick(ended)) => {}
                }
                self.finish_synchronized_update();
                let (resize, close) = {
                    let mut status = lock(&self.shared.status);
                    (status.resize.take(), status.close)
                };
                if let Some(size) = resize {
                    self.resize(size);
                }
                self.check_exit();
                if self.advance(close) {
                    break;
                }
                if self.wake_pending && self.last_wake.elapsed() >= WAKE_INTERVAL {
                    self.wake_pending = false;
                    self.last_wake = Instant::now();
                    (self.wake)(Signal::Output);
                }
            }
            // Ends the writer, unless it is stuck; then the end of the
            // program already makes its write fail.
            let _ = self.shared.input.try_send(Vec::new());
            self.shared.finished();
        }

        fn tick(&self, ended: bool) -> Duration {
            let mut tick = match self.phase {
                Phase::Running if ended && !self.exited => BUSY_TICK,
                Phase::Running => IDLE_TICK,
                // Closing pokes this thread.
                Phase::Ended => Duration::from_mins(1),
                Phase::Asked(_) | Phase::Leftovers(_) => BUSY_TICK,
            };
            if self.wake_pending {
                tick = tick.min(WAKE_INTERVAL.saturating_sub(self.last_wake.elapsed()));
            }
            if let Some(at) = self.parser.sync_timeout().sync_timeout() {
                tick = tick.min(at.saturating_duration_since(Instant::now()));
            }
            tick
        }

        /// A program can hold its output back to show it at once. If it
        /// never finishes, show it after the usual time limit.
        fn finish_synchronized_update(&mut self) {
            if self.parser.sync_timeout().sync_timeout().is_some_and(|at| at <= Instant::now()) {
                self.parser.stop_sync(&mut *self.shared.term.lock());
                self.screen_changed();
            }
        }

        fn screen_changed(&mut self) {
            self.shared.screen_changed();
            self.wake_pending = true;
        }

        fn resize(&mut self, size: Size) {
            if *lock(&self.size) == size {
                return;
            }
            *lock(&self.size) = size;
            self.shared.term.lock().resize(size);
            // Fails only when the program is gone.
            let _ = self.master.resize(size.pty());
            self.screen_changed();
        }

        fn check_exit(&mut self) {
            if self.exited {
                return;
            }
            let exit = match self.child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => Exit { code: status.exit_code(), signal: status.signal().map(str::to_owned) },
                // Someone else collected it: it is gone all the same.
                Err(_) => Exit { code: 1, signal: None },
            };
            self.exited = true;
            lock(&self.shared.status).exit = Some(exit);
            self.shared.changed.notify_all();
            (self.wake)(Signal::Exited);
        }

        fn record(&mut self) {
            self.tree.record(!self.exited);
            self.recorded = Instant::now();
            self.active = false;
        }

        /// Ends what the program left behind.
        fn end_leftovers(&mut self) {
            self.record();
            self.phase = match self.tree.signal(Kill::TERM) {
                0 => Phase::Ended,
                _ => Phase::Leftovers(Instant::now()),
            };
        }

        /// Moves the closing forward; true when nothing is left to do.
        fn advance(&mut self, close: bool) -> bool {
            match self.phase {
                Phase::Running | Phase::Asked(_) if self.exited => {
                    self.end_leftovers();
                }
                Phase::Running if close => {
                    self.record();
                    processes::send(self.root, Kill::TERM);
                    self.phase = Phase::Asked(Instant::now());
                }
                Phase::Running => {
                    if self.active && self.recorded.elapsed() >= RECORD_INTERVAL {
                        self.record();
                    }
                }
                Phase::Asked(since) => {
                    if self.recorded.elapsed() >= CLOSING_RECORD_INTERVAL {
                        self.record();
                    }
                    if since.elapsed() >= KILL_AFTER {
                        // Not collected yet, so the id is still its own.
                        processes::send(self.root, Kill::KILL);
                    }
                }
                Phase::Leftovers(since) => {
                    if self.recorded.elapsed() >= LEFTOVER_CHECK {
                        self.recorded = Instant::now();
                        let waited = since.elapsed();
                        let left =
                            if waited < LEFTOVER_GRACE { self.tree.running() } else { self.tree.signal(Kill::KILL) };
                        if left == 0 || waited >= LEFTOVER_LIMIT {
                            self.phase = Phase::Ended;
                        }
                    }
                }
                Phase::Ended => {}
            }
            // Stays until closed, so that the last screen can be read.
            close && matches!(self.phase, Phase::Ended)
        }
    }
}
