//! Claude Code's hook events, and the JSON that answers them.

use bw_term::clean_text;
use serde_json::{Value, json};

use crate::types::{ActionSummary, FailureReason};

/// The hooks that bitwerk asks for, and their time limits in seconds.
pub const HOOKS: [(&str, Option<u32>); 7] = [
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PermissionRequest", Some(600)),
    ("Stop", None),
    ("StopFailure", None),
    ("Interrupt", None),
    ("SessionEnd", None),
];

/// Longest error text passed to the user, in characters.
const MAX_DETAIL: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEvent {
    /// Claude's own session id, used to resume.
    pub session: String,
    pub kind: HookKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookKind {
    SessionStart,
    Prompt {
        text: String,
    },
    Permission(Permission),
    Stop {
        text: String,
    },
    StopFailure {
        reason: FailureReason,
        detail: String,
    },
    Interrupt,
    /// Session end and everything unknown: nothing to do.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    pub action: ActionSummary,
    /// Names exactly this action, for "Allow in this chat".
    pub key: String,
}

impl HookEvent {
    /// Reads an event. Missing fields are empty: hooks change between
    /// versions, and a status event must never be lost for that.
    pub fn parse(event: &Value) -> Self {
        let text = |name: &str| event[name].as_str().unwrap_or_default().to_owned();
        let kind = match event["hook_event_name"].as_str().unwrap_or_default() {
            "SessionStart" => HookKind::SessionStart,
            "UserPromptSubmit" => HookKind::Prompt { text: text("prompt") },
            "PermissionRequest" => HookKind::Permission(permission(&text("tool_name"), &event["tool_input"])),
            "Stop" => HookKind::Stop { text: text("last_assistant_message") },
            "StopFailure" => failure(&text("error"), &text("error_details"), &text("last_assistant_message")),
            "Interrupt" => HookKind::Interrupt,
            _ => HookKind::Other,
        };
        Self { session: text("session_id"), kind }
    }
}

fn permission(tool: &str, input: &Value) -> Permission {
    let field = |name: &str| input[name].as_str().unwrap_or_default().to_owned();
    let (title, detail) = match tool {
        "Bash" => ("Run a command".to_owned(), field("command")),
        "Read" => ("Read a file".to_owned(), field("file_path")),
        tool => (format!("Use {tool}"), String::new()),
    };
    // The explanation changes from one call to the next; it is not part of
    // the action.
    let explanation = field("description");
    let mut action = input.clone();
    if let Some(fields) = action.as_object_mut() {
        fields.remove("description");
    }
    // Show everything when there is more than the one known field: an unseen
    // option could change what the action does.
    let known = action.as_object().is_some_and(|fields| fields.len() == 1);
    let detail =
        if detail.is_empty() || !known { serde_json::to_string_pretty(&action).unwrap_or_default() } else { detail };
    let key = format!("{tool} {action}");
    Permission { action: ActionSummary { title, detail, explanation }, key }
}

fn failure(error: &str, details: &str, message: &str) -> HookKind {
    let reason = match error {
        "rate_limit" => FailureReason::UsageLimit,
        "authentication_failed" | "oauth_org_not_allowed" => FailureReason::LoginNeeded,
        "billing_error" => FailureReason::Billing,
        "overloaded" | "server_error" => FailureReason::ServerProblem,
        "invalid_request" => FailureReason::Rejected,
        "model_not_found" => FailureReason::ModelUnavailable,
        "max_output_tokens" => FailureReason::AnswerTooLong,
        _ => from_text(&format!("{error} {details} {message}").to_lowercase()),
    };
    // Claude's message for the user first; the details are more technical.
    let detail = if message.trim().is_empty() { details } else { message };
    HookKind::StopFailure { reason, detail: shorten(detail) }
}

/// For errors without a known name.
fn from_text(text: &str) -> FailureReason {
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&["usage limit", "session limit", "weekly limit", "rate limit", "rate_limit"]) {
        FailureReason::UsageLimit
    } else if has(&["log in", "login", "authenticat", "unauthorized", "oauth"]) {
        FailureReason::LoginNeeded
    } else if has(&["credit", "billing", "payment"]) {
        FailureReason::Billing
    } else if has(&["network", "connection", "connect", "timed out", "econn", "offline"]) {
        FailureReason::Offline
    } else if has(&["overloaded", "server error", "internal error"]) {
        FailureReason::ServerProblem
    } else {
        FailureReason::Unknown
    }
}

pub fn shorten(text: &str) -> String {
    let text = clean_text(text);
    let text = text.trim();
    match text.char_indices().nth(MAX_DETAIL) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

pub fn allow() -> Value {
    decision(&json!({ "behavior": "allow" }))
}

/// `interrupt` also ends the turn.
pub fn deny(message: &str, interrupt: bool) -> Value {
    let mut answer = json!({ "behavior": "deny", "message": message });
    if interrupt {
        answer["interrupt"] = json!(true);
    }
    decision(&answer)
}

fn decision(decision: &Value) -> Value {
    json!({
        "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision }
    })
}

pub fn context(text: &str) -> Value {
    json!({
        "hookSpecificOutput": { "hookEventName": "UserPromptSubmit", "additionalContext": text }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(event: impl std::borrow::Borrow<Value>) -> HookKind {
        HookEvent::parse(event.borrow()).kind
    }

    #[test]
    fn permission_shows_the_exact_action() {
        let event = json!({
            "session_id": "s", "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": { "command": "bwerk show > out.txt", "description": "Save the list" },
        });
        let HookKind::Permission(permission) = kind(event) else { panic!() };
        assert_eq!(permission.action.detail, "bwerk show > out.txt");
        assert_eq!(permission.action.explanation, "Save the list");
        assert_eq!(permission.key, r#"Bash {"command":"bwerk show > out.txt"}"#);

        // Options that are not shown on their own appear in full.
        let event = json!({
            "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": { "command": "ls", "run_in_background": true },
        });
        let HookKind::Permission(permission) = kind(event) else { panic!() };
        assert!(permission.action.detail.contains("run_in_background"));
    }

    #[test]
    fn failures_have_a_plain_reason() {
        let reason = |error: &str, message: &str| {
            let event = json!({
                "hook_event_name": "StopFailure", "error": error, "last_assistant_message": message,
            });
            let HookKind::StopFailure { reason, .. } = kind(event) else { panic!() };
            assert!(!reason.explain().is_empty());
            reason
        };
        assert_eq!(reason("rate_limit", ""), FailureReason::UsageLimit);
        assert_eq!(reason("authentication_failed", ""), FailureReason::LoginNeeded);
        assert_eq!(reason("overloaded", ""), FailureReason::ServerProblem);
        assert_eq!(reason("unknown", "Please run /login"), FailureReason::LoginNeeded);
        assert_eq!(reason("", "Connection error."), FailureReason::Offline);
        assert_eq!(reason("unknown", "?"), FailureReason::Unknown);
    }

    #[test]
    fn strange_events_are_harmless() {
        for event in [json!(null), json!([1]), json!({ "hook_event_name": 3 })] {
            assert_eq!(kind(event), HookKind::Other);
        }
        assert_eq!(
            kind(json!({ "hook_event_name": "PermissionRequest" })),
            HookKind::Permission(permission("", &Value::Null))
        );
        assert_eq!(shorten(&"é".repeat(600)).chars().count(), 501);
        assert_eq!(shorten(" a\x1b[1mb "), "a[1mb");
    }
}
