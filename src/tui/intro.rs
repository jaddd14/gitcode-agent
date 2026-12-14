//! A brief idle turn; no splash and no separate input reader.

use super::widgets::Glyphs;
use crate::theme::ColorMode;
use std::time::{Duration, Instant};

pub(super) fn enabled(mode: ColorMode) -> bool {
    mode == ColorMode::TrueColor
        && !Glyphs::detect().ascii
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("GITCODE_REDUCE_MOTION").as_deref() != Ok("1")
}

// Short transitions and longer resting poses, with the last pose centered.
const STEPS: [(u64, usize); 8] = [
    (450, 1),
    (610, 0),
    (1110, 1),
    (1270, 2),
    (1590, 3),
    (1750, 4),
    (2250, 3),
    (2410, 2),
];

#[derive(Default)]
pub(super) struct Turn {
    started: Option<Instant>,
    step: usize,
}

impl Turn {
    pub(super) fn painted(&mut self) {
        self.started.get_or_insert_with(Instant::now);
    }
    pub(super) fn pose(&self) -> usize {
        self.step.checked_sub(1).map_or(2, |i| STEPS[i].1)
    }
    pub(super) fn deadline(&self) -> Option<tokio::time::Instant> {
        Some((self.started? + Duration::from_millis(STEPS.get(self.step)?.0)).into())
    }
    pub(super) fn advance(&mut self) -> bool {
        let elapsed = self.started.map_or(0, |start| start.elapsed().as_millis());
        self.step = STEPS
            .iter()
            .take_while(|(ms, _)| elapsed >= u128::from(*ms))
            .count();
        self.step < STEPS.len()
    }
}

const REST: Duration = Duration::from_secs(18);

#[derive(Default)]
pub(super) struct Idle(Option<tokio::time::Instant>);

impl Idle {
    pub(super) fn reset(&mut self) {
        self.0 = None;
    }
    pub(super) fn update(
        &mut self,
        eligible: bool,
        now: tokio::time::Instant,
    ) -> Option<tokio::time::Instant> {
        if !eligible {
            self.reset();
            return None;
        }
        Some(*self.0.get_or_insert(now + REST))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_movement_requires_fresh_uninterrupted_rest() {
        let start = tokio::time::Instant::now();
        let mut idle = Idle::default();
        assert_eq!(idle.update(false, start), None);
        assert_eq!(idle.update(true, start), Some(start + REST));
        let later = start + Duration::from_secs(4);
        assert_eq!(idle.update(true, later), Some(start + REST));
        idle.reset();
        assert_eq!(idle.update(true, later), Some(later + REST));
        assert_eq!(idle.update(false, later), None);
        assert_eq!(idle.update(true, later), Some(later + REST));
    }
}
