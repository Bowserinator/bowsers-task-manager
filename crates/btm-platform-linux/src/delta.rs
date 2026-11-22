//! Rates of change between successive samples of monotonically increasing counters.
use std::time::Instant;

/// Time between successive samples.
#[derive(Default)]
pub struct Interval(Option<Instant>);

impl Interval {
    /// Records `now` and returns the seconds since the previous call. `None` for the first call or
    /// when no time has passed, so callers can treat both as "no rate yet".
    pub fn advance(&mut self, now: Instant) -> Option<f64> {
        let secs = self.0.map(|at| now.saturating_duration_since(at).as_secs_f64()).filter(|s| *s > 0.0);
        self.0 = Some(now);
        secs
    }

    /// Forgets the previous sample.
    pub fn reset(&mut self) {
        self.0 = None;
    }
}

/// One counter and when it was last read.
#[derive(Default)]
pub struct CounterRate(Option<(u64, Instant)>);

impl CounterRate {
    /// Records `value` and returns how much it grew per second since the previous call. `None` for
    /// the first call or when no time has passed.
    pub fn update(&mut self, value: u64, now: Instant) -> Option<f64> {
        let rate = self.0.and_then(|(before, at)| {
            let secs = now.saturating_duration_since(at).as_secs_f64();
            (secs > 0.0).then(|| value.saturating_sub(before) as f64 / secs)
        });
        self.0 = Some((value, now));
        rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn interval_skips_first_and_zero_gaps() {
        let t0 = Instant::now();
        let mut i = Interval::default();
        assert_eq!(i.advance(t0), None);
        assert_eq!(i.advance(t0), None);
        assert_eq!(i.advance(t0 + Duration::from_secs(2)), Some(2.0));
        i.reset();
        assert_eq!(i.advance(t0 + Duration::from_secs(3)), None);
    }

    #[test]
    fn counter_rate_is_per_second() {
        let t0 = Instant::now();
        let mut c = CounterRate::default();
        assert_eq!(c.update(100, t0), None);
        assert_eq!(c.update(300, t0 + Duration::from_secs(2)), Some(100.0));
        assert_eq!(c.update(50, t0 + Duration::from_secs(3)), Some(0.0));
    }
}
