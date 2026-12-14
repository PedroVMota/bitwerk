//! Messages between bitwerk and the `bwerk` command.
//!
//! One JSON object per line, in both directions. A connection carries one
//! request and its reply; the server then closes it. This crate holds only
//! the types, the limits and the text form of batches: no circuit logic, no
//! sockets. See `docs/AI-CHAT-PLAN.md`.

use serde::{Deserialize, Serialize};

pub mod lines;

/// Protocol version; requests with another one are refused.
pub const VERSION: u32 = 1;
/// Longest accepted request line, in bytes.
pub const MAX_REQUEST: usize = 1024 * 1024;
/// Longest reply text before it is cut and paged, in characters.
pub const MAX_REPLY_TEXT: usize = 20_000;
/// Most operations in one batch.
pub const MAX_OPS: usize = 500;
/// Longest chat message, in characters.
pub const MAX_CHAT_TEXT: usize = 8_000;
/// Longest component label, in characters.
pub const MAX_LABEL: usize = 32;

/// Environment variable: path of the socket.
pub const ENV_SOCKET: &str = "BITWERK_SOCKET";
/// Environment variable: id of the AI session (an identity, not a secret).
pub const ENV_SESSION: &str = "BITWERK_SESSION";
/// Environment variable: workspace id, for information only.
pub const ENV_WORKSPACE: &str = "BITWERK_WORKSPACE";

/// One request line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    /// Chosen by the client. Sending the same id again returns the saved
    /// reply instead of running the command twice.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Only for use outside an AI session; a session has a fixed workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Fail with [`ErrorCode::Stale`] unless the circuit is at this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_rev: Option<u64>,
    #[serde(flatten)]
    pub command: Command,
}

/// What to do: `"cmd"` names it, `"args"` holds its fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", content = "args", rename_all = "snake_case")]
pub enum Command {
    // Look.
    Workspaces,
    Status,
    Show(ShowArgs),
    Describe {
        target: String,
    },
    Kinds {
        names: Vec<String>,
    },
    Parts {
        #[serde(default)]
        search: Option<String>,
    },
    Selection,
    Check,
    Events {
        #[serde(default)]
        since: u64,
        #[serde(default)]
        wait_secs: u32,
    },
    // Edit.
    Apply {
        title: String,
        ops: Vec<Line>,
        #[serde(default)]
        dry_run: bool,
    },
    Propose {
        title: String,
        ops: Vec<Line>,
    },
    DraftDiscard,
    Undo,
    // Simulate and test.
    Sim(SimAction),
    Switch {
        target: String,
        on: bool,
    },
    Read {
        targets: Vec<String>,
    },
    Table {
        inputs: Vec<String>,
        outputs: Vec<String>,
        #[serde(default)]
        expect: Option<Vec<String>>,
    },
    Bench {
        steps: Vec<BenchStep>,
    },
    // Files: always need the user's approval inside bitwerk.
    File {
        action: FileAction,
        #[serde(default)]
        path: Option<String>,
    },
    // Talk to the user.
    Say {
        text: String,
        #[serde(default)]
        show: Vec<String>,
    },
    Progress {
        text: String,
    },
    Ask {
        text: String,
        #[serde(default)]
        options: Vec<String>,
    },
    Done {
        text: String,
    },
    /// Status event of the AI tool, exactly as its hook received it.
    Hook {
        event: serde_json::Value,
    },
}

/// Filter of [`Command::Show`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowArgs {
    /// `[x, y, width, height]` in grid units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<[i32; 4]>,
    /// Only what is close to this component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near: Option<String>,
    /// Macro definition to show instead of the main circuit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_macro: Option<String>,
    /// First line to return, to page through long output.
    #[serde(default)]
    pub from: usize,
}

/// One operation and the input line it came from (1-based), for errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub line: u32,
    #[serde(flatten)]
    pub op: Op,
}

/// One change to the circuit. Components are named by label (`U1`) or number
/// (`#42`); pins as `U1.in0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// `add nand U1 at 12,3 [rot 90] [key=value ...]`
    Add {
        kind: String,
        label: String,
        at: [i32; 2],
        #[serde(default)]
        rot: u16,
        #[serde(default)]
        params: Vec<Param>,
    },
    /// `connect A.out U1.in0 [via 4,0 4,3]`
    Connect {
        from: String,
        to: String,
        #[serde(default)]
        via: Vec<[i32; 2]>,
    },
    /// `disconnect U1.in0`
    Disconnect { pin: String },
    /// `delete U1 U2`
    Delete { targets: Vec<String> },
    /// `move U1 to 20,3`
    Move { target: String, to: [i32; 2] },
    /// `rotate U1 90` (absolute)
    Rotate { target: String, rot: u16 },
    /// `set U1 inputs=3`
    Set { target: String, params: Vec<Param> },
    /// `label #42 U7`
    Label { target: String, label: String },
    /// `color Y green` (`default` clears it)
    Color { target: String, color: String },
    /// `note N1 "text" at 0,-4`
    Note { label: String, text: String, at: [i32; 2] },
    /// `mem RAM1 0x00 1F 2A`
    Mem { target: String, addr: u32, words: Vec<u16> },
}

