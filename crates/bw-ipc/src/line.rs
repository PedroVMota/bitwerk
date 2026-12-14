//! Reading and writing one line, with a size limit and a deadline.
//!
//! Each system call waits at most [`SLICE`], so a slow or silent peer never
//! holds a thread past its deadline or past the shutdown of the server.

use std::io::{self, ErrorKind, Read as _, Write as _};
use std::time::{Duration, Instant};

use crate::system::{self, Stream};

/// Longest time between two looks at the deadline.
pub const SLICE: Duration = Duration::from_millis(100);
const CHUNK: usize = 16 * 1024;

#[derive(Debug)]
pub enum LineError {
    /// The deadline passed.
    Slow,
    TooLong,
    /// `stop` returned true.
    Stopped,
    Io(io::Error),
}

/// Reads up to a line feed or the end of the data, whichever comes first.
/// Also says whether the line feed was there.
pub fn read(
    stream: &Stream,
    max: usize,
    deadline: Instant,
    stop: impl Fn() -> bool,
) -> Result<(Vec<u8>, bool), LineError> {
    system::limit_waits(stream, SLICE).map_err(LineError::Io)?;
    let mut line = Vec::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        match (&mut &*stream).read(&mut chunk) {
            Ok(0) => return Ok((line, false)),
            Ok(n) => {
                let got = chunk.get(..n).unwrap_or_default();
                let end = got.iter().position(|b| *b == b'\n');
                line.extend_from_slice(got.get(..end.unwrap_or(n)).unwrap_or_default());
                if line.len() > max {
                    return Err(LineError::TooLong);
                }
                if end.is_some() {
                    return Ok((line, true));
                }
            }
            Err(e) if is_wait(&e) => {}
            Err(e) => return Err(LineError::Io(e)),
        }
        check(deadline, &stop)?;
    }
}

/// Writes `line` and a line feed.
pub fn write(stream: &Stream, line: &str, deadline: Instant, stop: impl Fn() -> bool) -> Result<(), LineError> {
    system::limit_waits(stream, SLICE).map_err(LineError::Io)?;
    let bytes = [line.as_bytes(), b"\n"].concat();
    let mut rest = bytes.as_slice();
    while !rest.is_empty() {
        match (&mut &*stream).write(rest) {
            Ok(0) => return Err(LineError::Io(ErrorKind::WriteZero.into())),
            Ok(n) => {
                rest = rest.get(n..).unwrap_or_default();
                // A finished write counts, even at the last moment.
                if rest.is_empty() {
                    break;
                }
            }
            Err(e) if is_wait(&e) => {}
            Err(e) => return Err(LineError::Io(e)),
        }
        check(deadline, &stop)?;
    }
    Ok(())
}

fn check(deadline: Instant, stop: &impl Fn() -> bool) -> Result<(), LineError> {
    if stop() {
        Err(LineError::Stopped)
    } else if Instant::now() >= deadline {
        Err(LineError::Slow)
    } else {
        Ok(())
    }
}

fn is_wait(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}
