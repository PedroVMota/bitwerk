//! The input box.

use egui::{Event, ImeEvent, Key, KeyboardShortcut, Modifiers};

/// Enter sends, Shift+Enter adds a line.
pub const NEW_LINE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter);

/// The text being written, and what belongs to it.
#[derive(Debug, Default)]
pub struct Composer {
    pub text: String,
    /// What was in the box before a waiting message was edited.
    pub aside: String,
    /// The input method is in the middle of a character.
    pub composing: bool,
    /// Give the box the keyboard in the next frame.
    pub focus: bool,
    /// The text was replaced: put the cursor at its end.
    pub to_end: bool,
    /// The selection that the user does not want to mention.
    pub dismissed: Vec<String>,
    /// For the AI only, with the next message.
    pub note: Option<String>,
}

/// Was Enter pressed to send? An Enter that only confirms a composed
/// character, such as `´` + `e`, does not count.
pub fn enter_sends(events: &[Event], composing: &mut bool) -> bool {
    let mut sends = false;
    // Some systems report the key right after the text it confirmed.
    let mut just_committed = false;
    for event in events {
        match event {
            Event::Ime(ImeEvent::Preedit { text, .. }) => *composing = !text.is_empty(),
            Event::Ime(ImeEvent::Commit(text)) => {
                *composing = false;
                just_committed = !text.is_empty();
            }
            Event::Key { key: Key::Enter, pressed: true, modifiers, repeat: false, .. } => {
                let plain = !modifiers.shift && !modifiers.alt;
                if plain && !*composing && !just_committed {
                    sends = true;
                }
                just_committed = false;
            }
            _ => {}
        }
    }
    sends
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enter(modifiers: Modifiers, repeat: bool) -> Event {
        Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat, modifiers }
    }

    fn preedit(text: &str) -> Event {
        Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None })
    }

    fn commit(text: &str) -> Event {
        Event::Ime(ImeEvent::Commit(text.into()))
    }

    #[test]
    fn only_a_plain_enter_sends() {
        let sends = |events: &[Event]| enter_sends(events, &mut false);
        assert!(sends(&[enter(Modifiers::NONE, false)]));
        assert!(sends(&[enter(Modifiers::COMMAND, false)]));
        assert!(!sends(&[enter(Modifiers::SHIFT, false)]));
        assert!(!sends(&[enter(Modifiers::NONE, true)]), "a key that is held down");
        assert!(!sends(&[]));
    }

    #[test]
    fn composing_does_not_send() {
        let mut composing = false;
        // A dead key, over several frames.
        assert!(!enter_sends(&[preedit("´")], &mut composing));
        assert!(composing);
        assert!(!enter_sends(&[enter(Modifiers::NONE, false)], &mut composing));
        assert!(!enter_sends(&[preedit(""), commit("é")], &mut composing));
        assert!(!composing);
        assert!(enter_sends(&[enter(Modifiers::NONE, false)], &mut composing));
        // Enter chooses a candidate, and both arrive together.
        assert!(!enter_sends(&[preedit("ni"), commit("你"), enter(Modifiers::NONE, false)], &mut composing));
        // Given up with Esc.
        assert!(enter_sends(&[preedit("a"), preedit(""), enter(Modifiers::NONE, false)], &mut composing));
    }
}
