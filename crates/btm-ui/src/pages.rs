//! Tab pages: refreshing the Slint models from snapshots and wiring page callbacks.
use crate::app::{open_context, push_demand, CtxTarget, Shared, State};
use crate::dialogs::COMMON_SIGNALS;
use crate::dialogs_ui;
use crate::listviews::{service_key, startup_key, ServiceLine, StartupLine, CRON_VIEW, SERVICES_VIEW, STARTUP_VIEW};
use crate::menus::Item;
use crate::selection::{Selection, Vis};
use crate::portsview::{is_port_row, key_pid, PORTS_VIEW};
use crate::perfview::{build_page, build_sidebar, copy_text, mini_ticks_for, ticks_for, CpuMode, PerfCfg};
use crate::procview::{parse_key, Col, DispRow, HeadInfo, NavKey, NavOutcome, ViewOpts, VIEW_NAME};
use crate::usersview::UserOpts;
use crate::sysview;
use crate::{AppIconData, ColumnInfo, LogoSeg, MainWindow, PlotMetrics, ProcRow, ServiceRow, StartupRow, SysLine};
use btm_core::demand::Tab;
use btm_core::error::Allowed;
use btm_core::process::{ProcKey, ProcessRow};
use btm_core::providers::{ServiceInfo, StartupEntry};
use btm_core::tree::{SortColumn, SortDir, SortSpec};
use btm_core::window::WindowMode;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::HashMap;
use std::iter::once;
use std::rc::Rc;
use std::time::{Duration, Instant};

macro_rules! on {
    ($ui:expr, $state:expr, $reg:ident, |$w:ident, $st:ident $(, $arg:ident)*| $body:block) => {{
        let (weak, s) = ($ui.as_weak(), $state.clone());
        $ui.$reg(move |$($arg),*| {
            let Some($w) = weak.upgrade() else { return };
            let mut $st = s.borrow_mut();
            $body
        });
    }};
}

pub(crate) use on;

fn ss(s: &str) -> SharedString {
    SharedString::from(s)
}

pub(crate) fn vec_model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Make `m` equal to `new`, touching only rows that differ.
pub(crate) fn sync_model<T: Clone + PartialEq + 'static>(m: &VecModel<T>, new: Vec<T>) {
    let old = m.row_count();
    for (i, item) in new.iter().enumerate() {
        if i < old {
            if m.row_data(i).as_ref() != Some(item) {
                m.set_row_data(i, item.clone());
            }
        } else {
            m.push(item.clone());
        }
    }
    while m.row_count() > new.len() {
        m.remove(m.row_count() - 1);
    }
}

fn is_processes_view(st: &State) -> bool {
    st.mode == WindowMode::Compact || st.tabs.current() == Tab::Processes
}

pub fn is_ports_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Ports
}

pub fn is_users_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Users
}

fn is_startup_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Startup
}

fn is_services_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Services
}

fn supports_search(st: &State) -> bool {
    is_processes_view(st) || is_users_view(st) || is_ports_view(st) || is_list_view(st) || crate::journal::is_view(st) || crate::containerview::is_view(st)
}

/// Search text of the tab being shown. Processes, Users and Ports filter by the same text.
fn filter_mut(st: &mut State) -> &mut String {
    if is_startup_view(st) {
        &mut st.startup.filter
    } else if is_services_view(st) {
        &mut st.services.filter
    } else if crate::cronview::is_view(st) {
        &mut st.cron.filter
    } else if crate::journal::is_view(st) {
        &mut st.journal.search
    } else if crate::containerview::is_view(st) {
        &mut st.containers.search
    } else {
        &mut st.proc.filter
    }
}

/// Whether the search bar is open for the tab being shown.
fn search_open_mut(st: &mut State) -> &mut bool {
    if is_startup_view(st) {
        &mut st.startup.search_open
    } else if is_services_view(st) {
        &mut st.services.search_open
    } else if crate::cronview::is_view(st) {
        &mut st.cron.search_open
    } else if crate::journal::is_view(st) {
        &mut st.journal.search_open
    } else if crate::containerview::is_view(st) {
        &mut st.containers.search_open
    } else {
        &mut st.search_open
    }
}

fn is_list_view(st: &State) -> bool {
    is_startup_view(st) || is_services_view(st) || crate::cronview::is_view(st)
}

/// Selection of the Startup, Services or Crontab list being shown.
fn list_selection(st: &mut State) -> &mut Selection<String> {
    if is_startup_view(st) {
        &mut st.startup
    } else if crate::cronview::is_view(st) {
        &mut st.cron
    } else {
        &mut st.services
    }
}

/// Tells a list's selection which rows are shown, in order.
pub(crate) fn set_list_rows<'a>(sel: &mut Selection<String>, keys: impl Iterator<Item = &'a String>) {
    sel.set_rows(keys.map(|k| Vis { key: Some(k.clone()), group: None, hidden: Vec::new(), depth: 0, has_children: false, expanded: false }).collect());
}

/// Shows the search bar the way the tab being shown has it.
pub fn sync_search(ui: &MainWindow, st: &mut State) {
    let open = supports_search(st) && *search_open_mut(st);
    let text = if open { filter_mut(st).clone() } else { String::new() };
    ui.set_search_open(open);
    ui.set_search_text(ss(&text));
    if !open {
        ui.invoke_refocus();
    }
}

/// Processes holding the selected rows of the Ports table, each once.
pub fn selected_port_keys(st: &State) -> Vec<ProcKey> {
    let mut keys: Vec<ProcKey> = Vec::new();
    for row_key in st.ports.selected_keys() {
        let Some(pid) = key_pid(&row_key) else { continue };
        if let Some(r) = st.snap.processes.rows.iter().find(|r| r.key.pid == pid) {
            if !keys.contains(&r.key) {
                keys.push(r.key);
            }
        }
    }
    keys
}

/// Redraws the table of the tab being shown.
fn refresh_table(ui: &MainWindow, st: &mut State) {
    if is_startup_view(st) {
        refresh_startup(ui, st);
    } else if is_services_view(st) {
        refresh_services(ui, st);
    } else if crate::cronview::is_view(st) {
        crate::cronview::render(ui, st);
    } else if is_ports_view(st) {
        refresh_ports(ui, st);
    } else if is_users_view(st) {
        refresh_users(ui, st);
    } else if crate::journal::is_view(st) {
        crate::journal::apply_search(ui, st);
    } else if crate::containerview::is_view(st) {
        crate::containerview::refresh(ui, st);
    } else {
        refresh_processes(ui, st);
    }
}

// ---- saved state -----------------------------------------------------------------------------------

pub fn restore_saved(st: &mut State) {
    st.proc.load_prefs(&st.store.load_columns(VIEW_NAME));
    if let Some((c, d)) = st.store.load_sort(VIEW_NAME) {
        if let (Some(column), Some(dir)) = (SortColumn::parse(&c), SortDir::parse(&d)) {
            st.proc.sort = SortSpec { column, dir };
        }
    }
    st.proc.load_persisted(st.store.load_expanded(VIEW_NAME));
    st.startup.cols.load(&st.store.load_columns(STARTUP_VIEW));
    st.ports.widths.load(&st.store.load_columns(PORTS_VIEW));
    st.services.cols.load(&st.store.load_columns(SERVICES_VIEW));
    st.cron.cols.load(&st.store.load_columns(CRON_VIEW));
    st.perf.selected = st.settings.last_perf_device.clone().map(btm_core::model::DeviceId::new);
    st.perf.cpu_mode = CpuMode::parse(&st.store.get_raw("perf.cpu_mode").unwrap_or_default());
    st.perf.show_kernel = st.store.get_raw("perf.kernel").as_deref() == Some("1");
}

/// Whether a plain click on this process row should also fold or unfold its children.
fn click_expands(st: &State, key: ProcKey, ctrl: bool, shift: bool) -> bool {
    st.settings.single_click_expand
        && st.settings.tree_mode
        && !ctrl
        && !shift
        && st.snap.processes.rows.iter().any(|r| r.ppid == key.pid)
}

pub fn save_expanded(st: &State) {
    st.persist(st.store.save_expanded(VIEW_NAME, &st.proc.persist_keys(&st.snap.processes.rows)));
}

