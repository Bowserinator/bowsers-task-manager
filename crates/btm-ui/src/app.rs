//! Glue between Slint (`MainWindow`), the store, the collector and the pure logic modules.
use crate::backend::Backend;
use crate::dialogs::CpuChoice;
use crate::ghost::Ghost;
use crate::icons::IconCache;
use crate::listviews::{ServicesView, StartupView};
use crate::menus::{self, Effect, Item, MenuCtx, MenuState, Nav, NavOutcome, MENU_CONTEXT, MENU_OPTIONS};
use crate::perfview::PerfState;
use crate::portsview::PortsView;
use crate::usersview::UsersView;
use crate::platform_window;
use crate::procview::{Col, DispRow, ProcTable};
use crate::screens;
use crate::tabs::TabModel;
use crate::{dialogs_ui, pages};
use crate::{MainWindow, MenuEntry, Theme};
use btm_core::demand::{DetailSection, Demand, Tab};
use btm_core::error::PrivilegeState;
use btm_core::model::DeviceId;
use btm_core::process::ProcKey;
use btm_core::providers::ServiceInfo;
use btm_core::settings::Settings;
use btm_core::snapshot::Snapshot;
use btm_core::traits::{CpuSet, Signal};
use btm_core::window::{self, Debounce, MonitorInfo, WindowMode, WindowState};
use btm_platform::CollectorHandle;
use btm_store::Store;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the open context menu refers to.
#[derive(Clone, Debug, PartialEq)]
pub enum CtxTarget {
    None,
    Process(ProcKey),
    ProcessGroup(Vec<ProcKey>),
    Startup(String),
    Service(String),
    Journal,
    Cron,
    Header(Col),
}

/// An action that failed for lack of rights and is repeated after authenticating.
#[derive(Clone, Debug, PartialEq)]
pub enum RetryAction {
    Signal(Pending),
    Nice { key: ProcKey, nice: i32, io: Option<(i32, u8)> },
    Affinity { key: ProcKey, cpus: CpuSet },
    Service { keys: Vec<String>, action: btm_core::providers::ServiceAction },
}

/// A destructive action waiting for confirmation (also what "Retry as administrator" repeats).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pending {
    pub key: ProcKey,
    pub sig: Signal,
    pub tree: bool,
}

pub struct DetailsState {
    pub key: ProcKey,
    pub section: usize,
    pub search: String,
    /// Rows currently shown (after the search filter), for copying.
    pub shown: Vec<Vec<String>>,
    /// Column titles the current widths were chosen for.
    pub titles: Vec<String>,
    pub col_widths: Vec<f32>,
    pub name: String,
    pub gone: bool,
    /// Last table collected for each section while the process still existed.
    pub last: std::collections::HashMap<usize, LastKnown>,
}

#[derive(Clone)]
pub struct LastKnown {
    pub kind: i32,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub muted: Vec<bool>,
}

pub const DETAIL_SECTIONS: [(DetailSection, &str); 11] = [
    (DetailSection::General, "General"),
    (DetailSection::Environment, "Environment"),
    (DetailSection::OpenFiles, "Open files"),
    (DetailSection::Network, "Network"),
    (DetailSection::Threads, "Threads"),
    (DetailSection::Memory, "Memory"),
    (DetailSection::Limits, "Limits"),
    (DetailSection::Namespaces, "Namespaces"),
    (DetailSection::Cgroup, "Cgroup"),
    (DetailSection::CpuAffinity, "CPU affinity"),
    (DetailSection::FileLocks, "File locks"),
];

/// Slint models owned by the UI thread; their contents are updated in place so scroll position,
/// hover and drags survive refreshes.
pub struct Models {
    pub proc_rows: Rc<VecModel<crate::ProcRow>>,
    pub proc_cols: Rc<VecModel<crate::ColumnInfo>>,
    pub port_rows: Rc<VecModel<crate::ProcRow>>,
    pub port_cols: Rc<VecModel<crate::ColumnInfo>>,
    pub user_rows: Rc<VecModel<crate::ProcRow>>,
    pub user_cols: Rc<VecModel<crate::ColumnInfo>>,
    pub sysinfo: Rc<VecModel<crate::SysLine>>,
    pub sysinfo_logo: Rc<VecModel<crate::LogoSeg>>,
    pub sidebar: Rc<VecModel<crate::SidebarItem>>,
    pub graph_rows: Rc<VecModel<ModelRc<crate::PerfGraph>>>,
    pub tips: Rc<VecModel<SharedString>>,
    pub startup: Rc<VecModel<crate::StartupRow>>,
    pub services: Rc<VecModel<crate::ServiceRow>>,
    pub journal: Rc<VecModel<crate::JournalRow>>,
    pub cron: Rc<VecModel<crate::CronRow>>,
    pub affinity: Rc<VecModel<crate::AffinityCpu>>,
    pub err_rows: Rc<VecModel<crate::ErrRow>>,
    pub det_rows: Rc<VecModel<ModelRc<SharedString>>>,
}

