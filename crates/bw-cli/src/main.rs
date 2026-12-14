//! The `bwerk` command: controls a running bitwerk through its local socket.
//!
//! The main user is an AI that reads the output, so texts are short, errors
//! say what to do instead, and nothing waits forever. Exit codes: 0 success,
//! 1 refused, 2 wrong usage, 3 cannot reach bitwerk, 4 timeout, 5 stale.

use std::ffi::OsString;
use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bw_ipc::{ClientError, find_sockets, reply_limit, request};
use bw_proto::{Command, ENV_SESSION, ENV_SOCKET, ErrorCode, ErrorInfo, Reply, Request, VERSION};
use serde_json::json;

mod args;
mod help;
mod hook;
mod input;

use args::{Action, Parsed};

/// Extra time after the server's own limit, so its explanation arrives.
const MARGIN: Duration = Duration::from_secs(3);

/// A failure that bwerk itself found, or a refusal by bitwerk.
pub enum Failure {
    Usage(String),
    /// Not allowed inside an AI session.
    Session(String),
    Client(ClientError),
    Refused(ErrorInfo),
}

impl Failure {
    const fn exit_code(&self) -> u8 {
        match self {
            Self::Session(_) => 1,
            Self::Usage(_) | Self::Client(ClientError::TooLarge(_)) => 2,
            Self::Client(ClientError::Unreachable(_) | ClientError::BadReply(_)) => 3,
            Self::Client(ClientError::Timeout) => 4,
            Self::Refused(e) => match e.code {
                ErrorCode::Timeout => 4,
                ErrorCode::Stale => 5,
                _ => 1,
            },
        }
    }

    /// Name in the `--json` output, for failures that bitwerk did not report.
    const fn code(&self) -> &'static str {
        match self {
            Self::Usage(_) => "usage",
            Self::Session(_) => "denied",
            Self::Client(ClientError::TooLarge(_)) => "too_large",
            Self::Client(ClientError::Timeout) => "timeout",
            Self::Client(_) => "unreachable",
            Self::Refused(_) => "refused",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Usage(message) | Self::Session(message) => message.clone(),
            Self::Client(e) => e.to_string(),
            Self::Refused(e) => match e.line {
                Some(line) if !e.message.starts_with("line ") => format!("line {line}: {}", e.message),
                _ => e.message.clone(),
            },
        }
    }

    fn hint(&self) -> Option<&str> {
        match self {
            Self::Refused(e) => e.hint.as_deref(),
            Self::Client(ClientError::Unreachable(_)) => {
                Some("is bitwerk open, with its AI chat or external control on?")
            }
            Self::Client(ClientError::Timeout) => Some("check with `bwerk status` before you repeat a change"),
            _ => None,
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Before anything else: a hook must never fail or wait for long.
    if args.first().is_some_and(|a| a == "hook") {
        hook::run();
        return ExitCode::SUCCESS;
    }
    let parsed = args::parse(args, &mut input::read_stdin);
    let json = parsed.json;
    match run(parsed) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            report(&failure, json);
            ExitCode::from(failure.exit_code())
        }
    }
}

fn run(parsed: Parsed) -> Result<(), Failure> {
    let Parsed { json, if_rev, workspace, action } = parsed;
    let session = session();
    if session.is_some() && (workspace.is_some() || matches!(action, Ok(Action::Send(Command::Workspaces)))) {
        return Err(Failure::Session("an AI session works only with its own workspace".into()));
    }
    let command = match action? {
        Action::Print(text) => {
            print(&text);
            return Ok(());
        }
        Action::Send(command) => command,
    };
    let sockets = sockets()?;
    if sockets.len() > 1 {
        return match command {
            Command::Workspaces => {
                list_workspaces(&sockets, json);
                Ok(())
            }
            _ => Err(Failure::Usage(choose_one(&sockets))),
        };
    }
    let limit = reply_limit(&command) + MARGIN;
    let request = Request { if_rev, workspace, ..new_request(session, command) };
    let socket = sockets.first().map_or(Path::new(""), PathBuf::as_path);
    show(bw_ipc::request(socket, &request, limit).map_err(Failure::Client)?, json)
}

