//! Pictures at another size: still ones, and films as they go.
//!
//! Made smaller, each new pixel is the average of what it covers, so that small text
//! stays readable; made larger, it is a mix of the nearest old ones.

/// What each new sample takes from the old ones, along one side.
struct Axis {
    /// The first old sample and how many, and where their weights begin.
    spans: Vec<(usize, usize, usize)>,
    /// They add up to 256 for each new sample.
    weights: Vec<u16>,
}

impl Axis {
    fn new(from: usize, to: usize) -> Self {
        let mut axis = Self {
            spans: Vec::with_capacity(to),
            weights: Vec::with_capacity(2 * to.max(from)),
        };
        for i in 0..to {
            let weights = axis.weights.len();
            let first = if to > from {
                axis.between(from, to, i)
            } else {
                axis.covered(from, to, i)
            };
            let count = axis.weights.len() - weights;
            axis.spans.push((first, count, weights));
        }
        axis
    }

    /// The old samples that a new one covers, each for its share of it. Returns the
    /// first of them.
    fn covered(&mut self, from: usize, to: usize, i: usize) -> usize {
        // With `to` as the length of an old sample, a new one is `from` long.
        let (start, end) = (i * from, (i + 1) * from);
        let (first, last) = (start / to, (end - 1) / to);
        let (mut covered, mut given) = (0, 0);
        for old in first..=last {
            covered += end.min((old + 1) * to) - start.max(old * to);
            let due = (covered * 256 + from / 2) / from;
            self.weights.push((due - given) as u16);
            given = due;
        }
        first
    }

    /// The two old samples that a new one is between, each according to how close it
    /// is.
    fn between(&mut self, from: usize, to: usize, i: usize) -> usize {
        // From the middle of the first old sample, with `2 * to` as their length.
        let at = ((2 * i + 1) * from).saturating_sub(to);
        let first = at / (2 * to);
        let far = ((at % (2 * to)) * 256 + to) / (2 * to);
        if first + 1 >= from || far == 0 {
            self.weights.push(256);
        } else {
            self.weights.extend([256 - far as u16, far as u16]);
        }
        first
    }
}

/// Change the size of a picture with `C` bytes per sample, whose rows are `stride`
/// bytes apart. Sizes are in samples: width, then height; the old one cannot be
/// nothing.
///
/// # Panics
/// If `data` is shorter than it says.
#[must_use]
pub fn scale<const C: usize>(
    data: &[u8],
    stride: usize,
    from: (usize, usize),
    to: (usize, usize),
) -> Vec<u8> {
    let row = from.0 * C;
    let mut out = Vec::with_capacity(to.0 * to.1 * C);
    if from == to {
        for line in data.chunks(stride).take(from.1) {
            out.extend_from_slice(&line[..row]);
        }
        return out;
    }
    let (across, down) = (Axis::new(from.0, to.0), Axis::new(from.1, to.1));
    // Rows first: that part is done many bytes at a time.
    let mut sums = vec![0u16; row];
    for (first, count, weights) in &down.spans {
        sums.fill(0);
        for (i, weight) in down.weights[*weights..][..*count].iter().enumerate() {
            let line = &data[(first + i) * stride..][..row];
            for (sum, v) in sums.iter_mut().zip(line) {
                *sum += u16::from(*v) * weight;
            }
        }
        if from.0 == to.0 {
            out.extend(sums.iter().map(|v| ((v + 128) >> 8) as u8));
            continue;
        }
        let samples = sums.as_chunks::<C>().0;
        for (first, count, weights) in &across.spans {
            let mut sample = [0u32; C];
            let weights = &across.weights[*weights..][..*count];
            for (old, weight) in samples[*first..][..*count].iter().zip(weights) {
                for (s, v) in sample.iter_mut().zip(old) {
                    *s += u32::from(*v) * u32::from(*weight);
                }
            }
            out.extend(sample.map(|s| ((s + 0x8000) >> 16) as u8));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_new_sample_is_made_of_whole_ones() {
        for (from, to) in [
            (1920, 1280),
            (1920, 854),
            (1366, 640),
            (7, 3),
            (3, 7),
            (640, 641),
            (1, 9),
            (320, 640),
            (5000, 2),
        ] {
            let axis = Axis::new(from, to);
            assert_eq!(axis.spans.len(), to);
            for (first, count, weights) in axis.spans {
                assert!(first + count <= from);
                let sum: u16 = axis.weights[weights..][..count].iter().sum();
                assert_eq!(sum, 256, "{from} to {to}");
            }
        }
    }

    #[test]
    fn fine_stripes_become_an_even_grey_not_coarse_stripes() {
        let stripes: Vec<u8> = (0..1200 * 4)
            .map(|i| if i % 2 == 0 { 0 } else { 200 })
            .collect();
        let grey = scale::<1>(&stripes, 1200, (1200, 4), (400, 2));
        let (min, max) = (grey.iter().min().unwrap(), grey.iter().max().unwrap());
        assert!(*min >= 60 && *max <= 140, "{min}..{max}");
        let grey = scale::<1>(&stripes, 1200, (1200, 4), (600, 2));
        assert!(grey.iter().all(|v| *v == 100));
    }

    #[test]
    fn made_larger_a_slope_stays_a_slope() {
        let slope = [0, 100, 200];
        let larger = scale::<1>(&slope, 3, (3, 1), (12, 1));
        assert_eq!(larger, [0, 0, 13, 38, 63, 88, 113, 138, 163, 188, 200, 200]);
        // Both ways, and each colour apart.
        let corner = [0, 10, 100, 10, 0, 10, 100, 10];
        let larger = scale::<2>(&corner, 4, (2, 2), (4, 4));
        let row = [0, 10, 25, 10, 75, 10, 100, 10];
        assert!(larger.chunks(8).all(|r| r == row), "{larger:?}");
    }

    #[test]
    fn the_same_size_is_a_copy() {
        let data = [1, 2, 9, 3, 4, 9];
        assert_eq!(scale::<1>(&data, 3, (2, 2), (2, 2)), [1, 2, 3, 4]);
    }
}
