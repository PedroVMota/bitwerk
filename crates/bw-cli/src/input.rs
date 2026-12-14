//! Standard input: texts, batches and bench steps.

use std::io::{IsTerminal as _, Read as _};

use bw_proto::{Line, MAX_OPS, MAX_REQUEST, lines};
use serde_json::Value;

use crate::Failure;

/// Reads all of standard input. Refuses a keyboard, where the command would
/// seem to hang.
pub fn read_stdin() -> Result<String, Failure> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(Failure::Usage("nothing on standard input; write it after the command with <<'EOF' … EOF".into()));
    }
    let mut bytes = Vec::new();
    let max = u64::try_from(MAX_REQUEST).unwrap_or(u64::MAX);
    let read = stdin.lock().take(max + 1).read_to_end(&mut bytes);
    read.map_err(|e| Failure::Usage(format!("cannot read standard input: {e}")))?;
    if bytes.len() > MAX_REQUEST {
        return Err(Failure::Usage(format!("standard input is too large, at most {MAX_REQUEST} bytes")));
    }
    String::from_utf8(bytes).map_err(|_| Failure::Usage("standard input is not UTF-8 text".into()))
}

/// The operations of a batch: lines, or a JSON array as on the socket.
pub fn operations(text: &str) -> Result<Vec<Line>, Failure> {
    let ops = if text.trim_start().starts_with('[') {
        json_operations(text)?
    } else {
        lines::parse(text).map_err(|e| Failure::Usage(e.to_string()))?
    };
    if ops.is_empty() {
        return Err(Failure::Usage("the batch is empty; write one change per line on standard input".into()));
    }
    Ok(ops)
}

fn json_operations(text: &str) -> Result<Vec<Line>, Failure> {
    let values: Vec<Value> =
        serde_json::from_str(text).map_err(|e| Failure::Usage(format!("not a JSON array of operations: {e}")))?;
    if values.len() > MAX_OPS {
        return Err(Failure::Usage(format!("too many operations, at most {MAX_OPS} fit in one batch")));
    }
    let numbered = (1u32..).zip(values).map(|(n, mut value)| {
        if let Some(fields) = value.as_object_mut() {
            fields.entry("line").or_insert_with(|| n.into());
        }
        serde_json::from_value(value).map_err(|e| Failure::Usage(format!("operation {n}: {e}")))
    });
    numbered.collect()
}
