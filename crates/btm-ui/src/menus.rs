//! Menu content, per-tab enabling, keyboard navigation and activation. Pure Rust (no Slint types)
//! so every behavior is unit-tested; `app.rs` converts to Slint models.
use btm_core::demand::Tab;
use btm_core::logaxis::TimeScale;
use btm_core::settings::{GraphWindow, MemoryMetric, SearchEngine, Settings, ThemeMode, UpdateSpeed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Action,
    Check,
    Radio,
    Submenu,
    Separator,
}

impl Kind {
    /// Matches `MenuEntry.kind` in structs.slint.
    pub fn code(self) -> i32 {
        match self {
            Kind::Action => 0,
            Kind::Check => 1,
            Kind::Radio => 2,
            Kind::Submenu => 3,
            Kind::Separator => 4,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub label: String,
    pub shortcut: String,
    pub kind: Kind,
    pub checked: bool,
    pub enabled: bool,
    pub tooltip: String,
    pub children: Vec<Item>,
}

impl Item {
    pub(crate) fn new(id: &str, label: &str, kind: Kind) -> Item {
        Item { id: id.into(), label: label.into(), shortcut: String::new(), kind, checked: false, enabled: true, tooltip: String::new(), children: vec![] }
    }
    pub(crate) fn action(id: &str, label: &str) -> Item {
        Item::new(id, label, Kind::Action)
    }
    pub(crate) fn check(id: &str, label: &str, on: bool) -> Item {
        let mut i = Item::new(id, label, Kind::Check);
        i.checked = on;
        i
    }
    pub(crate) fn radio(id: &str, label: &str, on: bool) -> Item {
        let mut i = Item::new(id, label, Kind::Radio);
        i.checked = on;
        i
    }
    pub(crate) fn sub(id: &str, label: &str, children: Vec<Item>) -> Item {
        let mut i = Item::new(id, label, Kind::Submenu);
        i.children = children;
        i
    }
    pub(crate) fn sep() -> Item {
        Item::new("", "", Kind::Separator)
    }
    pub(crate) fn key(mut self, s: &str) -> Item {
        self.shortcut = s.into();
        self
    }
    pub(crate) fn described(mut self, tip: &str) -> Item {
        self.tooltip = tip.into();
        self
    }
    pub(crate) fn disabled(mut self, why: &str) -> Item {
        self.enabled = false;
        self.tooltip = why.into();
        self
    }
    /// Can the keyboard land on it?
    pub fn focusable(&self) -> bool {
        self.enabled && self.kind != Kind::Separator
    }
}

/// What the menus need to know about the world.
#[derive(Clone, Debug)]
pub struct MenuCtx {
    pub tab: Tab,
    pub wayland: bool,
    pub has_journal: bool,
}

pub const MENU_FILE: usize = 0;
pub const MENU_OPTIONS: usize = 1;
pub const MENU_VIEW: usize = 2;
/// Context menus share the popup machinery under this menu index.
pub const MENU_CONTEXT: usize = 3;

/// Height of a popup panel holding `items` (rows, separators and padding).
pub fn panel_height(items: &[Item]) -> f32 {
    4.0 + items.iter().map(|i| if i.kind == Kind::Separator { 9.0 } else { 24.0 }).sum::<f32>()
}

pub fn build(menu: usize, s: &Settings, ctx: &MenuCtx) -> Vec<Item> {
    match menu {
        MENU_FILE => vec![
            Item::action("file.auth", "Authenticate as administrator\u{2026}"),
            Item::sep(),
            Item::action("file.exit", "Exit"),
        ],
        MENU_OPTIONS => options(s, ctx),
        MENU_VIEW => view(s, ctx),
        _ => vec![],
    }
}

/// Disable `item` and say in its label which session it cannot be used in.
fn unavailable(mut item: Item, session: &str, why: &str) -> Item {
    item.label = format!("{} (Unavailable on {session})", item.label);
    item.disabled(why)
}

#[derive(Clone, Copy)]
enum MenuChoice {
    Theme(ThemeMode),
    Scale(TimeScale),
    History(GraphWindow),
    Memory(MemoryMetric),
    Search(SearchEngine),
    DefaultTab(Tab),
    Speed(UpdateSpeed),
}

impl MenuChoice {
    fn id(self) -> String {
        let (prefix, value) = match self {
            Self::Theme(v) => ("opt.theme", v.as_str()),
            Self::Scale(v) => ("opt.time_scale", v.as_str()),
            Self::History(v) => ("opt.graph_window", v.as_str()),
            Self::Memory(v) => ("opt.memory_metric", v.as_str()),
            Self::Search(v) => ("opt.search_engine", v.as_str()),
            Self::DefaultTab(v) => ("opt.default_tab", v.as_str()),
            Self::Speed(v) => ("view.speed", v.as_str()),
        };
        format!("{prefix}.{value}")
    }

    fn parse(id: &str) -> Option<Self> {
        let (prefix, value) = id.rsplit_once('.')?;
        Some(match prefix {
            "opt.theme" => Self::Theme(ThemeMode::parse(value)?),
            "opt.time_scale" => Self::Scale(TimeScale::parse(value)?),
            "opt.graph_window" => Self::History(GraphWindow::parse(value)?),
            "opt.memory_metric" => Self::Memory(MemoryMetric::parse(value)?),
            "opt.search_engine" => Self::Search(SearchEngine::parse(value)?),
            "opt.default_tab" => Self::DefaultTab(Tab::parse(value)?),
            "view.speed" => Self::Speed(UpdateSpeed::parse(value)?),
            _ => return None,
        })
    }
}

fn options(s: &Settings, ctx: &MenuCtx) -> Vec<Item> {
    let aot = Item::check("opt.always_on_top", "Always on top", s.always_on_top);
    let aot = if ctx.wayland { unavailable(aot, "Wayland", "This app cannot request Keep Above on Wayland. Your compositor may offer it.") } else { aot };

    let default_tab = Item::sub(
        "opt.default_tab",
        "Set default tab",
        Tab::ALL.iter().filter(|t| ctx.has_journal || **t != Tab::Systemd).map(|t| Item::radio(&MenuChoice::DefaultTab(*t).id(), t.label(), s.default_tab == *t)).collect(),
    );
    let theme = Item::sub(
        "opt.theme",
        "Theme",
        [(ThemeMode::System, "System"), (ThemeMode::Light, "Light"), (ThemeMode::Dark, "Dark")]
            .iter()
            .map(|(m, l)| Item::radio(&MenuChoice::Theme(*m).id(), l, s.theme == *m))
            .collect(),
    );
    let scale = Item::sub(
        "opt.time_scale",
        "Graph time scale",
        TimeScale::ALL.iter().map(|t| Item::radio(&MenuChoice::Scale(*t).id(), t.label(), s.time_scale == *t)).collect(),
    );
    let window = Item::sub(
        "opt.graph_window",
        "Graph history",
        GraphWindow::ALL.iter().map(|w| Item::radio(&MenuChoice::History(*w).id(), w.label(), s.graph_window == *w)).collect(),
    );
    let mem = Item::sub(
        "opt.memory_metric",
        "Memory column metric",
        MemoryMetric::ALL.iter().map(|m| Item::radio(&MenuChoice::Memory(*m).id(), m.label(), s.memory_metric == *m).described(m.description())).collect(),
    );
    let search = Item::sub(
        "opt.search_engine",
        "Default search engine",
        SearchEngine::ALL.iter().map(|e| Item::radio(&MenuChoice::Search(*e).id(), e.label(), s.search_engine == *e)).collect(),
    );
    vec![
        aot,
        default_tab,
        Item::sep(),
        theme,
        scale,
        window,
        Item::check("opt.confirm", "Confirm destructive signals", s.confirm_destructive),
        Item::check("opt.single_click_expand", "Single click to expand tree", s.single_click_expand),
        Item::check("opt.include_child_stats", "Include child stats with parent", s.include_child_stats),
        mem,
        search,
    ]
}

fn view(s: &Settings, ctx: &MenuCtx) -> Vec<Item> {
    let procs = ctx.tab == Tab::Processes;
    let only_procs = |i: Item| if procs { i } else { i.disabled("Available on the Processes tab") };
    let users = ctx.tab == Tab::Users;
    let process_tabs = |i: Item| if procs || users { i } else { i.disabled("Available on the Processes and Users tabs") };
    let can_fold = procs || users || ctx.tab == Tab::Ports;
    let foldable = |i: Item| if can_fold { i } else { i.disabled("Available on the Processes, Users and Ports tabs") };
    let speed = Item::sub(
        "view.speed",
        "Update speed",
        UpdateSpeed::ALL
            .iter()
            .map(|u| {
                let label = match u.interval_secs() {
                    Some(secs) => format!("{} ({secs}s)", u.label()),
                    None => u.label().to_string(),
                };
                Item::radio(&MenuChoice::Speed(*u).id(), &label, s.update_speed == *u)
            })
            .collect(),
    );
    let extra = Item::sub(
        "view.extra",
        "Extra",
        vec![
            Item::check("view.full_name", "User col. shows full name", s.show_full_account_name),
            Item::check("view.overlay_spikes", "Overlay spikes on graphs", s.overlay_max_spikes),
            Item::check("view.icon_theme_dirs", "Prioritize icon theme's icons", s.prioritize_icon_theme_dirs),
        ],
    );
    vec![
        Item::action("view.refresh", "Refresh now").key("F5"),
        speed,
        Item::sep(),
        only_procs(Item::check("view.group", "Group by type", s.group_by_type)),
        process_tabs(Item::check("view.tree", "Tree view", s.tree_mode)),
        foldable(Item::action("view.expand_all", "Expand all")),
        foldable(Item::action("view.collapse_all", "Collapse all")),
        process_tabs(Item::check("view.kernel", "Show kernel threads", s.show_kernel_threads)),
        extra,
    ]
}

/// Side effects the app layer must perform after an activation.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Persist settings.
    Save,
    ThemeChanged,
    IconPriorityChanged,
    SpeedChanged(UpdateSpeed),
    AlwaysOnTop(bool),
    Authenticate,
    Exit,
    RefreshNow,
    ExpandAll,
    CollapseAll,
    /// Anything that changes what the Processes table shows or collects.
    ProcessViewChanged,
    DefaultTabChanged,
}

/// Apply a menu id to the settings. Unknown ids do nothing.
pub fn apply(id: &str, s: &mut Settings) -> Vec<Effect> {
    let toggle = match id {
        "opt.always_on_top" => Some((&mut s.always_on_top, None)),
        "opt.confirm" => Some((&mut s.confirm_destructive, None)),
        "opt.single_click_expand" => Some((&mut s.single_click_expand, None)),
        "opt.include_child_stats" => Some((&mut s.include_child_stats, Some(Effect::ProcessViewChanged))),
        "view.full_name" => Some((&mut s.show_full_account_name, Some(Effect::ProcessViewChanged))),
        "view.overlay_spikes" => Some((&mut s.overlay_max_spikes, None)),
        "view.icon_theme_dirs" => Some((&mut s.prioritize_icon_theme_dirs, Some(Effect::IconPriorityChanged))),
        "view.group" => Some((&mut s.group_by_type, Some(Effect::ProcessViewChanged))),
        "view.tree" => Some((&mut s.tree_mode, Some(Effect::ProcessViewChanged))),
        "view.kernel" => Some((&mut s.show_kernel_threads, Some(Effect::ProcessViewChanged))),
        _ => None,
    };
    if let Some((value, effect)) = toggle {
        *value = !*value;
        let mut effects = vec![Effect::Save];
        effects.extend(if id == "opt.always_on_top" { Some(Effect::AlwaysOnTop(*value)) } else { effect });
        return effects;
    }
    let mut fx = Vec::new();
    let save = |fx: &mut Vec<Effect>| fx.push(Effect::Save);
    match id {
        "file.auth" => fx.push(Effect::Authenticate),
        "file.exit" => fx.push(Effect::Exit),
        "view.refresh" => fx.push(Effect::RefreshNow),
        "view.expand_all" => fx.push(Effect::ExpandAll),
        "view.collapse_all" => fx.push(Effect::CollapseAll),
        _ => {
            let Some(choice) = MenuChoice::parse(id) else {
                eprintln!("Unknown menu action: {id:?}");
                return fx;
            };
            save(&mut fx);
            match choice {
                MenuChoice::Theme(v) => { s.theme = v; fx.push(Effect::ThemeChanged); }
                MenuChoice::Scale(v) => s.time_scale = v,
                MenuChoice::History(v) => s.graph_window = v,
                MenuChoice::Memory(v) => { s.memory_metric = v; fx.push(Effect::ProcessViewChanged); }
                MenuChoice::Search(v) => s.search_engine = v,
                MenuChoice::DefaultTab(v) => { s.default_tab = v; fx.push(Effect::DefaultTabChanged); }
                MenuChoice::Speed(v) => { s.update_speed = v; fx.push(Effect::SpeedChanged(v)); }
            }
        }
    }
    fx
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Enter,
    Right,
    Left,
}

impl Nav {
    /// Codes sent by app.slint's key handler.
    pub fn from_code(c: i32) -> Option<Nav> {
        match c {
            -1 => Some(Nav::Up),
            1 => Some(Nav::Down),
            2 => Some(Nav::Enter),
            3 => Some(Nav::Right),
            4 => Some(Nav::Left),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NavOutcome {
    None,
    Activate(String),
    /// Move to the neighbouring top-level menu (-1 / +1).
    SwitchMenu(i32),
}

/// Open-menu state: which menu, highlight, submenu focus.
#[derive(Clone, Debug, Default)]
pub struct MenuState {
    pub open: Option<usize>,
    pub items: Vec<Item>,
    pub highlight: Option<usize>,
    /// Index of the submenu item whose children are shown.
    pub sub: Option<usize>,
    pub sub_highlight: Option<usize>,
    /// Keyboard focus is inside the submenu.
    pub sub_focus: bool,
}

fn step(items: &[Item], from: Option<usize>, dir: i32) -> Option<usize> {
    let n = items.len() as i32;
    if n == 0 || !items.iter().any(|i| i.focusable()) {
        return None;
    }
    let mut cur = match from {
        Some(i) => i as i32,
        None => {
            if dir > 0 {
                -1
            } else {
                n
            }
        }
    };
    for _ in 0..n {
        cur = (cur + dir).rem_euclid(n);
        if items[cur as usize].focusable() {
            return Some(cur as usize);
        }
    }
    None
}

impl MenuState {
    pub fn open_menu(&mut self, menu: usize, items: Vec<Item>) {
        *self = MenuState { open: Some(menu), items, ..Default::default() };
    }
    pub fn close(&mut self) {
        *self = MenuState::default();
    }
    /// Flip the check mark of the item with `id`, wherever it is in the menu.
    pub fn toggle_checked(&mut self, id: &str) {
        fn walk(items: &mut [Item], id: &str) {
            for i in items {
                if i.id == id {
                    i.checked = !i.checked;
                }
                walk(&mut i.children, id);
            }
        }
        walk(&mut self.items, id);
    }

    pub fn sub_items(&self) -> &[Item] {
        self.sub.and_then(|i| self.items.get(i)).map(|i| i.children.as_slice()).unwrap_or(&[])
    }

    /// Pointer hovered a top-level row; `id` empty = a non-submenu row.
    pub fn hover(&mut self, id: &str) {
        if self.sub_focus {
            return;
        }
        self.sub = if id.is_empty() { None } else { self.items.iter().position(|i| i.id == id && i.kind == Kind::Submenu && i.enabled) };
        self.sub_highlight = None;
    }

    pub fn nav(&mut self, key: Nav) -> NavOutcome {
        if self.open.is_none() {
            return NavOutcome::None;
        }
        match key {
            Nav::Down | Nav::Up => {
                let dir = if key == Nav::Down { 1 } else { -1 };
                if self.sub_focus {
                    let ch = self.sub_items().to_vec();
                    self.sub_highlight = step(&ch, self.sub_highlight, dir);
                } else {
                    self.highlight = step(&self.items, self.highlight, dir);
                    self.sub = None;
                }
                NavOutcome::None
            }
            Nav::Right => {
                if !self.sub_focus {
                    if let Some(h) = self.highlight {
                        if self.items[h].kind == Kind::Submenu && self.items[h].enabled {
                            self.enter_sub(h);
                            return NavOutcome::None;
                        }
                    }
                    return NavOutcome::SwitchMenu(1);
                }
                NavOutcome::None
            }
            Nav::Left => {
                if self.sub_focus {
                    self.sub_focus = false;
                    self.sub = None;
                    self.sub_highlight = None;
                    NavOutcome::None
                } else {
                    NavOutcome::SwitchMenu(-1)
                }
            }
            Nav::Enter => {
                if self.sub_focus {
                    let ch = self.sub_items();
                    return match self.sub_highlight.and_then(|i| ch.get(i)) {
                        Some(i) if i.focusable() => NavOutcome::Activate(i.id.clone()),
                        _ => NavOutcome::None,
                    };
                }
                match self.highlight.and_then(|i| self.items.get(i)).cloned() {
                    Some(it) if it.kind == Kind::Submenu && it.enabled => {
                        let h = self.highlight.unwrap();
                        self.enter_sub(h);
                        NavOutcome::None
                    }
                    Some(it) if it.focusable() => NavOutcome::Activate(it.id),
                    _ => NavOutcome::None,
                }
            }
        }
    }

    fn enter_sub(&mut self, idx: usize) {
        self.sub = Some(idx);
        self.sub_focus = true;
        let ch = self.items[idx].children.clone();
        self.sub_highlight = step(&ch, None, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(tab: Tab, wayland: bool) -> MenuCtx {
        MenuCtx { tab, wayland, has_journal: false }
    }

    fn find<'a>(items: &'a [Item], id: &str) -> &'a Item {
        items
            .iter()
            .flat_map(|i| std::iter::once(i).chain(i.children.iter()))
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("no item {id}"))
    }

    #[test]
    fn every_planned_item_exists() {
        let s = Settings::default();
        let c = ctx(Tab::Processes, false);
        let file = build(MENU_FILE, &s, &c);
        assert_eq!(file.iter().filter(|i| i.kind != Kind::Separator).count(), 2);
        for id in ["file.auth", "file.exit"] {
            find(&file, id);
        }
        let opt = build(MENU_OPTIONS, &s, &c);
        for id in [
            "opt.always_on_top", "opt.default_tab", "opt.theme", "opt.time_scale",
            "opt.graph_window", "opt.confirm", "opt.memory_metric", "opt.search_engine",
        ] {
            find(&opt, id);
        }
        find(&opt, "opt.default_tab.disk_scanner");
        assert_eq!(find(&opt, "opt.time_scale").children.len(), 4);
        assert_eq!(find(&opt, "opt.graph_window").children.len(), 6);
        let view = build(MENU_VIEW, &s, &c);
        for id in ["view.refresh", "view.speed", "view.group", "view.tree", "view.expand_all", "view.collapse_all", "view.kernel", "view.extra", "view.full_name", "view.overlay_spikes"] {
            find(&view, id);
        }
        assert_eq!(find(&view, "view.speed").children.len(), 4);
        assert_eq!(find(&find(&view, "view.extra").children, "view.icon_theme_dirs").label, "Prioritize icon theme's icons");
    }

    #[test]
    fn every_radio_id_round_trips() {
        let settings = Settings::default();
        let context = ctx(Tab::Processes, false);
        for menu in [MENU_OPTIONS, MENU_VIEW] {
            for item in build(menu, &settings, &context).into_iter().flat_map(|i| i.children) {
                if item.kind == Kind::Radio {
                    assert_eq!(MenuChoice::parse(&item.id).unwrap().id(), item.id);
                }
            }
        }
    }

    #[test]
    fn view_items_follow_the_active_tab() {
        let s = Settings::default();
        let on_perf = build(MENU_VIEW, &s, &ctx(Tab::Performance, false));
        assert!(!find(&on_perf, "view.tree").enabled);
        assert!(!find(&on_perf, "view.tree").tooltip.is_empty());
        assert!(find(&on_perf, "view.refresh").enabled);
        assert!(find(&on_perf, "view.speed").enabled);
        let on_procs = build(MENU_VIEW, &s, &ctx(Tab::Processes, false));
        assert!(find(&on_procs, "view.tree").enabled);
    }

    #[test]
    fn wayland_gating() {
        let s = Settings::default();
        let w = build(MENU_OPTIONS, &s, &ctx(Tab::Processes, true));
        assert!(!find(&w, "opt.always_on_top").enabled);
        let x = build(MENU_OPTIONS, &s, &ctx(Tab::Processes, false));
        assert!(find(&x, "opt.always_on_top").enabled);
    }

    #[test]
    fn toggles_and_radios_change_settings_and_check_state() {
        let mut s = Settings::default();
        assert!(s.confirm_destructive);
        let fx = apply("opt.confirm", &mut s);
        assert!(!s.confirm_destructive);
        assert!(fx.contains(&Effect::Save));
        assert!(apply("opt.theme.dark", &mut s).contains(&Effect::ThemeChanged));
        assert_eq!(s.theme, ThemeMode::Dark);
        let menu = build(MENU_OPTIONS, &s, &ctx(Tab::Processes, false));
        let theme = find(&menu, "opt.theme");
        let checked: Vec<_> = theme.children.iter().filter(|c| c.checked).map(|c| c.label.as_str()).collect();
        assert_eq!(checked, ["Dark"]); // radio exclusivity
        assert_eq!(apply("view.speed.paused", &mut s), vec![Effect::Save, Effect::SpeedChanged(UpdateSpeed::Paused)]);
        assert_eq!(s.update_speed, UpdateSpeed::Paused);
        apply("opt.time_scale.linear", &mut s);
        assert_eq!(s.time_scale, TimeScale::Linear);
        apply("opt.graph_window.30s", &mut s);
        assert_eq!(s.graph_window, GraphWindow::S30);
        apply("opt.default_tab.startup", &mut s);
        assert_eq!(s.default_tab, Tab::Startup);
        apply("opt.memory_metric.pss", &mut s);
        assert_eq!(s.memory_metric, MemoryMetric::Pss);
    }

    #[test]
    fn unknown_ids_are_ignored_and_actions_do_not_touch_settings() {
        let mut s = Settings::default();
        assert!(apply("nonsense", &mut s).is_empty());
        assert!(apply("opt.theme.neon", &mut s).is_empty());
        assert_eq!(apply("file.exit", &mut s), vec![Effect::Exit]);
        assert_eq!(apply("view.refresh", &mut s), vec![Effect::RefreshNow]);
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn keyboard_skips_separators_and_disabled_and_wraps() {
        let s = Settings::default();
        let mut st = MenuState::default();
        let items = build(MENU_VIEW, &s, &ctx(Tab::Performance, false));
        let last = items.len() - 1;
        st.open_menu(MENU_VIEW, items);
        // enabled: refresh(0), speed(1) and the last row (extra); everything between is disabled or a separator
        assert_eq!(st.nav(Nav::Down), NavOutcome::None);
        assert_eq!(st.highlight, Some(0));
        st.nav(Nav::Down);
        assert_eq!(st.highlight, Some(1));
        st.nav(Nav::Down);
        assert_eq!(st.highlight, Some(last)); // skipped disabled rows
        st.nav(Nav::Down);
        assert_eq!(st.highlight, Some(0)); // wrapped
        st.nav(Nav::Up);
        assert_eq!(st.highlight, Some(last));
    }

    #[test]
    fn enter_activates_actions_and_opens_submenus() {
        let s = Settings::default();
        let mut st = MenuState::default();
        st.open_menu(MENU_VIEW, build(MENU_VIEW, &s, &ctx(Tab::Processes, false)));
        st.nav(Nav::Down);
        assert_eq!(st.nav(Nav::Enter), NavOutcome::Activate("view.refresh".into()));
        st.nav(Nav::Down); // speed submenu
        assert_eq!(st.nav(Nav::Enter), NavOutcome::None);
        assert!(st.sub_focus);
        assert_eq!(st.sub_items().len(), 4);
        st.nav(Nav::Down);
        let out = st.nav(Nav::Enter);
        assert!(matches!(out, NavOutcome::Activate(ref id) if id.starts_with("view.speed.")));
        assert_eq!(st.nav(Nav::Left), NavOutcome::None);
        assert!(!st.sub_focus);
        assert_eq!(st.nav(Nav::Left), NavOutcome::SwitchMenu(-1));
    }

    #[test]
    fn right_arrow_on_plain_row_switches_menu() {
        let s = Settings::default();
        let mut st = MenuState::default();
        st.open_menu(MENU_FILE, build(MENU_FILE, &s, &ctx(Tab::Processes, false)));
        st.nav(Nav::Down);
        assert_eq!(st.nav(Nav::Right), NavOutcome::SwitchMenu(1));
    }

    #[test]
    fn hover_opens_submenu_only_for_submenu_rows() {
        let s = Settings::default();
        let mut st = MenuState::default();
        st.open_menu(MENU_OPTIONS, build(MENU_OPTIONS, &s, &ctx(Tab::Processes, false)));
        st.hover("opt.theme");
        assert_eq!(st.sub_items().len(), 3);
        st.hover("");
        assert!(st.sub_items().is_empty());
        st.hover("opt.confirm"); // not a submenu
        assert!(st.sub_items().is_empty());
    }

    #[test]
    fn nav_when_closed_is_noop() {
        let mut st = MenuState::default();
        assert_eq!(st.nav(Nav::Down), NavOutcome::None);
        assert_eq!(Nav::from_code(2), Some(Nav::Enter));
        assert_eq!(Nav::from_code(9), None);
    }
}
