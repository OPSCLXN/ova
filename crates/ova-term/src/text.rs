//! Text as a terminal sees it: grapheme clusters, each one or two cells wide.
//!
//! All text on its way to the screen goes through [`clusters`], which also makes
//! it harmless: control characters could otherwise carry escape sequences, and
//! direction overrides make a message show something else than it says.
//!
//! The character tables are rented (`unicode-segmentation`, `unicode-width`).

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Characters that never reach the terminal.
#[must_use]
pub fn is_forbidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{AD}' | '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// Cut `text` into what the reader perceives as characters, each with its width
/// in cells (1 or 2). Invisible and dangerous characters are left out.
pub fn clusters(text: &str) -> impl Iterator<Item = (&str, u16)> {
    let mut rest = text;
    std::iter::from_fn(move || loop {
        let bytes = rest.as_bytes();
        // Nearly everything is ASCII, where a character is a byte unless a
        // combining mark follows.
        let len = match bytes {
            [] => return None,
            [a, b, ..] if a.is_ascii() && b.is_ascii() => 1,
            _ => rest.graphemes(true).next().map_or(bytes.len(), str::len),
        };
        let (cluster, after) = rest.split_at(len);
        rest = after;
        if let Some(width) = cluster_width(cluster) {
            return Some((cluster, width));
        }
    })
}

fn cluster_width(cluster: &str) -> Option<u16> {
    if let [b] = cluster.as_bytes() {
        return (0x20..0x7f).contains(b).then_some(1);
    }
    if cluster.chars().any(is_forbidden) {
        return None;
    }
    match cluster.width() {
        0 => None,
        w => Some(w.min(2) as u16),
    }
}

/// The width of `text` in cells.
#[must_use]
pub fn width(text: &str) -> usize {
    clusters(text).map(|(_, w)| usize::from(w)).sum()
}

/// The longest beginning of `text` that fits in `max` cells, and its width.
#[must_use]
pub fn prefix(text: &str, max: usize) -> (&str, usize) {
    let mut used = 0;
    for (cluster, w) in clusters(text) {
        if used + usize::from(w) > max {
            let end = cluster.as_ptr() as usize - text.as_ptr() as usize;
            return (&text[..end], used);
        }
        used += usize::from(w);
    }
    (text, used)
}

/// Where the character before position `at` of `text` begins.
#[must_use]
pub fn before(text: &str, at: usize) -> usize {
    let last = text[..at].graphemes(true).next_back();
    at - last.map_or(0, str::len)
}

/// Where the character at position `at` of `text` ends.
#[must_use]
pub fn after(text: &str, at: usize) -> usize {
    let first = text[at..].graphemes(true).next();
    at + first.map_or(0, str::len)
}

/// Whether every terminal agrees on the width of this cluster. They differ on
/// emoji and symbols, depending on their age and fonts.
pub(crate) fn width_is_certain(cluster: &str) -> bool {
    let mut chars = cluster.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return false;
    };
    matches!(c,
        ' '..='~'
        | '\u{A1}'..='\u{A8}' | '\u{AA}'..='\u{AC}' | '\u{AF}'..='\u{24F}'
        | '\u{370}'..='\u{52F}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2190}'..='\u{2193}'
        | '\u{2500}'..='\u{259F}'
        // Chinese, Japanese, Korean: always two cells.
        | '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}'
        | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7A3}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_are_what_people_call_characters() {
        let text = "ae\u{301}日👨‍👩‍👧🇫🇷";
        let found: Vec<_> = clusters(text).collect();
        assert_eq!(
            found,
            [("a", 1), ("e\u{301}", 1), ("日", 2), ("👨‍👩‍👧", 2), ("🇫🇷", 2)]
        );
        assert_eq!(width(text), 8);
    }

    #[test]
    fn nothing_dangerous_gets_through() {
        let text = "a\x1b[31mb\u{9b}2J\u{202E}c\r\n\td\u{7f}\u{200B}e";
        let seen: String = clusters(text).map(|(c, _)| c).collect();
        assert_eq!(seen, "a[31mb2Jcde");
    }

    #[test]
    fn prefixes_never_cut_a_character() {
        assert_eq!(prefix("abcdef", 3), ("abc", 3));
        assert_eq!(prefix("日本", 3), ("日", 2));
        assert_eq!(prefix("ab", 9), ("ab", 2));
        assert_eq!(prefix("日", 1), ("", 0));
    }
}
