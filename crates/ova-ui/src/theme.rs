//! Colours by role.

use ova_term::{Attrs, Rgb, Style};

/// A palette: which colour serves which purpose.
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
    /// Failures and dangerous actions.
    pub error: Rgb,
    /// Background of the side panels and dialogs.
    pub panel: Rgb,
    /// Background of what is selected, where the keyboard acts.
    pub select: Rgb,
    /// Background of what is selected elsewhere.
    pub select_dim: Rgb,
    /// Background of what concerns the user.
    pub mark: Rgb,
    /// Background of code.
    pub code: Rgb,
}

impl Theme {
    /// The default dark theme.
    #[must_use]
    pub fn dark() -> Self {
        Self {
            bg: Rgb::from_u32(0x0e_12_1a),
            fg: Rgb::from_u32(0xd7_dd_e6),
            dim: Rgb::from_u32(0x7f_8a_9a),
            accent: Rgb::from_u32(0x5a_c8_fa),
            bar_bg: Rgb::from_u32(0x1b_22_2e),
            bar_fg: Rgb::from_u32(0xc3_cb_d6),
            ok: Rgb::from_u32(0x5a_e0_9e),
            warn: Rgb::from_u32(0xf0_a5_4a),
            error: Rgb::from_u32(0xff_6b_6b),
            panel: Rgb::from_u32(0x14_1a_24),
            select: Rgb::from_u32(0x25_4a_6e),
            select_dim: Rgb::from_u32(0x23_2c_3a),
            mark: Rgb::from_u32(0x2e_2a_18),
            code: Rgb::from_u32(0x1a_20_2b),
        }
    }

    /// A light theme for bright terminals.
    #[must_use]
    pub fn light() -> Self {
        Self {
            bg: Rgb::from_u32(0xf7_f8_fa),
            fg: Rgb::from_u32(0x1b_22_2e),
            dim: Rgb::from_u32(0x62_6b_79),
            accent: Rgb::from_u32(0x0a_5c_a8),
            bar_bg: Rgb::from_u32(0xdf_e4_eb),
            bar_fg: Rgb::from_u32(0x2a_31_3d),
            ok: Rgb::from_u32(0x15_7a_4b),
            warn: Rgb::from_u32(0x9a_58_0c),
            error: Rgb::from_u32(0xc0_24_2e),
            panel: Rgb::from_u32(0xec_ef_f3),
            select: Rgb::from_u32(0xb9_d8_f5),
            select_dim: Rgb::from_u32(0xd9_de_e6),
            mark: Rgb::from_u32(0xff_f3_cf),
            code: Rgb::from_u32(0xe8_eb_f0),
        }
    }

    /// A high-contrast theme (accessibility): pure black/white with vivid cues.
    #[must_use]
    pub fn high_contrast() -> Self {
        Self {
            bg: Rgb::from_u32(0x00_00_00),
            fg: Rgb::from_u32(0xff_ff_ff),
            dim: Rgb::from_u32(0xc8_c8_c8),
            accent: Rgb::from_u32(0x00_e5_ff),
            bar_bg: Rgb::from_u32(0xff_ff_ff),
            bar_fg: Rgb::from_u32(0x00_00_00),
            ok: Rgb::from_u32(0x00_ff_5f),
            warn: Rgb::from_u32(0xff_d7_00),
            error: Rgb::from_u32(0xff_8a_8a),
            panel: Rgb::from_u32(0x00_00_00),
            select: Rgb::from_u32(0x00_35_b8),
            select_dim: Rgb::from_u32(0x40_40_40),
            mark: Rgb::from_u32(0x3a_30_00),
            code: Rgb::from_u32(0x1c_1c_1c),
        }
    }

    /// Resolve a theme by its config name (see [`THEME_NAMES`]).
    #[must_use]
    pub fn by_name(name: &str) -> Option<Self> {
        match name {
            "sombre" | "dark" => Some(Self::dark()),
            "clair" | "light" => Some(Self::light()),
            "contraste" | "high-contrast" => Some(Self::high_contrast()),
            _ => None,
        }
    }