/// Column changes arrive in bursts (dragging), so they are written by the periodic timer.
pub fn flush_columns(st: &mut State) {
    if st.cols_dirty {
        st.cols_dirty = false;
        st.persist(st.store.save_columns(VIEW_NAME, &st.proc.to_prefs()));
        st.persist(st.store.save_columns(STARTUP_VIEW, &st.startup.cols.to_prefs()));
        st.persist(st.store.save_columns(PORTS_VIEW, &st.ports.widths.to_prefs()));
        st.persist(st.store.save_columns(SERVICES_VIEW, &st.services.cols.to_prefs()));
        st.persist(st.store.save_columns(CRON_VIEW, &st.cron.cols.to_prefs()));
    }
}

fn save_sort(st: &State) {
    st.persist(st.store.save_sort(VIEW_NAME, st.proc.sort.column.as_str(), st.proc.sort.dir.as_str()));
}

// ---- refreshing ------------------------------------------------------------------------------------

pub fn refresh_all(ui: &MainWindow, st: &mut State) {
    if is_processes_view(st) {
        refresh_processes(ui, st);
    } else {
        match st.tabs.current() {
            Tab::Performance => refresh_perf(ui, st),
            Tab::Startup => refresh_startup(ui, st),
            Tab::Services => refresh_services(ui, st),
            Tab::Users => refresh_users(ui, st),
            Tab::Ports => refresh_ports(ui, st),
            Tab::DiskScanner => {},
            Tab::Containers => crate::containerview::refresh(ui, st),
            Tab::Sysinfo => refresh_sysinfo(ui, st),
            Tab::Systemd => crate::journal::refresh(ui, st, false),
            Tab::Crontab => {
                crate::cronview::refresh(ui, st, false);
                crate::cronview::render(ui, st);
            }
            Tab::Processes => {}
        }
    }
    refresh_action(ui, st);
    dialogs_ui::refresh_details(ui, st);
}

fn view_opts(st: &State) -> ViewOpts {
    ViewOpts {
        group_by_type: st.settings.group_by_type,
        tree: st.settings.tree_mode,
        show_kernel: st.settings.show_kernel_threads,
        include_children: st.settings.include_child_stats,
        compact: st.mode == WindowMode::Compact,
    }
}

fn to_proc_row(r: &DispRow, icon: AppIconData) -> ProcRow {
    ProcRow {
        kind: r.kind,
        key: ss(&r.key),
        depth: r.depth,
        has_children: r.has_children,
        expanded: r.expanded,
        selected: r.selected,
        name: ss(&r.name),
        icon,
        cells: vec_model(r.cells.iter().map(|c| ss(c)).collect()),
        bands: vec_model(r.bands.clone()),
    }
}

fn to_col_info(h: &HeadInfo) -> ColumnInfo {
    ColumnInfo { id: ss(h.id), title: ss(h.title), aggregate: ss(&h.aggregate), width: h.width, right: h.right, sort: h.sort, is_name: h.is_name, stretch: h.stretch, sortable: h.sortable }
}

/// Shows `heads` as the table's columns; returns the width they take together.
fn sync_heads(m: &VecModel<ColumnInfo>, mut heads: Vec<HeadInfo>) -> f32 {
    // The last column takes the leftover width, so its text starts at the left edge whatever it holds.
    if let Some(h) = heads.last_mut() {
        h.right = false;
    }
    sync_model(m, heads.iter().map(to_col_info).collect());
    heads.iter().map(|h| h.width).sum()
}

/// Makes `m` show `rows`, replacing only the rows that differ from the previous `prev`.
fn sync_proc_rows(m: &VecModel<ProcRow>, prev: &[DispRow], rows: &[DispRow], processes: &[ProcessRow], icons: &mut crate::icons::IconCache) {
    let by_key: HashMap<_, _> = processes.iter().map(|p| (p.key, p)).collect();
    for (i, r) in rows.iter().enumerate() {
        if prev.get(i) != Some(r) {
            let owner = r.icon_owner.and_then(|key| by_key.get(&key).copied());
            let row = to_proc_row(r, icons.for_process(owner, &r.icon, r.icon_tint));
            if i < m.row_count() {
                m.set_row_data(i, row);
            } else {
                m.push(row);
            }
        }
    }
    while m.row_count() > rows.len() {
        m.remove(m.row_count() - 1);
    }
}

pub fn refresh_processes(ui: &MainWindow, st: &mut State) {
    let o = view_opts(st);
    let snap = st.snap.clone();
    let procs = st.ghost.apply(&mut st.proc.selected, &snap.processes, Instant::now());
    st.proc.prune_selection(&procs.rows);
    let rows = st.proc.build(&procs, &o);
    let heads = if o.compact { crate::procview::compact_headers(&st.proc, &procs) } else { st.proc.headers(&procs) };
    ui.set_proc_columns_width(sync_heads(&st.models.proc_cols, heads));
    sync_proc_rows(&st.models.proc_rows, &st.prev_rows, &rows, &procs.rows, &mut st.icons);
    st.prev_rows = rows;
    let count = if st.proc.query().is_some() { st.proc.match_count(&procs.rows) } else { 0 };
    show_match_count(ui, &st.proc.filter, count);
}

/// Tells how many processes match the search text; nothing while there is none.
pub(crate) fn show_match_count(ui: &MainWindow, filter: &str, count: usize) {
    let status = match (filter.trim().is_empty(), count) {
        (true, _) => String::new(),
        (false, 0) => "No matches".to_string(),
        (false, 1) => "1 match".to_string(),
        (false, n) => format!("{n} matches"),
    };
    ui.set_search_status(ss(&status));
}

pub fn refresh_ports(ui: &MainWindow, st: &mut State) {
    let snap = st.snap.clone();
    ui.set_ports_columns_width(sync_heads(&st.models.port_cols, st.ports.headers(&st.proc, &snap.processes)));
    let rows = st.ports.rows(&snap.ports, &st.proc, &snap.processes);
    sync_proc_rows(&st.models.port_rows, &st.prev_port_rows, &rows, &snap.processes.rows, &mut st.icons);
    st.prev_port_rows = rows;
    let count = st.ports.shown_keys().count();
    show_match_count(ui, &st.proc.filter, count);
}

pub fn refresh_users(ui: &MainWindow, st: &mut State) {
    let snap = st.snap.clone();
    let o = UserOpts { tree: st.settings.tree_mode, show_kernel: st.settings.show_kernel_threads, include_children: st.settings.include_child_stats };
    st.users.prune_selection(&snap.processes.rows);
    ui.set_users_columns_width(sync_heads(&st.models.user_cols, st.users.headers(&st.proc, &snap.processes)));
    let rows = st.users.rows(&st.proc, &snap.processes, &o);
    sync_proc_rows(&st.models.user_rows, &st.prev_user_rows, &rows, &snap.processes.rows, &mut st.icons);
    st.prev_user_rows = rows;
    let count = st.proc.count_matching(st.users.shown_keys(), &snap.processes.rows);
    show_match_count(ui, &st.proc.filter, count);
}

pub fn refresh_sysinfo(ui: &MainWindow, st: &mut State) {
    let info = st.backend.sysinfo.as_ref().map(|p| p.read()).unwrap_or_default();
    let title = sysview::title(&info);
    let mut lines: Vec<_> = sysview::lines(&info, &st.snap).into_iter().map(|(label, value)| SysLine { label: ss(&label), value: ss(&value) }).collect();
    if let Some(reason) = &st.backend.service_unavailable {
        lines.push(SysLine { label: ss("Service manager"), value: ss(&format!("None ({reason})")) });
    }
    sync_model(&st.models.sysinfo, lines);
    let logo = sysview::logo(&info.names);
    let (cols, rows) = sysview::logo_size(&logo);
    ui.set_sysinfo_logo_cols(cols as i32);
    ui.set_sysinfo_logo_rows(rows as i32);
    let segments = logo.into_iter().map(|s| LogoSeg {
        text: ss(&s.text),
        row: s.row as i32,
        col: s.col as i32,
        color: s.color.map(|(r, g, b)| slint::Color::from_rgb_u8(r, g, b)).unwrap_or_default(),
        themed: s.color.is_none(),
    });
    sync_model(&st.models.sysinfo_logo, segments.collect());
    ui.set_sysinfo_title(ss(&title));
}

