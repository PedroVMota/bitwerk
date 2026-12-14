//! Real programs in real terminals.
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers")]

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bw_term::{Color, Key, Modifiers, Signal, Size, SpawnOptions, TermError, Terminal, Wake, finish_closing};

const LONG: Duration = Duration::from_secs(10);

fn shell(script: &str) -> SpawnOptions {
    SpawnOptions {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        env: [("PATH", "/usr/bin:/bin"), ("TERM", "xterm-256color"), ("LANG", "en_US.UTF-8")]
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .to_vec(),
        cwd: std::env::temp_dir(),
        size: Size { cols: 80, rows: 24 },
        scrollback: 100,
    }
}

fn silent() -> Wake {
    Arc::new(|_| {})
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timeout waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_text(terminal: &Terminal, text: &str) {
    let start = Instant::now();
    while !terminal.text().contains(text) {
        assert!(start.elapsed() < LONG, "no {text:?} in:\n{}", terminal.text());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether a process runs. The tests only look at ones they started.
fn runs(pid: &str) -> bool {
    let out = std::process::Command::new("/bin/ps").args(["-o", "stat=", "-p", pid]).output();
    let out = out.unwrap().stdout;
    !out.is_empty() && !out.starts_with(b"Z")
}

/// The number the script printed after `name=`.
fn printed(terminal: &Terminal, name: &str) -> String {
    wait_text(terminal, &format!("{name}="));
    let text = terminal.text();
    let rest = text.split(&format!("{name}=")).nth(1).unwrap();
    rest.chars().take_while(char::is_ascii_digit).collect()
}

#[test]
fn shows_output_and_the_exit_code() {
    let wakes = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    let count = Arc::clone(&wakes);
    let wake: Wake = Arc::new(move |signal| {
        let counter = if signal == Signal::Exited { &count.1 } else { &count.0 };
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let script = "printf '\\033[32mgreen\\033[0m'; printf ' [%s]' \"$HOME\"; exit 3";
    let terminal = Terminal::spawn(&shell(script), wake).unwrap();
    let exit = terminal.wait_exit(LONG).unwrap();
    assert_eq!((exit.code, exit.signal), (3, None));
    // Nothing of our own environment reached it.
    wait_text(&terminal, "green []");
    let shot = terminal.snapshot();
    assert_eq!(shot.rows[0].runs[0].style.fg, Color::Indexed(2));
    assert!(Arc::ptr_eq(&shot, &terminal.snapshot()));
    wait_for("wakes", LONG, || wakes.0.load(Ordering::SeqCst) > 0);
    assert_eq!(wakes.1.load(Ordering::SeqCst), 1);
    assert!(matches!(terminal.write(b"x".to_vec()), Err(TermError::Closed)));
}

#[test]
fn keys_paste_and_resize_reach_the_program() {
    let script = "stty -echo; echo ready; read a; echo \"got <$a>\"; read b; echo \"got <$b>\"; \
                  read c; stty size; trap 'echo interrupted; exit 9' INT; sleep 30";
    let terminal = Terminal::spawn(&shell(script), silent()).unwrap();
    wait_text(&terminal, "ready");
    terminal.write("olá ".into()).unwrap();
    terminal.key(Key::Char('é'), Modifiers::default()).unwrap();
    terminal.key(Key::Enter, Modifiers::default()).unwrap();
    wait_text(&terminal, "got <olá é>");
    terminal.paste("pas\x03te\x1b[A\n").unwrap();
    wait_text(&terminal, "got <paste[A>");
    terminal.resize(Size { cols: 101, rows: 33 });
    wait_for("resize", LONG, || terminal.snapshot().cols == 101);
    terminal.key(Key::Enter, Modifiers::default()).unwrap();
    wait_text(&terminal, "33 101");
    std::thread::sleep(Duration::from_millis(200));
    terminal.key(Key::Char('c'), Modifiers { ctrl: true, ..Modifiers::default() }).unwrap();
    assert_eq!(terminal.wait_exit(LONG).unwrap().code, 9);
}

#[test]
fn answers_questions_but_not_about_the_clipboard() {
    // Asks for the cursor position and the clipboard, then shows the answer.
    let script = "stty raw -echo min 0 time 10; printf 'ab\\033]52;c;?\\007\\033[6n'; \
                  a=$(dd bs=64 count=1 2>/dev/null | od -An -c | tr -d ' \\n'); stty sane; \
                  echo; echo \"answer $a\"";
    let terminal = Terminal::spawn(&shell(script), silent()).unwrap();
    terminal.wait_exit(LONG).unwrap();
    wait_text(&terminal, "answer 033[1;3R");
}

#[test]
fn a_program_that_never_reads_does_not_block_us() {
    let terminal = Terminal::spawn(&shell("stty -echo raw; echo on; sleep 60"), silent()).unwrap();
    wait_text(&terminal, "on");
    let start = Instant::now();
    let full = (0..2000).any(|_| terminal.write(vec![b'x'; 4096]).is_err());
    assert!(full, "the queue has no limit");
    assert!(start.elapsed() < Duration::from_secs(1));
    terminal.close();
    assert!(terminal.wait_closed(LONG));
}

#[test]
fn a_flood_of_output_stays_responsive() {
    let terminal = Terminal::spawn(&shell("yes bitwerk"), silent()).unwrap();
    wait_text(&terminal, "bitwerk");
    for _ in 0..20 {
        let start = Instant::now();
        let shot = terminal.snapshot();
        assert!(shot.history <= 100);
        assert!(start.elapsed() < Duration::from_millis(500));
    }
    terminal.close();
    assert!(terminal.wait_closed(LONG));
}

#[test]
fn a_polite_program_ends_by_itself() {
    let script = "trap 'echo bye; exit 7' TERM; echo ready; while :; do sleep 0.05; done";
    let terminal = Terminal::spawn(&shell(script), silent()).unwrap();
    wait_text(&terminal, "ready");
    terminal.close();
    assert!(terminal.wait_closed(LONG));
    assert_eq!(terminal.exit().unwrap().code, 7);
}

#[test]
fn closing_ends_stubborn_programs_and_their_hidden_children() {
    // A process of our own that the terminal did not start must survive.
    let mut bystander = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
    // `set -m` gives the command its own group; perl gives up the terminal.
    let script = "trap '' TERM HUP; set -m; \
        perl -e 'use POSIX; $SIG{TERM}=\"IGNORE\"; $SIG{HUP}=\"IGNORE\"; POSIX::setsid(); sleep 100' & \
        echo child=$!; while :; do sleep 1; done";
    let terminal = Terminal::spawn(&shell(script), silent()).unwrap();
    let child = printed(&terminal, "child");
    let root = terminal.pid().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(200));
    assert!(runs(&child) && runs(&root));
    let start = Instant::now();
    drop(terminal);
    assert!(start.elapsed() < Duration::from_millis(100), "dropping must not wait");
    assert!(finish_closing(Duration::from_secs(15)));
    assert!(start.elapsed() >= bw_term::KILL_AFTER);
    assert!(!runs(&root) && !runs(&child));
    assert!(bystander.try_wait().unwrap().is_none());
    bystander.kill().unwrap();
    bystander.wait().unwrap();
}

#[test]
fn what_a_program_leaves_behind_ends_with_it() {
    let script = "set -m; perl -e 'use POSIX; POSIX::setsid(); sleep 100' & echo child=$!; \
                  trap 'exit 0' TERM; while :; do sleep 0.05; done";
    let terminal = Terminal::spawn(&shell(script), silent()).unwrap();
    let child = printed(&terminal, "child");
    std::thread::sleep(Duration::from_millis(200));
    terminal.close();
    assert!(terminal.wait_closed(LONG));
    assert!(!runs(&child));
}

#[test]
fn reports_what_cannot_start() {
    let mut options = shell("true");
    options.program = "/nowhere/claude".into();
    assert!(matches!(Terminal::spawn(&options, silent()), Err(TermError::Spawn { .. })));
    let mut options = shell("true");
    options.cwd = "/nowhere".into();
    assert!(matches!(Terminal::spawn(&options, silent()), Err(TermError::NoFolder(_))));
}