impl Models {
    fn new() -> Models {
        Models {
            proc_rows: Rc::new(VecModel::default()),
            proc_cols: Rc::new(VecModel::default()),
            port_rows: Rc::new(VecModel::default()),
            port_cols: Rc::new(VecModel::default()),
            user_rows: Rc::new(VecModel::default()),
            user_cols: Rc::new(VecModel::default()),
            sysinfo: Rc::new(VecModel::default()),
            sysinfo_logo: Rc::new(VecModel::default()),
            sidebar: Rc::new(VecModel::default()),
            graph_rows: Rc::new(VecModel::default()),
            tips: Rc::new(VecModel::default()),
            startup: Rc::new(VecModel::default()),
            services: Rc::new(VecModel::default()),
            journal: Rc::new(VecModel::default()),
            cron: Rc::new(VecModel::default()),
            affinity: Rc::new(VecModel::default()),
            err_rows: Rc::new(VecModel::default()),
            det_rows: Rc::new(VecModel::default()),
        }
    }
}

pub struct State {
    pub settings: Settings,
    pub store: Store,
    persist_failed: std::cell::Cell<bool>,
    pub tabs: TabModel,
    pub menu: MenuState,
    pub handle: CollectorHandle,
    pub backend: Backend,
    pub mode: WindowMode,
    pub monitors: Vec<MonitorInfo>,
    pub wayland: bool,
    pub privilege: PrivilegeState,
    /// False while the window is minimized: only the cheap history tier keeps collecting.
    pub window_visible: bool,
    debounce: Debounce,
    last_geometry: Option<(i32, i32, i32, i32, bool)>,
    /// Set while the restored geometry is still being applied; nothing is saved until it ends.
    settle: Option<Settle>,
    /// Constant offset between the position that was requested and the one the window reports.
    pos_bias: (i32, i32),

    pub snap: Arc<Snapshot>,
    pub models: Models,
    pub proc: ProcTable,
    pub ghost: Ghost,
    pub icons: IconCache,
    pub prev_rows: Vec<DispRow>,
    pub ports: PortsView,
    pub prev_port_rows: Vec<DispRow>,
    pub users: UsersView,
    pub prev_user_rows: Vec<DispRow>,
    pub perf: PerfState,
    pub graph_models: Vec<Rc<VecModel<crate::PerfGraph>>>,
    pub graph_shape: (Option<DeviceId>, Vec<usize>),
    pub hover: Option<(i32, f32)>,
    pub page_copy: String,
    pub startup: StartupView,
    pub services: ServicesView,
    pub journal: crate::journal::JournalView,
    pub disk: crate::diskview::DiskView,
    pub containers: crate::containerview::ContainerView,
    pub cron: crate::listviews::CronView,
    pub cron_load: crate::cronview::CronLoad,
    pub startup_overrides: HashMap<String, bool>,
    pub service_overrides: HashMap<String, ServiceInfo>,
    pub search_open: bool,
    pub ctx_target: CtxTarget,
    pub pending: Option<Pending>,
    /// A signal for several processes waiting for confirmation.
    pub pending_many: Option<(Vec<ProcKey>, Signal)>,
    pub error_copy: String,
    /// What the open error dialog's "Retry as administrator" button repeats.
    pub retry: Option<RetryAction>,
    /// Repeated as soon as the running authentication succeeds.
    pub after_auth: Option<RetryAction>,
    pub dialog_target: Option<ProcKey>,
    pub dialog_group: Vec<ProcKey>,
    pub affinity: Vec<CpuChoice>,
    pub details: Option<DetailsState>,
    pub prev_det: Vec<Vec<String>>,
    pub logs_text: String,
    pub reveal_nonce: i32,
    pub view_first: usize,
    pub view_count: usize,
    pub cols_dirty: bool,
    /// Developer diagnostics printed to stdout.
    pub debug: bool,
}

impl State {
    pub(crate) fn persist(&self, result: Result<(), btm_store::StoreError>) {
        if let Err(error) = result {
            if !self.persist_failed.replace(true) {
                eprintln!("Could not save preferences: {error}");
            }
        }
    }
}

/// A restored placement that the window manager may not have honoured yet.
struct Settle {
    target: window::Placement,
    ticks_left: u16,
}

/// Largest offset treated as the window manager's own adjustment rather than a user move.
const MAX_POS_BIAS: i32 = 64;
/// Polls (10 ms apart) spent re-applying the restored placement.
const SETTLE_TICKS: u16 = 300;