pub fn reveal_selection(ui: &MainWindow, st: &mut State) {
    if crate::journal::is_view(st) {
        return;
    }
    let (ports, users) = (is_ports_view(st), is_users_view(st));
    if is_list_view(st) {
        let Some(i) = list_selection(st).selected_index() else { return };
        st.reveal_nonce += 1;
        if is_startup_view(st) {
            ui.set_startup_reveal_row(i as i32);
            ui.set_startup_reveal_nonce(st.reveal_nonce);
        } else if crate::cronview::is_view(st) {
            ui.set_cron_reveal_row(i as i32);
            ui.set_cron_reveal_nonce(st.reveal_nonce);
        } else {
            ui.set_services_reveal_row(i as i32);
            ui.set_services_reveal_nonce(st.reveal_nonce);
        }
        return;
    }
    let index = if ports {
        st.ports.selected_index()
    } else if users {
        st.users.selected_index()
    } else {
        st.proc.selected_index()
    };
    if let Some(i) = index {
        st.reveal_nonce += 1;
        if ports {
            ui.set_ports_reveal_row(i as i32);
            ui.set_ports_reveal_nonce(st.reveal_nonce);
        } else if users {
            ui.set_users_reveal_row(i as i32);
            ui.set_users_reveal_nonce(st.reveal_nonce);
        } else {
            ui.set_reveal_row(i as i32);
            ui.set_reveal_nonce(st.reveal_nonce);
        }
    }
}

pub fn selected_row(st: &State) -> Option<ProcessRow> {
    let k = st.proc.selected?;
    st.snap.processes.rows.iter().find(|r| r.key == k).cloned()
}

/// Every selected process (just the focused one when the selection is not visible).
pub fn selected_rows(st: &State) -> Vec<ProcessRow> {
    let mut keys = st.proc.selected_keys();
    if keys.is_empty() {
        keys.extend(st.proc.selected);
    }
    keys.into_iter().filter_map(|k| row_for(st, k)).collect()
}

pub fn row_for(st: &State, k: ProcKey) -> Option<ProcessRow> {
    st.snap.processes.rows.iter().find(|r| r.key == k).cloned()
}

fn perf_cfg(st: &State) -> PerfCfg {
    PerfCfg { scale: st.settings.time_scale, window: st.settings.graph_window, overlay_spikes: st.settings.overlay_max_spikes, sizes: st.perf.sizes.clone() }
}

/// A plot reported its size: redraw the graphs in its units if it changed.
pub fn plot_resized(ui: &MainWindow, st: &mut State, key: &str, size: (f32, f32)) {
    if key == "diskmap" { crate::diskview::resize(ui, st, size.0.min(size.1)); return; }
    if st.perf.sizes.set(key, size) {
        refresh_perf(ui, st);
    }
}

pub fn refresh_perf(ui: &MainWindow, st: &mut State) {
    if st.mode == WindowMode::Compact || st.tabs.current() != Tab::Performance {
        return;
    }
    let snap = st.snap.clone();
    st.perf.ensure_selection(&snap.devices);
    st.perf.accumulate_energy(&snap);
    let cfg = perf_cfg(st);
    sync_rows(&st.models.sidebar, build_sidebar(&snap, st.perf.selected.as_ref(), &cfg));
    let Some(dev) = st.perf.selected.as_ref().and_then(|id| snap.device(id)) else {
        clear_perf_page(ui, st);
        return;
    };
    let page = build_page(dev, &snap, &st.perf, &cfg);
    st.page_copy = copy_text(&page);

    // Graphs: keep the same elements while the page shape is unchanged so hover survives updates.
    let shape: Vec<usize> = page.graph_rows.iter().map(|r| r.len()).collect();
    let key = (st.perf.selected.clone(), shape);
    if st.graph_shape != key {
        st.graph_models = page.graph_rows.iter().map(|r| Rc::new(VecModel::from(r.clone()))).collect();
        let m = &st.models.graph_rows;
        while m.row_count() > 0 {
            m.remove(m.row_count() - 1);
        }
        for g in &st.graph_models {
            m.push(ModelRc::from(g.clone()));
        }
        st.graph_shape = key;
    } else {
        for (r, row) in page.graph_rows.iter().enumerate() {
            for (c, g) in row.iter().enumerate() {
                st.graph_models[r].set_row_data(c, g.clone());
            }
        }
    }
    while st.models.tips.row_count() < page.defs.len() {
        st.models.tips.push(SharedString::default());
    }
    while st.models.tips.row_count() > page.defs.len() {
        st.models.tips.remove(st.models.tips.row_count() - 1);
    }
    st.perf.defs = page.defs;
    if let Some((id, s)) = st.hover {
        let tip = st.perf.tooltip(&snap, &cfg, id, s);
        if (id as usize) < st.models.tips.row_count() {
            st.models.tips.set_row_data(id as usize, ss(&tip));
        }
    }
    ui.set_perf_title(ss(&page.title));
    ui.set_perf_subtitle(ss(&page.subtitle));
    ui.set_perf_tint(page.tint);
    ui.set_perf_estimated(page.estimated);
    ui.set_perf_banner(ss(&page.banner));
    ui.set_perf_ticks(vec_model(ticks_for(&cfg)));
    ui.set_perf_mini_ticks(vec_model(mini_ticks_for(&cfg)));
    ui.set_perf_tiles(vec_model(page.tiles));
    ui.set_perf_bar(vec_model(page.bar));
    ui.set_perf_big(vec_model(page.big));
    ui.set_perf_info(vec_model(page.info));
    ui.set_perf_info_right(vec_model(page.info_right));
}

/// What the page shows when the machine has no device to display.
fn clear_perf_page(ui: &MainWindow, st: &mut State) {
    sync_rows(&st.models.graph_rows, Vec::new());
    st.graph_models.clear();
    st.graph_shape = (None, Vec::new());
    st.page_copy.clear();
    st.perf.defs.clear();
    ui.set_perf_title(ss("Performance"));
    ui.set_perf_subtitle(SharedString::default());
    ui.set_perf_estimated(false);
    ui.set_perf_banner(ss("No performance data is available on this system yet."));
    ui.set_perf_tiles(vec_model(Vec::new()));
    ui.set_perf_bar(vec_model(Vec::new()));
    ui.set_perf_big(vec_model(Vec::new()));
    ui.set_perf_info(vec_model(Vec::new()));
    ui.set_perf_info_right(vec_model(Vec::new()));
}

/// Row-by-row update for models whose rows contain nested models (always replaced, never compared).
fn sync_rows<T: Clone + 'static>(m: &VecModel<T>, new: Vec<T>) {
    let old = m.row_count();
    let n = new.len();
    for (i, item) in new.into_iter().enumerate() {
        if i < old {
            m.set_row_data(i, item);
        } else {
            m.push(item);
        }
    }
    while m.row_count() > n {
        m.remove(m.row_count() - 1);
    }
}

pub fn effective_startup_enabled(st: &State, e: &StartupEntry) -> bool {
    st.startup_overrides.get(&startup_key(e)).copied().unwrap_or(e.enabled)
}

pub fn refresh_startup(ui: &MainWindow, st: &mut State) {
    let lines: Vec<StartupLine> = st.startup.lines(&st.snap.startup, &|e| effective_startup_enabled(st, e));
    let by_key: HashMap<String, &StartupEntry> = st.snap.startup.iter().map(|e| (startup_key(e), e)).collect();
    let mut rows = Vec::with_capacity(lines.len());
    for l in &lines {
        let icon = st.icons.for_startup(by_key.get(&l.key).copied(), &l.icon, l.icon_tint);
        rows.push(StartupRow { key: ss(&l.key), name: ss(&l.name), source: ss(&l.source), status: ss(&l.status), command: ss(&l.command), icon, selected: l.selected, enabled: l.enabled });
    }
    sync_model(&st.models.startup, rows);
    set_list_rows(&mut st.startup, lines.iter().map(|l| &l.key));
    ui.set_startup_sorts(vec_model(st.startup.sort_marks()));
    ui.set_startup_col_widths(vec_model(st.startup.cols.widths().to_vec()));
    if is_startup_view(st) {
        show_match_count(ui, &st.startup.filter, lines.len());
    }
}

/// Snapshot services with the results of actions performed from this window applied.
pub fn effective_services(st: &State) -> Vec<ServiceInfo> {
    st.snap.services.iter().map(|s| st.service_overrides.get(&service_key(s)).cloned().unwrap_or_else(|| s.clone())).collect()
}

