//! Unix sockets in a private directory.

use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use interprocess::ConnectWaitMode;
use interprocess::local_socket::traits::{Listener as _, Stream as _, StreamCommon as _};
use interprocess::local_socket::{ConnectOptions, GenericFilePath, ListenerNonblockingMode, ListenerOptions, ToFsName};
use interprocess::os::unix::uds_local_socket as uds;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::process::{Pid, geteuid, test_kill_process};

pub type Stream = uds::Stream;

/// Longest socket path in bytes: macOS allows 103, Linux 107.
const MAX_PATH: usize = 103;
/// Longest wait when looking whether a socket is in use.
const PROBE: Duration = Duration::from_millis(500);
/// Servers that one process may run.
const MAX_SERVERS: usize = 16;

/// Directories where bitwerk may put its socket, best first.
pub fn socket_dirs() -> Vec<PathBuf> {
    let name = format!("bitwerk-{}", geteuid().as_raw());
    let runtime = if cfg!(target_os = "macos") { None } else { std::env::var_os("XDG_RUNTIME_DIR") };
    let mut dirs = Vec::new();
    for base in [runtime.map(PathBuf::from), Some(std::env::temp_dir()), Some("/tmp".into())].into_iter().flatten() {
        let dir = base.join(&name);
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Is `dir` a real directory that only we can use?
fn check_private(dir: &Path) -> io::Result<()> {
    let found = fs::symlink_metadata(dir)?;
    let refuse = |why| Err(io::Error::new(ErrorKind::PermissionDenied, why));
    if !found.is_dir() {
        return refuse("the socket directory is a link or a file");
    }
    if found.uid() != geteuid().as_raw() {
        return refuse("the socket directory belongs to another user");
    }
    if found.mode() & 0o077 != 0 {
        return refuse("other users can open the socket directory");
    }
    Ok(())
}

fn make_private(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    check_private(dir)
}

/// Ends [`Listener::accept`] when dropped.
pub struct Stopper(#[expect(dead_code, reason = "only its drop matters")] UnixStream);

/// A bound socket; dropping it removes the file.
pub struct Listener {
    socket: uds::Listener,
    path: PathBuf,
    /// Device and inode, to remove only our own file.
    file: (u64, u64),
    stopped: UnixStream,
}

/// Binds a socket named after this process in `dir`.
pub fn listen(dir: &Path) -> io::Result<(Listener, Stopper)> {
    make_private(dir)?;
    remove_leftovers(dir);
    let pid = std::process::id();
    for n in 1..=MAX_SERVERS {
        let path = dir.join(if n == 1 { format!("{pid}.sock") } else { format!("{pid}-{n}.sock") });
        if fs::symlink_metadata(&path).is_ok() {
            // Left by an earlier process with our number, unless this
            // process runs another server.
            if !is_refused(&path) {
                continue;
            }
            fs::remove_file(&path)?;
        }
        return bind(path);
    }
    Err(io::Error::new(ErrorKind::AddrInUse, "too many servers in this process"))
}

fn bind(path: PathBuf) -> io::Result<(Listener, Stopper)> {
    if path.as_os_str().as_bytes().len() > MAX_PATH {
        return Err(io::Error::new(ErrorKind::InvalidFilename, "the path of the socket is too long"));
    }
    let socket: uds::Listener = ListenerOptions::new()
        .name(path.as_path().to_fs_name::<GenericFilePath>()?)
        .nonblocking(ListenerNonblockingMode::Accept)
        .reclaim_name(false)
        .create_sync_as()?;
    // The directory is already private, so there is no moment when others
    // can connect.
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    let found = fs::symlink_metadata(&path)?;
    let (ours, theirs) = UnixStream::pair()?;
    Ok((Listener { socket, path, file: (found.dev(), found.ino()), stopped: ours }, Stopper(theirs)))
}

impl Listener {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Waits for a client. None: the [`Stopper`] was dropped.
    pub fn accept(&self) -> io::Result<Option<Stream>> {
        loop {
            let mut ready = [PollFd::new(&self.socket, PollFlags::IN), PollFd::new(&self.stopped, PollFlags::IN)];
            match poll(&mut ready, None) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            if ready.last().is_some_and(|stopped| !stopped.revents().is_empty()) {
                return Ok(None);
            }
            match self.socket.accept() {
                Ok(stream) => {
                    // macOS passes the mode of the listener on.
                    stream.set_nonblocking(false)?;
                    return Ok(Some(stream));
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|found| (found.dev(), found.ino()) == self.file) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn connect(path: &Path, limit: Duration) -> io::Result<Stream> {
    ConnectOptions::new()
        .name(path.to_fs_name::<GenericFilePath>()?)
        .wait_mode(ConnectWaitMode::Timeout(limit))
        .connect_sync_as()
}

/// Does the other end run as our user?
pub fn peer_is_us(stream: &Stream) -> bool {
    stream.peer_creds().ok().and_then(|peer| peer.euid()) == Some(geteuid().as_raw())
}

/// Did the other end close completely? A client that only finished sending
/// (`nc` at the end of its input) still waits for the reply.
pub fn peer_left(stream: &Stream) -> bool {
    // With POLLIN, macOS would also report the second case as HUP.
    let mut fds = [PollFd::new(stream, PollFlags::OUT)];
    let now = rustix::event::Timespec { tv_sec: 0, tv_nsec: 0 };
    poll(&mut fds, Some(&now)).is_ok()
        && fds.iter().any(|fd| fd.revents().intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL))
}

/// Makes single reads and writes end after `limit`.
pub fn limit_waits(stream: &Stream, limit: Duration) -> io::Result<()> {
    let result = stream.set_recv_timeout(Some(limit)).and_then(|()| stream.set_send_timeout(Some(limit)));
    // macOS refuses this once the other end closed. Nothing waits then, and
    // what it sent can still be read.
    if result.is_err() && peer_left(stream) { Ok(()) } else { result }
}

/// Nobody listens: the file was left by a process that crashed.
fn is_refused(path: &Path) -> bool {
    connect(path, PROBE).is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused)
}

fn sockets(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_socket()))
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "sock"))
        .collect()
}

/// Sockets in `dir` that answer. Empty when the directory is not private.
pub fn live_sockets(dir: &Path) -> Vec<PathBuf> {
    if check_private(dir).is_err() {
        return Vec::new();
    }
    let mut found = sockets(dir);
    found.retain(|path| connect(path, PROBE).is_ok_and(|stream| peer_is_us(&stream)));
    found.sort();
    found
}

/// Removes sockets whose process ended without cleaning up.
fn remove_leftovers(dir: &Path) {
    for path in sockets(dir) {
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let pid = name.split('-').next().and_then(|pid| pid.parse().ok()).and_then(Pid::from_raw);
        // A busy server can also refuse on macOS, so the process must be gone.
        let ended = pid.is_some_and(|pid| test_kill_process(pid) == Err(rustix::io::Errno::SRCH));
        if ended && is_refused(&path) {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bwu-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_directory_must_be_private() {
        let dir = temp("priv");
        make_private(&dir).unwrap();
        make_private(&dir).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);

        let link = temp("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(make_private(&link).is_err());
        assert!(listen(&link).is_err());
        fs::remove_file(&link).unwrap();

        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        assert!(make_private(&dir).is_err());
        assert!(live_sockets(&dir).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn leftovers_go_and_live_sockets_stay() {
        let dir = temp("left");
        let pid = std::process::id();
        make_private(&dir).unwrap();
        // Dropping a std listener leaves its file, like a crash does.
        let leave = |name: &str| drop(std::os::unix::net::UnixListener::bind(dir.join(name)).unwrap());
        leave(&format!("{pid}.sock"));
        leave("999999998.sock");
        leave("other.sock");
        fs::write(dir.join("999999997.sock"), "not a socket").unwrap();

        let (first, _stop) = listen(&dir).unwrap();
        assert_eq!(first.path(), dir.join(format!("{pid}.sock")));
        assert_eq!(fs::metadata(first.path()).unwrap().mode() & 0o777, 0o600);
        assert!(!dir.join("999999998.sock").exists());
        assert!(dir.join("other.sock").exists() && dir.join("999999997.sock").exists());

        // A second server does not take the place of the first.
        let (second, _stop) = listen(&dir).unwrap();
        assert_ne!(first.path(), second.path());
        assert_eq!(live_sockets(&dir).len(), 2);

        // A file that is no longer ours stays.
        let path = second.path().to_owned();
        fs::remove_file(&path).unwrap();
        fs::write(&path, "new").unwrap();
        drop((first, second));
        assert!(path.exists());
        assert!(!dir.join(format!("{pid}.sock")).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_path_that_does_not_fit_is_refused() {
        let dir = temp(&"x".repeat(90));
        assert!(listen(&dir).is_err_and(|e| e.kind() == ErrorKind::InvalidFilename));
        fs::remove_dir_all(&dir).unwrap();
    }
}
