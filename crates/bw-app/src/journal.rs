//! The document's change counter and a short log of who changed what.
//!
//! [`Journal::rev`] rises with **every** change of the document: edits,
//! switches, undo / redo and replacing the project. (`BitwerkApp::revision`
//! is something else: the version of the circuit the render scene and the
//! simulator are at, which a toggled switch does not change.) It never goes
//! back, not even when another project is opened.
//!
//! The log says what happened in plain words (`moved U1`) with the author of
//! each change, for readers that were not looking: an AI session asks what
//! the user did since its last command. Edits of the same kind made in one
//! UI pass share one entry; only the last [`MAX_CHANGES`] entries are kept.

use std::collections::VecDeque;
use std::sync::Arc;

use bw_core::{Applied, Circuit, ComponentId, Edit};

/// Most log entries kept.
pub const MAX_CHANGES: usize = 1_000;
/// Most components named in one entry; the rest are counted.
const MAX_NAMES: usize = 5;

/// Who made a change.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    User,
    Ai(Arc<AiOrigin>),
}

/// The AI session behind a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiOrigin {
    /// Identifies the session (two sessions may have the same name).
    pub session: String,
    /// Shown to the user.
    pub name: String,
    /// The user's request the change belongs to.
    pub request: Option<String>,
}

impl Origin {
    /// An AI session, optionally with the request being worked on.
    #[must_use]
    pub fn ai(session: &str, name: &str, request: Option<&str>) -> Self {
        Self::Ai(Arc::new(AiOrigin {
            session: session.to_string(),
            name: name.to_string(),
            request: request.map(str::to_string),
        }))
    }

    #[must_use]
    pub fn as_ai(&self) -> Option<&AiOrigin> {
        match self {
            Self::User => None,
            Self::Ai(a) => Some(a),
        }
    }
}

/// What an entry of the log is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    /// The circuit is another one.
    Circuit,
    /// Only a switch was turned on or off.
    Switch,
    /// Nothing in the circuit, such as a proposal.
    Talk,
}

/// One entry of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// [`Journal::rev`] right after it.
    pub rev: u64,
    pub origin: Origin,
    /// Without the author, e.g. `moved U1 and U2`.
    pub text: String,
    pub about: About,
}

/// What an edit does, in words, before its subjects are known to the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phrase {
    /// `moved`; complete sentences for edits without a subject.
    verb: String,
    /// `U1`; `None` for edits that are only counted (wires).
    subject: Option<String>,
    /// ` in macro 'Counter'`, or empty.
    place: String,
}

/// The entry edits are still being added to.
struct Open {
    rev: u64,
    origin: Origin,
    verb: String,
    place: String,
    names: Vec<String>,
    count: usize,
}

impl Open {
    fn text(&self) -> String {
        let more = self.count.saturating_sub(self.names.len());
        let Some((last, others)) = self.names.split_last() else {
            let times = if self.count > 1 { format!(" (×{})", self.count) } else { String::new() };
            return format!("{}{times}{}", self.verb, self.place);
        };
        let names = if more > 0 {
            format!("{} and {more} more", self.names.join(", "))
        } else if others.is_empty() {
            last.clone()
        } else {
            format!("{} and {last}", others.join(", "))
        };
        format!("{} {names}{}", self.verb, self.place)
    }
}

/// Change counter and log of the open document.
#[derive(Default)]
pub struct Journal {
    rev: u64,
    log: VecDeque<Change>,
    open: Option<Open>,
    /// Highest `rev` of an entry that was dropped from the log.
    dropped: u64,
}

impl Journal {
    /// Number of changes so far.
    #[must_use]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// One change described by a whole sentence.
    pub fn record(&mut self, origin: &Origin, text: impl Into<String>) {
        self.add(origin, text.into(), About::Circuit);
    }

    /// A switch that was turned on or off.
    pub fn record_switch(&mut self, origin: &Origin, name: &str, on: bool) {
        self.add(origin, format!("turned {name} {}", if on { "on" } else { "off" }), About::Switch);
    }

    /// Something worth knowing that leaves the circuit as it is.
    pub fn record_talk(&mut self, origin: &Origin, text: impl Into<String>) {
        self.add(origin, text.into(), About::Talk);
    }

    fn add(&mut self, origin: &Origin, text: String, about: About) {
        self.close();
        self.rev += 1;
        self.push(Change { rev: self.rev, origin: origin.clone(), text, about });
    }

