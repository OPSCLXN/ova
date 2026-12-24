//! Telling a voice from a silence, so that silence is not sent.

/// How sure of hearing a voice one must be to begin sending.
const OPEN: f32 = 0.55;

/// Below this, it may be over.
const CLOSE: f32 = 0.35;

/// Quieter than this, in decibels, it is no one's voice.
const INAUDIBLE: f32 = -58.0;

/// Blocks still sent once the voice stops: ends of words are quiet, and a breath
/// between two sentences is part of speaking. 400 ms.
const HOLD: u32 = 20;

/// What to do with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nobody speaks: keep it.
    Closed,
    /// Someone begins to speak.
    Opens,
    /// Someone is speaking.
    Open,
    /// Send this one, and no more after it.
    Closes,
}

/// Decides block after block whether to send.
#[derive(Debug, Default)]
pub struct Gate {
    /// Blocks left to send, 0 when closed.
    left: u32,
}

impl Gate {
    /// Judge a block, given how likely it is a voice (0 to 1) and its level.
    pub fn judge(&mut self, likely: f32, level: f32) -> Verdict {
        let threshold = if self.left > 0 { CLOSE } else { OPEN };
        let speaking = likely > threshold && level > INAUDIBLE;
        let was_open = self.left > 0;
        if speaking {
            self.left = HOLD;
        } else {
            self.left = self.left.saturating_sub(1);
        }
        match (was_open, self.left > 0) {
            (false, false) => Verdict::Closed,
            (false, true) => Verdict::Opens,
            (true, true) => Verdict::Open,
            (true, false) => Verdict::Closes,
        }
    }

    /// Whether blocks are being sent.
    pub fn is_open(&self) -> bool {
        self.left > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_opens_at_once_and_closes_after_a_while() {
        let mut gate = Gate::default();
        assert_eq!(gate.judge(0.1, -20.0), Verdict::Closed);
        assert_eq!(gate.judge(0.9, -20.0), Verdict::Opens);
        assert_eq!(gate.judge(0.4, -20.0), Verdict::Open); // not sure, still open
        for _ in 1..HOLD {
            assert_eq!(gate.judge(0.0, -70.0), Verdict::Open);
        }
        assert_eq!(gate.judge(0.0, -70.0), Verdict::Closes);
        assert_eq!(gate.judge(0.0, -70.0), Verdict::Closed);
        assert!(!gate.is_open());
    }

    #[test]
    fn a_murmur_from_the_next_room_does_not_open_it() {
        let mut gate = Gate::default();
        assert_eq!(gate.judge(0.99, -65.0), Verdict::Closed);
        assert_eq!(gate.judge(0.99, -45.0), Verdict::Opens);
    }
}
