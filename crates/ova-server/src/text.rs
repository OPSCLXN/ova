//! Cleaning what people type before it is stored and shown to others.
//!
//! Clients draw in a terminal, where control characters are commands: a name
//! containing an escape sequence could repaint someone else's screen, and
//! direction overrides can disguise one name as another. Clients defend
//! themselves too; refusing such characters at the door protects them all,
//! including future ones.

/// Whether `c` is invisible or acts on the text around it instead of showing
/// something.
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
                | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}'
        )
}

/// A one-line label (name, topic, reason): unsafe characters removed, runs of
/// spaces merged, trimmed. `None` if it is longer than `max` characters.
#[must_use]
pub fn clean_line(s: &str, max: usize) -> Option<String> {
    let spaced: String = s
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !is_unsafe(*c))
        .collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    (line.chars().count() <= max).then_some(line)
}

/// A message: line breaks kept, tabs turned into spaces, other unsafe characters
/// removed, blank edges trimmed. `None` if it is longer than `max` characters.
#[must_use]
pub fn clean_body(s: &str, max: usize) -> Option<String> {
    let unix = s.replace("\r\n", "\n").replace('\r', "\n");
    let body: String = unix
        .replace('\t', "    ")
        .chars()
        .filter(|c| *c == '\n' || !is_unsafe(*c))
        .collect();
    let body = body.trim_matches('\n').trim_end();
    (body.chars().count() <= max).then(|| body.to_string())
}

/// A file name safe to propose when saving: no directory part, no reserved
/// character, never empty.
#[must_use]
pub fn clean_file_name(s: &str, max: usize) -> String {
    let base = s.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = base
        .chars()
        .filter(|c| !is_unsafe(*c))
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let name: String = name.chars().take(max).collect();
    if name.is_empty() {
        "fichier".into()
    } else {
        name
    }
}

/// The handles mentioned in a message (`@sano`), without duplicates, at most
/// `max` of them.
#[must_use]
pub fn mentions(body: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut before = ' ';
    let mut rest = body;
    while let Some(at) = rest.find('@') {
        let previous = rest[..at].chars().next_back().unwrap_or(before);
        let after = &rest[at + 1..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let handle = after[..end].to_ascii_lowercase();
        // `alice@example.com` is an address, not a mention.
        if !handle.is_empty() && !previous.is_alphanumeric() && !out.contains(&handle) {
            out.push(handle);
            if out.len() == max {
                break;
            }
        }
        before = '@';
        rest = after;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_cannot_drive_a_terminal_or_hide_their_text() {
        assert_eq!(
            clean_line("\x1b[31mrouge\x07\u{202E}cba", 50).unwrap(),
            "[31mrougecba"
        );
        assert_eq!(clean_line("  a\t\n  b\u{200B} ", 50).unwrap(), "a b");
        assert_eq!(clean_line("\x1b\x07\u{FEFF}", 50).unwrap(), "");
        assert_eq!(
            clean_line("éèà", 3).unwrap(),
            "éèà",
            "characters, not bytes"
        );
        assert!(clean_line("abcd", 3).is_none());
    }

    #[test]
    fn emoji_sequences_survive() {
        // Family (joined with ZWJ) and a flag.
        for s in ["👨\u{200D}👩\u{200D}👧", "🇫🇷", "❤\u{FE0F}"] {
            assert_eq!(clean_line(s, 20).unwrap(), s);
            assert_eq!(clean_body(s, 20).unwrap(), s);
        }
    }

    #[test]
    fn messages_keep_their_layout() {
        assert_eq!(
            clean_body("\n\n  fn a() {\r\n\tb();\r}\n\n", 100).unwrap(),
            "  fn a() {\n    b();\n}"
        );
        assert_eq!(clean_body("a\x1b]0;titre\x07b", 100).unwrap(), "a]0;titreb");
        assert_eq!(clean_body(" \n \n", 10).unwrap(), "");
        assert!(clean_body(&"x".repeat(11), 10).is_none());
    }

    #[test]
    fn file_names_stay_in_their_directory() {
        for (from, to) in [
            ("../../etc/passwd", "passwd"),
            ("C:\\Users\\a\\photo.png", "photo.png"),
            ("..", "fichier"),
            ("", "fichier"),
            (".bashrc", "bashrc"),
            ("a:b?.txt", "a_b_.txt"),
            ("dossier/", "fichier"),
            ("vacances été.jpg", "vacances été.jpg"),
        ] {
            assert_eq!(clean_file_name(from, 100), to, "{from:?}");
        }
        assert_eq!(clean_file_name(&"x".repeat(300), 100).len(), 100);
    }

    #[test]
    fn finds_mentions_but_not_addresses() {
        assert_eq!(
            mentions("@sano et (@Bob_2), @sano ! ecris a a@b.fr @@x é@y @", 10),
            ["sano", "bob_2", "x"]
        );
        assert_eq!(mentions("@a @b @c", 2), ["a", "b"]);
        assert!(mentions("rien", 10).is_empty());
    }
}
