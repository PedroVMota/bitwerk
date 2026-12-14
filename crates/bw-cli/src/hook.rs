//! `bwerk hook`: forwards a status event of Claude Code to bitwerk.
//!
//! Claude Code waits for this command, so every problem ends quietly with
//! success: no bitwerk, no answer in time, or an event that is not JSON.

use std::io::Read as _;
use std::time::Duration;

use bw_proto::{Command, ENV_SOCKET, MAX_REQUEST};
use crossbeam_channel::bounded;
use serde_json::Value;

/// A person decides; bitwerk answers before Claude Code gives up at 600 s.
const APPROVAL: Duration = Duration::from_secs(590);
/// Every other event only informs.
const QUICK: Duration = Duration::from_secs(3);
/// Larger events are not worth reading.
const MAX_EVENT: u64 = 64 * 1024 * 1024;
/// Room for the rest of the request around the event.
const ENVELOPE: usize = 1024;

pub fn run() {
    // Only sessions started by bitwerk report to it.
    let Some(socket) = crate::variable(ENV_SOCKET) else { return };
    let Some(event) = read_event() else { return };
    let waits = event.get("hook_event_name").and_then(Value::as_str) == Some("PermissionRequest");
    let limit = if waits { APPROVAL } else { QUICK };
    let request = crate::new_request(crate::session(), Command::Hook { event: fit(event) });
    if let Ok(reply) = bw_ipc::request(socket.as_ref(), &request, limit)
        && reply.ok
        && !reply.result.is_null()
    {
        crate::print(&reply.result.to_string());
    }
}

/// Reads on a thread, so an input that never ends cannot hold Claude Code.
fn read_event() -> Option<Value> {
    let (send, event) = bounded(1);
    let reader = std::thread::Builder::new().name("bwerk-stdin".into()).spawn(move || {
        let mut bytes = Vec::new();
        let read = std::io::stdin().lock().take(MAX_EVENT).read_to_end(&mut bytes);
        let _ = send.send(read.ok().and_then(|_| serde_json::from_slice(&bytes).ok()));
    });
    reader.ok()?;
    event.recv_timeout(QUICK).ok().flatten()
}

/// Shortens long texts until the event fits into one request. An approval
/// for writing a large file must still reach the user.
fn fit(mut event: Value) -> Value {
    for longest in [64 * 1024, 4 * 1024, 256, 16] {
        if event.to_string().len() + ENVELOPE <= MAX_REQUEST {
            return event;
        }
        shorten(&mut event, longest);
    }
    event
}

fn shorten(value: &mut Value, longest: usize) {
    match value {
        Value::String(text) if text.len() > longest => {
            text.truncate(text.floor_char_boundary(longest));
            text.push_str("… [cut by bwerk]");
        }
        Value::Array(items) => items.iter_mut().for_each(|v| shorten(v, longest)),
        Value::Object(fields) => fields.values_mut().for_each(|v| shorten(v, longest)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_events_are_shortened_to_fit() {
        let small = serde_json::json!({ "hook_event_name": "Stop", "text": "é".repeat(1000) });
        assert_eq!(fit(small.clone()), small);
        let large = serde_json::json!({
            "hook_event_name": "PermissionRequest",
            "tool_input": { "file_path": "/a", "content": "é\n\"".repeat(MAX_REQUEST), "more": ["x".repeat(MAX_REQUEST)] },
        });
        let fitted = fit(large);
        assert!(fitted.to_string().len() < MAX_REQUEST);
        assert_eq!(fitted["hook_event_name"], "PermissionRequest");
        assert_eq!(fitted["tool_input"]["file_path"], "/a");
        assert!(fitted["tool_input"]["content"].as_str().unwrap().ends_with("[cut by bwerk]"));
    }
}
