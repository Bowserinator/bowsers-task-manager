//! Performance tab view-model: sidebar summaries and one generic device page per device kind.
use crate::graph::*;
use crate::{BarSeg, CoreTile, GraphSeries, PerfGraph, SidebarItem, StatItem, TickMark, TileSection};
use btm_core::extras::DeviceExtras;
use btm_core::history::{History, HistorySet};
use btm_core::logaxis::{resample, Aggregation, LogAxis, ResampleOpts, TimeScale};
use btm_core::model::*;
use btm_core::settings::GraphWindow;
use btm_core::snapshot::Snapshot;
use btm_core::units::*;
use slint::{ModelRc, SharedString, VecModel};
use std::collections::HashMap;

/// Opacity of the area under a filled line.
const FILL_OPACITY: f32 = 0.28;
/// Above this many logical processors the per-core graphs give way to a shaded grid.
const HEAT_GRID_CORES: usize = 32;

pub const DASH: &str = "\u{2014}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuMode {
    Overall,
    Logical,
    Grouped,
}

impl CpuMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CpuMode::Overall => "overall",
            CpuMode::Logical => "logical",
            CpuMode::Grouped => "grouped",
        }
    }
    pub fn parse(s: &str) -> CpuMode {
        match s {
            "logical" => CpuMode::Logical,
            "grouped" => CpuMode::Grouped,
            "overall" => CpuMode::Overall,
            _ => CpuMode::Logical,
        }
    }
}

pub struct PerfCfg {
    pub scale: TimeScale,
    pub window: GraphWindow,
    pub overlay_spikes: bool,
    pub sizes: PlotSizes,
}

/// Sizes of the plot areas as laid out by the window, so paths are drawn in the plot's own pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct PlotSizes {
    sidebar: PlotSize,
    tile: PlotSize,
    graphs: HashMap<i32, PlotSize>,
}

impl Default for PlotSizes {
    fn default() -> Self {
        PlotSizes { sidebar: (62.0, 46.0), tile: (120.0, 74.0), graphs: HashMap::new() }
    }
}

impl PlotSizes {
    /// Records the size reported for the plot called `key`; true if it changed.
    pub fn set(&mut self, key: &str, size: PlotSize) -> bool {
        if !(size.0 > 0.0 && size.1 > 0.0) {
            return false;
        }
        let slot = match key {
            "sidebar" => &mut self.sidebar,
            "tile" => &mut self.tile,
            _ => match key.strip_prefix("graph").and_then(|n| n.parse::<i32>().ok()) {
                Some(id) => self.graphs.entry(id).or_insert((0.0, 0.0)),
                None => return false,
            },
        };
        let changed = (slot.0 - size.0).abs() > 0.5 || (slot.1 - size.1).abs() > 0.5;
        *slot = size;
        changed
    }

    fn graph(&self, id: i32) -> PlotSize {
        self.graphs.get(&id).copied().unwrap_or((600.0, 120.0))
    }
}

/// Data needed to explain a graph under the pointer.
#[derive(Clone, Debug, Default)]
pub struct GraphDef {
    pub specs: Vec<(usize, String, Unit)>,
}

pub struct PerfState {
    pub selected: Option<DeviceId>,
    pub cpu_mode: CpuMode,
    pub show_kernel: bool,
    pub defs: Vec<GraphDef>,
    /// Plot sizes reported by the window.
    pub sizes: PlotSizes,
    /// Package energy since the app started, joules.
    pub energy_j: f64,
    /// Bytes moved and fastest rates seen per adapter since the app started.
    net: HashMap<DeviceId, NetUsage>,
    /// Lowest and highest reading of the hottest sensor per thermal device since the app started.
    hottest: HashMap<DeviceId, (f32, f32)>,
    last_seq: u64,
    last_t: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct NetUsage {
    sent: f64,
    received: f64,
    peak_send: f32,
    peak_recv: f32,
}

impl Default for PerfState {
    fn default() -> Self {
        PerfState { selected: None, cpu_mode: CpuMode::Logical, show_kernel: false, defs: vec![], sizes: PlotSizes::default(), energy_j: 0.0, net: HashMap::new(), hottest: HashMap::new(), last_seq: 0, last_t: 0.0 }
    }
}

impl PerfState {
    /// Keep a valid selection: the saved device if it still exists, else the first one. With no
    /// devices at all (before the first snapshot) the saved choice is kept.
    pub fn ensure_selection(&mut self, devices: &[Device]) {
        if devices.is_empty() {
            return;
        }
        let ok = self.selected.as_ref().is_some_and(|s| devices.iter().any(|d| &d.id == s));
        if !ok {
            self.selected = devices.first().map(|d| d.id.clone());
        }
    }

    fn net_usage(&self, id: &DeviceId) -> Vec<(String, String)> {
        let Some(u) = self.net.get(id) else { return vec![] };
        vec![
            ("Sent".into(), format_bytes(u.sent as u64)),
            ("Received".into(), format_bytes(u.received as u64)),
            ("Peak send".into(), format_rate_bits(f64::from(u.peak_send))),
            ("Peak receive".into(), format_rate_bits(f64::from(u.peak_recv))),
        ]
    }

