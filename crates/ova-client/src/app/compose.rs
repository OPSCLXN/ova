//! Writing messages: the text, the files that go with it, and help with names
//! and emojis.

use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use ova_proto::{Attachment, MessageId};
use ova_term::{Key, KeyCode};
use ova_ui::{fuzzy, Editor};

use super::emoji;

/// Longest message the server accepts.
pub const MAX_MESSAGE: usize = 4000;

/// Most files with a message.
pub const MAX_FILES: usize = 10;

/// Suggestions shown at once.
const MAX_CHOICES: usize = 6;

/// What the text will be.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// A new message.
    #[default]
    New,
    /// An answer to this message.
    Reply(MessageId),
    /// The new text of this message.
    Edit(MessageId),
}

/// A file to go with the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    /// Local number.
    pub key: u64,
    /// Its name.
    pub name: String,
    /// Its size.
    pub size: u64,
    /// How far it is.
    pub state: StagedState,
    /// It is sent for as long as this is held.
    pub wanted: Arc<()>,
}

/// How far a file is on its way to the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagedState {
    /// This many bytes were sent.
    Sending(u64),
    /// It is there.
    Ready(Attachment),
    /// It could not be sent, for this reason.
    Failed(String),
}

/// A suggestion to complete a word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// What it would write.
    pub insert: String,
    /// What it is.
    pub label: String,
}

/// Suggestions to complete the word being typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// Where that word is.
    range: Range<usize>,
    /// The suggestions, best first.
    pub choices: Vec<Choice>,
    /// The current one.
    pub selected: usize,
}

/// Someone who can be mentioned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// Their handle.
    pub handle: String,
    /// Their name here.
    pub name: String,
}

/// A message being written.
#[derive(Clone, Debug)]
pub struct Composer {
    /// Its text.
    pub editor: Editor,
    /// What it will be.
    pub mode: Mode,
    /// The files that go with it.
    pub files: Vec<Staged>,
    /// To be sent as soon as the files are there.
    pub waiting: bool,
    /// Help with the word being typed.
    pub completion: Option<Completion>,
    /// When others were last told that the user is typing.
    pub announced: Option<Instant>,
    /// The message put aside while another is being changed.
    aside: String,
    /// The word for which help was refused.
    refused: Option<usize>,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            editor: Editor::paragraph(MAX_MESSAGE),
            mode: Mode::New,
            files: Vec::new(),
            waiting: false,
            completion: None,
            announced: None,
            aside: String::new(),
            refused: None,
        }
    }
}

