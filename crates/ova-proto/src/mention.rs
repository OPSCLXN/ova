//! Mentions: how `@handle` is recognised in a message.
//!
//! The server uses this to know whom to alert, clients to highlight the same
//! words: one rule, in one place.

use std::ops::Range;

/// Where the mentions are in `body`: byte ranges, `@` included.
pub fn mention_ranges(body: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut from = 0;
    std::iter::from_fn(move || loop {
        let at = from + body[from..].find('@')?;
        let after = at + 1;
        let len = body[after..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(body.len() - after);
        from = after;
        // `alice@example.com` is an address, not a mention.
        let previous = body[..at].chars().next_back();
        if len > 0 && !previous.is_some_and(char::is_alphanumeric) {
            return Some(at..after + len);
        }
    })
}

/// The handles mentioned in `body`, lowercase, without `@` or duplicates, at
/// most `max` of them.
#[must_use]
pub fn mentions(body: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for range in mention_ranges(body) {
        let handle = body[range.start + 1..range.end].to_ascii_lowercase();
        if !out.contains(&handle) {
            if out.len() == max {
                break;
            }
            out.push(handle);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_mentions_but_not_addresses() {
        assert_eq!(
            mentions("@sano et (@Bob_2), @sano ! ecris a a@b.fr @@x é@y @", 10),
            ["sano", "bob_2", "x"]
        );
        assert_eq!(mentions("@a @b @c", 2), ["a", "b"]);
        assert!(mentions("rien", 10).is_empty());
    }

    #[test]
    fn ranges_cover_the_mention_exactly() {
        let body = "é @bob, @carol";
        let found: Vec<&str> = mention_ranges(body).map(|r| &body[r]).collect();
        assert_eq!(found, ["@bob", "@carol"]);
    }
}
