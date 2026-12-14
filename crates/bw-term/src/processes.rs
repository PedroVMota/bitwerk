//! The processes started by a terminal's program, so that none is left
//! behind. Background commands often have no terminal and lose their parent
//! when the program ends, so the tree is recorded while it is complete.

use std::process::{Command, Stdio};

use rustix::process::{Pid, Signal, kill_process};

/// One line of the process table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    process: Process,
    parent: i32,
    tty: String,
}

/// A process id can be used again by another program; together with the start
/// time it names one process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    pid: i32,
    started: String,
}

/// The program of a terminal and everything it started, as far as seen.
#[derive(Debug)]
pub struct Tree {
    root: i32,
    /// Terminal name as `ps` prints it. Only processes started from ours can
    /// have it, as long as we keep the terminal open.
    tty: Option<String>,
    known: Vec<Process>,
}

impl Tree {
    pub fn new(root: i32, tty: Option<&std::path::Path>) -> Self {
        let tty = tty.and_then(|t| t.strip_prefix("/dev").ok()).and_then(std::path::Path::to_str).map(str::to_owned);
        Self { root, tty, known: Vec::new() }
    }

    /// Records what the program started since the last call. `root_alive`
    /// must be false once the program was reaped: its id may be reused.
    pub fn record(&mut self, root_alive: bool) {
        self.record_from(&table(), root_alive);
    }

    fn record_from(&mut self, table: &[Entry], root_alive: bool) {
        let mut found: Vec<&Entry> = table
            .iter()
            .filter(|e| {
                (root_alive && e.process.pid == self.root)
                    || self.tty.as_ref() == Some(&e.tty)
                    || self.known.contains(&e.process)
            })
            .collect();
        // Children of what was found, then their children, and so on.
        let mut next = 0;
        while let Some(parent) = found.get(next).map(|e| e.process.pid) {
            for entry in table {
                if entry.parent == parent && !found.iter().any(|f| f.process == entry.process) {
                    found.push(entry);
                }
            }
            next += 1;
        }
        for entry in found {
            let pid = entry.process.pid;
            // The program itself is handled by its owner.
            if pid > 1 && pid != self.root && !self.known.contains(&entry.process) {
                self.known.push(entry.process.clone());
            }
        }
    }

    /// Signals every recorded process that still runs; returns how many.
    pub fn signal(&self, signal: Signal) -> usize {
        if self.known.is_empty() {
            return 0;
        }
        let alive = self.alive(&table());
        for pid in &alive {
            send(*pid, signal);
        }
        alive.len()
    }

    /// How many recorded processes still run.
    pub fn running(&self) -> usize {
        if self.known.is_empty() { 0 } else { self.alive(&table()).len() }
    }

    /// Recorded processes that still run and are still the same ones.
    fn alive(&self, table: &[Entry]) -> Vec<i32> {
        table.iter().filter(|e| self.known.contains(&e.process)).map(|e| e.process.pid).collect()
    }
}

/// Sends a signal to one process. A process that is already gone is fine.
pub fn send(pid: i32, signal: Signal) {
    if pid > 1
        && let Some(pid) = Pid::from_raw(pid)
    {
        let _ = kill_process(pid, signal);
    }
}

/// Every running process. Empty when `ps` fails: then only the program
/// itself can be ended.
fn table() -> Vec<Entry> {
    Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,tty=,stat=,lstart="])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| parse(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

fn parse(table: &str) -> Vec<Entry> {
    table
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let parent = words.next()?.parse().ok()?;
            let tty = words.next()?.to_owned();
            // A process that ended but was not collected yet runs no more.
            if words.next()?.starts_with('Z') {
                return None;
            }
            let started = words.collect::<Vec<_>>().join(" ");
            Some(Entry { process: Process { pid, started }, parent, tty })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
    1     0 ??       Ss   Mon Dec  7 05:08:18 2026
  100     1 ??       S    Mon Dec  7 05:08:24 2026
  200   100 ttys003  Ss+  Sun Dec 13 10:00:00 2026
  201   200 ttys003  S+   Sun Dec 13 10:00:01 2026
  202   201 ??       S    Sun Dec 13 10:00:02 2026
  203   202 ??       Z    Sun Dec 13 10:00:02 2026
  204     1 ttys003  S    Sun Dec 13 10:00:03 2026
  300   100 ttys004  Ss+  Sun Dec 13 10:00:00 2026
  301   300 ??       S    Sun Dec 13 10:00:00 2026";

    fn tree() -> Tree {
        Tree::new(200, Some(std::path::Path::new("/dev/ttys003")))
    }

    #[test]
    fn finds_the_whole_tree_and_nothing_else() {
        let mut tree = tree();
        tree.record_from(&parse(TABLE), true);
        let mut pids: Vec<_> = tree.known.iter().map(|p| p.pid).collect();
        pids.sort_unstable();
        assert_eq!(pids, [201, 202, 204]);
    }

    #[test]
    fn remembers_processes_that_lost_their_parent() {
        let mut tree = tree();
        tree.record_from(&parse(TABLE), true);
        let later = parse(
            "202 1 ?? S Sun Dec 13 10:00:02 2026
             205 202 ?? S Sun Dec 13 10:00:09 2026",
        );
        tree.record_from(&later, false);
        assert_eq!(tree.alive(&later), [202, 205]);
    }

    #[test]
    fn a_reused_id_is_another_process() {
        let mut tree = tree();
        tree.record_from(&parse(TABLE), true);
        let later = parse(
            "200 1 ttys009 S Sun Dec 13 11:00:00 2026
             202 1 ?? S Sun Dec 13 11:00:00 2026
             206 202 ?? S Sun Dec 13 11:00:01 2026
             207 200 ?? S Sun Dec 13 11:00:01 2026",
        );
        tree.record_from(&later, false);
        assert!(tree.alive(&later).is_empty());
    }

    #[test]
    fn reads_the_real_table() {
        let own = i32::try_from(std::process::id()).unwrap();
        assert!(table().iter().any(|e| e.process.pid == own && !e.process.started.is_empty()));
    }
}