/// Prints a reply, or turns a refusal into a failure.
fn show(reply: Reply, json: bool) -> Result<(), Failure> {
    if json {
        print(&serde_json::to_string(&reply).unwrap_or_default());
    }
    if !reply.ok {
        let error = reply.error.unwrap_or_else(|| ErrorInfo::new(ErrorCode::Internal, "refused without a reason"));
        return Err(Failure::Refused(error));
    }
    if !json {
        match (reply.text.trim_end(), reply.rev) {
            ("", Some(rev)) => print(&format!("ok (revision {rev})")),
            ("", None) => print("ok"),
            (text, _) => print(text),
        }
        if reply.user_changes > 0 {
            let n = reply.user_changes;
            let times = if n == 1 { "once".to_owned() } else { format!("{n} times") };
            warn(&format!(
                "note: the user changed the circuit {times} since your last command; look again with `bwerk show`"
            ));
        }
    }
    Ok(())
}

fn report(failure: &Failure, json: bool) {
    if !json {
        warn(&format!("error: {}", failure.message()));
        if let Some(hint) = failure.hint() {
            warn(&format!("hint: {hint}"));
        }
    } else if !matches!(failure, Failure::Refused(_)) {
        // A refusal was already printed as the whole reply.
        let error = json!({ "code": failure.code(), "message": failure.message(), "hint": failure.hint() });
        print(&json!({ "ok": false, "error": error }).to_string());
    }
}

/// Writes without panicking when the reader closed the pipe (`| head`).
fn print(text: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{text}");
}

fn warn(text: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{text}");
}

fn variable(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

fn session() -> Option<String> {
    variable(ENV_SESSION).map(|id| id.to_string_lossy().into_owned())
}

fn new_request(session: Option<String>, command: Command) -> Request {
    Request { v: VERSION, id: new_id(), session, workspace: None, if_rev: None, command }
}

/// Different for every command of every process. It is not a secret.
fn new_id() -> String {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    // The only source of randomness in the standard library.
    let random = RandomState::new().build_hasher().finish();
    format!("{:x}-{:x}-{random:x}", std::process::id(), since.as_nanos())
}

/// The bitwerk to talk to: the one that started us, or all running ones.
fn sockets() -> Result<Vec<PathBuf>, Failure> {
    if let Some(path) = variable(ENV_SOCKET) {
        return Ok(vec![path.into()]);
    }
    let found = find_sockets();
    if found.is_empty() {
        return Err(Failure::Client(ClientError::Unreachable("no running bitwerk found".into())));
    }
    Ok(found)
}

fn workspaces_of(socket: &Path) -> Result<Reply, ClientError> {
    request(socket, &new_request(None, Command::Workspaces), MARGIN)
}

fn list_workspaces(sockets: &[PathBuf], json: bool) {
    for socket in sockets {
        if !json {
            print(&format!("{ENV_SOCKET}={}", socket.display()));
        }
        // One window that does not answer must not hide the others.
        if let Err(failure) = workspaces_of(socket).map_err(Failure::Client).and_then(|reply| show(reply, json)) {
            report(&failure, json);
        }
    }
}

fn choose_one(sockets: &[PathBuf]) -> String {
    let mut message = format!("{} bitwerk windows are open. Put one of these before the command:", sockets.len());
    for socket in sockets {
        let text = workspaces_of(socket).map(|reply| reply.text).unwrap_or_default();
        message.push_str("\n  ");
        message.push_str(ENV_SOCKET);
        message.push('=');
        message.push_str(&socket.display().to_string());
        for line in text.lines().take(5) {
            message.push_str("\n    ");
            message.push_str(line);
        }
    }
    message
}