    /// Integrate package power over time (once per snapshot).
    pub fn accumulate_energy(&mut self, snap: &Snapshot) {
        if snap.seq == self.last_seq {
            return;
        }
        let dt = (snap.t - self.last_t).clamp(0.0, 10.0);
        self.last_seq = snap.seq;
        self.last_t = snap.t;
        for d in snap.devices.iter().filter(|d| d.kind == DeviceKind::Network) {
            let (Some(si), Some(ri), Some(v)) = (d.series_index("send"), d.series_index("recv"), snap.latest_for(&d.id)) else { continue };
            let (send, recv) = (v.get(si).copied().unwrap_or(0.0), v.get(ri).copied().unwrap_or(0.0));
            let u = self.net.entry(d.id.clone()).or_default();
            u.sent += f64::from(send.max(0.0)) * f64::from(dt);
            u.received += f64::from(recv.max(0.0)) * f64::from(dt);
            u.peak_send = u.peak_send.max(send);
            u.peak_recv = u.peak_recv.max(recv);
        }
        for d in snap.devices.iter().filter(|d| d.kind == DeviceKind::Thermal) {
            let Some(v) = snap.latest_for(&d.id) else { continue };
            let hottest = d.series.iter().zip(v.iter()).filter(|(s, x)| s.unit == Unit::Celsius && x.is_finite()).map(|(_, x)| *x).fold(f32::NEG_INFINITY, f32::max);
            if hottest.is_finite() {
                let r = self.hottest.entry(d.id.clone()).or_insert((hottest, hottest));
                r.0 = r.0.min(hottest);
                r.1 = r.1.max(hottest);
            }
        }
        if let Some(d) = snap.devices.iter().find(|d| d.kind == DeviceKind::Energy) {
            if let (Some(i), Some(v)) = (d.series_index("power.pkg"), snap.latest_for(&d.id)) {
                if let Some(w) = v.get(i) {
                    self.energy_j += (*w as f64) * dt as f64;
                }
            }
        }
    }

    pub fn tooltip(&self, snap: &Snapshot, cfg: &PerfCfg, graph_id: i32, s: f32) -> String {
        if s < 0.0 {
            return String::new();
        }
        let Some(def) = self.defs.get(graph_id as usize) else { return String::new() };
        let Some(id) = &self.selected else { return String::new() };
        let hs = lock(&snap.history);
        let Some(h) = hs.get(id) else { return String::new() };
        tooltip(h, &def.specs, &LogAxis::new(cfg.window.secs(), cfg.scale), s)
    }
}

fn lock(h: &std::sync::RwLock<HistorySet>) -> std::sync::RwLockReadGuard<'_, HistorySet> {
    h.read().unwrap_or_else(|e| e.into_inner())
}

fn mr<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn gs(p: &Paths, tint: i32, line_opacity: f32, fill_opacity: f32) -> GraphSeries {
    GraphSeries { line: p.line.as_str().into(), fill: p.fill.as_str().into(), tint, line_opacity, fill_opacity }
}

fn stat(label: &str, value: impl Into<SharedString>, tint: i32) -> StatItem {
    StatItem { label: label.into(), value: value.into(), tint, sample: stat_sample(label).into(), marker: false }
}

/// Typical widest value of a statistic, so its section keeps the same width as the value changes.
fn stat_sample(label: &str) -> &'static str {
    match label {
        "Utilization" | "Active time" | "Battery" => "100%",
        "Speed" | "Frequency" => "0.00 GHz",
        "Processes" | "Threads" => "00000",
        "Handles" => "000000",
        "Up time" => "000:00:00:00",
        "Temperature" | "Hottest" | "Max so far" | "Min so far" => "000 \u{b0}C",
        "Power" | "Package power" | "Battery rate" => "000.0 W",
        "Average response time" => "000.0 ms",
        "Read speed" | "Write speed" => "0000.0 MB/s",
        "Send" | "Receive" => "0000.0 Mbps",
        "Energy since launch" => "~0000.00 Wh",
        "In use" | "Available" | "Cached" | "Swap in use" | "Committed" | "Dedicated memory" | "Shared memory" | "Memory" => "000.0 GB",
        _ => "0000 RPM",
    }
}

pub fn kind_tint(k: DeviceKind) -> i32 {
    match k {
        DeviceKind::Cpu => 0,
        DeviceKind::Memory => 1,
        DeviceKind::Gpu => 2,
        DeviceKind::Npu => 3,
        DeviceKind::Disk => 4,
        DeviceKind::Network => 5,
        DeviceKind::Energy => 6,
        DeviceKind::Thermal => 7,
    }
}

/// Everything the device page shows (Slint models inside).
pub struct Page {
    pub title: String,
    pub subtitle: String,
    pub tint: i32,
    pub estimated: bool,
    pub banner: String,
    pub graph_rows: Vec<Vec<PerfGraph>>,
    pub defs: Vec<GraphDef>,
    pub tiles: Vec<TileSection>,
    pub bar: Vec<BarSeg>,
    pub big: Vec<StatItem>,
    pub info: Vec<StatItem>,
    pub info_right: Vec<StatItem>,
}

struct Ctx<'a> {
    dev: &'a Device,
    h: &'a History,
    axis: LogAxis,
    cfg: &'a PerfCfg,
    defs: Vec<GraphDef>,
    /// Computed fields shown before the device's static ones.
    extra_info: Vec<(String, String)>,
    /// Slow-to-read details of this device, once they have been read.
    extras: Option<&'a DeviceExtras>,
    /// Statistics gathered since the app started, shown with the device's details.
    usage: Vec<(String, String)>,
    /// Per-sensor readings shown with the details, each marked with its graph colour.
    sensors: Vec<StatItem>,
}

impl<'a> Ctx<'a> {
    fn last(&self, id: &str) -> Option<f32> {
        self.dev.series_index(id).and_then(|i| self.h.latest(i)).filter(|v| v.is_finite())
    }

