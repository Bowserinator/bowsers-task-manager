//! Pure window geometry logic: monitor matching, clamping, restore, debouncing.
//! Ported from the idea in ls-paint's `restore_window_settings`, extended with monitor identity.
use std::time::{Duration, Instant};

pub const MIN_WIDTH: i32 = 620;
pub const MIN_HEIGHT: i32 = 440;
pub const MAX_DIMENSION: i32 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    Normal,
    Compact,
}

impl WindowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowMode::Normal => "normal",
            WindowMode::Compact => "compact",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "normal" => Some(WindowMode::Normal),
            "compact" => Some(WindowMode::Compact),
            _ => None,
        }
    }
    /// Smallest allowed size in this mode.
    pub fn min_size(self) -> (i32, i32) {
        match self {
            WindowMode::Normal => (MIN_WIDTH, MIN_HEIGHT),
            WindowMode::Compact => (320, 200),
        }
    }
    pub fn default_size(self) -> (i32, i32) {
        match self {
            WindowMode::Normal => (900, 640),
            WindowMode::Compact => (420, 360),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

impl MonitorInfo {
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowState {
    pub mode: WindowMode,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
    pub monitor: Option<MonitorInfo>,
    pub saved_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
    /// The saved monitor was found (by name or fingerprint).
    pub monitor_matched: bool,
}

fn overlap(a: (i32, i32, i32, i32), m: &MonitorInfo) -> i64 {
    let (x, y, w, h) = a;
    let ox = ((x as i64 + w as i64).min(m.x as i64 + m.w as i64) - (x as i64).max(m.x as i64)).max(0);
    let oy = ((y as i64 + h as i64).min(m.y as i64 + m.h as i64) - (y as i64).max(m.y as i64)).max(0);
    ox * oy
}

/// Find the saved monitor: first by name, then by exact size+position fingerprint.
pub fn find_monitor<'a>(saved: &MonitorInfo, monitors: &'a [MonitorInfo]) -> Option<&'a MonitorInfo> {
    if !saved.name.is_empty() {
        if let Some(m) = monitors.iter().find(|m| m.name == saved.name && !m.is_empty()) {
            return Some(m);
        }
    }
    monitors.iter().find(|m| m.x == saved.x && m.y == saved.y && m.w == saved.w && m.h == saved.h)
}

/// Monitor with the largest overlap with the window rect (for recording `monitor` on save).
pub fn monitor_for_rect(rect: (i32, i32, i32, i32), monitors: &[MonitorInfo]) -> Option<&MonitorInfo> {
    monitors
        .iter()
        .filter(|m| !m.is_empty())
        .map(|m| (overlap(rect, m), m))
        .filter(|(o, _)| *o > 0)
        .max_by_key(|(o, _)| *o)
        .map(|(_, m)| m)
}

/// Decide where the window goes at startup.
///
/// * `monitors` empty (unknown): trust the saved size, and the position only when supported.
/// * Wayland (`position_supported == false`): size + maximized only; position is always `None`.
/// * Saved monitor missing: centre on the first monitor (`monitors[0]`, assumed primary) at the saved size.
/// * Saved monitor present: clamp the saved rect into its area; a DPI change rescales the size.
pub fn restore(
    saved: Option<&WindowState>,
    mode: WindowMode,
    monitors: &[MonitorInfo],
    position_supported: bool,
) -> Placement {
    let (min_w, min_h) = mode.min_size();
    let (def_w, def_h) = mode.default_size();
    let clamp_size = |w: i32, h: i32| (w.clamp(min_w, MAX_DIMENSION), h.clamp(min_h, MAX_DIMENSION));

    let Some(st) = saved else {
        let (w, h) = clamp_size(def_w, def_h);
        return center_on_first(w, h, false, monitors, position_supported, false);
    };
    let (mut w, mut h) = clamp_size(st.w, st.h);

    let work: Vec<&MonitorInfo> = monitors.iter().filter(|m| !m.is_empty()).collect();
    if work.is_empty() {
        // Nothing known about the screens.
        let (x, y) = if position_supported { (st.x, st.y) } else { (None, None) };
        return Placement { x, y, w, h, maximized: st.maximized, monitor_matched: false };
    }

    let target = st.monitor.as_ref().and_then(|s| find_monitor(s, monitors));

    if let Some(m) = target {
        // DPI change since save: keep the physical-ish proportion by scaling the logical size.
        if let Some(saved_m) = &st.monitor {
            if saved_m.scale > 0.0 && m.scale > 0.0 && (saved_m.scale - m.scale).abs() > 0.01 {
                w = ((w as f32) * saved_m.scale / m.scale).round() as i32;
                h = ((h as f32) * saved_m.scale / m.scale).round() as i32;
                (w, h) = clamp_size(w, h);
            }
        }
        w = w.min(m.w.max(min_w));
        h = h.min(m.h.max(min_h));
        if !position_supported {
            return Placement { x: None, y: None, w, h, maximized: st.maximized, monitor_matched: true };
        }
        if let (Some(x), Some(y)) = (st.x, st.y) {
            let cx = (x as i64).clamp(m.x as i64, (m.x as i64 + m.w as i64 - w as i64).max(m.x as i64)) as i32;
            let cy = (y as i64).clamp(m.y as i64, (m.y as i64 + m.h as i64 - h as i64).max(m.y as i64)) as i32;
            return Placement { x: Some(cx), y: Some(cy), w, h, maximized: st.maximized, monitor_matched: true };
        }
        return center_on_first(w, h, st.maximized, std::slice::from_ref(m), true, true);
    }
    center_on_first(w, h, st.maximized, monitors, position_supported, false)
}

fn center_on_first(
    w: i32,
    h: i32,
    maximized: bool,
    monitors: &[MonitorInfo],
    position_supported: bool,
    matched: bool,
) -> Placement {
    let Some(m) = monitors.iter().find(|m| !m.is_empty()) else {
        return Placement { x: None, y: None, w, h, maximized, monitor_matched: matched };
    };
    let w = w.min(m.w);
    let h = h.min(m.h);
    if !position_supported {
        return Placement { x: None, y: None, w, h, maximized, monitor_matched: matched };
    }
    Placement {
        x: Some(m.x + (m.w - w) / 2),
        y: Some(m.y + (m.h - h) / 2),
        w,
        h,
        maximized,
        monitor_matched: matched,
    }
}

/// Debounces a stream of "geometry changed" pokes: `due()` becomes true once the stream has
/// been quiet for `delay`.
#[derive(Debug)]
pub struct Debounce {
    delay: Duration,
    pending_since: Option<Instant>,
}

impl Debounce {
    pub fn new(delay: Duration) -> Self {
        Debounce { delay, pending_since: None }
    }
    pub fn poke(&mut self, now: Instant) {
        self.pending_since = Some(now);
    }
    /// Returns true exactly once per quiet period.
    pub fn due(&mut self, now: Instant) -> bool {
        match self.pending_since {
            Some(t) if now.duration_since(t) >= self.delay => {
                self.pending_since = None;
                true
            }
            _ => false,
        }
    }
}

/// Parse `xrandr --query` output into monitors (connected outputs that have a geometry).
pub fn parse_xrandr(text: &str) -> Vec<MonitorInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        if parts.next() != Some("connected") {
            continue;
        }
        // The geometry token looks like 2560x1440+0+0 and may follow "primary".
        for tok in parts {
            if let Some(g) = parse_geometry(tok) {
                out.push(MonitorInfo { name: name.to_string(), x: g.2, y: g.3, w: g.0, h: g.1, scale: 1.0 });
                break;
            }
        }
    }
    out
}