pub fn refresh_services(ui: &MainWindow, st: &mut State) {
    if let Some(provider) = &st.backend.services {
        let caps = provider.caps();
        if !caps.scopes.contains(&st.services.scope) {
            if let Some(scope) = caps.scopes.first() { st.services.scope = *scope; }
        }
        ui.set_services_multiple_scopes(caps.scopes.len() > 1);
        ui.set_services_group_title(ss(caps.group_title));
        ui.set_services_backend_label(ss(&format!("Services: {}", caps.backend_name)));
    }
    let lines: Vec<ServiceLine> = st.services.lines(&effective_services(st));
    let rows = lines
        .iter()
        .map(|l| ServiceRow { key: ss(&l.key), name: ss(&l.name), pid: ss(&l.pid), description: ss(&l.description), status: ss(&l.status), startup: ss(&l.startup), group: ss(&l.group), tint: l.tint, selected: l.selected })
        .collect();
    sync_model(&st.models.services, rows);
    set_list_rows(&mut st.services, lines.iter().map(|l| &l.key));
    ui.set_services_empty_text(if lines.is_empty() && !st.services.filter.trim().is_empty() { "No matches" } else { "" }.into());
    ui.set_services_sorts(vec_model(st.services.sort_marks()));
    ui.set_services_col_widths(vec_model(st.services.cols.widths().to_vec()));
    ui.set_services_scope(if st.services.scope == btm_core::providers::ServiceScope::System { 0 } else { 1 });
    if is_services_view(st) {
        show_match_count(ui, &st.services.filter, lines.len());
    }
}

pub fn refresh_action(ui: &MainWindow, st: &mut State) {
    if is_processes_view(st) {
        let enabled = selected_rows(st).iter().any(|r| st.backend.controller.can_act_on(r, st.privilege).is_yes());
        ui.set_action_text(ss("End task"));
        ui.set_action_visible(true);
        ui.set_action_enabled(enabled);
        return;
    }
    match st.tabs.current() {
        Tab::Users => {
            let enabled = st.users.selected_keys().into_iter().filter_map(|k| row_for(st, k)).any(|r| st.backend.controller.can_act_on(&r, st.privilege).is_yes());
            ui.set_action_text(ss("End task"));
            ui.set_action_visible(true);
            ui.set_action_enabled(enabled);
        }
        Tab::Ports => {
            let enabled = selected_port_keys(st).into_iter().filter_map(|k| row_for(st, k)).any(|r| st.backend.controller.can_act_on(&r, st.privilege).is_yes());
            ui.set_action_text(ss("End task"));
            ui.set_action_visible(true);
            ui.set_action_enabled(enabled);
        }
        Tab::Startup => {
            let sel = selected_startup(st);
            ui.set_action_visible(true);
            ui.set_action_enabled(sel.is_some());
            let on = sel.is_some_and(|e| effective_startup_enabled(st, &e));
            ui.set_action_text(ss(if on { "Disable" } else { "Enable" }));
        }
        _ => ui.set_action_visible(false),
    }
}

pub fn selected_startup(st: &State) -> Option<StartupEntry> {
    let k = st.startup.selected.as_deref()?;
    st.snap.startup.iter().find(|e| startup_key(e) == k).cloned()
}

/// Every selected startup entry.
pub fn selected_startups(st: &State) -> Vec<StartupEntry> {
    let keys = st.startup.selected_keys();
    st.snap.startup.iter().filter(|e| keys.contains(&startup_key(e))).cloned().collect()
}

/// Every selected service, in the order shown.
pub fn selected_services(st: &State) -> Vec<ServiceInfo> {
    let keys = st.services.selected_keys();
    keys.iter().filter_map(|k| selected_service(st, k)).collect()
}

pub fn selected_service(st: &State, key: &str) -> Option<ServiceInfo> {
    effective_services(st).into_iter().find(|s| service_key(s) == key)
}

/// The service a process belongs to: the one it is the main process of, or else the one whose
/// control group is the process's own.
pub fn service_of(st: &State, row: &ProcessRow) -> Option<ServiceInfo> {
    let services = effective_services(st);
    if let Some(s) = services.iter().find(|s| s.pid == Some(row.key.pid)) {
        return Some(s.clone());
    }
    let cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", row.key.pid)).ok()?;
    let unit = cgroup.lines().filter_map(|l| l.rsplit(':').next()?.rsplit('/').next().filter(|c| c.ends_with(".service"))).next()?;
    services.into_iter().find(|s| s.name == unit)
}

/// The service a journal entry was logged by, found from its process or else its source name.
pub fn service_of_journal(st: &State, pid: &str, source: &str) -> Option<ServiceInfo> {
    let process = pid.parse::<u32>().ok().and_then(|pid| st.snap.processes.rows.iter().find(|r| r.key.pid == pid));
    if let Some(s) = process.and_then(|row| service_of(st, row)) {
        return Some(s);
    }
    if source.is_empty() {
        return None;
    }
    effective_services(st).into_iter().find(|s| s.name == source || s.name.strip_suffix(".service") == Some(source))
}

/// The container whose control group holds the process.
pub fn container_of(st: &State, row: &ProcessRow) -> Option<btm_core::container_tree::Container> {
    let cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", row.key.pid)).ok()?;
    st.snap.containers.rows.iter().find(|c| c.key.id.len() >= 12 && cgroup.contains(&c.key.id)).cloned()
}

// ---- context menus ---------------------------------------------------------------------------------

fn open_process_group_menu(ui: &MainWindow, st: &mut State, keys: Vec<ProcKey>, x: f32, y: f32) {
    let Some(row) = keys.first().and_then(|k| row_for(st, *k)) else { return };
    let items = process_menu(st, &row, keys.len(), &keys);
    st.ctx_target = CtxTarget::ProcessGroup(keys);
    open_context(ui, st, items, x, y);
}

/// Menu of a process or a group of processes.
fn process_menu(st: &State, row: &ProcessRow, count: usize, group: &[ProcKey]) -> Vec<Item> {
    let grouped = !group.is_empty();
    let allowed = if grouped {
        group.iter().find_map(|key| {
            let allowed = row_for(st, *key).map_or_else(
                || Allowed::No("A process in this tree is no longer running".into()),
                |row| st.backend.controller.can_act_on(&row, st.privilege),
            );
            (!allowed.is_yes()).then_some(allowed)
        }).unwrap_or(Allowed::Yes)
    } else {
        st.backend.controller.can_act_on(row, st.privilege)
    };
    let gate = |i: Item| match &allowed {
        Allowed::Yes => i,
        Allowed::No(why) => i.disabled(why),
    };
    let multi = count > 1 || grouped;
    let single = |i: Item| if multi { i.disabled("Select a single process") } else { i };
    let group_or_single = |i: Item| if grouped { i } else { single(i) };
    let signals: Vec<Item> = COMMON_SIGNALS
        .iter()
        .map(|s| Item::action(&format!("ctx.sig.{}", s.number()), &format!("{} ({})", s.name(), s.number())))
        .chain(once(group_or_single(Item::action("ctx.sig.other", "Other\u{2026}"))))
        .collect();
    let has_service = st.snap.services.iter().any(|s| s.pid == Some(row.key.pid));
    let open = Item::action("ctx.open", "Open file location");
    let open = if row.exe.is_some() { open } else { open.disabled("The executable path is not known") };
    let search = Item::action("ctx.search", "Search online");
    let search = if row.name.is_empty() { search.disabled("The process has no name") } else { search };
    let service = Item::action("ctx.service", "Go to service");
    let service = if has_service { service } else { service.disabled("This process is not part of a service") };
    let mut items = vec![
        single(Item::action("ctx.details", "Details\u{2026}")),
        single(open),
        single(Item::action("ctx.copycmd", "Copy command")),
        single(Item::action("ctx.copypid", "Copy PID")),
        Item::sep(),
        gate(Item::action("ctx.end", &if multi { format!("End {count} tasks") } else { "End task".to_string() })),
        gate(Item::action("ctx.kill", &if multi { format!("Kill {count} tasks") } else { "Kill".to_string() })),
        group_or_single(gate(Item::action("ctx.tree", "End process tree"))),
        gate(Item::sub("ctx.signal", "Send signal", signals)),
        Item::sep(),
        group_or_single(gate(Item::action("ctx.nice", "Set priority\u{2026}"))),
        group_or_single(gate(Item::action("ctx.affinity", "Set affinity\u{2026}"))),
        Item::sep(),
        group_or_single(search),
        single(service),
    ];
    let end_all = if let Some(container) = container_of(st, row) {
        let stop = Item::action("ctx.endctr", "End task (stop container)");
        let can = btm_core::container_tree::Action::Stop.allows(container.state);
        Some(if can { stop } else { stop.disabled("The container is not running") })
    } else if let (Some(service), Some(provider)) = (service_of(st, row), st.backend.services.as_ref()) {
        let stop = Item::action("ctx.endsvc", "End task (end service)");
        let can = crate::listviews::available_actions(&service, &provider.caps(), &provider.actions(&service)).contains(&btm_core::providers::ServiceAction::Stop);
        Some(if can { stop } else { stop.disabled("Not available in the current state") })
    } else {
        None
    };
    if let (Some(item), Some(at)) = (end_all, items.iter().position(|i| i.id == "ctx.end")) {
        items.insert(at, single(item));
    }
    items
}