pub type Shared = Rc<RefCell<State>>;

impl State {
    pub fn new(settings: Settings, store: Store, tabs: TabModel, handle: CollectorHandle, privilege: PrivilegeState, mut backend: Backend) -> State {
        let wayland = screens::is_wayland();
        let mut icons = IconCache::new(backend.icons.take());
        icons.set_prioritize_icon_theme_dirs(settings.prioritize_icon_theme_dirs);
        let mut s = State {
            mode: if settings.compact_mode { WindowMode::Compact } else { WindowMode::Normal },
            settings,
            store,
            persist_failed: std::cell::Cell::new(false),
            tabs,
            menu: MenuState::default(),
            handle,
            backend,
            monitors: screens::detect_monitors(wayland),
            wayland,
            privilege,
            window_visible: true,
            debounce: Debounce::new(Duration::from_millis(500)),
            last_geometry: None,
            settle: None,
            pos_bias: (0, 0),
            snap: Arc::new(Snapshot::empty()),
            models: Models::new(),
            proc: ProcTable::default(),
            ghost: Ghost::default(),
            icons,
            prev_rows: vec![],
            ports: PortsView::default(),
            prev_port_rows: vec![],
            users: UsersView::default(),
            prev_user_rows: vec![],
            perf: PerfState::default(),
            graph_models: vec![],
            graph_shape: (None, vec![]),
            hover: None,
            page_copy: String::new(),
            startup: StartupView::default(),
            services: ServicesView::default(),
            journal: crate::journal::JournalView::default(),
            disk: crate::diskview::DiskView::default(),
            containers: crate::containerview::ContainerView::default(),
            cron: crate::listviews::CronView::default(),
            cron_load: crate::cronview::CronLoad::default(),
            startup_overrides: HashMap::new(),
            service_overrides: HashMap::new(),
            search_open: false,
            ctx_target: CtxTarget::None,
            pending: None,
            pending_many: None,
            error_copy: String::new(),
            retry: None,
            after_auth: None,
            dialog_target: None,
            dialog_group: Vec::new(),
            affinity: vec![],
            details: None,
            prev_det: vec![],
            logs_text: String::new(),
            reveal_nonce: 0,
            view_first: 0,
            view_count: 30,
            cols_dirty: false,
            debug: false,
        };
        pages::restore_saved(&mut s);
        s
    }

    fn menu_ctx(&self) -> MenuCtx {
        MenuCtx { tab: self.tabs.current(), wayland: self.wayland, has_journal: self.backend.journal.is_some() }
    }

    /// Items of a top-level menu, including the column and tab visibility choosers.
    fn menu_items(&self, menu: usize) -> Vec<Item> {
        let mut items = menus::build(menu, &self.settings, &self.menu_ctx());
        if menu == MENU_OPTIONS {
            let columns = self
                .proc
                .columns
                .iter()
                .map(|c| {
                    let item = Item::check(&format!("col.toggle.{}", c.col.id()), c.col.title(), c.visible);
                    if c.col.required() {
                        item.disabled("This column is always shown")
                    } else {
                        item
                    }
                })
                .collect();
            items.push(Item::sub("opt.columns", "Process columns", columns));
            let tabs = Tab::ALL.into_iter().filter(|t| t.can_hide()).map(|t| {
                let item = Item::check(&format!("tab.toggle.{}", t.as_str()), t.label(), self.tabs.tabs().contains(&t));
                if self.tabs.available().contains(&t) {
                    item
                } else {
                    item.disabled("This tab is unavailable on this system.")
                }
            }).collect();
            items.push(Item::sub("opt.tabs", "Show tabs", tabs));
        }
        items
    }

    pub fn demand(&self) -> Demand {
        use btm_core::demand::Tab;
        Demand {
            tab: self.tabs.current(),
            compact: self.mode == WindowMode::Compact,
            columns: self.proc.visible_columns().iter().filter_map(|c| c.col.sort_column()).collect(),
            sort: self.proc.sort,
            row_range: (self.tabs.current() == Tab::Processes || self.mode == WindowMode::Compact).then_some((self.view_first, self.view_first + self.view_count)),
            details: self.details.as_ref().map(|d| (d.key, DETAIL_SECTIONS[d.section.min(DETAIL_SECTIONS.len() - 1)].0)),
            selected_device: self.perf.selected.clone(),
            window_visible: self.window_visible,
            memory_metric: self.settings.memory_metric,
            full_account_name: self.settings.show_full_account_name,
            ..Demand::default()
        }
    }
}

fn to_entry(i: &menus::Item) -> MenuEntry {
    MenuEntry {
        id: i.id.as_str().into(),
        label: i.label.as_str().into(),
        shortcut: i.shortcut.as_str().into(),
        kind: i.kind.code(),
        checked: i.checked,
        enabled: i.enabled,
        tooltip: i.tooltip.as_str().into(),
    }
}

