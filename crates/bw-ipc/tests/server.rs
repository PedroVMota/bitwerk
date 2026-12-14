//! The server with real sockets and clients that misbehave.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bw_ipc::{ClientError, Incoming, Limits, Options, Server, request};
use bw_proto::{Command, ErrorCode, MAX_REQUEST, Reply, Request, VERSION};
use crossbeam_channel::Receiver;

const LIMIT: Duration = Duration::from_secs(10);

struct Fixture {
    server: Option<Server>,
    requests: Receiver<Incoming>,
    dir: PathBuf,
    wakes: Arc<AtomicUsize>,
}

impl Fixture {
    fn new(name: &str, limits: Limits) -> Self {
        let dir = std::env::temp_dir().join(format!("bws-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        let wake = move || {
            count.fetch_add(1, Ordering::SeqCst);
        };
        let (server, requests) = Server::start_with(Options { dir: Some(dir.clone()), limits }, wake).unwrap();
        Self { server: Some(server), requests, dir, wakes }
    }

    fn path(&self) -> PathBuf {
        self.server.as_ref().unwrap().path().to_owned()
    }

    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(self.path()).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream
    }

    fn next(&self) -> Incoming {
        self.requests.recv_timeout(LIMIT).unwrap()
    }

    /// Answers every request with its text, like the app's event loop.
    fn echo(&self) -> std::thread::JoinHandle<usize> {
        let requests = self.requests.clone();
        std::thread::spawn(move || {
            let mut ran = 0;
            for Incoming { request, reply, .. } in requests {
                if !reply.cancelled() {
                    ran += 1;
                    reply.send(Reply::success(format!("{:?}", request.command)));
                }
            }
            ran
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server = None;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn say(id: &str, text: &str) -> Request {
    let command = Command::Say { text: text.into(), show: Vec::new() };
    Request { v: VERSION, id: id.into(), session: Some("s".into()), workspace: None, if_rev: None, command }
}

fn send(mut stream: &UnixStream, request: &Request) {
    writeln!(stream, "{}", serde_json::to_string(request).unwrap()).unwrap();
}

fn receive(stream: &UnixStream) -> Reply {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(line.ends_with('\n'), "{line:?}");
    serde_json::from_str(&line).unwrap()
}

fn code(reply: &Reply) -> ErrorCode {
    reply.error.as_ref().unwrap().code
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_request_reaches_the_app_and_its_reply_comes_back() {
    let f = Fixture::new("echo", Limits::default());
    let path = f.path();
    let client = std::thread::spawn(move || request(&path, &say("7", "hi"), LIMIT).unwrap());
    let Incoming { request, reply, deadline } = f.next();
    assert_eq!(request, say("7", "hi"));
    assert!(deadline > Instant::now() && !reply.cancelled());
    wait_until("the wake callback", || f.wakes.load(Ordering::SeqCst) == 1);
    reply.send(Reply { rev: Some(3), ..Reply::success("there") });
    let reply = client.join().unwrap();
    assert_eq!((reply.id.as_str(), reply.v, reply.rev, reply.text.as_str()), ("7", VERSION, Some(3), "there"));
}

#[test]
fn a_slow_client_is_cut_and_holds_nobody_up() {
    let f = Fixture::new("slow", Limits { transfer: Duration::from_millis(400), ..Limits::default() });
    let slow = f.connect();
    (&slow).write_all(b"{\"v\":1,").unwrap();
    let app = f.echo();
    assert!(request(&f.path(), &say("1", "hi"), LIMIT).unwrap().ok);
    // Small pieces do not extend the deadline.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) && (&slow).write_all(b" ").is_ok() {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(code(&receive(&slow)), ErrorCode::Timeout);
    drop(f);
    assert_eq!(app.join().unwrap(), 1);
}

#[test]
fn a_client_that_does_not_read_frees_its_place() {
    let f = Fixture::new("noread", Limits { transfer: Duration::from_millis(300), ..Limits::default() });
    let clients: Vec<UnixStream> = (0..16).map(|_| f.connect()).collect();
    for (n, client) in clients.iter().enumerate() {
        send(client, &say(&n.to_string(), "hi"));
    }
    for _ in &clients {
        f.next().reply.send(Reply::success("x".repeat(4 * 1024 * 1024)));
    }
    let app = f.echo();
    assert!(request(&f.path(), &say("after", "hi"), LIMIT).unwrap().ok);
    drop(f);
    assert_eq!(app.join().unwrap(), 1);
}

#[test]
fn cut_and_empty_connections_never_reach_the_app() {
    let f = Fixture::new("cut", Limits::default());
    let half = serde_json::to_string(&say("1", "hi")).unwrap();
    (&f.connect()).write_all(&half.as_bytes()[..half.len() / 2]).unwrap();
    drop(f.connect());
    let closed = f.connect();
    closed.shutdown(Shutdown::Write).unwrap();
    let mut rest = Vec::new();
    (&closed).read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
    assert!(f.requests.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn huge_and_senseless_input_is_refused() {
    let f = Fixture::new("huge", Limits::default());
    // Without a line feed, so only the limit can stop it.
    let client = f.connect();
    let chunk = vec![b'x'; 64 * 1024];
    let mut sent = 0;
    while (&client).write_all(&chunk).is_ok() {
        sent += chunk.len();
        assert!(sent < 4 * MAX_REQUEST, "the server reads without a limit");
    }
    assert_eq!(code(&receive(&client)), ErrorCode::TooLarge);

    for garbage in [&b"\xff\xfe\0\n"[..], b"\n", b"[]\n", b"{\"v\":1}\n", b"GET / HTTP/1.1\r\n\r\n"] {
        let client = f.connect();
        (&client).write_all(garbage).unwrap();
        assert_eq!(code(&receive(&client)), ErrorCode::BadRequest, "{garbage:?}");
    }
    let too_large = request(&f.path(), &say("1", &"x".repeat(MAX_REQUEST)), LIMIT);
    assert!(matches!(too_large, Err(ClientError::TooLarge(_))));
    // The largest request that fits goes through.
    let room = MAX_REQUEST - serde_json::to_string(&say("1", "")).unwrap().len();
    let app = f.echo();
    assert!(request(&f.path(), &say("1", &"x".repeat(room)), LIMIT).unwrap().ok);
    drop(f);
    assert_eq!(app.join().unwrap(), 1);
}

#[test]
fn a_repeated_id_runs_once() {
    let f = Fixture::new("twice", Limits::default());
    let first = f.connect();
    send(&first, &say("1", "hi"));
    let running = f.next();
    // The first connection breaks while the app works; the repeat waits too.
    let second = f.connect();
    send(&second, &say("1", "hi"));
    drop(first);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!running.reply.cancelled());
    running.reply.send(Reply::success("once"));
    assert_eq!(receive(&second).text, "once");
    // And after it finished.
    assert_eq!(request(&f.path(), &say("1", "hi"), LIMIT).unwrap().text, "once");
    assert_eq!(code(&request(&f.path(), &say("1", "other"), LIMIT).unwrap()), ErrorCode::BadRequest);
    assert!(f.requests.is_empty());
}

#[test]
fn many_clients_are_all_answered() {
    let f = Fixture::new("many", Limits::default());
    let app = f.echo();
    let path = f.path();
    let clients: Vec<_> = (0..100)
        .map(|n| {
            let path = path.clone();
            std::thread::spawn(move || {
                let text = format!("text {n}");
                let reply = request(&path, &say(&n.to_string(), &text), LIMIT).unwrap();
                assert!(reply.ok && reply.text.contains(&format!("{text:?}")), "{reply:?}");
            })
        })
        .collect();
    for client in clients {
        client.join().unwrap();
    }
    drop(f);
    assert_eq!(app.join().unwrap(), 100);
}

#[test]
fn too_many_connections_are_told_to_come_back() {
    let f = Fixture::new("full", Limits::default());
    let mut idle: Vec<UnixStream> = (0..16).map(|_| f.connect()).collect();
    let extra = f.connect();
    assert_eq!(code(&receive(&extra)), ErrorCode::Busy);
    let app = f.echo();
    let path = f.path();
    let client = std::thread::spawn(move || request(&path, &say("1", "hi"), LIMIT).unwrap());
    std::thread::sleep(Duration::from_millis(100));
    idle.pop();
    assert!(client.join().unwrap().ok);
    drop(f);
    assert_eq!(app.join().unwrap(), 1);
}

#[test]
fn the_app_notices_a_client_that_left() {
    let f = Fixture::new("left", Limits::default());
    let client = f.connect();
    send(&client, &say("1", "hi"));
    let waiting = f.next();
    // Only the end of the input, as with `nc`: the client still waits.
    client.shutdown(Shutdown::Write).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!waiting.reply.cancelled());
    let wakes = f.wakes.load(Ordering::SeqCst);
    drop(client);
    wait_until("the client left", || waiting.reply.cancelled());
    wait_until("the app was woken", || f.wakes.load(Ordering::SeqCst) > wakes);
}

#[test]
fn a_silent_app_gives_a_timeout_and_a_dropped_request_an_error() {
    let f = Fixture::new("silent", Limits { reply: Duration::from_millis(200), ..Limits::default() });
    let client = f.connect();
    send(&client, &say("1", "hi"));
    let late = f.next();
    assert_eq!(code(&receive(&client)), ErrorCode::Timeout);
    assert!(late.reply.cancelled());

    let client = f.connect();
    send(&client, &say("2", "hi"));
    drop(f.next());
    assert_eq!(code(&receive(&client)), ErrorCode::Internal);
}

#[test]
fn a_full_queue_is_busy() {
    let f = Fixture::new("queue", Limits { reply: Duration::ZERO, ..Limits::default() });
    // The app does not look, as while a native dialog is open.
    let codes: Vec<ErrorCode> = (0..3)
        .flat_map(|round| {
            let clients: Vec<UnixStream> = (0..16).map(|_| f.connect()).collect();
            for (n, client) in clients.iter().enumerate() {
                send(client, &say(&format!("{round}-{n}"), "hi"));
            }
            let codes: Vec<ErrorCode> = clients.iter().map(|c| code(&receive(c))).collect();
            std::thread::sleep(Duration::from_millis(50));
            codes
        })
        .collect();
    assert_eq!(codes.iter().filter(|c| **c == ErrorCode::Timeout).count(), 32, "{codes:?}");
    assert_eq!(codes.iter().filter(|c| **c == ErrorCode::Busy).count(), 16, "{codes:?}");
}

#[test]
fn shutdown_answers_those_who_wait_and_does_not_hang() {
    let mut f = Fixture::new("stop", Limits::default());
    let path = f.path();
    let waiting: Vec<UnixStream> = (0..4).map(|_| f.connect()).collect();
    for (n, client) in waiting.iter().enumerate() {
        send(client, &say(&n.to_string(), "hi"));
    }
    let running: Vec<Incoming> = waiting.iter().map(|_| f.next()).collect();
    // One sends nothing, and one does not read its large reply.
    let idle = f.connect();
    let stuck = f.connect();
    send(&stuck, &say("stuck", "hi"));
    f.next().reply.send(Reply::success("x".repeat(4 * 1024 * 1024)));

    let start = Instant::now();
    f.server = None;
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    assert!(!path.exists());
    for client in waiting.iter().chain([&idle]) {
        assert_eq!(code(&receive(client)), ErrorCode::WorkspaceClosed);
    }
    for incoming in running {
        assert!(incoming.reply.cancelled());
        incoming.reply.send(Reply::success("too late"));
    }
    assert!(matches!(request(&path, &say("x", "hi"), LIMIT), Err(ClientError::Unreachable(_))));
}
