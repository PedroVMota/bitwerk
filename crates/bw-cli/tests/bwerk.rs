//! The real `bwerk` program against the real server and a pretend app.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bw_ipc::{Incoming, Limits, Options, Server};
use bw_proto::{Command, ErrorCode, ErrorInfo, MAX_REQUEST, Reply, Request};
use serde_json::{Value, json};

/// Directory for one test, removed at the end.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bwc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// Where bwerk looks for sockets when this is the temporary directory.
    fn private(&self) -> PathBuf {
        self.0.join(format!("bitwerk-{}", std::fs::metadata(&self.0).unwrap().uid()))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct App {
    server: Option<Server>,
    seen: Arc<Mutex<Vec<Request>>>,
    temp: Temp,
}

impl App {
    /// `answer` returns None to leave a request open until the server ends.
    fn start(name: &str, answer: impl Fn(&Request) -> Option<Reply> + Send + 'static) -> Self {
        let temp = Temp::new(name);
        let (server, seen) = serve(&temp.private(), answer);
        Self { server: Some(server), seen, temp }
    }

    /// Answers like a working app.
    fn normal(name: &str) -> Self {
        Self::start(name, |request| Some(reply_to(request)))
    }

    fn bwerk(&self, args: &[&str]) -> Process {
        let mut process = bwerk(args);
        process.env("BITWERK_SOCKET", self.server.as_ref().unwrap().path());
        process
    }

    /// Runs a command that must succeed and returns what the app saw.
    fn command(&self, args: &[&str], input: &str) -> Command {
        let output = run(self.bwerk(args), input);
        assert!(output.status.success(), "{args:?}: {output:?}");
        self.seen.lock().unwrap().last().unwrap().command.clone()
    }
}

fn serve(
    dir: &Path,
    answer: impl Fn(&Request) -> Option<Reply> + Send + 'static,
) -> (Server, Arc<Mutex<Vec<Request>>>) {
    let options = Options { dir: Some(dir.to_owned()), limits: Limits::default() };
    let (server, requests) = Server::start_with(options, || {}).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut open = Vec::new();
        for Incoming { request, reply, .. } in requests {
            log.lock().unwrap().push(request.clone());
            match answer(&request) {
                Some(answer) => reply.send(answer),
                None => open.push(reply),
            }
        }
    });
    (server, seen)
}

fn reply_to(request: &Request) -> Reply {
    let refuse = |code, line| {
        let error = ErrorInfo { line, ..ErrorInfo::new(code, "no pin in7").with_hint("pins: in0, in1, out") };
        Reply { rev: Some(41), ..Reply::failure(error) }
    };
    match &request.command {
        Command::Status => Reply { rev: Some(42), user_changes: 2, ..Reply::success("project demo\n") },
        Command::Undo if request.if_rev == Some(1) => refuse(ErrorCode::Stale, None),
        Command::Undo => refuse(ErrorCode::Denied, None),
        Command::Check => refuse(ErrorCode::Timeout, None),
        Command::Propose { .. } => refuse(ErrorCode::Invalid, Some(5)),
        Command::Hook { event } if event["hook_event_name"] == "UserPromptSubmit" => {
            Reply { result: json!({ "additionalContext": "U1" }), ..Reply::success("") }
        }
        _ => Reply { rev: Some(43), ..Reply::success("") },
    }
}

/// bwerk without the variables of a session that runs these tests.
fn bwerk(args: &[&str]) -> Process {
    let mut process = Process::new(env!("CARGO_BIN_EXE_bwerk"));
    process.args(args);
    for name in ["BITWERK_SOCKET", "BITWERK_SESSION", "BITWERK_WORKSPACE", "XDG_RUNTIME_DIR"] {
        process.env_remove(name);
    }
    process
}

