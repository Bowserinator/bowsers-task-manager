//! Graph geometry: turns history into SVG path commands for the Slint `Path` element.
use btm_core::history::History;
use btm_core::logaxis::{resample, Aggregation, LogAxis, ResampleOpts};
use btm_core::model::{Scale, Unit};
use btm_core::units::*;

/// Width and height of a plot in logical pixels. Paths are written in these units, so the first
/// column sits on the left edge, the newest on the right edge, and the range spans the full height.
pub type PlotSize = (f32, f32);

pub const COLS_MAIN: usize = 240;
/// Columns drawn in the small sidebar and tile graphs.
pub const SIDEBAR_COLS: usize = 62;
pub const TILE_COLS: usize = 120;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paths {
    pub line: String,
    pub fill: String,
}

/// One line on a graph.
#[derive(Clone, Debug)]
pub struct SeriesSpec {
    pub idx: usize,
    pub tint: i32,
    pub fill: bool,
}

/// Convert resampled columns (NaN = gap) to path commands, scaled into `lo..hi`.
pub fn paths(cols: &[f32], lo: f32, hi: f32, size: PlotSize) -> Paths {
    let n = cols.len();
    let (w, h) = size;
    if n < 2 || !(hi > lo) || !(w > 0.0) || !(h > 0.0) {
        return Paths::default();
    }
    let dx = w / (n - 1) as f32;
    let y_of = |v: f32| {
        let f = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
        (1.0 - f) * h
    };
    let (mut line, mut fill) = (String::new(), String::new());
    let mut i = 0;
    while i < n {
        if !cols[i].is_finite() {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && cols[i].is_finite() {
            i += 1;
        }
        let end = i - 1;
        let x0 = start as f32 * dx;
        let x1 = end as f32 * dx;
        line.push_str(&format!("M {:.1} {:.1} ", x0, y_of(cols[start])));
        fill.push_str(&format!("M {:.1} {:.1} L {:.1} {:.1} ", x0, h, x0, y_of(cols[start])));
        for j in start + 1..=end {
            let (x, y) = (j as f32 * dx, y_of(cols[j]));
            line.push_str(&format!("L {:.1} {:.1} ", x, y));
            fill.push_str(&format!("L {:.1} {:.1} ", x, y));
        }
        if start == end {
            line.push_str(&format!("L {:.1} {:.1} ", x0 + 0.5, y_of(cols[start])));
        }
        fill.push_str(&format!("L {:.1} {:.1} Z ", x1, h));
    }
    Paths { line, fill }
}

/// Round `v` up to 1, 2 or 5 times a power of ten.
pub fn nice_ceil(v: f32) -> f32 {
    if !(v > 0.0) || !v.is_finite() {
        return 1.0;
    }
    let p = 10f32.powf(v.log10().floor());
    let m = v / p;
    let n = if m <= 1.0 {
        1.0
    } else if m <= 2.0 {
        2.0
    } else if m <= 5.0 {
        5.0
    } else {
        10.0
    };
    n * p
}

/// `hi`, or the next quarter-range step above `peak` when the data goes past it.
fn grown_top(lo: f32, hi: f32, peak: f32) -> f32 {
    let step = (hi - lo) / 4.0;
    if !(step > 0.0) || !(peak > hi) {
        return hi;
    }
    lo + ((peak - lo) / step).ceil() * step
}

pub struct Rendered {
    pub paths: Vec<Paths>,
    pub lo: f32,
    pub hi: f32,
}

/// Resample every series and fix a shared vertical range (`Fixed` scale, or the nice ceiling of the data).
pub fn render(h: &History, specs: &[SeriesSpec], scale: Scale, axis: &LogAxis, cols: usize, agg: Aggregation, size: PlotSize) -> Rendered {
    let ts = h.ts_vec();
    let now = h.newest_t().unwrap_or(0.0);
    let opts = ResampleOpts { agg, ..ResampleOpts::default() };
    let data: Vec<Vec<f32>> = specs.iter().map(|s| resample(&ts, &h.series_vec(s.idx), now, cols, axis, opts)).collect();
    let (lo, hi) = match scale {
        Scale::Fixed(lo, hi) => (lo, hi),
        Scale::AtLeast(lo, hi) => {
            let mx = data.iter().flatten().copied().filter(|v| v.is_finite()).fold(f32::NEG_INFINITY, f32::max);
            (lo, grown_top(lo, hi, mx))
        }
        Scale::Auto => {
            let mx = data.iter().flatten().copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
            (0.0, nice_ceil(mx * 1.1))
        }
    };
    let paths = data.iter().zip(specs).map(|(d, s)| {
        let mut p = paths(d, lo, hi, size);
        if !s.fill {
            p.fill.clear();
        }
        p
    }).collect();
    Rendered { paths, lo, hi }
}

pub fn format_value(unit: Unit, v: f32) -> String {
    match unit {
        Unit::Percent => format!("{:.0}%", v),
        Unit::Bytes => format_bytes(v.max(0.0) as u64),
        Unit::BytesPerSec => format_rate_bytes(v as f64),
        Unit::Watts => format_watts(v),
        Unit::Celsius => format_celsius(v),
        Unit::Rpm => format!("{:.0} RPM", v),
        Unit::Mhz => format_mhz(v),
        Unit::Count => format!("{:.1}", v),
    }
}

/// Tooltip for position `s` (0 = oldest, 1 = newest): value and age at that point.
pub fn tooltip(h: &History, specs: &[(usize, String, Unit)], axis: &LogAxis, s: f32) -> String {
    let Some(now) = h.newest_t() else { return String::new() };
    let age = axis.age_at(s);
    let t = now - age;
    let ts = h.ts_vec();
    if ts.is_empty() || t < ts[0] - 2.0 {
        return String::new();
    }
    let i = match ts.binary_search_by(|x| x.total_cmp(&t)) {
        Ok(i) => i,
        Err(i) => {
            if i == 0 {
                0
            } else if i >= ts.len() {
                ts.len() - 1
            } else if (ts[i] - t) < (t - ts[i - 1]) {
                i
            } else {
                i - 1
            }
        }
    };
    let parts: Vec<String> = specs
        .iter()
        .filter_map(|(idx, label, unit)| {
            let v = *h.series_vec(*idx).get(i)?;
            v.is_finite().then(|| format!("{}: {}", label, format_value(*unit, v)))
        })
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    format!("{}  ({} ago)", parts.join("  "), age_text(age))
}

pub fn age_text(age: f32) -> String {
    if age < 1.0 {
        "now".into()
    } else if age < 90.0 {
        format!("{:.0} s", age)
    } else {
        format!("{:.1} min", age / 60.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::logaxis::TimeScale;

    #[test]
    fn paths_break_on_gaps() {
        let p = paths(&[0.0, 50.0, f32::NAN, 100.0, 100.0], 0.0, 100.0, (400.0, 100.0));
        assert_eq!(p.line.matches('M').count(), 2);
        assert_eq!(p.fill.matches('Z').count(), 2);
        assert!(paths(&[1.0], 0.0, 1.0, (400.0, 100.0)).line.is_empty());
    }

    #[test]
    fn paths_span_the_whole_plot() {
        let p = paths(&[0.0, 100.0, 0.0], 0.0, 100.0, (300.0, 80.0));
        assert_eq!(p.line, "M 0.0 80.0 L 150.0 0.0 L 300.0 80.0 ");
        assert!(p.fill.starts_with("M 0.0 80.0 L 0.0 80.0 "));
        assert!(p.fill.ends_with("L 300.0 80.0 Z "));
    }

    #[test]
    fn at_least_scale_grows_with_data() {
        assert_eq!(grown_top(20.0, 100.0, 85.0), 100.0);
        assert_eq!(grown_top(20.0, 100.0, 100.0), 100.0);
        assert_eq!(grown_top(20.0, 100.0, 101.0), 120.0);
        assert_eq!(grown_top(20.0, 100.0, 125.0), 140.0);
        assert_eq!(grown_top(20.0, 100.0, f32::NEG_INFINITY), 100.0);
    }

    #[test]
    fn nice_ceilings() {
        assert_eq!(nice_ceil(0.0), 1.0);
        assert_eq!(nice_ceil(1.3), 2.0);
        assert_eq!(nice_ceil(3.0), 5.0);
        assert_eq!(nice_ceil(730.0), 1000.0);
    }

    #[test]
    fn render_and_tooltip() {
        let mut h = History::new(600.0, 1);
        for i in 0..30 {
            h.push(i as f32, &[i as f32 * 3.0]);
        }
        let axis = LogAxis::new(600.0, TimeScale::Balanced);
        let spec = [SeriesSpec { idx: 0, tint: 0, fill: true }];
        let r = render(&h, &spec, Scale::Fixed(0.0, 100.0), &axis, 100, Aggregation::Mean, (300.0, 100.0));
        assert!(!r.paths[0].line.is_empty() && !r.paths[0].fill.is_empty());
        let tip = tooltip(&h, &[(0, "Util".into(), Unit::Percent)], &axis, 1.0);
        assert!(tip.contains("Util: 87%"), "{tip}");
    }
}