/// The model to show for `items`, or None when `current` already shows exactly that. Replacing an
/// identical model would recreate the rows and drop the pointer's hover and press state.
fn changed_model(current: ModelRc<MenuEntry>, items: &[menus::Item]) -> Option<ModelRc<MenuEntry>> {
    let new: Vec<MenuEntry> = items.iter().map(to_entry).collect();
    let same = current.row_count() == new.len() && new.iter().enumerate().all(|(i, e)| current.row_data(i).as_ref() == Some(e));
    (!same).then(|| ModelRc::new(VecModel::from(new)))
}

fn idx(i: Option<usize>) -> i32 {
    i.map(|v| v as i32).unwrap_or(-1)
}

/// Push the menu state into the window.
pub fn sync_menu(ui: &MainWindow, st: &State) {
    if let Some(m) = changed_model(ui.get_menu_entries(), &st.menu.items) {
        ui.set_menu_entries(m);
    }
    if let Some(m) = changed_model(ui.get_submenu_entries(), st.menu.sub_items()) {
        ui.set_submenu_entries(m);
    }
    ui.set_menu_highlight(idx(st.menu.highlight));
    ui.set_submenu_highlight(if st.menu.sub_focus { idx(st.menu.sub_highlight) } else { -1 });
    ui.set_open_menu(idx(st.menu.open));
}

/// Open a context menu at window position `(x, y)`, kept inside the window.
pub fn open_context(ui: &MainWindow, st: &mut State, items: Vec<Item>, x: f32, y: f32) {
    let size = ui.window().size().to_logical(ui.window().scale_factor());
    let h = menus::panel_height(&items);
    let px = x.min(size.width - 250.0 - 2.0).max(0.0);
    let py = if y + h > size.height { (size.height - h).max(0.0) } else { y };
    ui.set_ctx_x(px);
    ui.set_ctx_y(py);
    st.menu.open_menu(MENU_CONTEXT, items);
    sync_menu(ui, st);
}

fn sync_tabs(ui: &MainWindow, st: &State) {
    let labels: Vec<SharedString> = st.tabs.labels().into_iter().map(SharedString::from).collect();
    ui.set_tab_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_current_tab(st.tabs.current_index() as i32);
    ui.set_current_page(st.tabs.current().index() as i32);
}

fn sync_settings(ui: &MainWindow, st: &State) {
    ui.global::<Theme>().set_mode(st.settings.theme.index());
    ui.set_compact(st.mode == WindowMode::Compact);
    ui.set_elevated(st.privilege.is_elevated());
    ui.set_privilege_text(st.privilege.label().into());
    sync_tabs(ui, st);
}

pub fn show_modal(ui: &MainWindow, title: &str, body: &str) {
    ui.set_modal_title(title.into());
    ui.set_modal_body(body.into());
    ui.set_modal_ok_text("OK".into());
    ui.set_modal_has_cancel(false);
    ui.set_modal_open(true);
}

pub fn show_confirm(ui: &MainWindow, title: &str, body: &str, ok_text: &str) {
    ui.set_modal_title(title.into());
    ui.set_modal_body(body.into());
    ui.set_modal_ok_text(ok_text.into());
    ui.set_modal_has_cancel(true);
    ui.set_modal_open(true);
}

/// Starts the administrator authentication, or explains why it is not offered.
pub fn begin_authentication(ui: &MainWindow, st: &mut State) {
    match st.backend.privilege.state() {
        PrivilegeState::Elevated => show_modal(ui, "Administrator access", "This session already has administrator access."),
        PrivilegeState::Authenticating => {}
        PrivilegeState::Standard | PrivilegeState::Lost => {
            if let Err(e) = st.backend.privilege.authenticate() {
                st.after_auth = None;
                show_modal(ui, "Administrator access", &e.summary);
                return;
            }
            sync_privilege(ui, st);
        }
    }
}

/// Follows the privilege state, which changes on its own while the user answers the prompt.
pub fn sync_privilege(ui: &MainWindow, st: &mut State) {
    let now = st.backend.privilege.state();
    let before = st.privilege;
    if now != before {
        st.privilege = now;
        ui.set_elevated(now.is_elevated());
        ui.set_privilege_text(now.label().into());
        st.handle.refresh_now();
    }
    if let Some(notice) = st.backend.privilege.take_notice() {
        st.after_auth = None;
        show_modal(ui, "Administrator access", &notice);
    } else if now == PrivilegeState::Lost && before != PrivilegeState::Lost {
        st.after_auth = None;
        show_modal(ui, "Administrator access", "The administrator session was lost. Authenticate again to restore full access.");
    }
    if now.is_elevated() {
        if let Some(action) = st.after_auth.take() {
            dialogs_ui::run_retry(ui, st, action);
        }
    }
}