    /// One applied edit. Consecutive edits that differ only in their subject
    /// share an entry, until [`Self::close`].
    pub fn record_edit(&mut self, origin: &Origin, phrase: Phrase) {
        self.rev += 1;
        let Phrase { verb, subject, place } = phrase;
        let same = self.open.as_ref().is_some_and(|o| {
            o.verb == verb && o.place == place && o.origin == *origin && o.names.is_empty() == subject.is_none()
        });
        if !same {
            self.close();
        }
        let o = self.open.get_or_insert_with(|| Open {
            rev: 0,
            origin: origin.clone(),
            verb,
            place,
            names: Vec::new(),
            count: 0,
        });
        o.rev = self.rev;
        match subject {
            // The same part again (rotated twice): still one part.
            Some(s) if o.names.last() == Some(&s) => {}
            Some(s) => {
                o.count += 1;
                if o.names.len() < MAX_NAMES {
                    o.names.push(s);
                }
            }
            None => o.count += 1,
        }
    }

    /// Ends the entry being added to (the end of a UI pass).
    pub fn close(&mut self) {
        if let Some(o) = self.open.take() {
            let text = o.text();
            self.push(Change { rev: o.rev, origin: o.origin, text, about: About::Circuit });
        }
    }

    fn push(&mut self, c: Change) {
        if self.log.len() >= MAX_CHANGES
            && let Some(old) = self.log.pop_front()
        {
            self.dropped = old.rev;
        }
        self.log.push_back(c);
    }
}

impl Journal {
    /// Entries newer than `rev`, oldest first. Call [`Self::close`] first if
    /// edits may have been made in this UI pass.
    pub fn since(&self, rev: u64) -> impl Iterator<Item = &Change> {
        let from = self.log.partition_point(|c| c.rev <= rev);
        self.log.iter().skip(from)
    }

    /// Does [`Self::since`]`(rev)` list everything, or are its oldest
    /// entries gone?
    #[must_use]
    pub fn complete_since(&self, rev: u64) -> bool {
        rev >= self.dropped
    }

    /// How many changes of the circuit newer than `rev` are the user's.
    #[must_use]
    pub fn user_changes_since(&self, rev: u64) -> usize {
        self.since(rev).filter(|c| c.origin == Origin::User && c.about != About::Talk).count()
    }
}

/// `U1`, or `NAND #42` without a label (`#42` if there is no such part).
#[must_use]
pub fn component_name(c: &Circuit, id: ComponentId) -> String {
    match (c.label(id), c.component(id)) {
        (Some(l), _) => l.to_string(),
        (None, Some(comp)) => format!("{} #{}", comp.kind.label(), id.0),
        (None, None) => format!("#{}", id.0),
    }
}

impl Phrase {
    /// Describes `edit`, about to be applied to `c`; `place` is added at the
    /// end. An added component is named by [`Self::applied`].
    #[must_use]
    pub fn of(edit: &Edit, c: &Circuit, place: &str) -> Self {
        let name = |id: ComponentId| Some(component_name(c, id));
        let macro_name = |id| c.macros().def(id).map(|d| format!("'{}'", d.name));
        let (verb, subject) = match edit {
            Edit::AddComponent { .. } => ("added", None),
            Edit::RemoveComponent(id) => ("deleted", name(*id)),
            Edit::MoveComponent(id, _) => ("moved", name(*id)),
            Edit::SetRotation(id, _) => ("rotated", name(*id)),
            Edit::SetKind(id, _) => ("changed", name(*id)),
            Edit::AddWire { .. } => ("drew a wire", None),
            Edit::RemoveSegment(_) => ("deleted a wire", None),
            Edit::MoveNode(..) | Edit::DragSegment(..) => ("moved a wire", None),
            Edit::SetMemoryWord { id, .. } | Edit::SetMemory { id, .. } => ("changed the contents of", name(*id)),
            Edit::DefineMacro { id, def } => match macro_name(*id) {
                Some(old) => ("changed macro", Some(old)),
                None => ("added macro", Some(format!("'{}'", def.name))),
            },
            Edit::RemoveMacro(id) => ("removed macro", Some(macro_name(*id).unwrap_or_default())),
            Edit::SetColor(id, _) => ("recoloured", name(*id)),
            Edit::SetNote { id, .. } => ("edited the text of", name(*id)),
            Edit::SetEvalMode(_) => ("changed the simulation mode", None),
            Edit::SetLabel(id, Some(l)) => ("labelled", name(*id).map(|n| format!("{n} as {l}"))),
            Edit::SetLabel(id, None) => ("removed the label of", name(*id)),
        };
        Self { verb: verb.to_string(), subject, place: place.to_string() }
    }