fn header_menu(st: &State, clicked: Col) -> Vec<Item> {
    let mut v = Vec::new();
    if clicked != Col::Name {
        v.push(Item::action("col.left", "Move left"));
        v.push(Item::action("col.right", "Move right"));
        v.push(Item::sep());
    }
    for c in st.proc.columns.iter().filter(|c| c.col != Col::Name) {
        v.push(Item::check(&format!("col.toggle.{}", c.col.id()), c.col.title(), c.visible));
    }
    v.push(Item::sep());
    v.push(Item::action("col.reset", "Reset columns"));
    v
}

fn open_header_menu(ui: &MainWindow, st: &mut State, id: &str, x: f32, y: f32) {
    let c = Col::parse(id).unwrap_or(Col::Name);
    st.ctx_target = CtxTarget::Header(c);
    let items = header_menu(st, c);
    open_context(ui, st, items, x, y);
}

fn startup_menu(st: &State, e: &StartupEntry) -> Vec<Item> {
    let on = effective_startup_enabled(st, e);
    let multi = st.startup.selected_keys().len() > 1;
    let single = |i: Item| if multi { i.disabled("Select a single entry") } else { i };
    vec![
        Item::action("st.toggle", if on { "Disable" } else { "Enable" }),
        single(Item::action("st.open", "Open file location")),
        Item::sep(),
        single(Item::action("st.search", "Search online")),
        single(Item::action("st.props", "Properties")),
    ]
}

fn service_menu(st: &State, s: &ServiceInfo) -> Vec<Item> {
    use btm_core::providers::ServiceAction as A;
    let Some(provider) = st.backend.services.as_ref() else { return Vec::new() };
    let caps = provider.caps();
    let avail = crate::listviews::available_actions(s, &caps, &provider.actions(s));
    let item = |a: A| {
        let i = Item::action(&format!("svc.{}", crate::listviews::action_id(a)), crate::listviews::action_label(a));
        if avail.contains(&a) {
            i
        } else {
            i.disabled("Not available in the current state")
        }
    };
    let multi = st.services.selected_keys().len() > 1;
    let single = |i: Item| if multi { i.disabled("Select a single service") } else { i };
    let path = Item::action("svc.copypath", "Copy config path");
    let path = if multi || provider.config_path(s).is_some() { path } else { path.disabled("The service has no configuration file") };
    let go = Item::action("svc.go", "Go to details");
    let go = if s.pid.is_some() { go } else { go.disabled("The service has no running process") };
    let mut items: Vec<_> = [A::Start, A::Stop, A::Restart, A::Reload].into_iter().filter(|a| caps.actions.contains(a)).map(item).collect();
    let boot: Vec<_> = [A::Enable, A::Disable, A::Mask, A::Unmask].into_iter().filter(|a| caps.actions.contains(a)).map(item).collect();
    if !boot.is_empty() { items.push(Item::sep()); items.extend(boot); }
    items.extend([Item::sep(), single(path), single(go), single(Item::action("svc.search", "Search online"))]);
    if caps.logs { items.push(single(item(A::ViewLogs))); }
    items
}

fn graph_menu(st: &State) -> Vec<Item> {
    let is_cpu = st.snap.device(st.perf.selected.as_ref().unwrap_or(&btm_core::model::DeviceId::new(""))).is_some_and(|d| d.kind == btm_core::model::DeviceKind::Cpu);
    let mut v = Vec::new();
    if is_cpu {
        let mode = |m: CpuMode, label: &str| Item::radio(&format!("g.mode.{}", m.as_str()), label, st.perf.cpu_mode == m);
        v.push(Item::sub(
            "g.change",
            "Change graph to",
            vec![mode(CpuMode::Overall, "Overall utilization"), mode(CpuMode::Logical, "Logical processors"), mode(CpuMode::Grouped, "Group by core type")],
        ));
        v.push(Item::check("g.kernel", "Show kernel times", st.perf.show_kernel));
        v.push(Item::sep());
    }
    v.push(Item::action("g.copy", "Copy"));
    v
}

// ---- keyboard --------------------------------------------------------------------------------------

fn open_search(ui: &MainWindow, st: &mut State) {
    *search_open_mut(st) = true;
    ui.set_search_open(true);
    ui.invoke_focus_search();
}

fn close_search(ui: &MainWindow, st: &mut State) {
    *search_open_mut(st) = false;
    filter_mut(st).clear();
    ui.set_search_open(false);
    ui.set_search_text(SharedString::default());
    ui.invoke_refocus();
    refresh_table(ui, st);
}

fn nav(ui: &MainWindow, st: &mut State, k: NavKey, extend: bool) {
    if crate::containerview::is_view(st) {
        crate::containerview::navigate(ui, st, k, extend);
        return;
    }
    if is_list_view(st) {
        let sel = list_selection(st);
        let out = if extend { sel.extend(k) } else { sel.navigate(k) };
        if !matches!(out, NavOutcome::Moved(_)) {
            return;
        }
    } else if is_ports_view(st) {
        let out = if extend { st.ports.extend(k) } else { st.ports.navigate(k) };
        match out {
            NavOutcome::None | NavOutcome::SetExpanded(..) => return,
            NavOutcome::Moved(_) => {}
            NavOutcome::SetGroupExpanded(id, _) => {
                st.ports.toggle(&id);
            }
        }
    } else if is_users_view(st) {
        let out = if extend { st.users.extend(k) } else { st.users.navigate(k) };
        match out {
            NavOutcome::None => return,
            NavOutcome::Moved(_) => {}
            NavOutcome::SetExpanded(key, on) => {
                let rows = st.snap.processes.rows.clone();
                st.users.set_expanded(key, on, &rows);
            }
            NavOutcome::SetGroupExpanded(id, _) => {
                let rows = st.snap.processes.rows.clone();
                if !st.users.toggle_user(&id, true) {
                    st.users.toggle_group(&id, &rows);
                }
            }
        }
    } else {
        let out = if extend { st.proc.extend(k) } else { st.proc.navigate(k) };
        match out {
            NavOutcome::None => return,
            NavOutcome::Moved(_) => {}
            NavOutcome::SetExpanded(key, on) => {
                let rows = st.snap.processes.rows.clone();
                st.proc.set_expanded(key, on, &rows);
                save_expanded(st);
            }
            NavOutcome::SetGroupExpanded(id, _) => {
                let rows = st.snap.processes.rows.clone();
                st.proc.toggle_group(&id, &rows);
                save_expanded(st);
            }
        }
    }
    refresh_table(ui, st);
    refresh_action(ui, st);
    reveal_selection(ui, st);
}

fn select_all_rows(ui: &MainWindow, st: &mut State) {
    if crate::containerview::is_view(st) {
        crate::containerview::select_all(ui, st);
        return;
    }
    if is_list_view(st) {
        list_selection(st).select_all();
    } else if is_ports_view(st) {
        st.ports.select_all();
    } else if is_users_view(st) {
        st.users.select_all();
    } else {
        st.proc.select_all();
    }
    refresh_table(ui, st);
    refresh_action(ui, st);
}

fn expand_all_rows(ui: &MainWindow, st: &mut State) {
    if crate::containerview::is_view(st) {
        crate::containerview::expand_all(ui, st);
        return;
    }
    if is_ports_view(st) {
        st.ports.set_all_expanded(true);
    } else if is_users_view(st) {
        st.users.expand_everything();
    } else {
        st.proc.expand_all();
        save_expanded(st);
    }
    refresh_table(ui, st);
}