    fn graph(&mut self, title: &str, lines: &[(&str, i32, bool)], scale: Option<Scale>) -> PerfGraph {
        self.graph_ex(title, lines, scale, vec![])
    }

    /// `extras` are computed lines (raw values aligned with the history timestamps), drawn thin.
    fn graph_ex(&mut self, title: &str, lines: &[(&str, i32, bool)], scale: Option<Scale>, extras: Vec<(Vec<f32>, i32)>) -> PerfGraph {
        let id = self.defs.len() as i32;
        let mut specs = Vec::new();
        let mut tip = Vec::new();
        let (mut unit, mut sc) = (Unit::Count, Scale::Auto);
        for (sid, tint, fill) in lines {
            let Some(idx) = self.dev.series_index(sid) else { continue };
            let d = &self.dev.series[idx];
            if specs.is_empty() {
                unit = d.unit;
                sc = d.scale;
            }
            specs.push(SeriesSpec { idx, tint: *tint, fill: *fill });
            tip.push((idx, d.label.clone(), d.unit));
        }
        let r = render(self.h, &specs, scale.unwrap_or(sc), &self.axis, COLS_MAIN, Aggregation::Mean, self.cfg.sizes.graph(id));
        let mut series: Vec<GraphSeries> = r.paths.iter().zip(&specs).map(|(p, s)| gs(p, s.tint, 1.0, FILL_OPACITY)).collect();
        if !extras.is_empty() {
            let ts = self.h.ts_vec();
            let now = self.h.newest_t().unwrap_or(0.0);
            for (vals, tint) in extras {
                let cols = resample(&ts, &vals, now, COLS_MAIN, &self.axis, ResampleOpts::default());
                series.push(gs(&paths(&cols, r.lo, r.hi, self.cfg.sizes.graph(id)), tint, 0.9, 0.0));
            }
        }
        if self.cfg.overlay_spikes && !specs.is_empty() {
            let m = render(self.h, &specs, Scale::Fixed(r.lo, r.hi), &self.axis, COLS_MAIN, Aggregation::Max, self.cfg.sizes.graph(id));
            series.extend(m.paths.iter().zip(&specs).map(|(p, s)| gs(&Paths { line: p.line.clone(), fill: String::new() }, s.tint, 0.4, 0.0)));
        }
        self.defs.push(GraphDef { specs: tip });
        PerfGraph { id, title: title.into(), max_label: format_value(unit, r.hi).into(), min_label: format_value(unit, r.lo).into(), span: self.cfg.window.long_label().into(), series: mr(series), legend: mr(vec![]) }
    }

    fn tile_series(&self, idx: usize, scale: Scale, tint: i32) -> GraphSeries {
        let spec = [SeriesSpec { idx, tint, fill: true }];
        let r = render(self.h, &spec, scale, &self.axis, TILE_COLS, Aggregation::Mean, self.cfg.sizes.tile);
        gs(&r.paths[0], tint, 1.0, FILL_OPACITY)
    }

    /// Rows shown under a heading until the slow-to-read details of the device have been read.
    fn placeholder_groups(&self) -> Vec<(String, Vec<StatItem>)> {
        if self.extras.is_some() {
            return Vec::new();
        }
        let rows = |labels: &[&str]| labels.iter().map(|l| stat(l, "--", 0)).collect::<Vec<_>>();
        match self.dev.kind {
            DeviceKind::Network => vec![("Addressing".into(), rows(&["IPv4 address", "IPv6 address"]))],
            DeviceKind::Disk => vec![("Health".into(), rows(&["SMART status", "Temperature", "Power-on time"]))],
            _ => Vec::new(),
        }
    }

    /// The details grid as two columns. Fields under the same heading stay together, and drive
    /// health always goes in the right column.
    fn info_split(&self) -> (Vec<StatItem>, Vec<StatItem>) {
        let mut blocks: Vec<Vec<StatItem>> = Vec::new();
        let mut right_only: Vec<Vec<StatItem>> = Vec::new();
        let mut plain: Vec<StatItem> = self.extra_info.iter().map(|(l, v)| stat(l, v.as_str(), 0)).collect();
        let mut grouped: Vec<(String, Vec<StatItem>)> = Vec::new();
        let mut place = |f: &InfoField, plain: &mut Vec<StatItem>| match &f.group {
            None => plain.push(stat(&f.label, f.value.as_str(), 0)),
            Some(g) => {
                let item = stat(&f.label, f.value.as_str(), 0);
                match grouped.iter_mut().find(|(n, _)| n == g) {
                    Some((_, rows)) => rows.push(item),
                    None => grouped.push((g.clone(), vec![item])),
                }
            }
        };
        for f in &self.dev.info {
            place(f, &mut plain);
        }
        if let Some(e) = self.extras {
            for f in &e.fields {
                place(f, &mut plain);
            }
        }
        for (name, rows) in self.placeholder_groups() {
            if !grouped.iter().any(|(n, _)| *n == name) {
                grouped.push((name, rows));
            }
        }
        if !self.sensors.is_empty() {
            grouped.push(("Sensors".into(), self.sensors.clone()));
        }
        if !self.usage.is_empty() {
            grouped.push(("Since the app started".into(), self.usage.iter().map(|(l, v)| stat(l, v.as_str(), 0)).collect()));
        }
        if let Some(t) = self.extras.and_then(|e| e.tables.first()) {
            let rows = t.rows.iter().map(|r| stat(&format!("{} {}", r.first().map(String::as_str).unwrap_or(""), r.get(1).map(String::as_str).unwrap_or("")), table_row_text(&t.columns, r), 0)).collect();
            grouped.push((t.title.clone(), rows));
        }
        if !plain.is_empty() {
            blocks.push(plain);
        }
        for (name, rows) in grouped {
            let mut b = vec![stat(&name, "", 0)];
            b.extend(rows);
            if is_drive_health(&name) {
                right_only.push(b);
            } else {
                blocks.push(b);
            }
        }
        let total: usize = blocks.iter().chain(&right_only).map(Vec::len).sum();
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for b in blocks {
            if left.len() < total.div_ceil(2) && right.is_empty() || left.is_empty() {
                left.extend(b);
            } else {
                right.extend(b);
            }
        }
        right.extend(right_only.into_iter().flatten());
        (left, right)
    }
}

