//! Log time axis
//!
//! `x_norm(age) = ln(1 + age/tau) / ln(1 + T/tau)`: 0 = newest (right edge), 1 = oldest (left edge).
//! `age_at(s) = tau * ((1 + T/tau)^(1 - s) - 1)` with `s` in `[0,1]` left to right.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[derive(Default)]
pub enum TimeScale {
    Strong,
    #[default]
    Balanced,
    Gentle,
    Linear,
}

impl TimeScale {
    pub const ALL: [TimeScale; 4] =
        [TimeScale::Linear, TimeScale::Gentle, TimeScale::Balanced, TimeScale::Strong];

    pub fn tau(self) -> Option<f32> {
        match self {
            TimeScale::Strong => Some(2.0),
            TimeScale::Balanced => Some(5.0),
            TimeScale::Gentle => Some(20.0),
            TimeScale::Linear => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            TimeScale::Strong => "Strong log",
            TimeScale::Balanced => "Balanced log",
            TimeScale::Gentle => "Gentle log",
            TimeScale::Linear => "Linear",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            TimeScale::Strong => "strong",
            TimeScale::Balanced => "balanced",
            TimeScale::Gentle => "gentle",
            TimeScale::Linear => "linear",
        }
    }
    pub fn parse(s: &str) -> Option<TimeScale> {
        TimeScale::ALL.into_iter().find(|t| t.as_str() == s)
    }
}


#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogAxis {
    /// Window length `T` in seconds.
    pub window: f32,
    /// `None` = linear.
    pub tau: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub age: f32,
    /// Position in `[0,1]` left to right.
    pub s: f32,
    pub label: String,
}

impl LogAxis {
    pub fn new(window: f32, scale: TimeScale) -> Self {
        LogAxis { window: window.max(f32::MIN_POSITIVE), tau: scale.tau() }
    }

    /// Fraction of the width measured from the right edge consumed by data younger than `age`.
    pub fn x_norm(&self, age: f32) -> f32 {
        let a = age.clamp(0.0, self.window);
        match self.tau {
            Some(tau) => (1.0 + a / tau).ln() / (1.0 + self.window / tau).ln(),
            None => a / self.window,
        }
    }

    /// Position `s` in `[0,1]` from the left edge for a given age.
    pub fn s_of_age(&self, age: f32) -> f32 {
        1.0 - self.x_norm(age)
    }

    /// Age at horizontal position `s` (0 = left/oldest, 1 = right/newest).
    pub fn age_at(&self, s: f32) -> f32 {
        let s = s.clamp(0.0, 1.0);
        match self.tau {
            Some(tau) => tau * ((1.0 + self.window / tau).powf(1.0 - s) - 1.0),
            None => (1.0 - s) * self.window,
        }
    }

    /// Horizontal positions (0 = oldest) of the vertical grid lines: 10 s, 30 s, then every minute.
    pub fn grid(&self) -> Vec<f32> {
        let minutes = (1..).map(|m| m as f32 * 60.0).take_while(|a| *a < self.window);
        [10.0, 30.0].into_iter().chain(minutes).filter(|a| *a < self.window).map(|a| self.s_of_age(a)).collect()
    }

    /// Positions of the lines splitting the time range into fifths.
    pub fn fifths(&self) -> Vec<f32> {
        (1..5).map(|k| self.s_of_age(self.window * k as f32 / 5.0)).collect()
    }

