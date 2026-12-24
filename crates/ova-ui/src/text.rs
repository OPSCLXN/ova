//! Styled text.

use ova_term::text::{clusters, prefix, width};
use ova_term::Style;

/// Text of one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The text.
    pub text: String,
    /// Its style.
    pub style: Style,
}

/// A line of text in several styles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line(pub Vec<Span>);

impl Line {
    /// An empty line.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The line followed by `text`.
    #[must_use]
    pub fn with(mut self, text: impl Into<String>, style: Style) -> Self {
        self.push(text, style);
        self
    }

    /// Add text at the end.
    pub fn push(&mut self, text: impl Into<String>, style: Style) {
        let text = text.into();
        match self.0.last_mut() {
            Some(last) if last.style == style => last.text.push_str(&text),
            _ => self.0.push(Span { text, style }),
        }
    }

    /// Its width in cells.
    #[must_use]
    pub fn width(&self) -> usize {
        self.0.iter().map(|s| width(&s.text)).sum()
    }

    /// Its beginning, if it does not fit in `max` cells.
    #[must_use]
    pub fn cut(self, max: u16) -> Self {
        let mut left = usize::from(max);
        if self.width() <= left {
            return self;
        }
        let mut line = Self::new();
        for span in self.0 {
            let short = ellipsis(&span.text, left);
            let cut = short != span.text;
            left -= width(&short);
            line.push(short, span.style);
            if cut {
                break;
            }
        }
        line
    }

    /// Its text, without styles.
    #[must_use]
    pub fn plain(&self) -> String {
        self.0.iter().map(|s| s.text.as_str()).collect()
    }
}

/// Cut a line so that each part fits in `max` cells: between words where
/// possible.
#[must_use]
pub fn wrap(line: &Line, max: u16) -> Vec<Line> {
    let max = usize::from(max.max(2));
    let pieces: Vec<(&str, usize, Style)> = line
        .0
        .iter()
        .flat_map(|s| clusters(&s.text).map(|(c, w)| (c, usize::from(w), s.style)))
        .collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start < pieces.len() {
        let mut used = 0;
        let mut end = start;
        // Just after the last space seen.
        let mut word = None;
        while let Some((c, w, _)) = pieces.get(end) {
            if used + w > max {
                break;
            }
            used += w;
            end += 1;
            if *c == " " {
                word = Some(end);
            }
        }
        let mut next = end;
        if let Some((following, ..)) = pieces.get(end) {
            if *following == " " {
                next = end + 1; // the space is where the line ends
            } else if let Some(word) = word.filter(|w| *w > start + leading(&pieces[start..])) {
                (end, next) = (word - 1, word);
            }
        }
        let mut part = Line::new();
        for (c, _, style) in &pieces[start..end] {
            part.push(*c, *style);
        }
        out.push(part);
        start = next;
    }
    if out.is_empty() {
        out.push(Line::new());
    }
    out
}

/// How many spaces begin the line: breaking there would leave it empty.
fn leading(pieces: &[(&str, usize, Style)]) -> usize {
    pieces.iter().take_while(|(c, ..)| *c == " ").count()
}

/// `text` if it fits in `max` cells, or its beginning and an ellipsis.
#[must_use]
pub fn ellipsis(text: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if width(text) <= max {
        return text.into();
    }
    match max {
        0 => "".into(),
        _ => format!("{}…", prefix(text, max - 1).0.trim_end()).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_term::{Attrs, Rgb};

    fn lines(text: &str, max: u16) -> Vec<String> {
        wrap(&Line::new().with(text, Style::default()), max)
            .iter()
            .map(Line::plain)
            .collect()
    }

    #[test]
    fn lines_break_between_words() {
        assert_eq!(lines("un deux trois", 7), ["un deux", "trois"]);
        assert_eq!(lines("un deux trois", 8), ["un deux", "trois"]);
        assert_eq!(lines("un deux trois", 13), ["un deux trois"]);
        assert_eq!(lines("", 10), [""]);
        assert_eq!(
            lines("anticonstitutionnel", 8),
            ["anticons", "titution", "nel"]
        );
        assert_eq!(
            lines("a anticonstitutionnel", 8),
            ["a", "anticons", "titution", "nel"]
        );
        assert_eq!(lines("日本語日本語", 5), ["日本", "語日", "本語"]);
        // Indentation is kept, even when what follows does not fit.
        assert_eq!(lines("    abcdefgh", 6), ["    ab", "cdefgh"]);
        for max in 1..20 {
            for l in lines(
                "Une  phrase, avec des   espaces 日本語 et des émojis 🎉🎉🎉.",
                max,
            ) {
                assert!(width(&l) <= usize::from(max.max(2)), "{max}: {l:?}");
            }
        }
    }

    #[test]
    fn styles_follow_their_text() {
        let (a, b) = (
            Style::default(),
            Style::new(Rgb::WHITE, Rgb::BLACK).with(Attrs::BOLD),
        );
        let line = Line::new().with("un de", a).with("ux tr", b).with("ois", a);
        assert_eq!(line.width(), 13);
        assert_eq!(
            wrap(&line, 7),
            [
                Line::new().with("un de", a).with("ux", b),
                Line::new().with("tr", b).with("ois", a)
            ]
        );
    }

    #[test]
    fn what_does_not_fit_ends_in_an_ellipsis() {
        assert_eq!(ellipsis("abc", 3), "abc");
        assert_eq!(ellipsis("abcd", 3), "ab…");
        assert_eq!(ellipsis("un deux", 4), "un…");
        assert_eq!(ellipsis("日本語", 4), "日…");
        assert_eq!(ellipsis("abc", 0), "");
    }
}
