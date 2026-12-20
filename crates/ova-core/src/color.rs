//! Colors.
//!
//! Ova targets truecolor terminals; [`Rgb`] is the primary type. [`Color`]
//! additionally models "use the terminal's default", which matters for text
//! that should inherit the user's theme.

/// A 24-bit RGB color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Pure black.
    pub const BLACK: Self = Self::new(0, 0, 0);
    /// Pure white.
    pub const WHITE: Self = Self::new(255, 255, 255);

    /// Construct from channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Construct from a packed `0xRRGGBB` value (the top byte is ignored).
    #[must_use]
    pub const fn from_u32(rgb: u32) -> Self {
        Self::new((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    }

    /// Pack into `0xRRGGBB`.
    #[must_use]
    pub const fn to_u32(self) -> u32 {
        (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }

    /// Linear interpolation between `self` (`t = 0.0`) and `other` (`t = 1.0`).
    ///
    /// `t` is clamped to `[0, 1]`. Blending is done in the (gamma-encoded) sRGB
    /// space — cheap and perfectly adequate for UI gradients.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            let a = f32::from(a);
            let b = f32::from(b);
            (a + (b - a) * t).round() as u8
        };
        Self::new(
            mix(self.r, other.r),
            mix(self.g, other.g),
            mix(self.b, other.b),
        )
    }

    /// Relative luminance in `[0, 1]` (Rec. 601 weights on the gamma-encoded
    /// channels). Useful for picking a readable foreground over a background.
    #[must_use]
    pub fn luma(self) -> f32 {
        (0.299 * f32::from(self.r) + 0.587 * f32::from(self.g) + 0.114 * f32::from(self.b)) / 255.0
    }
}

/// A cell color: either the terminal's default or an explicit [`Rgb`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    /// Inherit the terminal's configured default foreground/background.
    #[default]
    Reset,
    /// An explicit truecolor value.
    Rgb(Rgb),
}

impl From<Rgb> for Color {
    fn from(rgb: Rgb) -> Self {
        Self::Rgb(rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_roundtrips() {
        let c = Rgb::from_u32(0x1e_90_ff);
        assert_eq!(c, Rgb::new(0x1e, 0x90, 0xff));
        assert_eq!(c.to_u32(), 0x1e_90_ff);
        // High byte is ignored on the way in.
        assert_eq!(Rgb::from_u32(0xff_12_34_56), Rgb::new(0x12, 0x34, 0x56));
    }

    #[test]
    fn lerp_endpoints_and_midpoint() {
        let a = Rgb::BLACK;
        let b = Rgb::WHITE;
        assert_eq!(a.lerp(b, 0.0), a);
        assert_eq!(a.lerp(b, 1.0), b);
        assert_eq!(a.lerp(b, 0.5), Rgb::new(128, 128, 128));
    }

    #[test]
    fn lerp_clamps_t() {
        let a = Rgb::new(10, 20, 30);
        let b = Rgb::new(200, 200, 200);
        assert_eq!(a.lerp(b, -5.0), a);
        assert_eq!(a.lerp(b, 5.0), b);
    }

    #[test]
    fn luma_black_and_white() {
        assert!(Rgb::BLACK.luma() < 0.01);
        assert!((Rgb::WHITE.luma() - 1.0).abs() < 0.01);
        assert!(Rgb::WHITE.luma() > Rgb::BLACK.luma());
    }

    #[test]
    fn color_default_is_reset() {
        assert_eq!(Color::default(), Color::Reset);
        assert_eq!(Color::from(Rgb::WHITE), Color::Rgb(Rgb::WHITE));
    }
}
