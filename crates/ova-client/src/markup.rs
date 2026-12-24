//! The formatting of messages, a small and forgiving subset of Markdown:
//! `**bold**`, `*italic*`, `__underlined__`, `~~struck~~`, `` `code` ``, blocks
//! of code between ```` ``` ````, `> quotes`, links and mentions. What is not
//! closed is shown as typed.

use ova_proto::mention_ranges;
use ova_term::{Attrs, Style};
use ova_ui::{wrap, Line, Theme};

/// How deep formatting may be nested.
const DEPTH: u8 = 6;

/// A row of a formatted text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// What it says.
    pub line: Line,
    /// Background of the whole row, for blocks of code.
    pub fill: Option<Style>,
}

/// Lay `body` out in rows of at most `width` cells. `me` is the user's handle,
/// so that mentions of them stand out.
#[must_use]
pub fn layout(body: &str, base: Style, theme: &Theme, me: &str, width: u16) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut code = false;
    let block = base.fg(theme.fg).bg(theme.code);
    let of_code = |text: &str, style| {
        let row = |line| Row {
            line,
            fill: Some(block),
        };
        chop(text, style, width).into_iter().map(row)
    };
    for text in body.split('\n') {
        let fence = text.trim_start().starts_with("```");
        if fence && (code || body_has_end(body, text)) {
            code = !code;
            // The language, or code on the same line.
            let rest = text.trim_start().trim_start_matches('`').trim_end();
            let rest = rest.trim_end_matches('`');
            if code {
                rows.extend(of_code(rest, block.fg(theme.dim)));
            }
            continue;
        }
        if code {
            rows.extend(of_code(if text.is_empty() { " " } else { text }, block));
            continue;
        }
        let quoted = text.strip_prefix("> ").or((text == ">").then_some(""));
        let style = if quoted.is_some() {
            base.fg(theme.dim)
        } else {
            base
        };
        let mut line = Line::new();
        inline(quoted.unwrap_or(text), style, theme, me, DEPTH, &mut line);
        let room = if quoted.is_some() { 2 } else { 0 };
        for part in wrap(&line, width.saturating_sub(room)) {
            let line = match quoted {
                Some(_) => {
                    let mut l = Line::new().with("▎ ", base.fg(theme.accent));
                    l.0.extend(part.0);
                    l
                }
                None => part,
            };
            rows.push(Row { line, fill: None });
        }
    }
    rows
}

/// Whether another fence follows the one in `opening`, a slice of `body`.
fn body_has_end(body: &str, opening: &str) -> bool {
    let after = opening.as_ptr() as usize - body.as_ptr() as usize + opening.len();
    body[after..]
        .split('\n')
        .skip(1)
        .any(|l| l.trim_start().starts_with("```"))
}

/// Cut a line every `width` cells, words or not: code keeps its spaces.
fn chop(mut text: &str, style: Style, width: u16) -> Vec<Line> {
    let mut rows = Vec::new();
    while !text.is_empty() {
        let (part, _) = ova_term::text::prefix(text, usize::from(width.max(2)));
        let part = if part.is_empty() { text } else { part };
        rows.push(Line::new().with(part, style));
        text = &text[part.len()..];
    }
    rows
}

