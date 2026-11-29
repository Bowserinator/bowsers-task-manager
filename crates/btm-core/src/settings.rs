//! User settings (persisted by `btm-store`). Pure data with string round-tripping.
use crate::demand::Tab;
use crate::logaxis::TimeScale;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark].into_iter().find(|t| t.as_str() == s)
    }
    /// Value of the Slint `Theme.mode` property.
    pub fn index(self) -> i32 {
        match self {
            ThemeMode::System => 0,
            ThemeMode::Light => 1,
            ThemeMode::Dark => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateSpeed {
    High,
    Normal,
    Low,
    Paused,
}

impl UpdateSpeed {
    pub const ALL: [UpdateSpeed; 4] = [UpdateSpeed::High, UpdateSpeed::Normal, UpdateSpeed::Low, UpdateSpeed::Paused];
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateSpeed::High => "high",
            UpdateSpeed::Normal => "normal",
            UpdateSpeed::Low => "low",
            UpdateSpeed::Paused => "paused",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            UpdateSpeed::High => "High",
            UpdateSpeed::Normal => "Normal",
            UpdateSpeed::Low => "Low",
            UpdateSpeed::Paused => "Paused",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        UpdateSpeed::ALL.into_iter().find(|t| t.as_str() == s)
    }
    /// Tick interval in seconds; `None` = paused.
    pub fn interval_secs(self) -> Option<f32> {
        match self {
            UpdateSpeed::High => Some(0.5),
            UpdateSpeed::Normal => Some(1.0),
            UpdateSpeed::Low => Some(4.0),
            UpdateSpeed::Paused => None,
        }
    }
}

/// How much of the stored history the Performance graphs show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphWindow {
    S10,
    S30,
    M1,
    M2,
    M5,
    M10,
}