fn spawn(mut process: Process) -> Child {
    process.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

fn run(process: Process, input: &str) -> Output {
    let mut child = spawn(process);
    // bwerk may end before it reads everything.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap().trim_end()
}

#[test]
fn replies_are_printed_and_the_session_is_sent() {
    let app = App::normal("print");
    let mut status = app.bwerk(&["status"]);
    status.env("BITWERK_SESSION", "s1");
    let output = run(status, "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "project demo");
    assert!(text(&output.stderr).contains("the user changed the circuit 2 times"));
    let seen = app.seen.lock().unwrap().last().unwrap().clone();
    assert_eq!((seen.session.as_deref(), seen.workspace), (Some("s1"), None));

    let output = run(app.bwerk(&["--json", "--workspace", "demo", "status"]), "");
    let reply: Reply = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!((reply.rev, reply.user_changes), (Some(42), 2));
    assert!(output.stderr.is_empty());
    assert_eq!(app.seen.lock().unwrap().last().unwrap().workspace.as_deref(), Some("demo"));

    assert_eq!(text(&run(app.bwerk(&["say", "hi"]), "").stdout), "ok (revision 43)");
}

#[test]
fn texts_and_batches_come_from_standard_input() {
    let app = App::normal("stdin");
    let say = app.command(&["say", "--show", "U1,U2"], "It's `done` for $5.\nSee [U1].\n");
    let show = vec!["U1".into(), "U2".into()];
    assert_eq!(say, Command::Say { text: "It's `done` for $5.\nSee [U1].".into(), show });
    let Command::Apply { title, ops, dry_run } =
        app.command(&["apply", "NAND of A and B"], "# gate\nadd nand U1 at 12,-3\nconnect A.out U1.in0\n")
    else {
        panic!()
    };
    assert_eq!((title.as_str(), ops.len(), dry_run), ("NAND of A and B", 2, false));
    assert_eq!((ops[1].line, ops[1].op.to_string().as_str()), (3, "connect A.out U1.in0"));
    assert!(matches!(app.command(&["add", "led", "--label", "Y", "--at", "-1,2"], ""), Command::Apply { .. }));
    assert!(
        matches!(app.command(&["bench"], "set A on\ntick 3\nexpect Q0=1\n"), Command::Bench { steps } if steps.len() == 3)
    );
    assert_eq!(app.command(&["kinds", "led", "nand"], ""), Command::Kinds { names: vec!["led".into(), "nand".into()] });
}

#[test]
fn exit_codes_tell_what_went_wrong() {
    let app = App::normal("codes");
    let fails = |args: &[&str], input: &str| {
        let output = run(app.bwerk(args), input);
        assert!(output.stdout.is_empty(), "{output:?}");
        (output.status.code().unwrap(), text(&output.stderr).to_owned())
    };
    let hint = "hint: pins: in0, in1, out";
    assert_eq!(fails(&["undo"], ""), (1, format!("error: no pin in7\n{hint}")));
    assert_eq!(fails(&["propose", "t"], "delete U1"), (1, format!("error: line 5: no pin in7\n{hint}")));
    assert_eq!(fails(&["check"], "").0, 4);
    assert_eq!(fails(&["undo", "--if-rev", "1"], "").0, 5);
    let before = app.seen.lock().unwrap().len();
    for (args, input, expected) in [
        (&["explode"][..], "", "unknown command `explode`"),
        (&["apply", "t"], "add nand U1", "line 1: expected `at` and a position"),
        (&["apply", "t"], "", "the batch is empty"),
        (&["apply"], "delete U1", "expected a short title"),
        (&["done"], "", "expected a text"),
        (&["say"], &"x".repeat(MAX_REQUEST + 1), "too large"),
    ] {
        let (code, message) = fails(args, input);
        assert!(code == 2 && message.contains(expected), "{args:?}: {code} {message}");
    }
    assert_eq!(app.seen.lock().unwrap().len(), before);

    let output = run(app.bwerk(&["undo", "--json"]), "");
    assert_eq!(output.status.code(), Some(1));
    let reply: Reply = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply.error.unwrap().code, ErrorCode::Denied);
}

#[test]
fn an_unreachable_bitwerk_is_exit_code_3() {
    let temp = Temp::new("gone");
    let path = temp.0.join("x.sock");
    // Nothing there, and a file left by a crash.
    for left_over in [false, true] {
        if left_over {
            drop(UnixListener::bind(&path).unwrap());
        }
        let mut process = bwerk(&["status", "--json"]);
        process.env("BITWERK_SOCKET", &path);
        let output = run(process, "");
        assert_eq!(output.status.code(), Some(3));
        let failure: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(failure["error"]["code"], "unreachable");
    }
}

#[test]
fn an_ai_session_cannot_choose_a_workspace() {
    let app = App::normal("session");
    for args in [&["workspaces"][..], &["--workspace", "other", "status"], &["status", "--workspace=other"]] {
        let mut process = app.bwerk(args);
        process.env("BITWERK_SESSION", "s1");
        let output = run(process, "");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(text(&output.stderr).contains("only with its own workspace"));
    }
    assert!(app.seen.lock().unwrap().is_empty());
    assert!(run(app.bwerk(&["workspaces"]), "").status.success());
}

#[test]
fn a_running_bitwerk_is_found_without_a_variable() {
    let app = App::start("find", |_| Some(Reply::success("first project")));
    let (second, _) = serve(&app.temp.private(), |_| Some(Reply::success("second project")));
    let without = |args: &[&str]| {
        let mut process = bwerk(args);
        process.env("TMPDIR", &app.temp.0);
        run(process, "")
    };
    let output = without(&["status"]);
    let message = text(&output.stderr);
    assert_eq!(output.status.code(), Some(2));
    for expected in ["windows are open", "first project", "second project", second.path().to_str().unwrap()] {
        assert!(message.contains(expected), "{message}");
    }
    let output = without(&["workspaces"]);
    assert!(output.status.success());
    assert!(text(&output.stdout).contains("first project") && text(&output.stdout).contains("second project"));

    drop(second);
    // A window of the real app would also be found, in /tmp.
    let output = without(&["status"]);
    assert!(text(&output.stdout) == "first project" || output.status.code() == Some(2), "{output:?}");

    // A directory that others can open is not trusted.
    std::fs::set_permissions(app.temp.private(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!text(&without(&["status"]).stdout).contains("first project"));
}

#[test]
fn hooks_forward_the_event_and_print_only_a_result() {
    let app = App::normal("hook");
    let event = json!({ "hook_event_name": "UserPromptSubmit", "prompt": "é\n" });
    let output = run(app.bwerk(&["hook"]), &event.to_string());
    assert_eq!((output.status.code(), text(&output.stdout)), (Some(0), r#"{"additionalContext":"U1"}"#));
    assert_eq!(
        app.command(&["hook"], r#"{"hook_event_name":"Stop"}"#),
        Command::Hook { event: json!({ "hook_event_name": "Stop" }) }
    );
    // An approval for a file larger than a request still arrives.
    let large =
        json!({ "hook_event_name": "PermissionRequest", "tool_input": { "content": "x".repeat(2 * MAX_REQUEST) } });
    let Command::Hook { event } = app.command(&["hook"], &large.to_string()) else { panic!() };
    assert_eq!(event["hook_event_name"], "PermissionRequest");
}

#[test]
fn hooks_never_fail_or_wait_for_long() {
    let quiet = |process: Process, input: &str| {
        let start = Instant::now();
        let output = run(process, input);
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stdout.is_empty() && output.stderr.is_empty(), "{output:?}");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    };
    let stop = r#"{"hook_event_name":"Stop"}"#;
    quiet(bwerk(&["hook"]), stop);
    let temp = Temp::new("hookgone");
    let mut process = bwerk(&["hook"]);
    process.env("BITWERK_SOCKET", temp.0.join("x.sock"));
    quiet(process, stop);

    let silent = App::start("hookwait", |_| None);
    quiet(silent.bwerk(&["hook"]), stop);
    for nonsense in ["", "{", "\u{0}", &"[".repeat(100_000)] {
        quiet(silent.bwerk(&["hook"]), nonsense);
    }
    // An input that never ends.
    let start = Instant::now();
    let mut child = spawn(silent.bwerk(&["hook"]));
    let input = child.stdin.take();
    assert!(child.wait().unwrap().success());
    assert!(start.elapsed() < Duration::from_secs(5));
    drop(input);

    let refusing = App::start("hookno", |_| Some(Reply::failure(ErrorInfo::new(ErrorCode::UnknownSession, "no"))));
    quiet(refusing.bwerk(&["hook"]), stop);
}

#[test]
fn an_approval_waits_longer_than_other_hooks() {
    let mut app = App::start("approve", |_| None);
    let mut child = spawn(app.bwerk(&["hook"]));
    child.stdin.take().unwrap().write_all(br#"{"hook_event_name":"PermissionRequest"}"#).unwrap();
    std::thread::sleep(Duration::from_secs(4));
    assert!(child.try_wait().unwrap().is_none(), "it gave up");
    // Closing bitwerk ends the wait quietly.
    let start = Instant::now();
    app.server = None;
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success() && output.stdout.is_empty());
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_command_is_told_when_bitwerk_closes() {
    let mut app = App::start("close", |_| None);
    let child = spawn(app.bwerk(&["status"]));
    let end = Instant::now() + Duration::from_secs(5);
    while app.seen.lock().unwrap().is_empty() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    app.server = None;
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("bitwerk is closing"));
}

/// A server that breaks the first connection after reading the request: the
/// repeat must carry the same id.
#[test]
fn a_broken_connection_is_repeated_with_the_same_id() {
    let temp = Temp::new("repeat");
    let path = temp.0.join("x.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let mut process = bwerk(&["say", "hi"]);
    process.env("BITWERK_SOCKET", &path);
    let child = spawn(process);
    let read = |mut stream: &std::os::unix::net::UnixStream| {
        let mut line = Vec::new();
        let mut byte = [0];
        while stream.read(&mut byte).unwrap() == 1 && byte != *b"\n" {
            line.push(byte[0]);
        }
        serde_json::from_slice::<Request>(&line).unwrap()
    };
    let (first, _) = listener.accept().unwrap();
    let request = read(&first);
    // Half a reply is not a reply.
    (&first).write_all(br#"{"v":1,"id":"#).unwrap();
    drop(first);
    let (second, _) = listener.accept().unwrap();
    assert_eq!(read(&second), request);
    let reply = Reply { id: request.id, ..Reply::success("there") };
    writeln!(&second, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(text(&output.stdout), "there");
}

#[test]
fn many_commands_at_once_are_all_answered() {
    let app = App::normal("crowd");
    let children: Vec<Child> = (0..40).map(|n| spawn(app.bwerk(&["say", &format!("message {n}")]))).collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let mut texts: Vec<Command> = app.seen.lock().unwrap().iter().map(|r| r.command.clone()).collect();
    texts.sort_by_key(|c| format!("{c:?}"));
    texts.dedup();
    assert_eq!(texts.len(), 40);
}

#[test]
fn netcat_works_too() {
    let app = App::normal("nc");
    let mut process = Process::new("nc");
    process.arg("-U").arg(app.server.as_ref().unwrap().path());
    let child = process.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    // Not every Linux has a netcat that knows -U.
    let Ok(mut child) = child else { return };
    // As `printf … | nc -U`: the input ends before the reply arrives.
    child.stdin.take().unwrap().write_all(b"{\"v\":1,\"id\":\"1\",\"cmd\":\"status\"}\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let reply: Reply = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!((reply.id.as_str(), reply.text.as_str()), ("1", "project demo\n"));
}

#[test]
fn help_needs_no_bitwerk_and_a_closed_pipe_is_no_panic() {
    let output = run(bwerk(&["help", "apply"]), "");
    assert!(output.status.success() && text(&output.stdout).contains("connect PIN PIN"));
    let mut child = spawn(bwerk(&["help"]));
    drop(child.stdout.take());
    assert!(child.wait().unwrap().success());
}
