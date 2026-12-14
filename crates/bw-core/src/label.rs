//! Component labels (`U1`, `clk_div`): optional names, unique within one
//! circuit, so a person or a tool can refer to a component without its
//! number. They live in a side table (a circuit without labels pays
//! nothing for them) and never affect the simulation.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::component::ComponentId;

/// Maximum length of a component label (ASCII characters).
pub const MAX_LABEL_LEN: usize = 32;

/// Is `s` usable as a component label? A letter or `_`, then letters,
/// digits and `_`; ASCII only, at most [`MAX_LABEL_LEN`] characters. Labels
/// are case-sensitive.
#[must_use]
pub fn is_valid_label(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() <= MAX_LABEL_LEN
        && b.first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// An invalid label as shown in an error: escaped and cut short, because it
/// may come from a hostile file.
pub(crate) fn excerpt(s: &str) -> String {
    let mut out: String = s.chars().take(MAX_LABEL_LEN).flat_map(char::escape_debug).collect();
    if s.chars().nth(MAX_LABEL_LEN).is_some() {
        out.push('…');
    }
    out
}

/// The labels of one circuit, indexed both ways. Every change keeps both
/// maps in step.
#[derive(Debug, Clone, Default)]
pub(crate) struct Labels {
    by_id: BTreeMap<ComponentId, Arc<str>>,
    by_name: HashMap<Arc<str>, ComponentId>,
}

impl PartialEq for Labels {
    fn eq(&self, o: &Self) -> bool {
        self.by_id == o.by_id
    }
}

impl Labels {
    pub(crate) fn get(&self, id: ComponentId) -> Option<&Arc<str>> {
        self.by_id.get(&id)
    }

    pub(crate) fn find(&self, label: &str) -> Option<ComponentId> {
        self.by_name.get(label).copied()
    }

    /// In id order.
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (ComponentId, &Arc<str>)> {
        self.by_id.iter().map(|(&id, l)| (id, l))
    }

    /// Replaces the label of `id`. The caller has checked that no other
    /// component uses it.
    pub(crate) fn set(&mut self, id: ComponentId, label: Option<Arc<str>>) {
        if let Some(old) = self.by_id.remove(&id) {
            self.by_name.remove(&old);
        }
        if let Some(l) = label {
            self.by_id.insert(id, Arc::clone(&l));
            self.by_name.insert(l, id);
        }
    }
}