impl Composer {
    /// Whether there is nothing in it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.editor.is_empty() && self.files.is_empty()
    }

    /// Begin changing a message already sent.
    pub fn edit(&mut self, message: MessageId, body: &str) {
        if !matches!(self.mode, Mode::Edit(_)) {
            self.aside = self.editor.take();
        }
        self.mode = Mode::Edit(message);
        self.editor.take();
        self.editor.insert(body);
        self.completion = None;
    }

    /// Begin answering a message.
    pub fn reply(&mut self, message: MessageId) {
        self.back_to_new();
        self.mode = Mode::Reply(message);
    }

    /// Give up answering or changing a message. Returns whether that was the
    /// case.
    pub fn back_to_new(&mut self) -> bool {
        let edited = matches!(self.mode, Mode::Edit(_));
        if edited {
            self.editor.take();
            let aside = std::mem::take(&mut self.aside);
            self.editor.insert(&aside);
        }
        self.completion = None;
        std::mem::take(&mut self.mode) != Mode::New
    }

    /// Whether all files are on the server.
    #[must_use]
    pub fn files_ready(&self) -> bool {
        self.files
            .iter()
            .all(|f| matches!(f.state, StagedState::Ready(_)))
    }

    /// Whether some files could not be sent.
    #[must_use]
    pub fn files_failed(&self) -> bool {
        self.files
            .iter()
            .any(|f| matches!(f.state, StagedState::Failed(_)))
    }

    /// Take the message to send it, leaving nothing.
    pub fn take(&mut self) -> (String, Vec<Attachment>, Option<MessageId>) {
        let reply_to = match self.mode {
            Mode::Reply(id) => Some(id),
            _ => None,
        };
        let files = std::mem::take(&mut self.files);
        let files = files.into_iter().filter_map(|f| match f.state {
            StagedState::Ready(a) => Some(a),
            _ => None,
        });
        let taken = (self.editor.take(), files.collect(), reply_to);
        *self = Self::default();
        taken
    }

    /// Handle a key meant for the suggestions, if there are any.
    pub fn help_key(&mut self, key: Key) -> bool {
        let Some(help) = &mut self.completion else {
            return false;
        };
        if !key.mods.is_empty() {
            return false;
        }
        let last = help.choices.len() - 1;
        match key.code {
            KeyCode::Up if help.selected == 0 => help.selected = last,
            KeyCode::Up => help.selected -= 1,
            KeyCode::Down if help.selected == last => help.selected = 0,
            KeyCode::Down => help.selected += 1,
            KeyCode::Tab | KeyCode::Enter => {
                let insert = format!("{} ", help.choices[help.selected].insert);
                let range = help.range.clone();
                self.completion = None;
                self.editor.replace(range, &insert);
            }
            KeyCode::Esc => {
                self.refused = Some(help.range.start);
                self.completion = None;
            }
            _ => return false,
        }
        true
    }

    /// The word before the cursor, and where it is.
    fn word(&self) -> (Range<usize>, &str) {
        let before = &self.editor.text()[..self.editor.position()];
        let start = before.rfind(|c: char| c.is_whitespace()).map_or(0, |i| {
            i + before[i..].chars().next().map_or(1, char::len_utf8)
        });
        (start..before.len(), &before[start..])
    }

    /// Whether the word before the cursor is about someone: only then is it worth
    /// going through everyone.
    #[must_use]
    pub fn names_someone(&self) -> bool {
        self.word().1.starts_with('@')
    }

    /// Look for suggestions for the word before the cursor, among these people if it is
    /// about someone.
    pub fn suggest(&mut self, people: &[Person]) {
        self.completion = None;
        let (range, word) = self.word();
        if self.refused == Some(range.start) && !word.is_empty() {
            return;
        }
        let choices: Vec<Choice> = if let Some(name) = word.strip_prefix('@') {
            let texts = people.iter().map(|p| format!("{} {}", p.handle, p.name));
            fuzzy::rank(name, texts)
                .into_iter()
                .take(MAX_CHOICES)
                .map(|i| Choice {
                    insert: format!("@{}", people[i].handle),
                    label: people[i].name.clone(),
                })
                .collect()
        } else if let Some(name) = word.strip_prefix(':').filter(|n| {
            n.chars().count() >= 2 && n.chars().all(|c| c.is_alphanumeric() || c == '_')
        }) {
            emoji::find(name)
                .take(MAX_CHOICES)
                .map(|e| Choice {
                    insert: e.sign.into(),
                    label: e.name().into(),
                })
                .collect()
        } else {
            Vec::new()
        };
        // Once written in full there is nothing left to complete.
        let done = choices.first().is_some_and(|c| c.insert == word);
        self.refused = None;
        if !choices.is_empty() && !done {
            self.completion = Some(Completion {
                range,
                choices,
                selected: 0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people() -> Vec<Person> {
        [("alice", "Alice"), ("bob", "Bobby"), ("elise", "Élise D.")]
            .map(|(handle, name)| Person {
                handle: handle.into(),
                name: name.into(),
            })
            .to_vec()
    }

    fn typed(text: &str) -> Composer {
        let mut c = Composer::default();
        c.editor.insert(text);
        c.suggest(&people());
        c
    }

    fn press(c: &mut Composer, code: KeyCode) -> bool {
        c.help_key(Key::new(code, ova_term::Modifiers::NONE))
    }

    #[test]
    fn names_are_completed() {
        let mut c = typed("salut @li");
        let labels: Vec<_> = c
            .completion
            .as_ref()
            .unwrap()
            .choices
            .iter()
            .map(|c| c.label.as_str())
            .collect();
        assert_eq!(labels.len(), 2, "{labels:?}");
        assert!(press(&mut c, KeyCode::Down));
        assert!(press(&mut c, KeyCode::Up));
        assert!(press(&mut c, KeyCode::Tab));
        assert!(c.editor.text().starts_with("salut @") && c.editor.text().ends_with(' '));
        assert!(!press(&mut c, KeyCode::Tab), "nothing left to complete");
        assert!(typed("écrire à a@b").completion.is_none());
        assert!(typed("@alice").completion.is_none(), "already written");
        assert_eq!(typed("@").completion.unwrap().choices.len(), 3);
    }

    #[test]
    fn help_can_be_refused() {
        let mut c = typed("@bo");
        assert!(press(&mut c, KeyCode::Esc));
        c.editor.insert("b");
        c.suggest(&people());
        assert!(c.completion.is_none(), "not for this word again");
        c.editor.insert("x @a");
        c.suggest(&people());
        assert!(c.completion.is_some());
    }

    #[test]
    fn emojis_are_found_by_name() {
        let mut c = typed("bravo :coeur");
        assert!(press(&mut c, KeyCode::Enter));
        assert_eq!(c.editor.text(), "bravo ❤️ ");
        assert!(typed("il est 12:30").completion.is_none());
        assert!(typed("note :a").completion.is_none());
    }

    #[test]
    fn a_message_being_written_survives_changing_another() {
        let mut c = typed("brouillon");
        c.edit(5, "ancien");
        assert_eq!((c.editor.text(), c.mode), ("ancien", Mode::Edit(5)));
        c.edit(6, "autre");
        assert!(c.back_to_new());
        assert_eq!((c.editor.text(), c.mode), ("brouillon", Mode::New));
        assert!(!c.back_to_new());
        c.reply(7);
        assert_eq!(c.take(), ("brouillon".into(), vec![], Some(7)));
        assert!(c.is_empty() && c.mode == Mode::New);
    }
}