/// Headings of the drive health blocks.
fn is_drive_health(heading: &str) -> bool {
    matches!(heading, "Health" | "SMART attributes")
}

/// The cells of a table row after its first two, as "Column value, ...".
fn table_row_text(columns: &[String], row: &[String]) -> String {
    columns.iter().zip(row).skip(2).map(|(c, v)| format!("{} {}", c.to_lowercase(), v)).collect::<Vec<_>>().join(", ")
}

fn pair_rows(g: Vec<PerfGraph>) -> Vec<Vec<PerfGraph>> {
    g.chunks(2).map(|c| c.to_vec()).collect()
}

fn pct(v: Option<f32>) -> String {
    v.map(|v| format!("{:.0}%", v)).unwrap_or_else(|| DASH.into())
}

fn val(unit: Unit, v: Option<f32>, est: bool) -> String {
    match v {
        Some(v) => format!("{}{}", if est { "~" } else { "" }, format_value(unit, v)),
        None => DASH.into(),
    }
}

pub fn ticks_for(cfg: &PerfCfg) -> Vec<TickMark> {
    LogAxis::new(cfg.window.secs(), cfg.scale).grid().into_iter().map(|x| TickMark { x }).collect()
}

/// Vertical grid lines for the small graphs: the time range in fifths.
pub fn mini_ticks_for(cfg: &PerfCfg) -> Vec<TickMark> {
    LogAxis::new(cfg.window.secs(), cfg.scale).fifths().into_iter().map(|x| TickMark { x }).collect()
}

/// Build the page for `dev`.
pub fn build_page(dev: &Device, snap: &Snapshot, st: &PerfState, cfg: &PerfCfg) -> Page {
    let empty = History::new(cfg.window.secs(), dev.series.len());
    let hs = lock(&snap.history);
    let h = hs.get(&dev.id).unwrap_or(&empty);
    let mut c = Ctx { dev, h, axis: LogAxis::new(cfg.window.secs(), cfg.scale), cfg, defs: vec![], extra_info: vec![], extras: snap.device_extras.get(&dev.id), usage: vec![], sensors: vec![] };
    let estimated = snap.estimated.contains(&dev.id);
    let mut page = Page {
        title: dev.title.clone(),
        subtitle: dev.subtitle.clone(),
        tint: kind_tint(dev.kind),
        estimated,
        banner: String::new(),
        graph_rows: vec![],
        defs: vec![],
        tiles: vec![],
        bar: vec![],
        big: vec![],
        info: vec![],
        info_right: vec![],
    };
    match dev.kind {
        DeviceKind::Cpu => cpu_page(&mut c, snap, st, &mut page),
        DeviceKind::Memory => memory_page(&mut c, &mut page),
        DeviceKind::Gpu => gpu_page(&mut c, &mut page),
        DeviceKind::Npu => npu_page(&mut c, &mut page),
        DeviceKind::Disk => disk_page(&mut c, &mut page),
        DeviceKind::Network => network_page(&mut c, st, &mut page),
        DeviceKind::Energy => energy_page(&mut c, st, estimated, &mut page),
        DeviceKind::Thermal => thermal_page(&mut c, st, &mut page),
    }
    if page.banner.is_empty() {
        if let Some(n) = c.extras.and_then(|e| e.notice.as_ref()) {
            page.banner = n.clone();
        }
    }
    let (l, r) = c.info_split();
    page.info = l;
    page.info_right = r;
    page.defs = std::mem::take(&mut c.defs);
    page
}

fn core_class(s: &SeriesDesc) -> CoreClass {
    match s.group {
        Some(Group::Core(c)) => c,
        _ => CoreClass::Unknown,
    }
}

