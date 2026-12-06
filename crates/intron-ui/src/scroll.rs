//! Coalescing for mouse-wheel input.
//!
//! A trackpad or a fast wheel delivers a burst of SGR scroll events, sometimes
//! hundreds in one read. Applying each one to the transcript costs a full
//! redraw, so the event loop folds a burst into one signed row delta and
//! commits it once per loop iteration. This type is deliberately free of any
//! terminal or `ScrollBox` dependency so the folding rules are unit-testable.

/// Rows per wheel notch. One notch usually reports one line; three keeps
/// scrolling from feeling like a crawl.
pub const MOUSE_SCROLL_LINES: i32 = 3;

/// A hard ceiling on the pending delta, independent of the viewport. The
/// application clamps further to two viewport heights; this only stops an
/// absurd burst from growing the accumulator without bound.
pub const MAX_PENDING_ROWS: i32 = 240;

/// Which way a wheel notch turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelDirection {
    /// Toward older content.
    Up,
    /// Toward newer content.
    Down,
}

impl WheelDirection {
    fn delta(self) -> i32 {
        match self {
            Self::Up => MOUSE_SCROLL_LINES,
            Self::Down => -MOUSE_SCROLL_LINES,
        }
    }
}

/// A signed row delta with latest-value semantics.
///
/// Positive means up (older content), negative means down (newer content).
/// Opposite directions cancel, so a wheel wobble does not scroll twice.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScrollAccumulator {
    pending: i32,
}

impl ScrollAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one wheel notch into the pending delta.
    pub fn wheel(&mut self, direction: WheelDirection) {
        self.push(direction.delta());
    }

    /// Fold a raw signed row delta into the pending delta.
    fn push(&mut self, delta: i32) {
        self.pending = self
            .pending
            .saturating_add(delta)
            .clamp(-MAX_PENDING_ROWS, MAX_PENDING_ROWS);
    }

    /// The rows waiting to be applied. Positive is up.
    pub fn pending(&self) -> i32 {
        self.pending
    }

    pub fn is_empty(&self) -> bool {
        self.pending() == 0
    }

    /// Take the pending delta, clamped to `max_rows` in its direction, and
    /// leave the accumulator empty. A burst is one scroll, not a bank for
    /// later frames.
    pub fn take(&mut self, max_rows: u16) -> i32 {
        let pending = std::mem::take(&mut self.pending);
        let max = i32::from(max_rows.max(1));
        pending.clamp(-max, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_notch_is_three_lines() {
        let mut accumulator = ScrollAccumulator::new();
        accumulator.wheel(WheelDirection::Up);
        assert_eq!(accumulator.pending(), MOUSE_SCROLL_LINES);
        assert_eq!(accumulator.take(u16::MAX), MOUSE_SCROLL_LINES);
    }

    #[test]
    fn a_thousand_notches_clamp_to_the_maximum() {
        let mut accumulator = ScrollAccumulator::new();
        for _ in 0..1000 {
            accumulator.wheel(WheelDirection::Up);
        }
        assert_eq!(accumulator.pending(), MAX_PENDING_ROWS);

        // The frame clamp is tighter than the bank when the viewport is small.
        assert_eq!(accumulator.take(20), 20);
        assert!(accumulator.is_empty());
    }

    #[test]
    fn opposite_directions_cancel() {
        let mut accumulator = ScrollAccumulator::new();
        accumulator.wheel(WheelDirection::Up);
        accumulator.wheel(WheelDirection::Down);
        assert!(accumulator.is_empty());

        accumulator.wheel(WheelDirection::Down);
        accumulator.wheel(WheelDirection::Up);
        assert!(accumulator.is_empty());

        accumulator.wheel(WheelDirection::Up);
        accumulator.wheel(WheelDirection::Down);
        accumulator.wheel(WheelDirection::Up);
        assert_eq!(accumulator.pending(), MOUSE_SCROLL_LINES);
    }

    #[test]
    fn one_application_drains_the_accumulator() {
        let mut accumulator = ScrollAccumulator::new();
        for _ in 0..10 {
            accumulator.wheel(WheelDirection::Up);
        }
        for _ in 0..4 {
            accumulator.wheel(WheelDirection::Down);
        }
        assert_eq!(accumulator.pending(), 6 * MOUSE_SCROLL_LINES);

        let applied = accumulator.take(1000);
        assert_eq!(applied, 6 * MOUSE_SCROLL_LINES);
        assert!(accumulator.is_empty());
        assert_eq!(accumulator.take(1000), 0);
    }

    #[test]
    fn take_clamps_in_both_directions() {
        let mut up = ScrollAccumulator::new();
        up.wheel(WheelDirection::Up);
        up.wheel(WheelDirection::Up);
        assert_eq!(up.take(2), 2);

        let mut down = ScrollAccumulator::new();
        down.wheel(WheelDirection::Down);
        down.wheel(WheelDirection::Down);
        assert_eq!(down.take(2), -2);
    }

    #[test]
    fn a_zero_row_limit_still_scrolls_one_row() {
        let mut accumulator = ScrollAccumulator::new();
        accumulator.wheel(WheelDirection::Down);
        assert_eq!(accumulator.take(0), -1);
    }
}