impl GraphWindow {
    pub const ALL: [GraphWindow; 6] =
        [GraphWindow::S10, GraphWindow::S30, GraphWindow::M1, GraphWindow::M2, GraphWindow::M5, GraphWindow::M10];
    pub fn as_str(self) -> &'static str {
        match self {
            GraphWindow::S10 => "10s",
            GraphWindow::S30 => "30s",
            GraphWindow::M1 => "1m",
            GraphWindow::M2 => "2m",
            GraphWindow::M5 => "5m",
            GraphWindow::M10 => "10m",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            GraphWindow::S10 => "10 s",
            GraphWindow::S30 => "30 s",
            GraphWindow::M1 => "1 min",
            GraphWindow::M2 => "2 min",
            GraphWindow::M5 => "5 min",
            GraphWindow::M10 => "10 min",
        }
    }
    /// Spelled-out span for graph captions, e.g. "10 minutes".
    pub fn long_label(self) -> &'static str {
        match self {
            GraphWindow::S10 => "10 seconds",
            GraphWindow::S30 => "30 seconds",
            GraphWindow::M1 => "1 minute",
            GraphWindow::M2 => "2 minutes",
            GraphWindow::M5 => "5 minutes",
            GraphWindow::M10 => "10 minutes",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        GraphWindow::ALL.into_iter().find(|t| t.as_str() == s)
    }
    pub fn secs(self) -> f32 {
        match self {
            GraphWindow::S10 => 10.0,
            GraphWindow::S30 => 30.0,
            GraphWindow::M1 => 60.0,
            GraphWindow::M2 => 120.0,
            GraphWindow::M5 => 300.0,
            GraphWindow::M10 => 600.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMetric {
    Private,
    Rss,
    Pss,
}

impl MemoryMetric {
    pub const ALL: [MemoryMetric; 3] = [MemoryMetric::Private, MemoryMetric::Rss, MemoryMetric::Pss];
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryMetric::Private => "private",
            MemoryMetric::Rss => "rss",
            MemoryMetric::Pss => "pss",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            MemoryMetric::Private => "Private (unshared memory)",
            MemoryMetric::Rss => "RSS (Resident Set Size)",
            MemoryMetric::Pss => "PSS (Proportional Set Size)",
        }
    }
    /// What the metric counts, in a sentence.
    pub fn description(self) -> &'static str {
        match self {
            MemoryMetric::Private => "Memory used only by this process, not shared with any other",
            MemoryMetric::Rss => "All of the process's memory currently in RAM, counting shared memory in full",
            MemoryMetric::Pss => "Private memory plus an even share of each shared page, so totals add up",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        MemoryMetric::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

/// Web search used by the "Search online" action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchEngine {
    Google,
    Bing,
    DuckDuckGo,
    Yahoo,
    Yandex,
    Baidu,
    Brave,
    Ecosia,
    Startpage,
    Qwant,
    Naver,
}

impl SearchEngine {
    pub const ALL: [SearchEngine; 11] = [
        SearchEngine::Google,
        SearchEngine::Bing,
        SearchEngine::DuckDuckGo,
        SearchEngine::Yahoo,
        SearchEngine::Yandex,
        SearchEngine::Baidu,
        SearchEngine::Brave,
        SearchEngine::Ecosia,
        SearchEngine::Startpage,
        SearchEngine::Qwant,
        SearchEngine::Naver,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            SearchEngine::Google => "google",
            SearchEngine::Bing => "bing",
            SearchEngine::DuckDuckGo => "duckduckgo",
            SearchEngine::Yahoo => "yahoo",
            SearchEngine::Yandex => "yandex",
            SearchEngine::Baidu => "baidu",
            SearchEngine::Brave => "brave",
            SearchEngine::Ecosia => "ecosia",
            SearchEngine::Startpage => "startpage",
            SearchEngine::Qwant => "qwant",
            SearchEngine::Naver => "naver",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            SearchEngine::Google => "Google",
            SearchEngine::Bing => "Bing",
            SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::Yahoo => "Yahoo",
            SearchEngine::Yandex => "Yandex",
            SearchEngine::Baidu => "Baidu",
            SearchEngine::Brave => "Brave Search",
            SearchEngine::Ecosia => "Ecosia",
            SearchEngine::Startpage => "Startpage",
            SearchEngine::Qwant => "Qwant",
            SearchEngine::Naver => "Naver",
        }
    }
    /// Address of a results page, up to where the encoded query goes.
    pub fn query_prefix(self) -> &'static str {
        match self {
            SearchEngine::Google => "https://www.google.com/search?q=",
            SearchEngine::Bing => "https://www.bing.com/search?q=",
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/?q=",
            SearchEngine::Yahoo => "https://search.yahoo.com/search?p=",
            SearchEngine::Yandex => "https://yandex.com/search/?text=",
            SearchEngine::Baidu => "https://www.baidu.com/s?wd=",
            SearchEngine::Brave => "https://search.brave.com/search?q=",
            SearchEngine::Ecosia => "https://www.ecosia.org/search?q=",
            SearchEngine::Startpage => "https://www.startpage.com/do/search?q=",
            SearchEngine::Qwant => "https://www.qwant.com/?q=",
            SearchEngine::Naver => "https://search.naver.com/search.naver?query=",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        SearchEngine::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub theme: ThemeMode,
    pub update_speed: UpdateSpeed,
    pub time_scale: TimeScale,
    pub graph_window: GraphWindow,
    pub overlay_max_spikes: bool,
    pub always_on_top: bool,
    pub default_tab: Tab,
    pub last_tab: Option<Tab>,
    pub hidden_tabs: Vec<Tab>,
    pub show_full_account_name: bool,
    pub confirm_destructive: bool,
    pub container_stop_timeout: i32,
    pub prioritize_icon_theme_dirs: bool,
    pub memory_metric: MemoryMetric,
    pub search_engine: SearchEngine,
    pub group_by_type: bool,
    pub tree_mode: bool,
    pub single_click_expand: bool,
    pub include_child_stats: bool,
    pub show_kernel_threads: bool,
    pub compact_mode: bool,
    pub last_perf_device: Option<String>,
    /// Width in logical pixels of the Performance tab's device list; `None` uses the default.
    pub perf_sidebar_width: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeMode::System,
            update_speed: UpdateSpeed::Normal,
            time_scale: TimeScale::Balanced,
            graph_window: GraphWindow::M10,
            overlay_max_spikes: false,
            always_on_top: false,
            default_tab: Tab::Processes,
            last_tab: None,
            hidden_tabs: Vec::new(),
            show_full_account_name: false,
            confirm_destructive: true,
            container_stop_timeout: 10,
            prioritize_icon_theme_dirs: false,
            memory_metric: MemoryMetric::Private,
            search_engine: SearchEngine::Google,
            group_by_type: true,
            tree_mode: true,
            single_click_expand: false,
            include_child_stats: true,
            show_kernel_threads: false,
            compact_mode: false,
            last_perf_device: None,
            perf_sidebar_width: None,
        }
    }
}

