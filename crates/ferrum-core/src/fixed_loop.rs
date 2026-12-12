//! Fixed-timestep game loop accumulator.
//!
//! Game logic advances in fixed steps (deterministic, replay-friendly);
//! rendering interpolates with `alpha` between the last two states.
//! Frame time is clamped to `max_frame_time` (spiral-of-death guard) and
//! an optional per-frame step cap drops backlog instead of stalling.

use std::time::Duration;

/// Whole fixed steps contained in `acc` (Duration/Duration не существует в std).
fn whole_steps(acc: Duration, fixed: Duration) -> u32 {
    let r = acc.as_nanos() / fixed.as_nanos();
    u32::try_from(r).unwrap_or(u32::MAX)
}

/// Source of monotonic time for the main loop.
pub trait Clock {
    fn now(&self) -> std::time::Instant;
}

/// Real clock backed by `std::time::Instant`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
}

/// Result of one `advance`: how many fixed steps to simulate and the
/// interpolation alpha (`accumulator / fixed_dt`, in `[0, 1)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopAdvance {
    pub steps: u32,
    pub alpha: f32,
}

pub struct FixedLoop {
    fixed_dt: Duration,
    max_frame_time: Duration,
    max_steps: u32,
    accumulator: Duration,
    total_steps: u64,
}

impl FixedLoop {
    /// # Panics
    /// If `fixed_dt` is zero.
    pub fn new(fixed_dt: Duration, max_frame_time: Duration) -> Self {
        assert!(!fixed_dt.is_zero(), "fixed_dt must be non-zero");
        assert!(!max_frame_time.is_zero(), "max_frame_time must be non-zero");
        Self {
            fixed_dt,
            max_frame_time,
            max_steps: u32::MAX,
            accumulator: Duration::ZERO,
            total_steps: 0,
        }
    }

    /// Cap simulation steps per frame; excess backlog is dropped
    /// (slow-motion) instead of spiraling. Returns `self` for chaining.
    pub fn with_max_steps(mut self, max_steps: u32) -> Self {
        assert!(max_steps > 0, "max_steps must be non-zero");
        self.max_steps = max_steps;
        self
    }

    pub fn fixed_dt(&self) -> Duration {
        self.fixed_dt
    }

    pub fn accumulator(&self) -> Duration {
        self.accumulator
    }

    pub fn total_steps(&self) -> u64 {
        self.total_steps
    }

    /// Interpolation factor in `[0, 1)` for rendering between states.
    pub fn alpha(&self) -> f32 {
        (self.accumulator.as_secs_f64() / self.fixed_dt.as_secs_f64()).clamp(0.0, 1.0) as f32
    }

    /// Clear accumulator and total step counter.
    pub fn reset(&mut self) {
        self.accumulator = Duration::ZERO;
        self.total_steps = 0;
    }

    /// Feed one rendered frame's elapsed time; returns fixed steps to run.
    pub fn advance(&mut self, frame_dt: Duration) -> LoopAdvance {
        let clamped = frame_dt.min(self.max_frame_time);
        self.accumulator += clamped;
        let available = whole_steps(self.accumulator, self.fixed_dt);
        let steps = available.min(self.max_steps);
        let consumed = self
            .fixed_dt
            .checked_mul(steps)
            .expect("steps * fixed_dt cannot overflow: bounded by accumulator");
        self.accumulator -= consumed;
        if steps == self.max_steps && self.accumulator >= self.fixed_dt {
            // Дроп бэклога: игра замедляется вместо спирали смерти.
            let full = whole_steps(self.accumulator, self.fixed_dt);
            let drop_total = self
                .fixed_dt
                .checked_mul(full)
                .expect("full * fixed_dt bounded by accumulator");
            self.accumulator -= drop_total;
        }
        self.total_steps += steps as u64;
        LoopAdvance {
            steps,
            alpha: self.alpha(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn accumulates_partial_steps() {
        let mut lp = FixedLoop::new(ms(20), ms(250));
        let a1 = lp.advance(ms(10));
        assert_eq!(a1.steps, 0);
        assert!((a1.alpha - 0.5).abs() < 1e-6);
        let a2 = lp.advance(ms(10));
        assert_eq!(a2.steps, 1);
        assert!(a2.alpha.abs() < 1e-6);
        assert_eq!(lp.total_steps(), 1);
    }

    #[test]
    fn multiple_steps_per_frame() {
        let mut lp = FixedLoop::new(ms(16), ms(250));
        let adv = lp.advance(ms(50));
        assert_eq!(adv.steps, 3);
        assert!((adv.alpha - 2.0 / 16.0).abs() < 1e-6);
    }

    #[test]
    fn frame_time_is_clamped() {
        let mut lp = FixedLoop::new(ms(20), ms(100));
        let adv = lp.advance(Duration::from_secs(5));
        assert_eq!(adv.steps, 5, "5s clamped to 100ms = 5 steps of 20ms");
    }

    #[test]
    fn max_steps_drops_backlog() {
        let mut lp = FixedLoop::new(ms(10), ms(1000)).with_max_steps(2);
        let adv = lp.advance(ms(100));
        assert_eq!(adv.steps, 2);
        assert!(adv.alpha < 1.0, "backlog dropped, alpha={}", adv.alpha);
        assert_eq!(lp.total_steps(), 2);
    }

    #[test]
    fn deterministic_for_same_input_sequence() {
        let run = |lp: &mut FixedLoop| -> Vec<(u32, u32)> {
            [7u64, 13, 29, 3, 100, 16, 16, 1]
                .iter()
                .map(|&d| {
                    let a = lp.advance(ms(d));
                    (a.steps, lp.total_steps() as u32)
                })
                .collect()
        };
        let mut a = FixedLoop::new(ms(16), ms(250));
        let mut b = FixedLoop::new(ms(16), ms(250));
        assert_eq!(run(&mut a), run(&mut b));
    }
}
