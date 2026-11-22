//! Heat-map bands and text buckets (pure functions).
//!
//! Thresholds are provisional until sampled from reference Windows screenshots (Phase 0, task 0.9).
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeatMetric {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
}

const MIB: f64 = 1024.0 * 1024.0;

fn thresholds(m: HeatMetric) -> [f64; 4] {
    match m {
        // percent
        HeatMetric::Cpu | HeatMetric::Gpu => [0.5, 5.0, 25.0, 50.0],
        // bytes
        HeatMetric::Memory => [100.0 * MIB, 500.0 * MIB, 1024.0 * MIB, 2048.0 * MIB],
        // bytes per second (disk MB/s, network: 0.1 / 1 / 10 / 50 Mbps)
        HeatMetric::Disk => [0.1 * MIB, 1.0 * MIB, 10.0 * MIB, 50.0 * MIB],
        HeatMetric::Network => [12_500.0, 125_000.0, 1_250_000.0, 6_250_000.0],
    }
}

/// Band `0..=4`: the number of thresholds the value reaches. NaN is band 0.
pub fn heat_band(metric: HeatMetric, value: f64) -> u8 {
    if !value.is_finite() {
        return 0;
    }
    thresholds(metric).iter().filter(|t| value >= **t).count() as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PowerBucket {
    VeryLow,
    Low,
    Moderate,
    High,
    VeryHigh,
}

impl PowerBucket {
    pub fn label(self) -> &'static str {
        match self {
            PowerBucket::VeryLow => "Very low",
            PowerBucket::Low => "Low",
            PowerBucket::Moderate => "Moderate",
            PowerBucket::High => "High",
            PowerBucket::VeryHigh => "Very high",
        }
    }

    /// `fraction` = process power / total estimated system power, in `[0, 1]`.
    pub fn from_fraction(fraction: f32) -> PowerBucket {
        let f = if fraction.is_finite() { fraction } else { 0.0 };
        if f < 0.02 {
            PowerBucket::VeryLow
        } else if f < 0.08 {
            PowerBucket::Low
        } else if f < 0.20 {
            PowerBucket::Moderate
        } else if f < 0.40 {
            PowerBucket::High
        } else {
            PowerBucket::VeryHigh
        }
    }
}

/// Trailing-window average used for "Power usage trend" (2 minutes, like Windows).
#[derive(Clone, Debug)]
pub struct PowerTrendWindow {
    window_secs: f32,
    pts: VecDeque<(f32, f32)>,
}

impl PowerTrendWindow {
    pub fn new(window_secs: f32) -> Self {
        PowerTrendWindow { window_secs, pts: VecDeque::new() }
    }
    pub fn two_minutes() -> Self {
        Self::new(120.0)
    }
    pub fn push(&mut self, t: f32, fraction: f32) {
        self.pts.push_back((t, fraction));
        while let Some(&(t0, _)) = self.pts.front() {
            if t0 < t - self.window_secs {
                self.pts.pop_front();
            } else {
                break;
            }
        }
    }
    pub fn mean(&self) -> f32 {
        if self.pts.is_empty() {
            0.0
        } else {
            self.pts.iter().map(|p| p.1).sum::<f32>() / self.pts.len() as f32
        }
    }
    pub fn bucket(&self) -> PowerBucket {
        PowerBucket::from_fraction(self.mean())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_cpu() {
        assert_eq!(heat_band(HeatMetric::Cpu, 0.0), 0);
        assert_eq!(heat_band(HeatMetric::Cpu, 0.5), 1);
        assert_eq!(heat_band(HeatMetric::Cpu, 7.0), 2);
        assert_eq!(heat_band(HeatMetric::Cpu, 30.0), 3);
        assert_eq!(heat_band(HeatMetric::Cpu, 99.0), 4);
        assert_eq!(heat_band(HeatMetric::Cpu, f64::NAN), 0);
    }

    #[test]
    fn bands_memory_and_monotonic() {
        assert_eq!(heat_band(HeatMetric::Memory, 50.0 * MIB), 0);
        assert_eq!(heat_band(HeatMetric::Memory, 3.0 * 1024.0 * MIB), 4);
        for m in [HeatMetric::Cpu, HeatMetric::Memory, HeatMetric::Disk, HeatMetric::Network, HeatMetric::Gpu] {
            let mut prev = 0;
            let mut v = 0.0;
            while v < 1e10 {
                let b = heat_band(m, v);
                assert!(b >= prev && b <= 4);
                prev = b;
                v = v * 1.5 + 1.0;
            }
        }
    }

    #[test]
    fn buckets() {
        assert_eq!(PowerBucket::from_fraction(0.0), PowerBucket::VeryLow);
        assert_eq!(PowerBucket::from_fraction(0.05), PowerBucket::Low);
        assert_eq!(PowerBucket::from_fraction(0.1), PowerBucket::Moderate);
        assert_eq!(PowerBucket::from_fraction(0.3), PowerBucket::High);
        assert_eq!(PowerBucket::from_fraction(0.9), PowerBucket::VeryHigh);
        assert_eq!(PowerBucket::from_fraction(f32::NAN), PowerBucket::VeryLow);
        assert!(PowerBucket::High > PowerBucket::Low);
        assert_eq!(PowerBucket::VeryHigh.label(), "Very high");
    }

    #[test]
    fn trend_window_averages_and_expires() {
        let mut w = PowerTrendWindow::two_minutes();
        for i in 0..60 {
            w.push(i as f32, 0.5);
        }
        assert_eq!(w.bucket(), PowerBucket::VeryHigh);
        for i in 60..400 {
            w.push(i as f32, 0.0);
        }
        // the 0.5 samples are older than 120 s now
        assert_eq!(w.bucket(), PowerBucket::VeryLow);
    }
}