fn parse_geometry(tok: &str) -> Option<(i32, i32, i32, i32)> {
    let xpos = tok.find('x')?;
    let sign = tok[xpos..].find(['+', '-'])? + xpos;
    let (size, rest) = (&tok[..sign], &tok[sign..]);
    let (w, h) = size.split_once('x')?;
    let (w, h): (i32, i32) = (w.parse().ok()?, h.parse().ok()?);
    // rest is like "+0+0" or "+1920-0" or "-1280+0"
    let mut nums = Vec::new();
    let mut cur = String::new();
    for c in rest.chars() {
        if (c == '+' || c == '-') && !cur.is_empty() {
            nums.push(cur.clone());
            cur.clear();
        }
        if c != '+' {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        nums.push(cur);
    }
    if nums.len() != 2 {
        return None;
    }
    Some((w, h, nums[0].parse().ok()?, nums[1].parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, x: i32, y: i32, w: i32, h: i32) -> MonitorInfo {
        MonitorInfo { name: name.into(), x, y, w, h, scale: 1.0 }
    }

    fn state(x: i32, y: i32, w: i32, h: i32, m: Option<MonitorInfo>) -> WindowState {
        WindowState { mode: WindowMode::Normal, x: Some(x), y: Some(y), w, h, maximized: false, monitor: m, saved_at: 0 }
    }

    #[test]
    fn restore_on_matching_monitor_clamps() {
        let m = mon("DP-1", 0, 0, 1920, 1080);
        let p = restore(Some(&state(1800, 1000, 900, 640, Some(m.clone()))), WindowMode::Normal, &[m], true);
        assert!(p.monitor_matched);
        assert_eq!((p.x, p.y), (Some(1020), Some(440)));
    }

    #[test]
    fn restore_centers_on_saved_monitor_without_position() {
        let monitors = [mon("DP-1", 0, 0, 1920, 1080), mon("DP-2", 1920, 0, 1920, 1080)];
        let saved = WindowState {
            x: None,
            y: None,
            ..state(0, 0, 900, 640, Some(monitors[1].clone()))
        };
        let p = restore(Some(&saved), WindowMode::Normal, &monitors, true);
        assert!(p.monitor_matched);
        assert_eq!((p.x, p.y), (Some(2430), Some(220)));
    }

    #[test]
    fn restore_finds_monitor_by_name_even_if_moved() {
        let saved = mon("DP-2", 1920, 0, 1920, 1080);
        let now = [mon("DP-1", 0, 0, 1920, 1080), mon("DP-2", 0, 0, 2560, 1440)];
        let p = restore(Some(&state(2000, 100, 800, 600, Some(saved))), WindowMode::Normal, &now, true);
        assert!(p.monitor_matched);
        // clamped into DP-2's new rect at origin 0
        assert_eq!((p.x, p.y), (Some(1760), Some(100)));
    }

    #[test]
    fn missing_monitor_centres_on_first() {
        let saved = mon("HDMI-9", 3000, 0, 1920, 1080);
        let now = [mon("eDP-1", 0, 0, 1600, 900)];
        let p = restore(Some(&state(3100, 50, 800, 600, Some(saved))), WindowMode::Normal, &now, true);
        assert!(!p.monitor_matched);
        assert_eq!((p.x, p.y), (Some(400), Some(150)));
    }

    #[test]
    fn wayland_restores_size_only() {
        let m = mon("DP-1", 0, 0, 1920, 1080);
        let mut st = state(100, 100, 1000, 700, Some(m.clone()));
        st.maximized = true;
        let p = restore(Some(&st), WindowMode::Normal, &[m], false);
        assert_eq!((p.x, p.y), (None, None));
        assert_eq!((p.w, p.h), (1000, 700));
        assert!(p.maximized);
    }

    #[test]
    fn oversized_window_shrinks_to_monitor() {
        let m = mon("DP-1", 0, 0, 1280, 720);
        let p = restore(Some(&state(0, 0, 3000, 2000, Some(m.clone()))), WindowMode::Normal, &[m], true);
        assert_eq!((p.w, p.h), (1280, 720));
    }

    #[test]
    fn dpi_change_rescales_size() {
        let mut saved = mon("DP-1", 0, 0, 3840, 2160);
        saved.scale = 2.0;
        let mut now = saved.clone();
        now.scale = 1.0;
        let p = restore(Some(&state(0, 0, 800, 600, Some(saved))), WindowMode::Normal, &[now], true);
        assert_eq!((p.w, p.h), (1600, 1200));
    }

    #[test]
    fn unknown_screens_trust_saved() {
        let p = restore(Some(&state(10, 20, 800, 600, None)), WindowMode::Normal, &[], true);
        assert_eq!((p.x, p.y, p.w, p.h), (Some(10), Some(20), 800, 600));
        let p = restore(Some(&state(10, 20, 800, 600, None)), WindowMode::Normal, &[], false);
        assert_eq!((p.x, p.y), (None, None));
    }

    #[test]
    fn no_saved_state_centres_default() {
        let m = mon("DP-1", 0, 0, 1920, 1080);
        let p = restore(None, WindowMode::Normal, &[m], true);
        assert_eq!((p.w, p.h), (900, 640));
        assert_eq!((p.x, p.y), (Some(510), Some(220)));
    }

    #[test]
    fn minimum_size_enforced_per_mode() {
        let p = restore(Some(&state(0, 0, 10, 10, None)), WindowMode::Normal, &[], true);
        assert_eq!((p.w, p.h), (MIN_WIDTH, MIN_HEIGHT));
        let mut st = state(0, 0, 10, 10, None);
        st.mode = WindowMode::Compact;
        let p = restore(Some(&st), WindowMode::Compact, &[], true);
        assert_eq!((p.w, p.h), (320, 200));
    }

    #[test]
    fn monitor_for_rect_picks_max_overlap() {
        let ms = [mon("A", 0, 0, 1000, 1000), mon("B", 1000, 0, 1000, 1000)];
        assert_eq!(monitor_for_rect((900, 0, 400, 400), &ms).unwrap().name, "B");
        assert_eq!(monitor_for_rect((0, 0, 400, 400), &ms).unwrap().name, "A");
        assert!(monitor_for_rect((5000, 5000, 10, 10), &ms).is_none());
    }

    #[test]
    fn debounce_fires_once_after_quiet() {
        let t0 = Instant::now();
        let mut d = Debounce::new(Duration::from_millis(500));
        assert!(!d.due(t0));
        d.poke(t0);
        assert!(!d.due(t0 + Duration::from_millis(100)));
        d.poke(t0 + Duration::from_millis(300)); // still moving
        assert!(!d.due(t0 + Duration::from_millis(700)));
        assert!(d.due(t0 + Duration::from_millis(900)));
        assert!(!d.due(t0 + Duration::from_millis(1000)));
    }

    #[test]
    fn xrandr_parse() {
        let text = "Screen 0: minimum 320 x 200, current 4480 x 1440, maximum 16384 x 16384\n\
DP-1 connected primary 2560x1440+0+0 (normal left inverted right x axis y axis) 597mm x 336mm\n   2560x1440     59.95*+\n\
HDMI-1 connected 1920x1080+2560+0 (normal left inverted right x axis y axis) 527mm x 296mm\n\
DP-2 disconnected (normal left inverted right x axis y axis)\n\
eDP-1 connected (normal left inverted right x axis y axis) 0mm x 0mm\n";
        let m = parse_xrandr(text);
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].name.as_str(), m[0].w, m[0].h, m[0].x, m[0].y), ("DP-1", 2560, 1440, 0, 0));
        assert_eq!((m[1].name.as_str(), m[1].x), ("HDMI-1", 2560));
    }

    #[test]
    fn geometry_negative_offsets() {
        assert_eq!(parse_geometry("1920x1080-1920+0"), Some((1920, 1080, -1920, 0)));
        assert_eq!(parse_geometry("1920x1080+0-100"), Some((1920, 1080, 0, -100)));
        assert_eq!(parse_geometry("(normal"), None);
    }
}