/// Keys used in the `settings` table. One place, so the store and tests agree.
pub mod keys {
    pub const THEME: &str = "theme";
    pub const UPDATE_SPEED: &str = "update_speed";
    pub const TIME_SCALE: &str = "time_scale";
    pub const GRAPH_WINDOW: &str = "graph_window";
    pub const OVERLAY_MAX_SPIKES: &str = "overlay_max_spikes";
    pub const ALWAYS_ON_TOP: &str = "always_on_top";
    pub const DEFAULT_TAB: &str = "default_tab";
    pub const LAST_TAB: &str = "last_tab";
    pub const HIDDEN_TABS: &str = "hidden_tabs";
    pub const SHOW_FULL_ACCOUNT_NAME: &str = "show_full_account_name";
    pub const CONFIRM_DESTRUCTIVE: &str = "confirm_destructive";
    pub const CONTAINER_STOP_TIMEOUT: &str = "container_stop_timeout";
    pub const PRIORITIZE_ICON_THEME_DIRS: &str = "prioritize_icon_theme_dirs";
    pub const MEMORY_METRIC: &str = "memory_metric";
    pub const SEARCH_ENGINE: &str = "search_engine";
    pub const GROUP_BY_TYPE: &str = "group_by_type";
    pub const TREE_MODE: &str = "tree_mode";
    pub const SINGLE_CLICK_EXPAND: &str = "single_click_expand";
    pub const INCLUDE_CHILD_STATS: &str = "include_child_stats";
    pub const SHOW_KERNEL_THREADS: &str = "show_kernel_threads";
    pub const COMPACT_MODE: &str = "compact_mode";
    pub const LAST_PERF_DEVICE: &str = "last_perf_device";
    pub const PERF_SIDEBAR_WIDTH: &str = "perf_sidebar_width";
}

