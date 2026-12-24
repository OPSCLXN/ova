//! What people write to each other is laid out within the width there is.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ova_client::markup;
use ova_term::{text, Key, KeyCode, Modifiers, Style};
use ova_ui::{wrap, Editor, Line, Theme};

const KEYS: [KeyCode; 12] = [
    KeyCode::Left,
    KeyCode::Right,
    KeyCode::Up,
    KeyCode::Down,
    KeyCode::Home,
    KeyCode::End,
    KeyCode::Backspace,
    KeyCode::Delete,
    KeyCode::Char('w'),
    KeyCode::Char('u'),
    KeyCode::Char('z'),
    KeyCode::Char('é'),
];

fuzz_target!(|data: &[u8]| {
    let [width, keys, rest @ ..] = data else {
        return;
    };
    let body = String::from_utf8_lossy(rest);
    let width = u16::from(*width % 100);
    let theme = Theme::dark();
    for row in markup::layout(&body, Style::default(), &theme, "alice", width) {
        let taken: usize = row.line.0.iter().map(|s| text::width(&s.text)).sum();
        // Something is shown even where nothing fits.
        assert!(taken <= usize::from(width).max(4), "{taken} > {width}");
    }
    let _ = markup::links(&body);
    let _ = markup::summary(&body);
    let _ = ova_proto::mentions(&body, 20);

    let mut words = String::new();
    for (cluster, taken) in text::clusters(&body) {
        assert!(!cluster.chars().any(text::is_forbidden), "{cluster:?}");
        assert!((1..=2).contains(&taken), "{cluster:?}");
        words.push_str(cluster);
    }
    let lines = wrap(&Line::new().with(&*body, Style::default()), width);
    assert!(lines.iter().all(|l| l.width() <= usize::from(width.max(2))));
    let mut kept: String = lines.iter().map(Line::plain).collect();
    // Spaces are where lines end.
    kept.retain(|c| c != ' ');
    words.retain(|c| c != ' ');
    assert_eq!(kept, words);
    let (start, taken) = text::prefix(&body, usize::from(width));
    assert!(taken <= usize::from(width) && body.starts_with(start));

    let mut editor = Editor::paragraph(200);
    editor.insert(&body);
    for i in 0..u32::from(*keys) {
        let n = (u32::from(*keys) * 31 + i * i * 7) as usize;
        let mods = [Modifiers::NONE, Modifiers::CTRL, Modifiers::SHIFT][n / 12 % 3];
        editor.key(Key::new(KEYS[n % 12], mods));
        assert!(editor.text().is_char_boundary(editor.position()));
    }
});
