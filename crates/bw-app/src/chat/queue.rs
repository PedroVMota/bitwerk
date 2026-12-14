//! Messages written while the AI works, waiting to be sent.

use std::collections::VecDeque;

/// Most waiting messages.
pub const MAX_QUEUED: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Queued {
    pub id: u64,
    pub text: String,
    /// What was selected when it was written.
    pub selection: Vec<String>,
    /// For the AI only, such as which proposal it is about.
    pub note: Option<String>,
    /// The message of the conversation that is sent again, instead of adding
    /// a new one.
    pub again: Option<u64>,
}

/// Why messages wait although the AI could take one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The AI asked something; a message written before that would be taken
    /// for the answer.
    Question,
    Stopped,
    /// The last message failed, for example at the usage limit.
    Failed,
}

#[derive(Debug, Default)]
pub struct Queue {
    items: VecDeque<Queued>,
    next: u64,
    pub hold: Option<Hold>,
    /// The message that is being changed in the input box.
    editing: Option<u64>,
}

impl Queue {
    pub fn items(&self) -> impl ExactSizeIterator<Item = &Queued> {
        self.items.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= MAX_QUEUED
    }

    pub const fn editing(&self) -> Option<u64> {
        self.editing
    }

    /// Adds a message at the end; its `id` is given here.
    pub fn push(&mut self, message: Queued) {
        self.items.push_back(Queued { id: self.next, ..message });
        self.next += 1;
    }

    /// Adds a message that goes before all others.
    pub fn push_front(&mut self, message: Queued) {
        self.items.push_front(Queued { id: self.next, ..message });
        self.next += 1;
    }

    pub fn cancel(&mut self, id: u64) {
        self.items.retain(|q| q.id != id);
        if self.editing == Some(id) {
            self.editing = None;
        }
        if self.items.is_empty() {
            self.hold = None;
        }
    }

    /// Starts to change a message; its text, for the input box.
    pub fn edit(&mut self, id: u64) -> Option<String> {
        let text = self.items.iter().find(|q| q.id == id)?.text.clone();
        self.editing = Some(id);
        Some(text)
    }

    /// Ends the change. `None` leaves the message as it was; an empty text
    /// removes it.
    pub fn edited(&mut self, text: Option<String>) {
        let Some(id) = self.editing.take() else { return };
        match text {
            Some(text) if text.trim().is_empty() => self.cancel(id),
            Some(text) => {
                if let Some(item) = self.items.iter_mut().find(|q| q.id == id) {
                    item.text = text;
                }
            }
            None => {}
        }
    }

    /// The message to send now. Nothing is sent while one is being changed:
    /// a later one would overtake it.
    pub fn take(&mut self) -> Option<Queued> {
        if self.hold.is_some() || self.editing.is_some() {
            return None;
        }
        self.items.pop_front()
    }

    /// Holds the messages that are waiting now.
    pub fn hold(&mut self, why: Hold) {
        if !self.items.is_empty() {
            self.hold = Some(why);
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.hold = None;
        self.editing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(texts: &[&str]) -> Queue {
        let mut queue = Queue::default();
        for text in texts {
            queue.push(Queued { text: (*text).into(), ..Queued::default() });
        }
        queue
    }

    fn taken(queue: &mut Queue) -> Option<String> {
        queue.take().map(|q| q.text)
    }

    #[test]
    fn keeps_the_order_and_waits_while_one_is_edited() {
        let mut queue = queue(&["a", "b", "c"]);
        assert_eq!(queue.edit(1).as_deref(), Some("b"));
        assert_eq!(taken(&mut queue), None);
        queue.edited(Some("B".into()));
        queue.cancel(2);
        assert_eq!(taken(&mut queue).as_deref(), Some("a"));
        assert_eq!(taken(&mut queue).as_deref(), Some("B"));
        assert_eq!(taken(&mut queue), None);
    }

    #[test]
    fn an_edit_can_be_given_up_or_remove_the_message() {
        let mut queue = queue(&["a", "b"]);
        queue.edit(0);
        queue.edited(None);
        queue.edit(1);
        queue.edited(Some("  ".into()));
        assert_eq!(queue.items().map(|q| q.text.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(queue.edit(7), None);
        assert_eq!(queue.editing(), None);
    }

    #[test]
    fn a_hold_ends_with_the_last_message() {
        let mut empty = Queue::default();
        empty.hold(Hold::Stopped);
        assert_eq!(empty.hold, None, "nothing to hold");
        let mut queue = queue(&["a"]);
        queue.hold(Hold::Failed);
        assert_eq!(taken(&mut queue), None);
        queue.cancel(0);
        assert_eq!(queue.hold, None);
    }
}