pub fn push_demand(st: &State) {
    st.handle.set_demand(st.demand());
}

// ---- window geometry --------------------------------------------------------------------------

fn capture(ui: &MainWindow, st: &State) -> WindowState {
    let w = ui.window();
    let (size, pos) = (w.size(), w.position());
    let maximized = w.is_maximized();
    let rect = (pos.x, pos.y, size.width as i32, size.height as i32);
    let monitor = window::monitor_for_rect(rect, &st.monitors).cloned();
    WindowState {
        mode: st.mode,
        x: if st.wayland { None } else { Some(pos.x - st.pos_bias.0) },
        y: if st.wayland { None } else { Some(pos.y - st.pos_bias.1) },
        w: size.width as i32,
        h: size.height as i32,
        maximized,
        monitor,
        saved_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
    }
}

/// Save the geometry for the current mode. A maximized window keeps its last un-maximized size.
pub fn save_window(ui: &MainWindow, st: &mut State) {
    if st.settle.is_some() {
        return;
    }
    let mut cur = capture(ui, st);
    if cur.maximized {
        if let Some(prev) = st.store.load_window_state(st.mode) {
            cur.w = prev.w;
            cur.h = prev.h;
            cur.x = prev.x;
            cur.y = prev.y;
        }
    }
    st.persist(st.store.save_window_state(&cur));
}

/// Size goes in before the first show; position after it (some backends drop an early position).
fn placement(st: &State, mode: WindowMode) -> window::Placement {
    let saved = st.store.load_window_state(mode);
    window::restore(saved.as_ref(), mode, &st.monitors, !st.wayland)
}

/// Makes the window's preferred size the restored size, so it is created at that size.
pub fn set_initial_size(ui: &MainWindow, p: &window::Placement) {
    let scale = ui.window().scale_factor().max(0.1);
    ui.set_initial_width(p.w.max(1) as f32 / scale);
    ui.set_initial_height(p.h.max(1) as f32 / scale);
}

pub fn apply_size(ui: &MainWindow, p: &window::Placement) {
    ui.window().set_size(slint::PhysicalSize::new(p.w.max(1) as u32, p.h.max(1) as u32));
}

