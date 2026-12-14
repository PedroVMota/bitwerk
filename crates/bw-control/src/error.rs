//! Errors of the circuit model, in the words the AI uses.

use bw_core::{CircuitError, PinRef};
use bw_proto::{ErrorCode, ErrorInfo};

use crate::names::Names;

pub(crate) fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Invalid, message)
}

pub(crate) fn not_found(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new(ErrorCode::NotFound, message)
}

pub(crate) fn unsupported(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Unsupported, message)
}

pub(crate) fn too_large(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new(ErrorCode::TooLarge, message)
}

/// Turns an error of [`bw_core::Circuit::apply`] into a message with labels
/// and pin names. `names` describes the circuit the edit was refused by.
#[must_use]
pub fn explain(names: &Names<'_>, e: &CircuitError) -> ErrorInfo {
    let pin = |p: &PinRef| names.pin(*p);
    match e {
        CircuitError::TwoDrivers(a, b) => invalid(format!("{} and {} would drive the same net", pin(a), pin(b)))
            .with_hint(format!(
                "only tri-state outputs may share a net; disconnect one of them first, for example `disconnect {}`",
                pin(a)
            )),
        CircuitError::NoSuchComponent(id) => not_found(format!("component #{} does not exist", id.0)),
        CircuitError::NoSuchPin(p) => not_found(format!("{} has no pin number {}", names.of(p.component), p.pin)),
        CircuitError::InvalidComponent(id) => invalid(format!("{} cannot have these settings", names.of(*id))),
        CircuitError::DuplicateLabel { label, owner } => {
            let kind =
                names.circuit().component(*owner).map_or_else(String::new, |c| format!(" ({})", names.word(&c.kind)));
            invalid(format!("the label {label} is already used by #{}{kind}", owner.0))
                .with_hint("labels are unique; choose another one")
        }
        CircuitError::InvalidLabel { label, .. } => bad_label(label),
        CircuitError::NotAMemory(id) => {
            invalid(format!("{} is not a memory", names.of(*id))).with_hint("only ram and rom components have contents")
        }
        CircuitError::AddressOutOfRange { addr } => invalid(format!("address 0x{addr:X} is outside the memory")),
        CircuitError::NotAText(id) => invalid(format!("{} is not a note", names.of(*id))),
        CircuitError::BadNote(_) => invalid(format!(
            "the text of a note has at most {} bytes and {} lines, without control characters",
            bw_core::note::MAX_NOTE_BYTES,
            bw_core::note::MAX_NOTE_LINES
        )),
        CircuitError::SameNode => invalid("a wire needs two different pins"),
        CircuitError::TooManyVertices => too_large(format!("a wire has at most {} points", bw_core::MAX_WIRE_VERTICES))
            .with_hint("leave out `via`: bitwerk then finds a path"),
        CircuitError::MacroTooLarge { .. } | CircuitError::TooManyMacros | CircuitError::IdSpaceExhausted => {
            too_large(e.to_string())
        }
        other => invalid(other.to_string()),
    }
}

pub(crate) fn bad_label(label: &str) -> ErrorInfo {
    invalid(format!("`{}` is not a valid label", shown(label))).with_hint(format!(
        "use a letter or _ first, then letters, digits and _ (at most {} characters), such as U1",
        bw_core::MAX_LABEL_LEN
    ))
}

/// Text from outside, as quoted in a message: escaped, cut when it is long.
pub(crate) fn shown(word: &str) -> String {
    let mut out: String = word.chars().take(40).flat_map(char::escape_debug).collect();
    if word.chars().nth(40).is_some() {
        out.push('…');
    }
    out
}
