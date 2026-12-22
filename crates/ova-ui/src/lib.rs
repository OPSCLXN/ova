//! `ova-ui` — layout and widgets drawn onto an [`ova_term::Surface`].
//!
//! M0 shipped a [`Theme`], the permanent compatibility **status line**, and the
//! discreet launch **banner**. M1 adds tier-aware image display via
//! [`place_image`] (the one place that chooses between an out-of-band graphics
//! protocol and the in-band half-block fallback). The full widget set
//! (server/channel lists, message view, call grid, modals) is built from M2
//! onward on these same primitives.
//!
//! All drawing is width-1 per character (M0 cell model), so these helpers avoid
//! double-width emoji in the grid to keep columns aligned; the human-readable
//! strings used for plain stdout may be richer.
#![forbid(unsafe_code)]

mod image_view;

pub use image_view::{place_image, ImagePlacement};

use ova_term::{Attrs, Capabilities, Cell, Color, Rect, Rgb, Surface};

/// A small color palette. M0 provides a dark theme; more arrive with the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// Window background.
    pub bg: Rgb,
    /// Primary text.
    pub fg: Rgb,
    /// De-emphasized text.
    pub dim: Rgb,
    /// Accent (titles, highlights).
    pub accent: Rgb,
    /// Status-bar background.
    pub bar_bg: Rgb,
    /// Status-bar foreground.
    pub bar_fg: Rgb,
    /// "Good"/available indicator.
    pub ok: Rgb,
    /// "Missing"/degraded indicator.
    pub warn: Rgb,
}

impl Theme {
    /// The default dark theme.
    #[must_use]
    pub fn dark() -> Self {
        Self {
            bg: Rgb::from_u32(0x0e_12_1a),
            fg: Rgb::from_u32(0xd7_dd_e6),
            dim: Rgb::from_u32(0x7a_84_93),
            accent: Rgb::from_u32(0x5a_c8_fa),
            bar_bg: Rgb::from_u32(0x1b_22_2e),
            bar_fg: Rgb::from_u32(0xc3_cb_d6),
            ok: Rgb::from_u32(0x5a_e0_9e),
            warn: Rgb::from_u32(0xf0_a5_4a),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

/// The permanent status-line text (width-1 glyphs only), e.g.
/// `img kitty ✓ · video ✓ · truecolor ✓`.
#[must_use]
pub fn status_line(caps: &Capabilities) -> String {
    let tick = |b: bool| if b { '✓' } else { '✗' };
    let img = if caps.image.can_image() {
        format!("img {} {}", caps.image.label(), tick(true))
    } else {
        format!("img {}", tick(false))
    };
    format!(
        "{img} · video {} · truecolor {}",
        tick(caps.video),
        tick(caps.truecolor)
    )
}

/// The discreet launch banner, present only when images are unavailable.
#[must_use]
pub fn compat_note(caps: &Capabilities) -> Option<String> {
    if caps.image.can_image() {
        None
    } else {
        Some(
            "Ce terminal n'affiche pas d'images (mode texte). \
             Pour la HD, essayez kitty ou WezTerm."
                .to_string(),
        )
    }
}

/// The column at which `text` starts to be centered in `width` cells.
#[must_use]
pub fn center_x(width: u16, text: &str) -> u16 {
    let len = text.chars().count() as u16;
    width.saturating_sub(len) / 2
}

/// Draw a centered line of `text` at row `y` with explicit styling.
pub fn draw_centered(
    surface: &mut Surface,
    text: &str,
    y: u16,
    fg: Color,
    bg: Color,
    attrs: Attrs,
) {
    let x = center_x(surface.size().w, text);
    surface.set_str(x, y, text, fg, bg, attrs);
}

/// Draw a centered, accented, bold banner line at row `y` (titles and notes).
pub fn draw_banner(surface: &mut Surface, theme: &Theme, text: &str, y: u16) {
    draw_centered(
        surface,
        text,
        y,
        Color::Rgb(theme.accent),
        Color::Reset,
        Attrs::BOLD,
    );
}

/// Draw the permanent status bar across the bottom row: an optional left hint
/// and the capability [`status_line`] on the right.
pub fn draw_status_bar(
    surface: &mut Surface,
    theme: &Theme,
    caps: &Capabilities,
    left_hint: Option<&str>,
) {
    let size = surface.size();
    if size.h == 0 || size.w == 0 {
        return;
    }
    let y = size.h - 1;
    let bar = Cell::styled(
        ' ',
        Color::Rgb(theme.bar_fg),
        Color::Rgb(theme.bar_bg),
        Attrs::NONE,
    );
    surface.fill(Rect::new(0, y, size.w, 1), &bar);

    if let Some(hint) = left_hint {
        surface.set_str(
            1,
            y,
            hint,
            Color::Rgb(theme.accent),
            Color::Rgb(theme.bar_bg),
            Attrs::BOLD,
        );
    }

    let status = status_line(caps);
    let len = status.chars().count() as u16;
    let x = size.w.saturating_sub(len + 1);
    surface.set_str(
        x,
        y,
        &status,
        Color::Rgb(theme.bar_fg),
        Color::Rgb(theme.bar_bg),
        Attrs::NONE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_term::{ImageTier, Size};

    fn caps(image: ImageTier, video: bool) -> Capabilities {
        Capabilities {
            image,
            video,
            truecolor: true,
            mouse: true,
            sync_output: true,
        }
    }

    #[test]
    fn status_line_reports_tier() {
        let s = status_line(&caps(ImageTier::Kitty, true));
        assert!(s.contains("kitty"));
        assert!(s.contains("video ✓"));
        assert!(s.contains("truecolor ✓"));
    }

    #[test]
    fn status_line_marks_missing_image() {
        let s = status_line(&caps(ImageTier::None, false));
        assert!(s.contains("img ✗"));
        assert!(s.contains("video ✗"));
    }

    #[test]
    fn compat_note_only_when_imageless() {
        assert!(compat_note(&caps(ImageTier::HalfBlock, false)).is_none());
        assert!(compat_note(&caps(ImageTier::None, false)).is_some());
    }

    #[test]
    fn status_bar_fills_last_row_and_writes_status() {
        let mut surf = Surface::new(Size::new(60, 5));
        let theme = Theme::dark();
        draw_status_bar(
            &mut surf,
            &theme,
            &caps(ImageTier::Sixel, true),
            Some("Ova"),
        );
        // Last row background is the bar color everywhere.
        for x in 0..60 {
            assert_eq!(surf.cell(x, 4).unwrap().bg, Color::Rgb(theme.bar_bg));
        }
        // The left hint is present.
        assert_eq!(surf.cell(1, 4).unwrap().ch, 'O');
    }

    #[test]
    fn centering_math() {
        assert_eq!(center_x(10, "abcd"), 3);
        assert_eq!(center_x(4, "abcdef"), 0); // wider than area → clamped
    }

    #[test]
    fn draw_centered_places_text() {
        let mut surf = Surface::new(Size::new(11, 1));
        draw_centered(&mut surf, "hi", 0, Color::Reset, Color::Reset, Attrs::NONE);
        // center_x(11,"hi") = (11-2)/2 = 4
        assert_eq!(surf.cell(4, 0).unwrap().ch, 'h');
        assert_eq!(surf.cell(5, 0).unwrap().ch, 'i');
    }
}