    /// Completes the description of an added component, now that `c` has it.
    #[must_use]
    pub fn applied(mut self, edit: &Edit, applied: &Applied, c: &Circuit) -> Self {
        if matches!(edit, Edit::AddComponent { .. }) {
            self.subject = applied.component().map(|id| component_name(c, id));
        }
        self
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::many_single_char_names, reason = "short test fixtures")]
    use super::*;
    use bw_core::{ComponentKind, GridPos, Rotation};

    fn led(c: &mut Circuit) -> ComponentId {
        c.add_component(ComponentKind::Led, GridPos::new(0, 0), Rotation::R0).expect("room")
    }

    /// Applies an edit and logs it like the app does.
    fn edit(j: &mut Journal, c: &mut Circuit, origin: &Origin, e: &Edit) {
        let p = Phrase::of(e, c, "");
        let a = c.apply(e).expect("edit applies");
        j.record_edit(origin, p.applied(e, &a, c));
    }

    fn texts(j: &Journal, rev: u64) -> Vec<&str> {
        j.since(rev).map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn edits_are_described_and_counted() {
        let (mut j, mut c) = (Journal::default(), Circuit::new());
        let user = Origin::User;
        let (a, b) = (led(&mut c), led(&mut c));
        edit(&mut j, &mut c, &user, &Edit::SetLabel(a, Some("U1".into())));
        edit(&mut j, &mut c, &user, &Edit::MoveComponent(a, GridPos::new(5, 0)));
        edit(&mut j, &mut c, &user, &Edit::MoveComponent(b, GridPos::new(9, 0)));
        j.close();
        let add = Edit::AddComponent { kind: ComponentKind::Not, pos: GridPos::new(0, 9), rotation: Rotation::R0 };
        edit(&mut j, &mut c, &user, &add);
        edit(&mut j, &mut c, &user, &Edit::RemoveComponent(a));
        j.close();
        assert_eq!(j.rev(), 5, "every edit counts");
        assert_eq!(texts(&j, 0), ["labelled LED #0 as U1", "moved U1 and LED #1", "added NOT #2", "deleted U1"]);
        assert_eq!(texts(&j, 3), ["added NOT #2", "deleted U1"]);
        assert!(texts(&j, 5).is_empty());
    }

    #[test]
    fn long_lists_are_cut_and_wires_are_counted() {
        let mut j = Journal::default();
        let phrase = |verb: &str, subject: Option<String>| Phrase { verb: verb.into(), subject, place: String::new() };
        for i in 0..8 {
            j.record_edit(&Origin::User, phrase("deleted", Some(format!("U{i}"))));
        }
        for _ in 0..3 {
            j.record_edit(&Origin::User, phrase("drew a wire", None));
        }
        j.close();
        assert_eq!(texts(&j, 0), ["deleted U0, U1, U2, U3, U4 and 3 more", "drew a wire (×3)"]);
        assert_eq!(j.rev(), 11);
    }

    #[test]
    fn authors_are_kept_apart() {
        let mut j = Journal::default();
        let ai = Origin::ai("s1", "Assistant", Some("r1"));
        j.record(&Origin::User, "moved U1");
        j.record(&ai, "add carry");
        j.record(&Origin::User, "turned A on");
        assert_eq!((j.user_changes_since(0), j.user_changes_since(1), j.user_changes_since(3)), (2, 1, 0));
        let who: Vec<_> = j.since(0).map(|c| c.origin.as_ai().map(|a| a.name.as_str())).collect();
        assert_eq!(who, [None, Some("Assistant"), None]);
    }

    #[test]
    fn the_log_is_bounded_and_says_so() {
        let mut j = Journal::default();
        for i in 0..MAX_CHANGES + 10 {
            j.record(&Origin::User, format!("change {i}"));
        }
        assert_eq!(j.since(0).count(), MAX_CHANGES);
        assert!(!j.complete_since(9) && j.complete_since(10));
        assert_eq!(j.since(10).next().map(|c| c.rev), Some(11));
    }
}