    /// Text on the window.
    #[must_use]
    pub fn text(&self) -> Style {
        Style::new(self.fg, self.bg)
    }

    /// Text on a side panel or a dialog.
    #[must_use]
    pub fn on_panel(&self) -> Style {
        Style::new(self.fg, self.panel)
    }

    /// Text on a bar: a title, a list, a word from the program.
    #[must_use]
    pub fn bar(&self) -> Style {
        Style::new(self.bar_fg, self.bar_bg)
    }

    /// A title on a side panel or a dialog.
    #[must_use]
    pub fn title(&self) -> Style {
        Style::new(self.accent, self.panel).with(Attrs::BOLD)
    }

    /// `color`, moved towards the text colour until it can be read on `on`.
    /// People choose the colours of their roles without knowing the reader's
    /// theme.
    #[must_use]
    pub fn readable(&self, color: Rgb, on: Rgb) -> Rgb {
        let mut c = color;
        for _ in 0..8 {
            if (c.luma() - on.luma()).abs() >= 0.35 {
                break;
            }
            c = c.lerp(self.fg, 0.25);
        }
        c
    }

    /// A colour of their own for each person, always the same.
    #[must_use]
    pub fn person(&self, id: u64) -> Rgb {
        const HUES: [u32; 8] = [
            0xf2_8b_82, 0xf6_b2_6b, 0xe6_cf_5c, 0x8f_d1_7f, 0x6f_d3_c5, 0x7f_b4_ff, 0xb7_9b_ff,
            0xf0_8f_d0,
        ];
        // Ids follow each other: spread them out.
        let i = id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 61;
        let c = Rgb::from_u32(HUES[i as usize]);
        // Pastels are for dark backgrounds.
        let c = if self.bg.luma() > 0.5 {
            c.lerp(Rgb::BLACK, 0.5)
        } else {
            c
        };
        self.readable(c, self.bg)
    }
}

/// The built-in theme names accepted in configuration.
pub const THEME_NAMES: &[&str] = &["sombre", "clair", "contraste"];

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast ratio of WCAG 2.
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let luminance = |c: Rgb| {
            let linear = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
        };
        let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
        (a / b).max(b / a)
    }

    #[test]
    fn every_theme_can_be_read() {
        for name in THEME_NAMES {
            let t = Theme::by_name(name).unwrap();
            let least = if *name == "contraste" { 7.0 } else { 4.5 };
            for (what, fg, bg) in [
                ("text", t.fg, t.bg),
                ("text on panel", t.fg, t.panel),
                ("selection", t.fg, t.select),
                ("dim selection", t.fg, t.select_dim),
                ("mark", t.fg, t.mark),
                ("code", t.fg, t.code),
                ("bar", t.bar_fg, t.bar_bg),
                ("dim", t.dim, t.bg),
                ("dim on panel", t.dim, t.panel),
                ("accent", t.accent, t.bg),
                ("accent on panel", t.accent, t.panel),
                ("ok", t.ok, t.panel),
                ("warn", t.warn, t.panel),
                ("error", t.error, t.panel),
            ] {
                let c = contrast(fg, bg);
                assert!(c >= least, "{name}: {what} only has {c:.1}");
            }
        }
        assert!(Theme::by_name("nope").is_none());
    }

    #[test]
    fn chosen_colours_are_made_readable() {
        for t in [Theme::dark(), Theme::light(), Theme::high_contrast()] {
            for c in [0x00_00_00, 0xff_ff_ff, 0x10_10_40, 0xff_ff_00] {
                let c = t.readable(Rgb::from_u32(c), t.bg);
                assert!((c.luma() - t.bg.luma()).abs() >= 0.34, "{c:?}");
            }
            for id in 1..50 {
                assert!(contrast(t.person(id), t.bg) > 3.0, "{id}");
            }
        }
    }
}