/// Add `text` to `out`, formatted.
fn inline(text: &str, style: Style, theme: &Theme, me: &str, depth: u8, out: &mut Line) {
    let mentions: Vec<_> = mention_ranges(text).collect();
    // Marks known not to be closed any more: looking again would be in vain,
    // and slow on purpose-made messages.
    let mut open: Vec<&str> = Vec::new();
    // Start of the plain text not added yet.
    let mut plain = 0;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let previous = text[..at].chars().next_back();
        let mut found = None;
        match c {
            '\\' => {
                if let Some(next) = rest[1..].chars().next().filter(char::is_ascii_punctuation) {
                    found = Some((1 + next.len_utf8(), Piece::Text(&rest[1..2])));
                }
            }
            '`' if !open.contains(&"`") => match rest[1..].find('`') {
                Some(end) if end > 0 => found = Some((end + 2, Piece::Code(&rest[1..=end]))),
                Some(_) => {}
                None => open.push("`"),
            },
            '*' | '_' | '~' if depth > 0 => {
                let known = [
                    ("**", Attrs::BOLD),
                    ("__", Attrs::UNDERLINE),
                    ("~~", Attrs::STRIKE),
                    ("*", Attrs::ITALIC),
                    ("_", Attrs::ITALIC),
                ];
                let mark = known.iter().find(|(m, _)| rest.starts_with(m));
                if let Some((mark, attrs)) = mark.filter(|(m, _)| !open.contains(m)) {
                    // In the middle of a word an underscore is just that.
                    if !(c == '_' && previous.is_some_and(char::is_alphanumeric)) {
                        match closing(rest, mark) {
                            Some(end) => {
                                let inner = &rest[mark.len()..end];
                                found = Some((end + mark.len(), Piece::Styled(inner, *attrs)));
                            }
                            None => open.push(mark),
                        }
                    }
                }
            }
            'h' if !previous.is_some_and(char::is_alphanumeric) => {
                if let Some(len) = link(rest) {
                    found = Some((len, Piece::Link(&rest[..len])));
                }
            }
            '@' => {
                if let Some(range) = mentions.iter().find(|r| r.start == at) {
                    found = Some((range.len(), Piece::Mention(&text[range.clone()])));
                }
            }
            _ => {}
        }
        let Some((len, piece)) = found else {
            at += c.len_utf8();
            continue;
        };
        out.push(&text[plain..at], style);
        match piece {
            Piece::Text(t) => out.push(t, style),
            Piece::Code(t) => out.push(t, style.bg(theme.code)),
            Piece::Link(t) => out.push(t, style.fg(theme.accent).with(Attrs::UNDERLINE)),
            Piece::Mention(t) => {
                let mine = t[1..].eq_ignore_ascii_case(me);
                let style = style.fg(theme.accent).with(Attrs::BOLD);
                out.push(t, if mine { style.bg(theme.mark) } else { style });
            }
            Piece::Styled(t, attrs) => {
                inline(t, style.with(attrs), theme, me, depth - 1, out);
            }
        }
        at += len;
        plain = at;
    }
    out.push(&text[plain..], style);
}