/// A component setting, as written: `inputs=3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimAction {
    Run,
    Pause,
    Stop,
    Step { ticks: u32 },
    Speed { hz: u32 },
}

/// One step of a clocked test on a private copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum BenchStep {
    Set {
        target: String,
        on: bool,
    },
    Tick {
        count: u32,
    },
    /// `expect Q0=1 Q1=0`; values are `0`, `1`, `Z` or `X`.
    Expect {
        values: Vec<Param>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileAction {
    Save,
    Open,
    New,
    Import,
    Export,
}

/// One reply line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub v: u32,
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u64>,
    /// What `bwerk` prints.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The same as data, for `--json`. For [`Command::Hook`]: the JSON the
    /// hook must print, or null for nothing.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub result: serde_json::Value,
    /// Changes the user made since this session's last command.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub user_changes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorInfo>,
}

impl Reply {
    /// A success that prints `text`. The server fills in the id.
    #[must_use]
    pub fn success(text: impl Into<String>) -> Self {
        Self {
            v: VERSION,
            id: String::new(),
            ok: true,
            workspace: None,
            rev: None,
            text: text.into(),
            result: serde_json::Value::Null,
            user_changes: 0,
            error: None,
        }
    }

    /// A refusal. The server fills in the id.
    #[must_use]
    pub fn failure(error: ErrorInfo) -> Self {
        Self { ok: false, error: Some(error), ..Self::success("") }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference")]
const fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct ErrorInfo {
    pub code: ErrorCode,
    pub message: String,
    /// What to try instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Input line of the batch that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl ErrorInfo {
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), hint: None, line: None }
    }

    #[must_use]
    pub fn with_hint(self, hint: impl Into<String>) -> Self {
        Self { hint: Some(hint.into()), ..self }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Not a valid request.
    BadRequest,
    /// Wrong protocol version.
    Version,
    /// The session is unknown or has ended.
    UnknownSession,
    /// The project of this session is no longer open.
    WorkspaceClosed,
    /// The circuit changed since `if_rev`.
    Stale,
    /// bitwerk cannot answer now (a dialog is open, the user is dragging).
    Busy,
    Timeout,
    /// The access level, a pause or the user refused it.
    Denied,
    NotFound,
    /// The circuit refused the change.
    Invalid,
    TooLarge,
    /// Known command that this version does not support.
    Unsupported,
    Internal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_written_by_hand_is_read() {
        let read = |text: &str| serde_json::from_str::<Request>(text);
        let status = read(r#"{"v":1,"id":"1","cmd":"status"}"#).unwrap();
        assert_eq!(status.command, Command::Status);
        let apply = read(
            r#"{"v":1,"id":"c1","session":"s","cmd":"apply","if_rev":41,
                "args":{"title":"t","ops":[{"line":1,"op":"add","kind":"nand","label":"U1","at":[1,-2]}]}}"#,
        )
        .unwrap();
        assert_eq!(apply.if_rev, Some(41));
        let Command::Apply { ops, dry_run: false, .. } = &apply.command else { panic!("{apply:?}") };
        assert_eq!(ops[0].op.to_string(), "add nand U1 at 1,-2");
        assert_eq!(read(&serde_json::to_string(&apply).unwrap()).unwrap(), apply);
        assert!(read(r#"{"v":1,"id":"1","cmd":"explode"}"#).is_err());
    }

    #[test]
    fn a_reply_leaves_out_what_is_empty() {
        let reply = Reply { id: "7".into(), ..Reply::success("done") };
        assert_eq!(serde_json::to_string(&reply).unwrap(), r#"{"v":1,"id":"7","ok":true,"text":"done"}"#);
        let failure = Reply::failure(ErrorInfo::new(ErrorCode::Stale, "changed").with_hint("look again"));
        let text = serde_json::to_string(&failure).unwrap();
        assert!(text.contains(r#""code":"stale","message":"changed","hint":"look again""#), "{text}");
        assert_eq!(serde_json::from_str::<Reply>(&text).unwrap(), failure);
    }
}