fn cpu_page(c: &mut Ctx, snap: &Snapshot, st: &PerfState, page: &mut Page) {
    let cores: Vec<(usize, &SeriesDesc)> = c.dev.series.iter().enumerate().filter(|(_, s)| s.id.0.starts_with("util.cpu")).collect();
    let hybrid = cores.iter().any(|(_, s)| core_class(s) != CoreClass::Unknown);
    let mode = if cores.len() > 1 { st.cpu_mode } else { CpuMode::Overall };
    match mode {
        CpuMode::Overall => {
            let mut lines = vec![("util", 0, true)];
            if st.show_kernel {
                lines.push(("kernel", 10, true));
            }
            let mut extras = vec![];
            if hybrid {
                for (class, tint) in [(CoreClass::Performance, 8), (CoreClass::Efficiency, 9)] {
                    let cols: Vec<Vec<f32>> = cores.iter().filter(|(_, s)| core_class(s) == class).map(|(i, _)| c.h.series_vec(*i)).collect();
                    if cols.is_empty() {
                        continue;
                    }
                    let n = c.h.len();
                    let avg = (0..n).map(|k| cols.iter().filter_map(|v| v.get(k)).sum::<f32>() / cols.len() as f32).collect();
                    extras.push((avg, tint));
                }
            }
            let g = c.graph_ex(&format!("% Utilization over {}", c.cfg.window.long_label()), &lines, None, extras);
            let f = c.graph("Speed", &[("freq", 11, true)], None);
            page.graph_rows = vec![vec![g], vec![f]];
        }
        CpuMode::Logical | CpuMode::Grouped => {
            let tile = |c: &Ctx, i: usize, s: &SeriesDesc| {
                let class = core_class(s);
                let tint = match class {
                    CoreClass::Performance => 8,
                    CoreClass::Efficiency => 9,
                    CoreClass::Unknown => 0,
                };
                CoreTile {
                    badge: class.badge().map(|b| b.to_string()).unwrap_or_default().into(),
                    tint,
                    value: pct(c.h.latest(i)).into(),
                    usage: c.h.latest(i).map_or(0.0, |v| (v / 100.0).clamp(0.0, 1.0)),
                    series: mr(vec![c.tile_series(i, Scale::Fixed(0.0, 100.0), tint)]),
                }
            };
            let heat = cores.len() > HEAT_GRID_CORES;
            if mode == CpuMode::Logical || !hybrid {
                page.tiles = vec![TileSection { title: "Logical processors".into(), heat, tiles: mr(cores.iter().map(|(i, s)| tile(&*c, *i, s)).collect()) }];
            } else {
                for (class, title) in [(CoreClass::Performance, "Performance cores"), (CoreClass::Efficiency, "Efficiency cores"), (CoreClass::Unknown, "Other logical processors")] {
                    let t: Vec<CoreTile> = cores.iter().filter(|(_, s)| core_class(s) == class).map(|(i, s)| tile(&*c, *i, s)).collect();
                    if !t.is_empty() {
                        page.tiles.push(TileSection { title: title.into(), heat, tiles: mr(t) });
                    }
                }
            }
        }
    }
    let procs = snap.processes.rows.iter().filter(|r| !r.is_kernel_thread).count();
    page.big = vec![
        stat("Utilization", pct(c.last("util")), 0),
        stat("Speed", val(Unit::Mhz, c.last("freq"), false), 0),
        stat("Processes", procs.to_string(), 0),
        stat("Threads", snap.processes.total_threads.to_string(), 0),
        stat("Handles", c.last("handles").map(|v| format!("{v:.0}")).unwrap_or_else(|| DASH.to_string()), 0),
        stat("Up time", format_uptime(snap.machine_uptime), 0),
    ];
}

fn memory_page(c: &mut Ctx, page: &mut Page) {
    let g = c.graph("Memory usage", &[("in_use", 1, true)], None);
    page.graph_rows = vec![vec![g]];
    let get = |id: &str| c.last(id).unwrap_or(0.0).max(0.0);
    let (used, modified, cached, free) = (get("in_use"), get("modified"), get("cached"), get("free"));
    // Modified pages are part of what is in use, so the bar shows the rest of it as "In use".
    let used_rest = (used - modified).max(0.0);
    let total = (used_rest + modified + cached + free).max(1.0);
    let seg = |label: &str, v: f32, tint: i32| BarSeg { label: label.into(), value: format_bytes(v as u64).into(), frac: v / total, tint };
    page.bar = vec![seg("In use", used_rest, 1), seg("Modified", modified, 10), seg("Standby (cache)", cached, 11), seg("Free", free, 4)];
    page.big = vec![
        stat("In use", format_bytes(used as u64), 1),
        stat("Available", format_bytes((free + cached) as u64), 1),
        stat("Cached", format_bytes(cached as u64), 1),
        stat("Swap in use", val(Unit::Bytes, c.last("swap_used"), false), 1),
        stat("Committed", val(Unit::Bytes, c.last("committed"), false), 1),
    ];
}

fn gpu_page(c: &mut Ctx, page: &mut Page) {
    let engines: Vec<(String, String)> = c
        .dev
        .series
        .iter()
        .filter(|s| matches!(s.group, Some(Group::Engine(_))))
        .map(|s| (s.id.0.clone(), s.label.clone()))
        .collect();
    let mut graphs = Vec::new();
    for (id, label) in &engines {
        graphs.push(c.graph(&format!("{label} %"), &[(id.as_str(), 2, true)], None));
    }
    page.graph_rows = pair_rows(graphs);
    let mem = vec![c.graph("Dedicated GPU memory", &[("mem.dedicated", 2, true)], None), c.graph("Shared GPU memory", &[("mem.shared", 11, true)], None)];
    page.graph_rows.push(mem);
    let first = engines.first().map(|(id, _)| id.clone()).unwrap_or_default();
    page.big = vec![
        stat("Utilization", pct(c.last(&first)), 2),
        dedicated_memory(c),
        stat("Shared memory", val(Unit::Bytes, c.last("mem.shared"), false), 2),
        stat("Temperature", val(Unit::Celsius, c.last("temp"), false), 2),
        stat("Power", val(Unit::Watts, c.last("power"), false), 2),
    ];
    let location = c.dev.id.name().unwrap_or(c.dev.id.as_str()).to_string();
    c.extra_info.push(("Location".into(), location));
}

