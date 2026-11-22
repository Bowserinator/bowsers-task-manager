//! In-memory, timestamped history (never persisted). Index-free so changing the update speed
//! never distorts the time axis.
use crate::model::DeviceId;
use std::collections::{HashMap, VecDeque};

/// Default window: 10 minutes.
pub const DEFAULT_CAP_SECS: f32 = 600.0;
/// A gap longer than this between two samples (suspend/resume, paused) breaks the line.
pub const DEFAULT_GAP_BREAK_SECS: f32 = 10.0;

#[derive(Clone, Debug)]
pub struct History {
    cap_secs: f32,
    gap_break_secs: f32,
    ts: VecDeque<f32>,
    series: Vec<VecDeque<f32>>,
}

impl History {
    pub fn new(cap_secs: f32, n_series: usize) -> Self {
        History {
            cap_secs,
            gap_break_secs: DEFAULT_GAP_BREAK_SECS,
            ts: VecDeque::new(),
            series: (0..n_series).map(|_| VecDeque::new()).collect(),
        }
    }

    pub fn n_series(&self) -> usize {
        self.series.len()
    }
    pub fn len(&self) -> usize {
        self.ts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ts.is_empty()
    }
    pub fn cap_secs(&self) -> f32 {
        self.cap_secs
    }
    pub fn newest_t(&self) -> Option<f32> {
        self.ts.back().copied()
    }
    pub fn oldest_t(&self) -> Option<f32> {
        self.ts.front().copied()
    }

    /// Append one row. `values` is padded with NaN / truncated to the series count.
    /// Samples whose timestamp does not advance are dropped (clock went backwards).
    /// A gap longer than the break threshold inserts an all-NaN row so lines are not
    /// interpolated across a suspend.
    pub fn push(&mut self, t: f32, values: &[f32]) {
        if let Some(&last) = self.ts.back() {
            if !(t > last) {
                return;
            }
            if t - last > self.gap_break_secs {
                self.ts.push_back(last + 0.001);
                for s in &mut self.series {
                    s.push_back(f32::NAN);
                }
            }
        }
        self.ts.push_back(t);
        for (i, s) in self.series.iter_mut().enumerate() {
            s.push_back(values.get(i).copied().unwrap_or(f32::NAN));
        }
        self.trim(t);
    }

    fn trim(&mut self, newest: f32) {
        let cutoff = newest - self.cap_secs;
        while let Some(&front) = self.ts.front() {
            if front < cutoff {
                self.ts.pop_front();
                for s in &mut self.series {
                    s.pop_front();
                }
            } else {
                break;
            }
        }
    }

    /// Re-trim after changing the cap (not used for speed changes).
    pub fn set_cap_secs(&mut self, cap: f32) {
        self.cap_secs = cap;
        if let Some(n) = self.newest_t() {
            self.trim(n);
        }
    }

    pub fn latest(&self, series: usize) -> Option<f32> {
        self.series.get(series).and_then(|s| s.back().copied())
    }

    pub fn ts_vec(&self) -> Vec<f32> {
        self.ts.iter().copied().collect()
    }

    pub fn series_vec(&self, series: usize) -> Vec<f32> {
        self.series.get(series).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }

    /// Min/max/last over the finite values of a series within the last `secs` seconds.
    pub fn stats(&self, series: usize, secs: f32) -> Option<SeriesStats> {
        let newest = self.newest_t()?;
        let s = self.series.get(series)?;
        let mut st = SeriesStats { min: f32::INFINITY, max: f32::NEG_INFINITY, last: f32::NAN, mean: 0.0, count: 0 };
        let mut sum = 0.0f64;
        for (t, v) in self.ts.iter().zip(s.iter()) {
            if *t < newest - secs || !v.is_finite() {
                continue;
            }
            st.min = st.min.min(*v);
            st.max = st.max.max(*v);
            st.last = *v;
            sum += *v as f64;
            st.count += 1;
        }
        if st.count == 0 {
            None
        } else {
            st.mean = (sum / st.count as f64) as f32;
            Some(st)
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SeriesStats {
    pub min: f32,
    pub max: f32,
    pub last: f32,
    pub mean: f32,
    pub count: usize,
}

impl Default for SeriesStats {
    fn default() -> Self {
        SeriesStats { min: 0.0, max: 0.0, last: 0.0, mean: 0.0, count: 0 }
    }
}

/// One `History` per device.
#[derive(Default, Debug)]
pub struct HistorySet {
    map: HashMap<DeviceId, History>,
}

impl HistorySet {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn ensure(&mut self, id: &DeviceId, n_series: usize) -> &mut History {
        let h = self.map.entry(id.clone()).or_insert_with(|| History::new(DEFAULT_CAP_SECS, n_series));
        h
    }
    pub fn get(&self, id: &DeviceId) -> Option<&History> {
        self.map.get(id)
    }
    pub fn remove(&mut self, id: &DeviceId) {
        self.map.remove(id);
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    pub fn total_points(&self) -> usize {
        self.map.values().map(|h| h.len() * h.n_series().max(1)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_by_age_not_count() {
        let mut h = History::new(10.0, 1);
        for i in 0..100 {
            h.push(i as f32 * 0.5, &[i as f32]);
        }
        // newest t = 49.5 -> cutoff 39.5
        assert!(h.oldest_t().unwrap() >= 39.5);
        assert!(h.oldest_t().unwrap() < 40.5);
        assert_eq!(h.latest(0), Some(99.0));
    }

    #[test]
    fn variable_intervals_keep_same_window() {
        let mut fast = History::new(60.0, 1);
        let mut slow = History::new(60.0, 1);
        let mut t = 0.0;
        while t < 300.0 {
            fast.push(t, &[1.0]);
            t += 0.5;
        }
        let mut t = 0.0;
        while t < 300.0 {
            slow.push(t, &[1.0]);
            t += 4.0;
        }
        assert!(fast.len() > slow.len() * 4);
        let span_f = fast.newest_t().unwrap() - fast.oldest_t().unwrap();
        let span_s = slow.newest_t().unwrap() - slow.oldest_t().unwrap();
        assert!(span_f <= 60.0 && span_s <= 60.0);
        assert!(span_f > 55.0 && span_s > 52.0);
    }

    #[test]
    fn backwards_clock_is_ignored() {
        let mut h = History::new(60.0, 1);
        h.push(10.0, &[1.0]);
        h.push(9.0, &[2.0]);
        h.push(10.0, &[3.0]);
        assert_eq!(h.len(), 1);
        assert_eq!(h.latest(0), Some(1.0));
    }

    #[test]
    fn gap_inserts_break_row() {
        let mut h = History::new(600.0, 2);
        h.push(1.0, &[1.0, 2.0]);
        h.push(100.0, &[3.0, 4.0]); // suspend/resume
        assert_eq!(h.len(), 3);
        let s = h.series_vec(0);
        assert!(s[1].is_nan());
        assert_eq!(s[2], 3.0);
    }

    #[test]
    fn short_values_padded() {
        let mut h = History::new(60.0, 3);
        h.push(1.0, &[1.0]);
        assert!(h.series_vec(2)[0].is_nan());
    }

    #[test]
    fn stats_window() {
        let mut h = History::new(600.0, 1);
        for i in 0..10 {
            h.push(i as f32, &[i as f32]);
        }
        let st = h.stats(0, 4.5).unwrap();
        assert_eq!(st.min, 5.0);
        assert_eq!(st.max, 9.0);
        assert_eq!(st.last, 9.0);
        assert_eq!(st.count, 5);
    }

    #[test]
    fn set_cap_retrims() {
        let mut h = History::new(600.0, 1);
        for i in 0..100 {
            h.push(i as f32, &[0.0]);
        }
        h.set_cap_secs(10.0);
        assert!(h.len() <= 12);
    }
}