enum Piece<'a> {
    Text(&'a str),
    Code(&'a str),
    Link(&'a str),
    Mention(&'a str),
    Styled(&'a str, Attrs),
}

/// Where the mark that begins `text` is closed.
fn closing(text: &str, mark: &str) -> Option<usize> {
    let begins = |s: &str| s.chars().next().is_some_and(|c| !c.is_whitespace());
    if !begins(&text[mark.len()..]) {
        return None;
    }
    let single = mark.len() == 1;
    let mut from = mark.len();
    loop {
        let mut at = from + text[from..].find(mark)?;
        // Of `***`, the first closes what is inside.
        while !single && text[at + mark.len()..].starts_with(&mark[..1]) {
            at += 1;
        }
        let after = &text[at + mark.len()..];
        let doubled = single && after.starts_with(mark);
        let glued = text[..at].ends_with(char::is_whitespace) || at == mark.len();
        let in_word = mark.starts_with('_') && after.starts_with(char::is_alphanumeric);
        if !doubled && !glued && !in_word {
            return Some(at);
        }
        from = at + if doubled { 2 } else { mark.len() };
    }
}

/// The length of the link `text` begins with.
fn link(text: &str) -> Option<usize> {
    let scheme = ["https://", "http://"]
        .iter()
        .find(|s| text.starts_with(*s))?;
    let end = text
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`' | '«' | '»'))
        .unwrap_or(text.len());
    let mut url = &text[..end];
    // The punctuation of the sentence around it is not part of it.
    while let Some(last) = url.chars().next_back() {
        let extra = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_' | '~' => true,
            ')' => url.matches(')').count() > url.matches('(').count(),
            ']' => url.matches(']').count() > url.matches('[').count(),
            _ => false,
        };
        if !extra {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    (url.len() > scheme.len()).then_some(url.len())
}

/// The links in a message, each once.
#[must_use]
pub fn links(body: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut at = 0;
    while let Some(i) = body[at..].find("http") {
        at += i;
        let len = link(&body[at..]).unwrap_or(4);
        let url = &body[at..at + len];
        if len > 4 && !found.iter().any(|f| f == url) {
            found.push(url.into());
        }
        at += len;
    }
    found
}

/// The beginning of a message on one line, without formatting marks, to quote
/// it or announce it.
#[must_use]
pub fn summary(body: &str) -> String {
    let theme = Theme::dark();
    let mut out = String::new();
    for text in body
        .split('\n')
        .filter(|l| !l.trim_start().starts_with("```"))
    {
        let mut line = Line::new();
        inline(text, theme.text(), &theme, "", DEPTH, &mut line);
        let text = line.plain();
        if !text.trim().is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(text.trim());
        }
        if out.len() > 300 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_term::Color;

    fn theme() -> Theme {
        Theme::dark()
    }

    /// The pieces of a line, with a letter for each kind of formatting.
    fn pieces(text: &str) -> String {
        let t = theme();
        let rows = layout(text, t.text(), &t, "moi", 200);
        let mut out = String::new();
        for span in rows.iter().flat_map(|r| &r.line.0) {
            let mut tag = String::new();
            for (attr, letter) in [
                (Attrs::BOLD, 'b'),
                (Attrs::ITALIC, 'i'),
                (Attrs::UNDERLINE, 'u'),
                (Attrs::STRIKE, 's'),
            ] {
                if span.style.attrs.contains(attr) {
                    tag.push(letter);
                }
            }
            if span.style.fg == Color::Rgb(t.accent) {
                tag.push('@');
            }
            if span.style.bg == Color::Rgb(t.code) {
                tag.push('`');
            }
            if span.style.bg == Color::Rgb(t.mark) {
                tag.push('!');
            }
            if tag.is_empty() {
                out.push_str(&span.text);
            } else {
                out.push_str(&format!("[{tag}:{}]", span.text));
            }
        }
        out
    }

    #[test]
    fn formatting() {
        for (text, expected) in [
            ("un **deux** *trois*", "un [b:deux] [i:trois]"),
            ("**gras *et italique***", "[b:gras ][bi:et italique]"),
            ("__sou__ ~~non~~ _oui_", "[u:sou] [s:non] [i:oui]"),
            ("`a*b*` et ``", "[`:a*b*] et ``"),
            (
                "nom_de_variable et __init__.py",
                "nom_de_variable et [u:init].py",
            ),
            ("2 * 3 * 4", "2 * 3 * 4"),
            ("**pas fermé", "**pas fermé"),
            ("\\*tel quel\\*", "*tel quel*"),
            ("C:\\Users\\*", "C:\\Users*"),
            (
                "bonjour @Moi et @toi, a@b.fr",
                "bonjour [b@!:@Moi] et [b@:@toi], a@b.fr",
            ),
            ("**** **", "**** **"),
        ] {
            assert_eq!(pieces(text), expected, "{text}");
        }
    }

    #[test]
    fn links_end_where_the_sentence_goes_on() {
        assert_eq!(
            pieces("voir (https://a.fr/x_(y)_z?q=1&r=_2_), et http://b."),
            "voir ([u@:https://a.fr/x_(y)_z?q=1&r=_2_]), et [u@:http://b]."
                .replace("r=_2_]", "r=_2]_")
        );
        let body = "https://a.fr, https://a.fr et xhttp://b http:// http://é.fr/`";
        assert_eq!(links(body), ["https://a.fr", "http://b", "http://é.fr/"]);
    }

    #[test]
    fn code_keeps_its_shape() {
        let t = theme();
        let body = "avant\n```rust\nfn  main() {\n\n    **x**\n}\n```\naprès";
        let rows = layout(body, t.text(), &t, "", 9);
        let text: Vec<String> = rows.iter().map(|r| r.line.plain()).collect();
        assert_eq!(
            text,
            [
                "avant",
                "rust",
                "fn  main(",
                ") {",
                " ",
                "    **x**",
                "}",
                "après"
            ]
        );
        assert!(rows[1..7].iter().all(|r| r.fill.is_some()));
        assert!(rows[0].fill.is_none() && rows[7].fill.is_none());
        // Some begin their code beside the fence.
        let rows = layout("```let a = 12345;\n```", t.text(), &t, "", 9);
        let text: Vec<String> = rows.iter().map(|r| r.line.plain()).collect();
        assert_eq!(text, ["let a = 1", "2345;"]);
        // A block never closed is not one.
        assert_eq!(pieces("```a\nb"), "```ab");
    }

    #[test]
    fn quotes_are_marked_on_every_row() {
        let t = theme();
        let rows = layout("> un deux trois\nquatre", t.text(), &t, "", 9);
        let text: Vec<String> = rows.iter().map(|r| r.line.plain()).collect();
        assert_eq!(text, ["▎ un deux", "▎ trois", "quatre"]);
    }

    #[test]
    fn hostile_messages_take_no_longer_than_others() {
        let start = std::time::Instant::now();
        let t = theme();
        for unit in [
            "*a ", "**a", "_a ", "`", "```\n", "http", "@", "[", "~~a", "\\", "* _",
        ] {
            let body = unit.repeat(4000 / unit.len());
            let _ = layout(&body, t.text(), &t, "moi", 80);
            let _ = (summary(&body), links(&body));
        }
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn summaries_fit_on_a_line() {
        assert_eq!(summary("**Un**\n\n> deux\n```\nx\n```"), "Un > deux x");
    }
}