/// Selects the next row whose process name starts with `c`; false when none does.
fn select_by_initial(ui: &MainWindow, st: &mut State, c: char, backwards: bool) -> bool {
    if crate::containerview::is_view(st) {
        return crate::containerview::select_by_initial(ui, st, c, backwards);
    }
    let found = if is_list_view(st) {
        let named: Vec<(String, String)> = if is_startup_view(st) {
            st.startup.lines(&st.snap.startup, &|e| effective_startup_enabled(st, e)).into_iter().map(|l| (l.key, l.name)).collect()
        } else if crate::cronview::is_view(st) {
            st.cron.lines().into_iter().map(|l| (l.key, l.user)).collect()
        } else {
            st.services.lines(&effective_services(st)).into_iter().map(|l| (l.key, l.name)).collect()
        };
        let names: HashMap<String, &str> = named.iter().map(|(k, n)| (k.clone(), n.as_str())).collect();
        list_selection(st).select_by_initial(c, backwards, &names)
    } else if is_ports_view(st) {
        st.ports.select_starting_with(c, backwards, &st.prev_port_rows)
    } else if is_users_view(st) {
        let rows = st.snap.processes.rows.clone();
        st.users.select_starting_with(c, backwards, &rows)
    } else {
        st.proc.select_starting_with(c, backwards, &st.snap.processes.rows)
    };
    if found.is_none() {
        return false;
    }
    refresh_table(ui, st);
    refresh_action(ui, st);
    reveal_selection(ui, st);
    true
}

/// Moves the selection of the table being shown to its first row when it is not shown any more.
fn reselect_if_hidden(st: &mut State) -> bool {
    if crate::containerview::is_view(st) {
        false
    } else if is_list_view(st) {
        list_selection(st).reselect_if_hidden()
    } else if is_ports_view(st) {
        st.ports.reselect_if_hidden()
    } else if is_users_view(st) {
        st.users.reselect_if_hidden()
    } else {
        st.proc.reselect_if_hidden()
    }
}

fn has_selection(st: &State) -> bool {
    if is_ports_view(st) {
        !selected_port_keys(st).is_empty()
    } else if is_users_view(st) {
        !st.users.selected_keys().is_empty()
    } else {
        selected_row(st).is_some()
    }
}

/// Keyboard handling shared by the searchable tables.
fn page_key(ui: &MainWindow, st: &mut State, name: &str, ctrl: bool, shift: bool) -> bool {
    if !supports_search(st) {
        return false;
    }
    if (ctrl && name.eq_ignore_ascii_case("f")) || (!ctrl && name == "/") {
        open_search(ui, st);
        return true;
    }
    if !ctrl && name == "escape" && *search_open_mut(st) {
        close_search(ui, st);
        return true;
    }
    if crate::journal::is_view(st) {
        if ctrl && name.eq_ignore_ascii_case("c") {
            crate::journal::copy_entry(ui, st, "row");
            return true;
        }
        return false;
    }
    let list = is_list_view(st);
    if ctrl && name.eq_ignore_ascii_case("a") {
        select_all_rows(ui, st);
        return true;
    }
    // Holding Ctrl or Shift while moving selects every row passed over.
    let moves = matches!(name, "up" | "down" | "pageup" | "pagedown" | "home" | "end");
    if ctrl && !moves {
        return false;
    }
    let extend = shift || ctrl;
    if list && matches!(name, "left" | "right" | "-" | "+" | "=" | "*" | "delete" | "enter") {
        return false;
    }
    match name {
        "up" => nav(ui, st, NavKey::Up, extend),
        "down" => nav(ui, st, NavKey::Down, extend),
        "pageup" => nav(ui, st, NavKey::PageUp, extend),
        "pagedown" => nav(ui, st, NavKey::PageDown, extend),
        "home" => nav(ui, st, NavKey::Home, extend),
        "end" => nav(ui, st, NavKey::End, extend),
        "enter" => nav(ui, st, NavKey::Toggle, false),
        "left" | "-" => nav(ui, st, NavKey::Left, false),
        "right" | "+" | "=" => nav(ui, st, NavKey::Right, false),
        "*" => expand_all_rows(ui, st),
        "delete" => {
            if crate::containerview::is_view(st) || !has_selection(st) {
                return false;
            }
            dialogs_ui::request_signal_selected(ui, st, if shift { btm_core::traits::Signal::Kill } else { btm_core::traits::Signal::Term });
        }
        _ => {
            let mut chars = name.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return false };
            if !c.is_alphanumeric() || ui.get_dialog() != 0 || ui.get_open_menu() >= 0 {
                return false;
            }
            return select_by_initial(ui, st, c, shift);
        }
    }
    true
}

// ---- wiring ----------------------------------------------------------------------------------------