/// Dedicated memory in use, with the total where the device reports it (which makes the value wider).
fn dedicated_memory(c: &Ctx) -> StatItem {
    let used = c.last("mem.dedicated");
    let total = c.dev.series_index("mem.dedicated").and_then(|i| match c.dev.series[i].scale {
        Scale::Fixed(_, hi) => Some(hi),
        Scale::AtLeast(..) | Scale::Auto => None,
    });
    match (used, total) {
        (Some(u), Some(t)) => StatItem { sample: "000.0 GB / 000.0 GB".into(), ..stat("Dedicated memory", format!("{} / {}", format_bytes(u as u64), format_bytes(t as u64)), 2) },
        _ => stat("Dedicated memory", val(Unit::Bytes, used, false), 2),
    }
}

fn npu_page(c: &mut Ctx, page: &mut Page) {
    let u = c.graph("% Utilization", &[("util", 3, true)], None);
    let m = c.graph("Memory", &[("mem", 3, true)], None);
    let f = c.graph("Frequency", &[("freq", 11, true)], None);
    page.graph_rows = vec![vec![u], vec![m, f]];
    page.big = vec![
        stat("Utilization", pct(c.last("util")), 3),
        stat("Memory", val(Unit::Bytes, c.last("mem"), false), 3),
        stat("Frequency", val(Unit::Mhz, c.last("freq"), false), 3),
    ];
}

fn disk_page(c: &mut Ctx, page: &mut Page) {
    let a = c.graph("Active time", &[("active", 4, true)], None);
    let t = c.graph("Disk transfer rate", &[("read", 4, true), ("write", 11, false)], None);
    page.graph_rows = vec![vec![a], vec![t]];
    page.big = vec![
        stat("Active time", pct(c.last("active")), 4),
        stat("Average response time", c.last("response").map(|v| format!("{v:.1} ms")).unwrap_or_else(|| DASH.into()), 4),
        stat("Read speed", val(Unit::BytesPerSec, c.last("read"), false), 4),
        stat("Write speed", val(Unit::BytesPerSec, c.last("write"), false), 4),
    ];
}

fn rate_bits(v: Option<f32>) -> String {
    v.map(|v| format_rate_bits(v as f64)).unwrap_or_else(|| DASH.into())
}

fn network_page(c: &mut Ctx, st: &PerfState, page: &mut Page) {
    c.usage = st.net_usage(&c.dev.id);
    let g = c.graph("Throughput", &[("recv", 5, true), ("send", 12, false)], None);
    page.graph_rows = vec![vec![g]];
    page.big = vec![stat("Send", rate_bits(c.last("send")), 12), stat("Receive", rate_bits(c.last("recv")), 5)];
}

fn energy_page(c: &mut Ctx, st: &PerfState, estimated: bool, page: &mut Page) {
    let p = c.graph("System power", &[("power.pkg", 6, true), ("power.cores", 0, false), ("power.gpu", 2, false), ("power.uncore", 3, false), ("power.dram", 9, false)], None);
    let mut rows = vec![vec![p]];
    if c.dev.series_index("battery.percent").is_some() {
        let b = c.graph("Battery charge", &[("battery.percent", 4, true)], None);
        let r = c.graph("Battery rate", &[("battery.rate", 11, true)], None);
        rows.push(vec![b, r]);
    }
    page.graph_rows = rows;
    page.big = vec![
        stat("Package power", val(Unit::Watts, c.last("power.pkg"), estimated), 6),
        stat("Battery", pct(c.last("battery.percent")), 6),
        stat("Battery rate", val(Unit::Watts, c.last("battery.rate"), estimated), 6),
        stat("Energy since launch", format!("{}{:.2} Wh", if estimated { "~" } else { "" }, st.energy_j / 3600.0), 6),
    ];
}

const THERMAL_TINTS: [i32; 5] = [7, 11, 12, 13, 14];

fn thermal_page(c: &mut Ctx, st: &PerfState, page: &mut Page) {
    let temps: Vec<(usize, String, String)> =
        c.dev.series.iter().enumerate().filter(|(_, s)| s.unit == Unit::Celsius).map(|(i, s)| (i, s.id.0.clone(), s.label.clone())).collect();
    let fans: Vec<String> = c.dev.series.iter().filter(|s| s.unit == Unit::Rpm).map(|s| s.id.0.clone()).collect();
    let lines: Vec<(&str, i32, bool)> = temps.iter().enumerate().map(|(n, (_, id, _))| (id.as_str(), THERMAL_TINTS[n % THERMAL_TINTS.len()], n == 0)).collect();
    let tg = c.graph("Temperature", &lines, Some(Scale::AtLeast(20.0, 100.0)));
    c.sensors = temps
        .iter()
        .enumerate()
        .map(|(n, (i, _, label))| {
            let value = c.h.latest(*i).filter(|v| v.is_finite()).map(format_celsius).unwrap_or_else(|| DASH.into());
            StatItem { marker: true, ..stat(label, value, THERMAL_TINTS[n % THERMAL_TINTS.len()]) }
        })
        .collect();
    let mut rows = vec![vec![tg]];
    if !fans.is_empty() {
        let fl: Vec<(&str, i32, bool)> = fans.iter().enumerate().map(|(n, id)| (id.as_str(), THERMAL_TINTS[(n + 1) % THERMAL_TINTS.len()], n == 0)).collect();
        rows.push(vec![c.graph("Fan speed", &fl, None)]);
    }
    page.graph_rows = rows;
    let hottest = temps.iter().filter_map(|(i, _, _)| c.h.latest(*i)).fold(f32::NEG_INFINITY, f32::max);
    if hottest.is_finite() && hottest >= 90.0 {
        page.banner = format!("Thermal throttling is likely: hottest sensor at {}", format_celsius(hottest));
    }
    let range = st.hottest.get(&c.dev.id);
    let celsius = |v: Option<f32>| v.map(format_celsius).unwrap_or_else(|| DASH.into());
    page.big = vec![
        stat("Hottest", if hottest.is_finite() { format_celsius(hottest) } else { DASH.into() }, 7),
        stat("Max so far", celsius(range.map(|r| r.1)), 7),
        stat("Min so far", celsius(range.map(|r| r.0)), 7),
    ];
    for id in &fans {
        page.big.push(stat(&c.dev.series[c.dev.series_index(id).unwrap_or(0)].label, val(Unit::Rpm, c.last(id), false), 7));
    }
}

