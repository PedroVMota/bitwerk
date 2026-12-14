//! Systems without an implementation yet: everything compiles and refuses.
//! On Windows this becomes a named pipe with the same functions.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type Stream = interprocess::local_socket::Stream;

pub struct Stopper;

/// There is never one.
pub enum Listener {}

impl Listener {
    pub fn path(&self) -> &Path {
        match *self {}
    }

    pub fn accept(&self) -> io::Result<Option<Stream>> {
        match *self {}
    }
}

pub fn socket_dirs() -> Vec<PathBuf> {
    Vec::new()
}

pub fn listen(_dir: &Path) -> io::Result<(Listener, Stopper)> {
    Err(unsupported())
}

pub fn connect(_path: &Path, _limit: Duration) -> io::Result<Stream> {
    Err(unsupported())
}

pub fn peer_is_us(_stream: &Stream) -> bool {
    false
}

pub fn peer_left(_stream: &Stream) -> bool {
    true
}

pub fn limit_waits(_stream: &Stream, _limit: Duration) -> io::Result<()> {
    Err(unsupported())
}

pub fn live_sockets(_dir: &Path) -> Vec<PathBuf> {
    Vec::new()
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "not available on this system yet")
}