pub fn apply_position(ui: &MainWindow, p: &window::Placement) {
    if let (Some(x), Some(y)) = (p.x, p.y) {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    if p.maximized {
        ui.window().set_maximized(true);
    }
}

pub fn initial_placement(st: &State) -> window::Placement {
    placement(st, st.mode)
}

/// Keep applying `target` until the window has taken it, without saving the in-between states.
pub fn begin_settle(st: &mut State, target: window::Placement) {
    st.settle = Some(Settle { target, ticks_left: SETTLE_TICKS });
}

fn settle_step(ui: &MainWindow, st: &mut State) {
    let Some(mut s) = st.settle.take() else { return };
    let w = ui.window();
    let (size, pos) = (w.size(), w.position());
    let near = |a: i32, b: i32, tol: i32| (a - b).abs() <= tol;
    let target_pos = s.target.x.zip(s.target.y);
    let reached = if s.target.maximized {
        w.is_maximized()
    } else {
        let size_ok = near(size.width as i32, s.target.w, 2) && near(size.height as i32, s.target.h, 2);
        let pos_ok = target_pos.is_none_or(|(x, y)| near(pos.x, x, MAX_POS_BIAS) && near(pos.y, y, MAX_POS_BIAS));
        size_ok && pos_ok
    };
    if reached || s.ticks_left == 0 {
        st.pos_bias = match target_pos {
            Some((x, y)) if !s.target.maximized && near(pos.x, x, MAX_POS_BIAS) && near(pos.y, y, MAX_POS_BIAS) => (pos.x - x, pos.y - y),
            _ => (0, 0),
        };
        st.last_geometry = None;
        return;
    }
    s.ticks_left -= 1;
    apply_size(ui, &s.target);
    apply_position(ui, &s.target);
    st.settle = Some(s);
}

fn switch_mode(ui: &MainWindow, st: &mut State) {
    save_window(ui, st);
    st.mode = if st.mode == WindowMode::Compact { WindowMode::Normal } else { WindowMode::Compact };
    st.settings.compact_mode = st.mode == WindowMode::Compact;
    st.persist(st.store.save_settings(&st.settings));
    st.menu.close();
    let p = placement(st, st.mode);
    // Size first, then flip the layout, so the content never renders in the wrong size.
    ui.window().set_maximized(false);
    apply_size(ui, &p);
    ui.set_compact(st.mode == WindowMode::Compact);
    pages::sync_search(ui, st);
    sync_menu(ui, st);
    apply_position(ui, &p);
    push_demand(st);
    crate::diskview::visible(ui, st);
    pages::refresh_all(ui, st);
    st.last_geometry = None;
}

// ---- wiring -----------------------------------------------------------------------------------

fn refresh_now(ui: &MainWindow, st: &mut State) {
    if crate::journal::visible(st) {
        crate::journal::refresh(ui, st, true);
    } else if crate::cronview::visible(st) {
        crate::cronview::refresh(ui, st, true);
    } else {
        st.handle.refresh_now();
    }
}

fn handle_effects(ui: &MainWindow, st: &mut State, fx: Vec<Effect>) {
    for e in fx {
        match e {
            Effect::Save => {
                st.persist(st.store.save_settings(&st.settings));
            }
            Effect::ThemeChanged => ui.global::<Theme>().set_mode(st.settings.theme.index()),
            Effect::IconPriorityChanged => {
                st.icons.set_prioritize_icon_theme_dirs(st.settings.prioritize_icon_theme_dirs);
                pages::refresh_all(ui, st);
            }
            Effect::SpeedChanged(s) => st.handle.set_speed(s),
            Effect::AlwaysOnTop(on) => {
                platform_window::set_always_on_top(ui, on);
            }
            Effect::Authenticate => begin_authentication(ui, st),
            Effect::Exit => {
                shutdown_save(ui, st);
                let _ = slint::quit_event_loop();
            }
            Effect::RefreshNow => refresh_now(ui, st),
            Effect::ExpandAll | Effect::CollapseAll => {
                let expand = e == Effect::ExpandAll;
                if st.tabs.current() == btm_core::demand::Tab::Ports {
                    st.ports.set_all_expanded(expand);
                } else if st.tabs.current() == btm_core::demand::Tab::Users {
                    if expand {
                        st.users.expand_everything();
                    } else {
                        st.users.collapse_everything();
                    }
                } else {
                    if expand {
                        st.proc.expand_all();
                    } else {
                        st.proc.collapse_all();
                    }
                    pages::save_expanded(st);
                }
            }
            Effect::ProcessViewChanged => {
                push_demand(st);
                st.handle.refresh_now();
            }
            Effect::DefaultTabChanged => {}
        }
    }
    pages::refresh_all(ui, st);
}

/// Persist everything that is saved on exit.
pub fn shutdown_save(ui: &MainWindow, st: &mut State) {
    crate::diskview::shutdown(st);
    st.settings.last_tab = Some(st.tabs.current());
    st.persist(st.store.save_settings(&st.settings));
    pages::flush_columns(st);
    save_window(ui, st);
}

pub fn wire(ui: &MainWindow, state: &Shared) -> Vec<Timer> {
    {
        let st = state.borrow();
        ui.set_proc_rows(ModelRc::from(st.models.proc_rows.clone()));
        ui.set_proc_columns(ModelRc::from(st.models.proc_cols.clone()));
        ui.set_ports_rows(ModelRc::from(st.models.port_rows.clone()));
        ui.set_ports_columns(ModelRc::from(st.models.port_cols.clone()));
        ui.set_users_rows(ModelRc::from(st.models.user_rows.clone()));
        ui.set_users_columns(ModelRc::from(st.models.user_cols.clone()));
        ui.set_sysinfo_lines(ModelRc::from(st.models.sysinfo.clone()));
        ui.set_sysinfo_logo(ModelRc::from(st.models.sysinfo_logo.clone()));
        ui.set_perf_sidebar(ModelRc::from(st.models.sidebar.clone()));
        if let Some(w) = st.settings.perf_sidebar_width {
            ui.set_perf_sidebar_width(w as f32);
        }
        ui.set_perf_graph_rows(ModelRc::from(st.models.graph_rows.clone()));
        ui.set_perf_tips(ModelRc::from(st.models.tips.clone()));
        ui.set_startup_rows(ModelRc::from(st.models.startup.clone()));
        ui.set_services_rows(ModelRc::from(st.models.services.clone()));
        ui.set_journal_rows(ModelRc::from(st.models.journal.clone()));
        ui.set_cron_rows(ModelRc::from(st.models.cron.clone()));
        ui.set_journal_levels(pages::vec_model(btm_core::journal::JournalFilter::LEVELS.map(SharedString::from).to_vec()));
        ui.set_journal_ranges(pages::vec_model(btm_core::journal::JournalFilter::HOURS.map(|h| format!("{h}h").into()).to_vec()));
        ui.set_affinity_cpus(ModelRc::from(st.models.affinity.clone()));
        ui.set_err_rows(ModelRc::from(st.models.err_rows.clone()));
        ui.set_det_rows(ModelRc::from(st.models.det_rows.clone()));
        sync_settings(ui, &st);
    }

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_menu_open_request(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let i = i as usize;
        if st.menu.open == Some(i) {
            st.menu.close();
        } else {
            let items = st.menu_items(i);
            st.menu.open_menu(i, items);
        }
        sync_menu(&ui, &st);
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_menu_close(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.menu.close();
        sync_menu(&ui, &st);
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_submenu_hover(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.menu.hover(id.as_str());
        sync_menu(&ui, &st);
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_menu_activate(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        activate(&ui, &mut st, id.as_str());
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_menu_nav(move |code| {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let Some(key) = Nav::from_code(code) else { return };
        match st.menu.nav(key) {
            NavOutcome::None => {}
            NavOutcome::Activate(id) => {
                activate(&ui, &mut st, &id);
                return;
            }
            NavOutcome::SwitchMenu(d) => {
                // Context menus have no neighbours to switch to.
                if let Some(cur) = st.menu.open.filter(|c| *c != MENU_CONTEXT) {
                    let next = (cur as i32 + d).rem_euclid(3) as usize;
                    let items = st.menu_items(next);
                    st.menu.open_menu(next, items);
                }
            }
        }
        sync_menu(&ui, &st);
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_tab_selected(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        if st.tabs.select_index(i.max(0) as usize) {
            after_tab_change(&ui, &mut st);
        }
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_tab_number_key(move |text| {
        let Some(ui) = weak.upgrade() else { return false };
        let mut st = s.borrow_mut();
        let Some(i) = TabModel::index_for_key(text.as_str()).filter(|i| *i < st.tabs.tabs().len()) else { return false };
        if st.tabs.select_index(i) {
            after_tab_change(&ui, &mut st);
        }
        true
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_tab_cycle(move |d| {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        if st.tabs.cycle(d) {
            after_tab_change(&ui, &mut st);
        }
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_toggle_compact(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        switch_mode(&ui, &mut st);
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_refresh_now(move || {
        if let Some(ui) = weak.upgrade() {
            refresh_now(&ui, &mut s.borrow_mut());
        }
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_journal_filter_selected(move |priority, range| {
        if let Some(ui) = weak.upgrade() {
            crate::journal::set_filter(&ui, &mut s.borrow_mut(), priority, range);
            ui.invoke_refocus();
        }
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_snapshot_ready(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_updates_paused() {
            return;
        }
        show_latest_snapshot(&ui, &mut s.borrow_mut());
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_updates_resumed(move || {
        if let Some(ui) = weak.upgrade() {
            let mut st = s.borrow_mut();
            show_latest_snapshot(&ui, &mut st);
            crate::containerview::refresh_if_changed(&ui, &mut st);
        }
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_modal_result(move |ok| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_modal_open(false);
        crate::containerview::confirmed(&ui, &mut s.borrow_mut(), ok);
        let (pending, many) = {
            let mut st = s.borrow_mut();
            (st.pending.take(), st.pending_many.take())
        };
        if ok {
            if let Some(p) = pending {
                dialogs_ui::perform_signal(&ui, &mut s.borrow_mut(), p);
            }
            if let Some((keys, sig)) = many {
                dialogs_ui::perform_signals(&ui, &mut s.borrow_mut(), keys, sig);
            }
        }
        ui.invoke_refocus();
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    ui.on_shield_clicked(move || {
        if let Some(ui) = weak.upgrade() {
            begin_authentication(&ui, &mut s.borrow_mut());
        }
    });

    pages::wire(ui, state);
    dialogs_ui::wire(ui, state);
    crate::diskview::wire(ui, state);
    crate::containerview::wire(ui, state);
    crate::diskview::visible(ui, &mut state.borrow_mut());

    // Save on close.
    let (weak, s) = (ui.as_weak(), state.clone());
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            shutdown_save(&ui, &mut s.borrow_mut());
        }
        slint::CloseRequestResponse::HideWindow
    });

    // Geometry poll: Slint has no move/resize callback, so poll and debounce
    let (weak, s) = (ui.as_weak(), state.clone());
    let geometry_timer = Timer::default();
    geometry_timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let visible = !ui.window().is_minimized();
        if visible != st.window_visible {
            st.window_visible = visible;
            crate::diskview::visible(&ui, &mut st);
            push_demand(&st);
            if visible {
                st.handle.refresh_now();
            }
        }
        if st.settle.is_some() {
            return;
        }
        let now = capture(&ui, &st);
        let key = (now.x.unwrap_or(0), now.y.unwrap_or(0), now.w, now.h, now.maximized);
        if st.last_geometry != Some(key) {
            if st.last_geometry.is_some() {
                st.debounce.poke(Instant::now());
            }
            st.last_geometry = Some(key);
        }
        if st.debounce.due(Instant::now()) {
            save_window(&ui, &mut st);
        }
        pages::flush_columns(&mut st);
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    let settle_timer = Timer::default();
    settle_timer.start(TimerMode::Repeated, Duration::from_millis(10), move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        if st.settle.is_some() {
            settle_step(&ui, &mut st);
        }
    });

    let (weak, s) = (ui.as_weak(), state.clone());
    let privilege_timer = Timer::default();
    privilege_timer.start(TimerMode::Repeated, Duration::from_millis(400), move || {
        if let Some(ui) = weak.upgrade() {
            let mut st = s.borrow_mut();
            sync_privilege(&ui, &mut st);
            let storage = if st.persist_failed.get() {
                "Some preferences could not be saved"
            } else if st.store.health() == btm_store::StoreHealth::InMemoryFallback {
                "Preferences are stored for this session only"
            } else {
                ""
            };
            ui.set_storage_status(storage.into());
            crate::journal::refresh(&ui, &mut st, false);
            crate::cronview::refresh(&ui, &mut st, false);
            if !ui.get_updates_paused() {
                crate::containerview::refresh_if_changed(&ui, &mut st);
            }
        }
    });

    vec![geometry_timer, settle_timer, privilege_timer]
}

fn activate(ui: &MainWindow, st: &mut State, id: &str) {
    // Visibility toggles leave the menu open for repeated changes.
    if id.starts_with("col.toggle.") || id.starts_with("tab.toggle.") {
        if id.starts_with("col.toggle.") {
            dialogs_ui::context_action(ui, st, id);
        } else {
            let Some(tab) = id.strip_prefix("tab.toggle.").and_then(Tab::parse)
                .filter(|t| t.can_hide() && st.tabs.available().contains(t)) else { return };
            if st.tabs.tabs().contains(&tab) {
                st.settings.hidden_tabs.push(tab);
            } else {
                st.settings.hidden_tabs.retain(|t| *t != tab);
            }
            if st.tabs.apply_visibility(&st.settings.hidden_tabs) {
                refresh_tab(ui, st);
            } else {
                sync_tabs(ui, st);
                st.persist(st.store.save_settings(&st.settings));
            }
        }
        st.menu.toggle_checked(id);
        sync_menu(ui, st);
        return;
    }
    if dialogs_ui::is_context_action(id) {
        st.menu.close();
        sync_menu(ui, st);
        dialogs_ui::context_action(ui, st, id);
        return;
    }
    let fx = menus::apply(id, &mut st.settings);
    st.menu.close();
    sync_menu(ui, st);
    handle_effects(ui, st, fx);
}

fn after_tab_change(ui: &MainWindow, st: &mut State) {
    st.menu.close();
    sync_menu(ui, st);
    refresh_tab(ui, st);
}

fn refresh_tab(ui: &MainWindow, st: &mut State) {
    sync_tabs(ui, st);
    crate::diskview::visible(ui, st);
    st.settings.last_tab = Some(st.tabs.current());
    st.persist(st.store.save_settings(&st.settings));
    push_demand(st);
    if st.tabs.current() == btm_core::demand::Tab::Ports {
        st.handle.refresh_now();
    }
    pages::sync_search(ui, st);
    pages::refresh_all(ui, st);
}

/// Switch to `tab` if it is visible.
pub fn select_tab(ui: &MainWindow, st: &mut State, tab: btm_core::demand::Tab) {
    if let Some(i) = st.tabs.tabs().iter().position(|t| *t == tab) {
        if st.tabs.select_index(i) {
            after_tab_change(ui, st);
        }
    }
}

/// Replaces the shown data with the newest collected snapshot.
fn show_latest_snapshot(ui: &MainWindow, st: &mut State) {
    let latest = st.handle.latest();
    if !std::sync::Arc::ptr_eq(&latest.services, &st.snap.services) {
        st.service_overrides.clear();
    }
    if !std::sync::Arc::ptr_eq(&latest.startup, &st.snap.startup) {
        st.startup_overrides.clear();
    }
    st.snap = latest;
    pages::refresh_all(ui, st);
}

/// Forward collector snapshots to the UI thread: the bridge only wakes the window, which then
/// reads the newest snapshot itself.
pub fn start_snapshot_bridge(ui: &MainWindow, handle: &CollectorHandle) {
    let wake = handle.wake();
    let weak = ui.as_weak();
    std::thread::Builder::new()
        .name("btm-ui-bridge".into())
        .spawn(move || {
            while wake.recv().is_ok() {
                if weak.upgrade_in_event_loop(|w| w.invoke_snapshot_ready()).is_err() {
                    break;
                }
            }
        })
        .expect("spawn ui bridge");
}