pub fn wire(ui: &MainWindow, state: &Shared) {
    let weak = ui.as_weak();
    ui.on_journal_row_selected(move |index| {
        if let Some(ui) = weak.upgrade() {
            ui.set_journal_selected_row(index);
        }
    });
    on!(ui, state, on_journal_row_context, |ui, st, index, x, y| {
        let Some(row) = st.models.journal.row_data(index as usize) else { return };
        ui.set_journal_selected_row(index);
        let mut pid = Item::action("journal.pid", "Copy PID");
        if row.pid.is_empty() {
            pid = pid.disabled("This entry has no PID.");
        }
        st.ctx_target = CtxTarget::Journal;
        open_context(&ui, &mut st, vec![
            Item::action("journal.row", "Copy row"),
            Item::action("journal.message", "Copy message"),
            pid,
            Item::sep(),
            Item::action("journal.service", "Go to service"),
        ], x, y);
    });
    // ---- Processes ----
    on!(ui, state, on_proc_header_clicked, |ui, st, id| {
        if let Some(c) = Col::parse(id.as_str()) {
            if st.proc.click_header(c) {
                save_sort(&st);
                refresh_processes(&ui, &mut st);
            }
        }
    });
    on!(ui, state, on_proc_header_context, |ui, st, id, x, y| {
        open_header_menu(&ui, &mut st, id.as_str(), x, y);
    });
    on!(ui, state, on_proc_column_resized, |ui, st, id, w| {
        if let Some(c) = Col::parse(id.as_str()) {
            st.proc.resize(c, w);
            st.cols_dirty = true;
            refresh_processes(&ui, &mut st);
        }
    });
    on!(ui, state, on_proc_row_clicked, |ui, st, key, ctrl, shift| {
        if key.starts_with("group:") || key.starts_with("name:") {
            st.proc.focus_group(key.as_str());
            if st.settings.single_click_expand {
                let rows = st.snap.processes.rows.clone();
                st.proc.toggle_group(key.as_str(), &rows);
                save_expanded(&st);
            }
        } else if let Some(k) = parse_key(key.as_str()) {
            st.proc.click(k, ctrl, shift);
            if click_expands(&st, k, ctrl, shift) {
                let rows = st.snap.processes.rows.clone();
                st.proc.toggle(k, &rows);
                save_expanded(&st);
            }
        }
        refresh_processes(&ui, &mut st);
        refresh_action(&ui, &mut st);
    });
    on!(ui, state, on_proc_row_toggled, |ui, st, key| {
        if key.starts_with("group:") || key.starts_with("name:") {
            let rows = st.snap.processes.rows.clone();
            st.proc.toggle_group(key.as_str(), &rows);
        } else if let Some(k) = parse_key(key.as_str()) {
            let rows = st.snap.processes.rows.clone();
            st.proc.toggle(k, &rows);
        }
        save_expanded(&st);
        refresh_processes(&ui, &mut st);
    });
    on!(ui, state, on_proc_row_double_clicked, |ui, st, key| {
        if key.starts_with("group:") || key.starts_with("name:") {
            if !st.settings.single_click_expand {
                let rows = st.snap.processes.rows.clone();
                st.proc.toggle_group(key.as_str(), &rows);
                save_expanded(&st);
                refresh_processes(&ui, &mut st);
            }
        } else if let Some(k) = parse_key(key.as_str()) {
            if st.proc.has_children(&k) && !st.settings.single_click_expand {
                let rows = st.snap.processes.rows.clone();
                st.proc.toggle(k, &rows);
                save_expanded(&st);
                refresh_processes(&ui, &mut st);
            } else {
                dialogs_ui::open_details(&ui, &mut st, k);
            }
        }
    });
    on!(ui, state, on_proc_row_context, |ui, st, key, x, y| {
        if key.starts_with("name:") {
            let keys = st.proc.group_processes(&st.snap.processes, &view_opts(&st), key.as_str());
            open_process_group_menu(&ui, &mut st, keys, x, y);
            return;
        }
        let Some(k) = parse_key(key.as_str()) else { return };
        let Some(row) = row_for(&st, k) else { return };
        if !st.proc.is_selected(&k) {
            st.proc.select(Some(k));
        }
        st.ctx_target = CtxTarget::Process(k);
        refresh_processes(&ui, &mut st);
        refresh_action(&ui, &mut st);
        let count = st.proc.selected_keys().len();
        let items = process_menu(&st, &row, count, &[]);
        open_context(&ui, &mut st, items, x, y);
    });
    on!(ui, state, on_proc_search_edited, |ui, st, t| {
        *filter_mut(&mut st) = t.to_string();
        refresh_table(&ui, &mut st);
        if crate::journal::is_view(&st) {
            return;
        }
        if is_list_view(&st) {
            if !filter_mut(&mut st).trim().is_empty() && reselect_if_hidden(&mut st) {
                refresh_table(&ui, &mut st);
                refresh_action(&ui, &mut st);
                reveal_selection(&ui, &mut st);
            }
            return;
        }
        // A hidden selection would still be the target of End task, so it moves to a shown process.
        if st.proc.query().is_some() && reselect_if_hidden(&mut st) {
            refresh_table(&ui, &mut st);
            refresh_action(&ui, &mut st);
            reveal_selection(&ui, &mut st);
        }
    });
    on!(ui, state, on_proc_search_accepted, |ui, st| {
        ui.invoke_refocus();
        reveal_selection(&ui, &mut st);
    });
    on!(ui, state, on_proc_search_close, |ui, st| {
        close_search(&ui, &mut st);
    });
    on!(ui, state, on_proc_viewport, |_ui, st, first, count| {
        st.view_first = first.max(0) as usize;
        st.view_count = count.max(1) as usize;
        st.proc.page_rows = st.view_count;
        if is_processes_view(&st) {
            push_demand(&st);
        }
    });
    on!(ui, state, on_action_clicked, |ui, st| {
        if is_ports_view(&st) || is_users_view(&st) {
            dialogs_ui::request_signal_selected(&ui, &mut st, btm_core::traits::Signal::Term);
        } else if is_processes_view(&st) {
            if !selected_rows(&st).is_empty() {
                dialogs_ui::request_signal_selected(&ui, &mut st, btm_core::traits::Signal::Term);
            }
        } else if st.tabs.current() == Tab::Startup {
            dialogs_ui::toggle_startup(&ui, &mut st);
        }
    });
    {
        let (weak, s) = (ui.as_weak(), state.clone());
        ui.on_page_key(move |name, ctrl, shift| {
            let Some(ui) = weak.upgrade() else { return false };
            let mut st = s.borrow_mut();
            page_key(&ui, &mut st, name.as_str(), ctrl, shift)
        });
    }

    // ---- Users ----
    on!(ui, state, on_users_header_clicked, |ui, st, id| {
        if let Some(c) = Col::parse(id.as_str()) {
            if st.users.click_header(c) {
                refresh_users(&ui, &mut st);
            }
        }
    });
    on!(ui, state, on_users_column_resized, |ui, st, id, w| {
        if let Some(c) = Col::parse(id.as_str()) {
            st.proc.resize(c, w);
            st.cols_dirty = true;
            refresh_users(&ui, &mut st);
        }
    });
    on!(ui, state, on_users_row_clicked, |ui, st, key, ctrl, shift| {
        let single = st.settings.single_click_expand;
        if st.users.toggle_user(key.as_str(), single) {
            st.users.focus_group(key.as_str());
        } else if let Some(k) = parse_key(key.as_str()) {
            st.users.click(k, ctrl, shift);
            if click_expands(&st, k, ctrl, shift) {
                let rows = st.snap.processes.rows.clone();
                st.users.toggle(k, &rows);
            }
        }
        refresh_users(&ui, &mut st);
        refresh_action(&ui, &mut st);
    });
    on!(ui, state, on_users_header_context, |ui, st, id, x, y| {
        open_header_menu(&ui, &mut st, id.as_str(), x, y);
    });
    on!(ui, state, on_users_row_context, |ui, st, key, x, y| {
        let Some(k) = parse_key(key.as_str()) else { return };
        let Some(row) = row_for(&st, k) else { return };
        if !st.users.is_selected(&k) {
            st.users.select(Some(k));
        }
        st.ctx_target = CtxTarget::Process(k);
        refresh_users(&ui, &mut st);
        refresh_action(&ui, &mut st);
        let count = st.users.selected_keys().len();
        let items = process_menu(&st, &row, count, &[]);
        open_context(&ui, &mut st, items, x, y);
    });
    on!(ui, state, on_users_viewport, |_ui, st, _first, count| {
        st.users.page_rows = count.max(1) as usize;
    });
    on!(ui, state, on_users_row_toggled, |ui, st, key| {
        if !st.users.toggle_user(key.as_str(), true) {
            if let Some(k) = parse_key(key.as_str()) {
                let rows = st.snap.processes.rows.clone();
                st.users.toggle(k, &rows);
            }
        }
        refresh_users(&ui, &mut st);
    });
    on!(ui, state, on_users_row_double_clicked, |ui, st, key| {
        let double_expands = !st.settings.single_click_expand;
        if st.users.toggle_user(key.as_str(), double_expands) {
            refresh_users(&ui, &mut st);
            return;
        }
        let Some(k) = parse_key(key.as_str()) else { return };
        if st.users.has_children(&k) && !st.settings.single_click_expand {
            let rows = st.snap.processes.rows.clone();
            st.users.toggle(k, &rows);
            refresh_users(&ui, &mut st);
        } else {
            dialogs_ui::open_details(&ui, &mut st, k);
        }
    });

    // ---- Ports ----
    on!(ui, state, on_ports_header_clicked, |ui, st, id| {
        if st.ports.click_header(id.as_str()) {
            refresh_ports(&ui, &mut st);
        }
    });
    on!(ui, state, on_ports_column_resized, |ui, st, id, w| {
        if !st.ports.resize(id.as_str(), w) {
            if let Some(c) = Col::parse(id.as_str()) {
                st.proc.resize(c, w);
            }
        }
        st.cols_dirty = true;
        refresh_ports(&ui, &mut st);
    });
    on!(ui, state, on_ports_row_clicked, |ui, st, key, ctrl, shift| {
        let single = st.settings.single_click_expand;
        st.ports.click(key.as_str(), ctrl, shift, single);
        refresh_ports(&ui, &mut st);
        refresh_action(&ui, &mut st);
    });
    on!(ui, state, on_ports_header_context, |ui, st, id, x, y| {
        open_header_menu(&ui, &mut st, id.as_str(), x, y);
    });
    on!(ui, state, on_ports_row_context, |ui, st, key, x, y| {
        let Some(pid) = key_pid(key.as_str()) else {
            let keys = st.ports.group_processes(&st.snap.ports, &st.proc, &st.snap.processes, key.as_str());
            open_process_group_menu(&ui, &mut st, keys, x, y);
            return;
        };
        let Some(row) = st.snap.processes.rows.iter().find(|r| r.key.pid == pid).cloned() else { return };
        if !st.ports.is_selected(&key.to_string()) {
            st.ports.select(Some(key.to_string()));
        }
        st.ctx_target = CtxTarget::Process(row.key);
        refresh_ports(&ui, &mut st);
        refresh_action(&ui, &mut st);
        let count = selected_port_keys(&st).len();
        let items = process_menu(&st, &row, count, &[]);
        open_context(&ui, &mut st, items, x, y);
    });
    on!(ui, state, on_ports_viewport, |_ui, st, _first, count| {
        st.ports.page_rows = count.max(1) as usize;
    });
    on!(ui, state, on_ports_row_toggled, |ui, st, key| {
        if st.ports.toggle(key.as_str()) {
            refresh_ports(&ui, &mut st);
        }
    });
    on!(ui, state, on_ports_row_double_clicked, |ui, st, key| {
        if is_port_row(key.as_str()) {
            if !st.settings.single_click_expand {
                st.ports.toggle(key.as_str());
                refresh_ports(&ui, &mut st);
            }
            return;
        }
        let owner = key_pid(key.as_str()).and_then(|pid| st.snap.processes.rows.iter().find(|r| r.key.pid == pid).map(|r| r.key));
        if let Some(k) = owner {
            dialogs_ui::open_details(&ui, &mut st, k);
        }
    });

    // ---- Performance ----
    on!(ui, state, on_perf_device_selected, |ui, st, id| {
        st.perf.selected = Some(btm_core::model::DeviceId::new(id.as_str()));
        st.settings.last_perf_device = Some(id.to_string());
        st.persist(st.store.save_settings(&st.settings));
        st.hover = None;
        push_demand(&st);
        refresh_perf(&ui, &mut st);
    });
    {
        // Plots report their laid-out size; apply it from the event loop, not from inside layout.
        let (weak, s) = (ui.as_weak(), state.clone());
        ui.global::<PlotMetrics>().on_resized(move |key, w, h| {
            let (weak, s, key) = (weak.clone(), s.clone(), key.to_string());
            slint::Timer::single_shot(Duration::ZERO, move || {
                let Some(ui) = weak.upgrade() else { return };
                let mut st = s.borrow_mut();
                plot_resized(&ui, &mut st, &key, (w, h));
            });
        });
    }
    on!(ui, state, on_perf_sidebar_resized, |_ui, st, w| {
        st.settings.perf_sidebar_width = Some(w.round().max(0.0) as u32);
        st.persist(st.store.save_settings(&st.settings));
    });
    on!(ui, state, on_perf_graph_hovered, |_ui, st, id, s| {
        st.hover = (s >= 0.0).then_some((id, s));
        let cfg = perf_cfg(&st);
        let tip = st.perf.tooltip(&st.snap, &cfg, id, s);
        if id >= 0 && (id as usize) < st.models.tips.row_count() {
            st.models.tips.set_row_data(id as usize, ss(&tip));
        }
    });
    on!(ui, state, on_perf_graph_context, |ui, st, x, y| {
        let items = graph_menu(&st);
        open_context(&ui, &mut st, items, x, y);
    });

    // ---- Startup ----
    on!(ui, state, on_startup_header, |ui, st, i| {
        st.startup.click_header(i.max(0) as usize);
        refresh_startup(&ui, &mut st);
    });
    on!(ui, state, on_startup_column_resized, |ui, st, i, w| {
        st.startup.cols.resize(i.max(0) as usize, w);
        st.cols_dirty = true;
        refresh_startup(&ui, &mut st);
    });
    on!(ui, state, on_startup_row_clicked, |ui, st, key, ctrl, shift| {
        st.startup.click(key.to_string(), ctrl, shift);
        refresh_startup(&ui, &mut st);
        refresh_action(&ui, &mut st);
    });
    on!(ui, state, on_startup_viewport, |_ui, st, _first, count| {
        st.startup.page_rows = count.max(1) as usize;
    });
    on!(ui, state, on_startup_row_context, |ui, st, key, x, y| {
        if st.startup.is_selected(&key.to_string()) {
            st.startup.focus_selected(&key.to_string());
        } else {
            st.startup.select(Some(key.to_string()));
        }
        refresh_startup(&ui, &mut st);
        refresh_action(&ui, &mut st);
        let Some(e) = selected_startup(&st) else { return };
        st.ctx_target = CtxTarget::Startup(key.to_string());
        let items = startup_menu(&st, &e);
        open_context(&ui, &mut st, items, x, y);
    });

    // ---- Crontab ----
    on!(ui, state, on_cron_header, |ui, st, i| {
        st.cron.click_header(i.max(0) as usize);
        crate::cronview::render(&ui, &mut st);
    });
    on!(ui, state, on_cron_column_resized, |ui, st, i, w| {
        st.cron.cols.resize(i.max(0) as usize, w);
        st.cols_dirty = true;
        crate::cronview::render(&ui, &mut st);
    });
    on!(ui, state, on_cron_row_clicked, |ui, st, key, ctrl, shift| {
        st.cron.click(key.to_string(), ctrl, shift);
        crate::cronview::render(&ui, &mut st);
    });
    on!(ui, state, on_cron_viewport, |_ui, st, _first, count| {
        st.cron.page_rows = count.max(1) as usize;
    });
    on!(ui, state, on_cron_row_context, |ui, st, key, x, y| {
        if st.cron.is_selected(&key.to_string()) {
            st.cron.focus_selected(&key.to_string());
        } else {
            st.cron.select(Some(key.to_string()));
        }
        crate::cronview::render(&ui, &mut st);
        st.ctx_target = CtxTarget::Cron;
        let items = crate::cronview::menu(&st);
        open_context(&ui, &mut st, items, x, y);
    });

    // ---- Services ----
    on!(ui, state, on_services_scope_selected, |ui, st, i| {
        st.services.scope = if i == 0 { btm_core::providers::ServiceScope::System } else { btm_core::providers::ServiceScope::User };
        st.services.select(None);
        refresh_services(&ui, &mut st);
    });
    on!(ui, state, on_services_header, |ui, st, i| {
        st.services.click_header(i.max(0) as usize);
        refresh_services(&ui, &mut st);
    });
    on!(ui, state, on_services_column_resized, |ui, st, i, w| {
        st.services.cols.resize(i.max(0) as usize, w);
        st.cols_dirty = true;
        refresh_services(&ui, &mut st);
    });
    on!(ui, state, on_services_row_clicked, |ui, st, key, ctrl, shift| {
        st.services.click(key.to_string(), ctrl, shift);
        refresh_services(&ui, &mut st);
    });
    on!(ui, state, on_services_viewport, |_ui, st, _first, count| {
        st.services.page_rows = count.max(1) as usize;
    });
    on!(ui, state, on_services_row_double_clicked, |ui, st, key| {
        if let Some(s) = selected_service(&st, key.as_str()) {
            dialogs_ui::go_to_process(&ui, &mut st, s.pid);
        }
    });
    on!(ui, state, on_services_row_context, |ui, st, key, x, y| {
        if st.services.is_selected(&key.to_string()) {
            st.services.focus_selected(&key.to_string());
        } else {
            st.services.select(Some(key.to_string()));
        }
        refresh_services(&ui, &mut st);
        let Some(s) = selected_service(&st, key.as_str()) else { return };
        st.ctx_target = CtxTarget::Service(key.to_string());
        let items = service_menu(&st, &s);
        open_context(&ui, &mut st, items, x, y);
    });
}