    /// Fixed labelled ticks that fit inside the window.
    pub fn ticks(&self) -> Vec<Tick> {
        const CANDIDATES: [(f32, &str); 6] =
            [(10.0, "10 s"), (30.0, "30 s"), (60.0, "1 m"), (120.0, "2 m"), (300.0, "5 m"), (600.0, "10 m")];
        CANDIDATES
            .iter()
            .filter(|(a, _)| *a <= self.window + 0.001)
            .map(|(a, l)| Tick { age: *a, s: self.s_of_age(*a), label: (*l).to_string() })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aggregation {
    Mean,
    /// Keeps spikes visible in the compressed (old) region.
    Max,
}

#[derive(Clone, Copy, Debug)]
pub struct ResampleOpts {
    pub agg: Aggregation,
    /// Interpolation is refused across a hole larger than this (NaN output instead).
    pub max_gap_secs: f32,
    /// Hold the last value this long past the newest sample at the right edge.
    pub hold_secs: f32,
}

impl Default for ResampleOpts {
    fn default() -> Self {
        ResampleOpts { agg: Aggregation::Mean, max_gap_secs: 10.0, hold_secs: 6.0 }
    }
}

/// One output value per pixel column, left (oldest) to right (newest). `NaN` = no data (line break).
///
/// `ts` must be ascending. O(width + n): the monotonic pointer walks the samples once.
/// Dense end (fewer than one sample per column): linear interpolation. Compressed end (many
/// samples per column): mean or max.
pub fn resample(
    ts: &[f32],
    vs: &[f32],
    now: f32,
    width: usize,
    axis: &LogAxis,
    opts: ResampleOpts,
) -> Vec<f32> {
    let mut out = vec![f32::NAN; width];
    let n = ts.len().min(vs.len());
    if width == 0 || n == 0 {
        return out;
    }
    let mut lo = 0usize;
    for (i, slot) in out.iter_mut().enumerate() {
        let s0 = i as f32 / width as f32;
        let s1 = (i + 1) as f32 / width as f32;
        let t0 = now - axis.age_at(s0);
        let t1 = now - axis.age_at(s1);
        while lo < n && ts[lo] < t0 {
            lo += 1;
        }
        let last_col = i + 1 == width;
        let mut j = lo;
        let (mut sum, mut cnt, mut mx) = (0.0f64, 0usize, f32::NEG_INFINITY);
        while j < n && (ts[j] < t1 || (last_col && ts[j] <= t1)) {
            let v = vs[j];
            if v.is_finite() {
                sum += v as f64;
                cnt += 1;
                mx = mx.max(v);
            }
            j += 1;
        }
        if j > lo {
            // Samples fell inside this column.
            if cnt > 0 {
                *slot = match opts.agg {
                    Aggregation::Mean => (sum / cnt as f64) as f32,
                    Aggregation::Max => mx,
                };
            }
            // All-NaN samples: leave NaN (a break).
            continue;
        }
        // No sample inside: interpolate at the column centre. `lo` is the first sample >= t1.
        let tc = 0.5 * (t0 + t1);
        let prev = if lo > 0 { Some(lo - 1) } else { None };
        let next = if lo < n { Some(lo) } else { None };
        *slot = match (prev, next) {
            (Some(p), Some(q)) => {
                let (tp, tq) = (ts[p], ts[q]);
                if tq - tp > opts.max_gap_secs || !vs[p].is_finite() || !vs[q].is_finite() {
                    f32::NAN
                } else if tq <= tp {
                    vs[p]
                } else {
                    let f = ((tc - tp) / (tq - tp)).clamp(0.0, 1.0);
                    vs[p] + (vs[q] - vs[p]) * f
                }
            }
            (Some(p), None) => {
                if tc - ts[p] <= opts.hold_secs && vs[p].is_finite() {
                    vs[p]
                } else {
                    f32::NAN
                }
            }
            _ => f32::NAN,
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(s: TimeScale) -> LogAxis {
        LogAxis::new(600.0, s)
    }

    #[test]
    fn plan_table_balanced() {
        let a = axis(TimeScale::Balanced);
        let expect = [(5.0, 0.145), (10.0, 0.229), (30.0, 0.406), (60.0, 0.535), (120.0, 0.671), (300.0, 0.857), (600.0, 1.0)];
        for (age, want) in expect {
            let got = a.x_norm(age);
            assert!((got - want).abs() < 0.002, "age {age}: got {got}, want {want}");
        }
    }

    #[test]
    fn round_trip() {
        for scale in TimeScale::ALL {
            let a = axis(scale);
            for k in 0..=100 {
                let s = k as f32 / 100.0;
                let back = a.s_of_age(a.age_at(s));
                assert!((back - s).abs() < 1e-3, "{scale:?} s={s} back={back}");
            }
        }
    }

    #[test]
    fn boundaries() {
        for scale in TimeScale::ALL {
            let a = axis(scale);
            assert!(a.age_at(1.0).abs() < 1e-4);
            assert!((a.age_at(0.0) - 600.0).abs() < 1e-2);
            assert_eq!(a.x_norm(0.0), 0.0);
            assert!((a.x_norm(600.0) - 1.0).abs() < 1e-5);
            assert_eq!(a.x_norm(10_000.0), a.x_norm(600.0)); // clamped
        }
    }

    #[test]
    fn age_monotonic_decreasing_in_s() {
        for scale in TimeScale::ALL {
            let a = axis(scale);
            let mut prev = f32::INFINITY;
            for k in 0..=500 {
                let age = a.age_at(k as f32 / 500.0);
                assert!(age <= prev + 1e-4);
                prev = age;
            }
        }
    }

    #[test]
    fn stronger_scale_gives_newest_more_width() {
        let strong = axis(TimeScale::Strong).x_norm(10.0);
        let bal = axis(TimeScale::Balanced).x_norm(10.0);
        let gentle = axis(TimeScale::Gentle).x_norm(10.0);
        let lin = axis(TimeScale::Linear).x_norm(10.0);
        assert!(strong > bal && bal > gentle && gentle > lin);
    }

    #[test]
    fn ticks_are_ordered_and_labelled() {
        let t = axis(TimeScale::Balanced).ticks();
        assert_eq!(t.len(), 6);
        assert_eq!(t[0].label, "10 s");
        assert!(t.windows(2).all(|w| w[0].s > w[1].s));
        assert!((t[5].s - 0.0).abs() < 1e-5);
        let short = LogAxis::new(120.0, TimeScale::Balanced).ticks();
        assert_eq!(short.len(), 4);
    }

    #[test]
    fn resample_constant_signal() {
        let ts: Vec<f32> = (0..=600).map(|i| i as f32).collect();
        let vs = vec![42.0; ts.len()];
        let out = resample(&ts, &vs, 600.0, 200, &axis(TimeScale::Balanced), ResampleOpts::default());
        assert_eq!(out.len(), 200);
        assert!(out.iter().all(|v| (v - 42.0).abs() < 1e-3), "{:?}", &out[..5]);
    }

    #[test]
    fn resample_dense_end_interpolates_a_ramp() {
        // v = t, one sample per second; newest region has several columns per sample.
        let ts: Vec<f32> = (0..=100).map(|i| i as f32).collect();
        let vs = ts.clone();
        let a = LogAxis::new(100.0, TimeScale::Strong);
        let out = resample(&ts, &vs, 100.0, 400, &a, ResampleOpts::default());
        // right-most columns must be near 100 and non-decreasing
        let tail = &out[380..400];
        assert!(tail.iter().all(|v| v.is_finite()));
        assert!(tail.windows(2).all(|w| w[1] >= w[0] - 1e-3));
        assert!(tail[19] > 98.0);
    }

    #[test]
    fn resample_max_keeps_spike_in_old_region() {
        let mut ts = Vec::new();
        let mut vs = Vec::new();
        for i in 0..=600 {
            ts.push(i as f32);
            vs.push(if i == 100 { 100.0 } else { 0.0 });
        }
        let a = axis(TimeScale::Balanced);
        let mean = resample(&ts, &vs, 600.0, 100, &a, ResampleOpts::default());
        let max = resample(&ts, &vs, 600.0, 100, &a, ResampleOpts { agg: Aggregation::Max, ..Default::default() });
        let m_mean = mean.iter().cloned().fold(0.0, f32::max);
        let m_max = max.iter().cloned().fold(0.0, f32::max);
        assert_eq!(m_max, 100.0);
        assert!(m_mean < 100.0);
    }

    #[test]
    fn resample_gap_breaks_line() {
        let ts = vec![0.0, 1.0, 2.0, 100.0, 101.0];
        let vs = vec![1.0; 5];
        let out = resample(&ts, &vs, 101.0, 100, &LogAxis::new(101.0, TimeScale::Linear), ResampleOpts::default());
        assert!(out.iter().any(|v| v.is_nan()));
        assert!(out.iter().any(|v| v.is_finite()));
    }

    #[test]
    fn resample_empty_and_zero_width() {
        let a = axis(TimeScale::Balanced);
        assert!(resample(&[], &[], 0.0, 10, &a, ResampleOpts::default()).iter().all(|v| v.is_nan()));
        assert!(resample(&[1.0], &[1.0], 1.0, 0, &a, ResampleOpts::default()).is_empty());
    }
}
