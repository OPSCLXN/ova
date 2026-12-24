//! What an H.264 film says of its pictures, before the first of them (H.264,
//! 7.3.2.1.1 and E.1.1).

use super::{Colours, Matrix};

/// What all the pictures of a film have in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sequence {
    /// Pixels that decoding one takes: at least as many as are shown.
    pub pixels: u32,
    /// Whether they are made as almost all are: 8 bits, colours at half the size, and
    /// all rows at once.
    pub usual: bool,
    /// Width over height of a pixel.
    pub pixel_shape: (u32, u32),
    /// How to turn them into red, green and blue, when it is said.
    pub colours: Option<Colours>,
}

impl Sequence {
    /// Read a parameter set, without the byte that says it is one. `None` if it makes
    /// no sense.
    #[must_use]
    pub fn read(body: &[u8]) -> Option<Self> {
        let mut bits = Bits::new(body);
        let profile = bits.take(8)?;
        bits.take(16)?; // constraints, level
        bits.number()?; // its own number
        let mut usual = true;
        if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
            let sampling = bits.number()?;
            if sampling == 3 {
                bits.take(1)?;
            }
            let deeper = (bits.number()?, bits.number()?);
            usual = sampling <= 1 && deeper == (0, 0);
            bits.take(1)?;
            if bits.take(1)? == 1 {
                for list in 0..if sampling == 3 { 12 } else { 8 } {
                    if bits.take(1)? == 1 {
                        skip_scaling_list(&mut bits, if list < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        bits.number()?; // length of picture numbers
        match bits.number()? {
            0 => {
                bits.number()?;
            }
            1 => {
                bits.take(1)?;
                bits.number()?;
                bits.number()?;
                for _ in 0..bits.number().filter(|n| *n < 256)? {
                    bits.number()?;
                }
            }
            2 => {}
            _ => return None,
        }
        bits.number()?; // reference pictures
        bits.take(1)?;
        let across = bits.number()?.checked_add(1)?;
        let down = bits.number()?.checked_add(1)?;
        let whole = bits.take(1)?;
        let blocks = across.checked_mul(down)?.checked_mul(2 - whole)?;
        let mut sequence = Self {
            pixels: blocks.checked_mul(256)?,
            usual: usual && whole == 1,
            pixel_shape: (1, 1),
            colours: None,
        };
        // The rest only helps to show them.
        sequence.read_looks(&mut bits, whole == 1);
        Some(sequence)
    }

    fn read_looks(&mut self, bits: &mut Bits<'_>, whole: bool) -> Option<()> {
        if !whole {
            bits.take(1)?;
        }
        bits.take(1)?;
        if bits.take(1)? == 1 {
            for _ in 0..4 {
                bits.number()?; // edges left out, which the codec sees to
            }
        }
        if bits.take(1)? == 0 {
            return None;
        }
        if bits.take(1)? == 1 {
            let shape = match bits.take(8)? {
                255 => (bits.take(16)?, bits.take(16)?),
                known => *SHAPES.get(known as usize)?,
            };
            if shape.0 > 0 && shape.1 > 0 {
                self.pixel_shape = shape;
            }
        }
        if bits.take(1)? == 1 {
            bits.take(1)?;
        }
        if bits.take(1)? == 1 {
            bits.take(3)?;
            let full = bits.take(1)? == 1;
            let mut matrix = None;
            if bits.take(1)? == 1 {
                bits.take(16)?;
                matrix = match bits.take(8)? {
                    1 | 9 | 10 => Some(Matrix::Bt709),
                    4..=7 => Some(Matrix::Bt601),
                    _ => None,
                };
            }
            let usual = Matrix::usual_for(self.pixels);
            self.colours = Some(Colours {
                matrix: matrix.unwrap_or(usual),
                full,
            });
        }
        Some(())
    }
}

/// The shapes of pixels that have a number (table E-1).
const SHAPES: [(u32, u32); 17] = [
    (1, 1),
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

fn skip_scaling_list(bits: &mut Bits<'_>, len: usize) -> Option<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..len {
        if next != 0 {
            let code = bits.number()?;
            // Signed numbers alternate: 1, -1, 2, -2…
            let half = i32::try_from(code.div_ceil(2)).ok()?;
            let delta = if code % 2 == 1 { half } else { -half };
            next = last.checked_add(delta)?.rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// Reads bits, leaving out the bytes that only keep start codes from appearing.
struct Bits<'a> {
    bytes: &'a [u8],
    /// Zero bytes in a row just before.
    zeros: usize,
    current: u8,
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            zeros: 0,
            current: 0,
            left: 0,
        }
    }

    fn bit(&mut self) -> Option<u32> {
        if self.left == 0 {
            if self.zeros >= 2 && self.bytes.first() == Some(&3) {
                self.bytes = &self.bytes[1..];
                self.zeros = 0;
            }
            let (first, rest) = self.bytes.split_first()?;
            self.bytes = rest;
            self.zeros = if *first == 0 { self.zeros + 1 } else { 0 };
            (self.current, self.left) = (*first, 8);
        }
        self.left -= 1;
        Some(u32::from(self.current >> self.left & 1))
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = value << 1 | self.bit()?;
        }
        Some(value)
    }

    /// A number written with as many leading zeros as digits (Exp-Golomb).
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.take(zeros)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_the_standard_writes_them() {
        // 1 | 010 | 011 | 00100 | 00111, then the end.
        let bytes = [0b1010_0110, 0b0100_0011, 0b1000_0000];
        let mut bits = Bits::new(&bytes);
        let read: Vec<_> = (0..5).map(|_| bits.number()).collect();
        assert_eq!(read, [Some(0), Some(1), Some(2), Some(3), Some(6)]);
        assert_eq!(bits.number(), None);
        // The third byte of 0 0 3 does not count.
        let mut bits = Bits::new(&[0, 0, 3, 1]);
        assert_eq!(bits.take(24), Some(1));
        assert_eq!(Bits::new(&[0; 9]).number(), None);
    }

    #[test]
    fn known_descriptions_are_understood() {
        // From x264, high profile, 1920×1080 in progressive scan…
        let high = [
            0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0, 0x44,
        ];
        let pixels = |body: &[u8]| Sequence::read(body).map(|s| (s.pixels, s.usual));
        assert_eq!(pixels(&high), Some((1920 * 1088, true)));
        // … and baseline, 640×360.
        let baseline = [0x42, 0xC0, 0x1E, 0xD9, 0x00, 0xA0, 0x2F, 0xF9, 0x61, 0x00];
        assert_eq!(pixels(&baseline), Some((640 * 368, true)));
        assert_eq!(pixels(&[]), None);
        assert_eq!(pixels(&high[..6]), None);
    }

    #[test]
    fn what_is_unusual_is_noticed() {
        // All from x264, 352×288.
        let read = |body: &[u8]| Sequence::read(body).unwrap();
        let usual = Sequence {
            pixels: 352 * 288,
            usual: true,
            pixel_shape: (1, 1),
            colours: None,
        };
        let stretched = [
            0x64, 0x00, 0x0D, 0xAC, 0xD9, 0x41, 0x60, 0x96, 0xC1, 0x04, 0x00, 0x00, 0x03, 0x00,
            0x04, 0x00, 0x00, 0x03, 0x00, 0xC8, 0x3C, 0x50, 0xA6, 0x58,
        ];
        let pixel_shape = (16, 11);
        assert_eq!(
            read(&stretched),
            Sequence {
                pixel_shape,
                ..usual
            }
        );
        let odd_shape = [
            0x64, 0x00, 0x0D, 0xAC, 0xD9, 0x41, 0x60, 0x96, 0xFF, 0xC0, 0x01, 0xC0, 0x01, 0x44,
            0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xC8, 0x3C, 0x50, 0xA6, 0x58,
        ];
        let pixel_shape = (7, 5);
        assert_eq!(
            read(&odd_shape),
            Sequence {
                pixel_shape,
                ..usual
            }
        );
        let high_definition = [
            0x64, 0x00, 0x0D, 0xAC, 0xD9, 0x41, 0x60, 0x96, 0xC0, 0x5A, 0x81, 0x01, 0x00, 0xA0,
            0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x06, 0x41, 0xE2, 0x85, 0x32, 0xC0,
        ];
        let colours = Some(Matrix::Bt709.into());
        assert_eq!(read(&high_definition), Sequence { colours, ..usual });
        let from_a_phone = [
            0x64, 0x00, 0x0D, 0xAC, 0xD9, 0x41, 0x60, 0x96, 0xC0, 0x5B, 0x81, 0x01, 0x03, 0x20,
            0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x06, 0x41, 0xE2, 0x85, 0x32, 0xC0,
        ];
        let colours = Some(Colours {
            matrix: Matrix::Bt601,
            full: true,
        });
        assert_eq!(read(&from_a_phone), Sequence { colours, ..usual });

        // Ten bits, then twice the colours, then rows one time out of two.
        let ten_bits = [
            0x6E, 0x00, 0x0D, 0xA6, 0xCD, 0x94, 0x16, 0x09, 0x6C, 0x04, 0x40,
        ];
        let colourful = [0x7A, 0x00, 0x0D, 0xBC, 0xD9, 0x41, 0x60, 0x96, 0xC0, 0x44];
        let interlaced = [0x64, 0x00, 0x15, 0xAC, 0xD9, 0x41, 0x61, 0x2D, 0x80, 0x88];
        for body in [&ten_bits[..], &colourful, &interlaced] {
            assert!(!read(body).usual, "{body:x?}");
        }
        // Without colours is fine.
        let grey = [
            0x64, 0x00, 0x0D, 0xF3, 0x65, 0x05, 0x82, 0x5B, 0x01, 0x6C, 0x80,
        ];
        assert!(read(&grey).usual);
    }
}