fn b(v: bool) -> String {
    (if v { "1" } else { "0" }).to_string()
}
fn pb(s: &str) -> Option<bool> {
    match s {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

impl Settings {
    /// All `(key, value)` pairs; `None` value means "remove the key".
    pub fn to_pairs(&self) -> Vec<(&'static str, Option<String>)> {
        vec![
            (keys::THEME, Some(self.theme.as_str().into())),
            (keys::UPDATE_SPEED, Some(self.update_speed.as_str().into())),
            (keys::TIME_SCALE, Some(self.time_scale.as_str().into())),
            (keys::GRAPH_WINDOW, Some(self.graph_window.as_str().into())),
            (keys::OVERLAY_MAX_SPIKES, Some(b(self.overlay_max_spikes))),
            (keys::ALWAYS_ON_TOP, Some(b(self.always_on_top))),
            (keys::DEFAULT_TAB, Some(self.default_tab.as_str().into())),
            (keys::LAST_TAB, self.last_tab.map(|t| t.as_str().to_string())),
            (keys::HIDDEN_TABS, (!self.hidden_tabs.is_empty()).then(|| self.hidden_tabs.iter().map(|t| t.as_str()).collect::<Vec<_>>().join(","))),
            (keys::SHOW_FULL_ACCOUNT_NAME, Some(b(self.show_full_account_name))),
            (keys::CONFIRM_DESTRUCTIVE, Some(b(self.confirm_destructive))),
            (keys::CONTAINER_STOP_TIMEOUT, Some(self.container_stop_timeout.to_string())),
            (keys::PRIORITIZE_ICON_THEME_DIRS, Some(b(self.prioritize_icon_theme_dirs))),
            (keys::MEMORY_METRIC, Some(self.memory_metric.as_str().into())),
            (keys::SEARCH_ENGINE, Some(self.search_engine.as_str().into())),
            (keys::GROUP_BY_TYPE, Some(b(self.group_by_type))),
            (keys::TREE_MODE, Some(b(self.tree_mode))),
            (keys::SINGLE_CLICK_EXPAND, Some(b(self.single_click_expand))),
            (keys::INCLUDE_CHILD_STATS, Some(b(self.include_child_stats))),
            (keys::SHOW_KERNEL_THREADS, Some(b(self.show_kernel_threads))),
            (keys::COMPACT_MODE, Some(b(self.compact_mode))),
            (keys::LAST_PERF_DEVICE, self.last_perf_device.clone()),
            (keys::PERF_SIDEBAR_WIDTH, self.perf_sidebar_width.map(|w| w.to_string())),
        ]
    }

    /// Apply one stored pair; unknown keys and unparsable values leave the default in place.
    pub fn apply(&mut self, key: &str, value: &str) {
        match key {
            keys::THEME => {
                if let Some(v) = ThemeMode::parse(value) {
                    self.theme = v
                }
            }
            keys::UPDATE_SPEED => {
                if let Some(v) = UpdateSpeed::parse(value) {
                    self.update_speed = v
                }
            }
            keys::TIME_SCALE => {
                if let Some(v) = TimeScale::parse(value) {
                    self.time_scale = v
                }
            }
            keys::GRAPH_WINDOW => {
                if let Some(v) = GraphWindow::parse(value) {
                    self.graph_window = v
                }
            }
            keys::OVERLAY_MAX_SPIKES => set_bool(&mut self.overlay_max_spikes, value),
            keys::ALWAYS_ON_TOP => set_bool(&mut self.always_on_top, value),
            keys::DEFAULT_TAB => {
                if let Some(v) = Tab::parse(value) {
                    self.default_tab = v
                }
            }
            keys::LAST_TAB => self.last_tab = Tab::parse(value),
            keys::HIDDEN_TABS => {
                self.hidden_tabs = value.split(',').filter_map(Tab::parse).filter(|t| t.can_hide()).collect();
            }
            keys::SHOW_FULL_ACCOUNT_NAME => set_bool(&mut self.show_full_account_name, value),
            keys::CONFIRM_DESTRUCTIVE => set_bool(&mut self.confirm_destructive, value),
            keys::CONTAINER_STOP_TIMEOUT => {
                if let Ok(seconds @ 0..=300) = value.parse() { self.container_stop_timeout = seconds; }
            }
            keys::PRIORITIZE_ICON_THEME_DIRS => set_bool(&mut self.prioritize_icon_theme_dirs, value),
            keys::MEMORY_METRIC => {
                if let Some(v) = MemoryMetric::parse(value) {
                    self.memory_metric = v
                }
            }
            keys::SEARCH_ENGINE => {
                if let Some(v) = SearchEngine::parse(value) {
                    self.search_engine = v
                }
            }
            keys::GROUP_BY_TYPE => set_bool(&mut self.group_by_type, value),
            keys::TREE_MODE => set_bool(&mut self.tree_mode, value),
            keys::SINGLE_CLICK_EXPAND => set_bool(&mut self.single_click_expand, value),
            keys::INCLUDE_CHILD_STATS => set_bool(&mut self.include_child_stats, value),
            keys::SHOW_KERNEL_THREADS => set_bool(&mut self.show_kernel_threads, value),
            keys::COMPACT_MODE => set_bool(&mut self.compact_mode, value),
            keys::LAST_PERF_DEVICE => {
                self.last_perf_device = if value.is_empty() { None } else { Some(value.to_string()) }
            }
            keys::PERF_SIDEBAR_WIDTH => {
                if let Ok(v) = value.parse::<u32>() {
                    self.perf_sidebar_width = Some(v)
                }
            }
            _ => {}
        }
    }
}

fn set_bool(dst: &mut bool, value: &str) {
    if let Some(v) = pb(value) {
        *dst = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_round_trip() {
        let mut s = Settings::default();
        s.theme = ThemeMode::Dark;
        s.update_speed = UpdateSpeed::Low;
        s.time_scale = TimeScale::Gentle;
        s.graph_window = GraphWindow::M2;
        s.default_tab = Tab::Performance;
        s.last_tab = Some(Tab::Startup);
        s.hidden_tabs = vec![Tab::Ports, Tab::Systemd];
        s.confirm_destructive = false;
        s.memory_metric = MemoryMetric::Pss;
        s.last_perf_device = Some("gpu:0".into());
        s.perf_sidebar_width = Some(260);
        let mut t = Settings::default();
        for (k, v) in s.to_pairs() {
            if let Some(v) = v {
                t.apply(k, &v);
            }
        }
        assert_eq!(s, t);
    }

    #[test]
    fn bad_values_keep_defaults() {
        let mut s = Settings::default();
        s.apply("theme", "purple");
        s.apply("update_speed", "");
        s.apply("compact_mode", "maybe");
        s.apply(keys::HIDDEN_TABS, "processes,performance,unknown");
        s.apply("nonsense", "1");
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn speeds() {
        assert_eq!(UpdateSpeed::High.interval_secs(), Some(0.5));
        assert_eq!(UpdateSpeed::Paused.interval_secs(), None);
    }
}