// ---- sidebar -----------------------------------------------------------------------------------

fn main_lines(dev: &Device) -> Vec<(String, i32, bool)> {
    let first = |pred: &dyn Fn(&SeriesDesc) -> bool| dev.series.iter().find(|s| pred(s)).map(|s| s.id.0.clone());
    match dev.kind {
        DeviceKind::Cpu => vec![("util".into(), 0, true)],
        DeviceKind::Memory => vec![("in_use".into(), 1, true)],
        DeviceKind::Gpu => first(&|s| matches!(s.group, Some(Group::Engine(_)))).map(|id| vec![(id, 2, true)]).unwrap_or_default(),
        DeviceKind::Npu => vec![("util".into(), 3, true)],
        DeviceKind::Disk => vec![("active".into(), 4, true)],
        DeviceKind::Network => vec![("recv".into(), 5, true), ("send".into(), 12, false)],
        DeviceKind::Energy => vec![("power.pkg".into(), 6, true)],
        DeviceKind::Thermal => first(&|s| s.unit == Unit::Celsius).map(|id| vec![(id, 7, true)]).unwrap_or_default(),
    }
}

fn summary(dev: &Device, latest: Option<&[f32]>, est: bool) -> String {
    let g = |id: &str| dev.series_index(id).and_then(|i| latest.and_then(|l| l.get(i).copied())).filter(|v| v.is_finite());
    let tilde = if est { "~" } else { "" };
    match dev.kind {
        DeviceKind::Cpu => format!("{} {}", pct(g("util")), val(Unit::Mhz, g("freq"), false)),
        DeviceKind::Memory => {
            let total = dev.series_index("in_use").and_then(|i| match dev.series[i].scale {
                Scale::Fixed(_, hi) => Some(hi),
                Scale::AtLeast(..) | Scale::Auto => None,
            });
            match (g("in_use"), total) {
                (Some(u), Some(t)) => format!("{} / {} ({:.0}%)", format_bytes(u as u64), format_bytes(t as u64), u / t * 100.0),
                (Some(u), None) => format_bytes(u as u64),
                _ => DASH.into(),
            }
        }
        DeviceKind::Gpu => {
            let eng = dev.series.iter().find(|s| matches!(s.group, Some(Group::Engine(_)))).and_then(|s| g(&s.id.0));
            format!("{} ({})", pct(eng), val(Unit::Celsius, g("temp"), false))
        }
        DeviceKind::Npu => pct(g("util")),
        DeviceKind::Disk => pct(g("active")),
        DeviceKind::Network => format!("S: {} R: {}", rate_bits(g("send")), rate_bits(g("recv"))),
        DeviceKind::Energy => format!("{}{}", tilde, g("power.pkg").map(format_watts).unwrap_or_else(|| DASH.into())),
        DeviceKind::Thermal => {
            let hottest = dev.series.iter().filter(|s| s.unit == Unit::Celsius).filter_map(|s| g(&s.id.0)).fold(f32::NEG_INFINITY, f32::max);
            if hottest.is_finite() {
                format_celsius(hottest)
            } else {
                DASH.into()
            }
        }
    }
}

/// The line under a device's title in the sidebar; devices whose title and summary already say it have none.
fn sidebar_subtitle(dev: &Device) -> &str {
    match dev.kind {
        DeviceKind::Memory | DeviceKind::Energy | DeviceKind::Thermal => "",
        _ => dev.subtitle.as_str(),
    }
}

pub fn build_sidebar(snap: &Snapshot, selected: Option<&DeviceId>, cfg: &PerfCfg) -> Vec<SidebarItem> {
    let hs = lock(&snap.history);
    let axis = LogAxis::new(cfg.window.secs(), cfg.scale);
    snap.devices
        .iter()
        .map(|dev| {
            let empty = History::new(cfg.window.secs(), dev.series.len());
            let h = hs.get(&dev.id).unwrap_or(&empty);
            let lines = main_lines(dev);
            let specs: Vec<SeriesSpec> = lines.iter().filter_map(|(id, tint, fill)| dev.series_index(id).map(|idx| SeriesSpec { idx, tint: *tint, fill: *fill })).collect();
            let scale = specs.first().map(|s| dev.series[s.idx].scale).unwrap_or(Scale::Auto);
            let r = render(h, &specs, scale, &axis, SIDEBAR_COLS, Aggregation::Mean, cfg.sizes.sidebar);
            let series: Vec<GraphSeries> = r.paths.iter().zip(&specs).map(|(p, s)| gs(p, s.tint, 1.0, FILL_OPACITY)).collect();
            SidebarItem {
                id: dev.id.as_str().into(),
                title: dev.title.as_str().into(),
                subtitle: sidebar_subtitle(dev).into(),
                summary: summary(dev, snap.latest_for(&dev.id), snap.estimated.contains(&dev.id)).into(),
                tint: kind_tint(dev.kind),
                selected: selected == Some(&dev.id),
                series: mr(series),
            }
        })
        .collect()
}