// ---- context actions that only touch page state ----------------------------------------------------

/// Page menu actions; returns false for ids it does not own.
pub fn page_context_action(ui: &MainWindow, st: &mut State, id: &str) -> bool {
    if let Some(what) = id.strip_prefix("cron.") {
        crate::cronview::context_action(ui, st, what);
        return true;
    }
    if let Some(id) = id.strip_prefix("container.") {
        crate::containerview::context_action(ui, st, id);
        return true;
    }
    if let Some(field) = id.strip_prefix("journal.") {
        if st.ctx_target == CtxTarget::Journal {
            if field == "service" {
                dialogs_ui::go_to_journal_service(ui, st);
            } else {
                crate::journal::copy_entry(ui, st, field);
            }
        }
        return true;
    }
    if let Some(rest) = id.strip_prefix("col.") {
        let target = if let CtxTarget::Header(c) = st.ctx_target { Some(c) } else { None };
        match rest {
            "left" => target.into_iter().for_each(|c| st.proc.move_column(c, -1)),
            "right" => target.into_iter().for_each(|c| st.proc.move_column(c, 1)),
            "reset" => st.proc.reset_columns(),
            _ => {
                if let Some(c) = rest.strip_prefix("toggle.").and_then(Col::parse) {
                    st.proc.toggle_visible(c);
                }
            }
        }
        st.cols_dirty = true;
        push_demand(st);
        refresh_all(ui, st);
        return true;
    }
    if let Some(rest) = id.strip_prefix("g.") {
        match rest {
            "kernel" => {
                st.perf.show_kernel = !st.perf.show_kernel;
                st.persist(st.store.set_raw("perf.kernel", if st.perf.show_kernel { "1" } else { "0" }));
            }
            "copy" => ui.invoke_copy_to_clipboard(ss(&st.page_copy)),
            _ => {
                if let Some(m) = rest.strip_prefix("mode.") {
                    st.perf.cpu_mode = CpuMode::parse(m);
                    st.persist(st.store.set_raw("perf.cpu_mode", st.perf.cpu_mode.as_str()));
                }
            }
        }
        refresh_perf(ui, st);
        return true;
    }
    false
}