/// Text copied by the graph context menu "Copy".
pub fn copy_text(page: &Page) -> String {
    let mut out = vec![format!("{} {}", page.title, page.subtitle)];
    out.extend(page.big.iter().map(|s| format!("{}: {}", s.label, s.value)));
    out.extend(page.info.iter().chain(page.info_right.iter()).map(|s| if s.value.is_empty() { format!("\n{}", s.label) } else { format!("{}: {}", s.label, s.value) }));
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::demand::Demand;
    use btm_platform::CollectorCore;
    use btm_platform_fake::FakePlatform;
    use std::time::Instant;

    fn snapshot(ticks: usize) -> Snapshot {
        let mut core = CollectorCore::new(&FakePlatform::new(1));
        let mut last = None;
        for i in 0..ticks {
            last = Some(core.tick(i as f32, Instant::now(), &Demand::default()));
        }
        last.unwrap()
    }

    fn cfg() -> PerfCfg {
        PerfCfg { scale: TimeScale::Balanced, window: GraphWindow::M10, overlay_spikes: false, sizes: PlotSizes::default() }
    }

    #[test]
    fn every_fake_device_builds_a_page_and_sidebar_entry() {
        let snap = snapshot(40);
        let st = PerfState::default();
        assert_eq!(build_sidebar(&snap, None, &cfg()).len(), snap.devices.len());
        for d in snap.devices.iter() {
            let p = build_page(d, &snap, &st, &cfg());
            assert!(!p.graph_rows.is_empty() || !p.tiles.is_empty(), "{}", d.id);
            assert!(!p.big.is_empty(), "{}", d.id);
            let n: usize = p.graph_rows.iter().map(|r| r.len()).sum();
            assert_eq!(n, p.defs.len(), "{}", d.id);
        }
    }

    #[test]
    fn cpu_modes() {
        let snap = snapshot(10);
        let cpu = snap.devices.iter().find(|d| d.kind == DeviceKind::Cpu).unwrap();
        let mut st = PerfState::default();
        st.cpu_mode = CpuMode::Grouped;
        let p = build_page(cpu, &snap, &st, &cfg());
        assert_eq!(p.tiles.len(), 2);
        st.cpu_mode = CpuMode::Logical;
        assert_eq!(build_page(cpu, &snap, &st, &cfg()).tiles.len(), 1);
    }

    #[test]
    fn selection_falls_back() {
        let snap = snapshot(2);
        let mut st = PerfState::default();
        st.selected = Some(DeviceId::new("gone"));
        st.ensure_selection(&snap.devices);
        assert_eq!(st.selected.as_ref().unwrap().as_str(), "cpu");
    }

    #[test]
    fn empty_device_list_keeps_the_saved_choice() {
        let mut st = PerfState::default();
        st.selected = Some(DeviceId::new("disk:sda"));
        st.ensure_selection(&[]);
        assert_eq!(st.selected.as_ref().unwrap().as_str(), "disk:sda");
    }

    fn snapshot_with_extras(id: &str) -> Snapshot {
        let mut core = CollectorCore::new(&FakePlatform::new(1));
        let demand = Demand { tab: btm_core::demand::Tab::Performance, window_visible: true, selected_device: Some(DeviceId::new(id)), ..Demand::default() };
        for i in 0..200 {
            let snap = core.tick(i as f32, Instant::now(), &demand);
            if snap.device_extras.contains_key(&DeviceId::new(id)) {
                return snap;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no extras were read");
    }

    #[test]
    fn network_details_are_grouped_under_headings() {
        let snap = snapshot_with_extras("net:wlan0");
        let dev = snap.devices.iter().find(|d| d.id.as_str() == "net:wlan0").unwrap();
        let mut st = PerfState::default();
        st.accumulate_energy(&snap);
        let page = build_page(dev, &snap, &st, &cfg());
        let rows: Vec<&StatItem> = page.info.iter().chain(page.info_right.iter()).collect();
        let heading = |h: &str| rows.iter().position(|r| r.label.as_str() == h && r.value.is_empty());
        let (a, w) = (heading("Addressing").unwrap(), heading("Wi-Fi").unwrap());
        assert!(a != w);
        assert!(rows.iter().any(|r| r.label.as_str() == "Signal strength"));
        assert!(heading("Since the app started").is_some());
        assert!(copy_text(&page).contains("SSID: Fake Network"));
    }

    #[test]
    fn disk_health_and_notices() {
        let snap = snapshot_with_extras("disk:nvme0n1");
        let dev = snap.devices.iter().find(|d| d.id.as_str() == "disk:nvme0n1").unwrap();
        let page = build_page(dev, &snap, &PerfState::default(), &cfg());
        assert!(page.info.iter().chain(page.info_right.iter()).any(|r| r.label.as_str() == "SMART status" && r.value.as_str() == "Good"));
        assert!(page.info.iter().chain(page.info_right.iter()).any(|r| r.label.as_str() == "SMART attributes" && r.value.is_empty()));
        let snap = snapshot_with_extras("disk:sdb");
        let dev = snap.devices.iter().find(|d| d.id.as_str() == "disk:sdb").unwrap();
        let page = build_page(dev, &snap, &PerfState::default(), &cfg());
        assert!(page.banner.contains("administrator"));
    }

    #[test]
    fn mode_strings_round_trip() {
        for m in [CpuMode::Overall, CpuMode::Logical, CpuMode::Grouped] {
            assert_eq!(CpuMode::parse(m.as_str()), m);
        }
    }
}
