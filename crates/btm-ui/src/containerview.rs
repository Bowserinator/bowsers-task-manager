use crate::app::{open_context, show_confirm, CtxTarget, Shared, State};
use crate::dialogs::{batch_error_view, error_view, ErrorView};
use crate::menus::Item;
use crate::pages::{on, sync_model, vec_model};
use crate::selection::{NavKey, NavOutcome, Selection, Vis};
use crate::{ContainerLine, MainWindow};
use btm_core::{
    container_tree::{State as ContainerState, *},
    demand::Tab,
    error::ActionError,
    heat::{heat_band, HeatMetric},
    traits::ContainerProvider,
    units::*,
    window::WindowMode,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Mutex},
};

const VIEW: &str = "containers.collapsed";
const WIDTHS: [f32; 10] = [72., 174., 106., 64., 86., 133., 133., 210., 144., 160.];
const HEADERS: [Option<Column>; 10] = [
    Some(Column::Source),
    Some(Column::Name),
    None,
    Some(Column::Cpu),
    Some(Column::Memory),
    Some(Column::Disk),
    Some(Column::Network),
    None,
    Some(Column::Status),
    None,
];
const ACTIONS: [Action; 6] =
    [Action::Start, Action::Stop, Action::Restart, Action::Kill, Action::Pause, Action::Resume];

#[derive(Clone, PartialEq, Eq, Hash)]
enum Target {
    Group((String, String)),
    Row(Key),
}
type Batch = (Vec<Container>, Action);
enum ResultData {
    Logs(String),
    Config(Vec<(String, String)>),
    Action,
    Confirm(Batch, String),
}
type JobResult = Result<ResultData, ErrorView>;

pub struct ContainerView {
    model: Rc<VecModel<ContainerLine>>,
    targets: Vec<Target>,
    selection: Selection<Target>,
    context: Vec<Target>,
    pending: Option<Batch>,
    collapsed: HashSet<(String, String)>,
    widths: Rc<VecModel<f32>>,
    sort: Option<(Column, bool)>,
    viewport: (usize, usize),
    ready: Arc<Mutex<Option<JobResult>>>,
    busy: bool,
    listing: Listing,
    dialog_row: Option<Container>,
    service_log_key: Option<String>,
    pub search: String,
    pub search_open: bool,
}

impl Default for ContainerView {
    fn default() -> Self {
        Self {
            model: Rc::new(VecModel::default()),
            targets: vec![],
            selection: Selection::default(),
            context: vec![],
            pending: None,
            collapsed: HashSet::new(),
            widths: Rc::new(VecModel::from(WIDTHS.to_vec())),
            sort: None,
            viewport: (0, 0),
            ready: Arc::default(),
            busy: false,
            listing: Listing::default(),
            dialog_row: None,
            service_log_key: None,
            search: String::new(),
            search_open: false,
        }
    }
}

/// Folds or unfolds a group; groups stay unfolded while searching.
fn set_group(st: &mut State, key: (String, String), expanded: bool) {
    let v = &mut st.containers;
    if !v.search.is_empty() {
        return;
    }
    if expanded {
        v.collapsed.remove(&key);
    } else {
        v.collapsed.insert(key);
    }
    save_collapsed(st);
}

fn toggle_group(st: &mut State, key: (String, String)) {
    let expanded = st.containers.collapsed.contains(&key);
    set_group(st, key, expanded);
}

fn save_collapsed(st: &State) {
    let keys: Vec<_> = st.containers.collapsed.iter().map(|(a, b)| format!("{a}\n{b}")).collect();
    st.persist(st.store.save_expanded(VIEW, &keys));
}

fn reveal(ui: &MainWindow, st: &mut State) {
    if let Some(i) = st.containers.selection.selected_index() {
        st.reveal_nonce += 1;
        ui.set_container_reveal_row(i as i32);
        ui.set_container_reveal_nonce(st.reveal_nonce);
    }
}

/// Moves the selection with a navigation key; `extend` also selects every row passed over.
pub fn navigate(ui: &MainWindow, st: &mut State, key: NavKey, extend: bool) {
    let sel = &mut st.containers.selection;
    let out = if extend { sel.extend(key) } else { sel.navigate(key) };
    match out {
        NavOutcome::Moved(_) => {}
        NavOutcome::SetExpanded(Target::Group(group), on) => set_group(st, group, on),
        NavOutcome::None | NavOutcome::SetExpanded(..) | NavOutcome::SetGroupExpanded(..) => return,
    }
    refresh(ui, st);
    reveal(ui, st);
}

pub fn select_all(ui: &MainWindow, st: &mut State) {
    st.containers.selection.select_all();
    refresh(ui, st);
}

pub fn expand_all(ui: &MainWindow, st: &mut State) {
    if st.containers.search.is_empty() {
        st.containers.collapsed.clear();
        save_collapsed(st);
        refresh(ui, st);
    }
}

/// Selects the next container or group whose name starts with `c`; false when none does.
pub fn select_by_initial(ui: &MainWindow, st: &mut State, c: char, backwards: bool) -> bool {
    let named: Vec<(Target, String)> =
        st.containers.targets.iter().filter_map(|t| target_name(st, t).map(|n| (t.clone(), n))).collect();
    let names: HashMap<Target, &str> = named.iter().map(|(t, n)| (t.clone(), n.as_str())).collect();
    if st.containers.selection.select_by_initial(c, backwards, &names).is_none() {
        return false;
    }
    refresh(ui, st);
    reveal(ui, st);
    true
}

pub fn is_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Containers
}

fn line(
    mut cells: [String; 10],
    m: Metrics,
    expanded: Option<bool>,
    status_tint: i32,
) -> ContainerLine {
    let pair = |v: Option<(u64, u64)>| {
        v.map(|(a, b)| format!("{} / {}", format_rate_bytes(a as f64), format_rate_bytes(b as f64)))
            .unwrap_or_else(dash)
    };
    cells[3] = m.cpu.map(|v| format!("{v:.1}%")).unwrap_or_else(dash);
    cells[4] = m.memory.map(format_bytes).unwrap_or_else(dash);
    cells[5] = pair(m.disk);
    cells[6] = pair(m.network);
    let rate = |v: Option<(u64, u64)>| v.map_or(0., |(a, b)| a as f64 + b as f64);
    ContainerLine {
        cells: vec_model(cells.into_iter().map(Into::into).collect()),
        group: expanded.is_some(),
        expanded: expanded.unwrap_or(false),
        bands: vec_model(vec![
            heat_band(HeatMetric::Cpu, m.cpu.unwrap_or_default()) as i32,
            heat_band(HeatMetric::Memory, m.memory.unwrap_or_default() as f64) as i32,
            heat_band(HeatMetric::Disk, rate(m.disk)) as i32,
            heat_band(HeatMetric::Network, rate(m.network)) as i32,
        ]),
        status_tint,
        selected: false,
        memory_tip: m
            .limit
            .map(|n| format!("Memory limit: {}", format_bytes(n)))
            .unwrap_or_default()
            .into(),
    }
}

fn dash() -> String {
    "–".into()
}

fn render_row(row: &Container) -> ContainerLine {
    let ports = if row.ports.len() > 2 {
        format!("{} (+{})", row.ports[0], row.ports.len() - 1)
    } else {
        row.ports.join(", ")
    };
    let status = if row.health.is_empty() {
        row.state.label().into()
    } else {
        format!("{} ({})", row.state.label(), row.health)
    };
    line(
        [
            row.runtime.label().into(),
            row.name.clone(),
            row.key.id.chars().take(12).collect(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            row.command.clone(),
            status,
            ports,
        ],
        row.metrics,
        None,
        match row.state {
            ContainerState::Running if row.health == "unhealthy" => 2,
            ContainerState::Running => 0,
            ContainerState::Dead => 2,
            ContainerState::Restarting => 3,
            _ => 1,
        },
    )
}

pub fn refresh_if_changed(ui: &MainWindow, st: &mut State) {
    if !st.window_visible || !is_view(st) {
        return;
    }
    let Some(listing) = st.backend.containers.as_ref().map(|p| p.listing()) else { return };
    if !Arc::ptr_eq(&listing.rows, &st.containers.listing.rows)
        || listing.message != st.containers.listing.message
        || listing.failed != st.containers.listing.failed
    {
        refresh(ui, st);
    }
}

pub fn refresh(ui: &MainWindow, st: &mut State) {
    let v = &mut st.containers;
    if let Some(provider) = st.backend.containers.as_ref() {
        v.listing = provider.listing();
    }
    let mut lines = vec![];
    let mut vis = vec![];
    v.targets.clear();
    for g in groups(&v.listing.rows, &v.search, &v.collapsed, v.sort) {
        let name = if g.key.1.is_empty() { "Ungrouped" } else { &g.key.1 };
        let mut cells: [String; 10] = Default::default();
        if !g.key.1.is_empty() {
            cells[0] = g.members[0].runtime.label().into();
        }
        cells[1] = name.into();
        cells[8] = format!("{}/{} running", g.running, g.members.len());
        lines.push(line(cells, g.metrics, Some(g.expanded), 1));
        let hidden = if g.expanded { vec![] } else { g.members.iter().map(|r| Target::Row(r.key.clone())).collect() };
        vis.push(Vis { key: Some(Target::Group(g.key.clone())), group: None, hidden, depth: 0, has_children: true, expanded: g.expanded });
        v.targets.push(Target::Group(g.key));
        if g.expanded {
            for row in g.shown {
                lines.push(render_row(row));
                vis.push(Vis { key: Some(Target::Row(row.key.clone())), group: None, hidden: vec![], depth: 1, has_children: false, expanded: false });
                v.targets.push(Target::Row(row.key.clone()));
            }
        }
    }
    v.selection.set_rows(vis);
    for (i, (item, target)) in lines.iter_mut().zip(&v.targets).enumerate() {
        item.selected = v.selection.is_selected(target) || (item.group && v.selection.parent_selected(i));
    }
    // Keep model rows stable when the text and metrics are unchanged.
    for (i, item) in lines.iter_mut().enumerate() {
        if let Some(prev) = v.model.row_data(i) {
            if prev.cells.iter().eq(item.cells.iter()) {
                item.cells = prev.cells;
            }
            if prev.bands.iter().eq(item.bands.iter()) {
                item.bands = prev.bands;
            }
        }
    }
    let lines_empty = lines.is_empty();
    sync_model(&v.model, lines);
    ui.set_container_message(v.listing.message.as_str().into());
    ui.set_container_message_error(v.listing.failed);
    ui.set_container_empty_text(if lines_empty && !v.search.trim().is_empty() { "No matches" } else { "" }.into());
    publish_viewport(st);
}

fn publish_viewport(st: &State) {
    if !is_view(st) {
        return;
    }
    if let Some(p) = st.backend.containers.as_ref() {
        let (first, count) = st.containers.viewport;
        p.set_stats_rows(
            st.containers
                .targets
                .iter()
                .skip(first)
                .take(count)
                .filter_map(|r| match r {
                    Target::Row(key) => Some(key.clone()),
                    _ => None,
                })
                .collect(),
        );
    }
}

fn contains(target: &Target, r: &Container) -> bool {
    match target {
        Target::Row(key) => &r.key == key,
        Target::Group((socket, group)) => {
            if group.is_empty() {
                r.group.is_none()
            } else {
                &r.key.socket == socket && r.group.as_ref() == Some(group)
            }
        }
    }
}

/// Containers covered by any of `targets`, in listing order.
fn members(st: &State, targets: &[Target]) -> Vec<Container> {
    st.containers.listing.rows.iter().filter(|r| targets.iter().any(|t| contains(t, r))).cloned().collect()
}

fn target_name(st: &State, target: &Target) -> Option<String> {
    match target {
        Target::Group(key) => Some(group_name(key).to_owned()),
        Target::Row(key) => st.containers.listing.rows.iter().find(|r| &r.key == key).map(|r| r.name.clone()),
    }
}

fn group_name(key: &(String, String)) -> &str {
    if key.1.is_empty() {
        "Ungrouped"
    } else {
        &key.1
    }
}

fn open_menu(ui: &MainWindow, st: &mut State, i: usize, x: f32, y: f32) {
    let Some(target) = st.containers.targets.get(i).cloned() else { return };
    if st.containers.selection.is_selected(&target) {
        st.containers.selection.focus_selected(&target);
    } else {
        st.containers.selection.select(Some(target));
    }
    let chosen = st.containers.selection.selected_keys();
    let rows = members(st, &chosen);
    let group = chosen.iter().any(|t| matches!(t, Target::Group(_)));
    let many = group || chosen.len() > 1;
    let single = |item: Item| if many { item.disabled("Select a single container") } else { item };
    let mut items = vec![Item::action("container.name", "Copy name")];
    if !group {
        items.push(Item::action("container.id", "Copy ID"));
        items.push(single(Item::action("container.logs", "View logs")));
        items.push(single(Item::action("container.config", "View config")));
        items.push(Item::sep());
    }
    let paused = !group && !rows.is_empty() && rows.iter().all(|row| row.state == ContainerState::Paused);
    for (idx, action) in ACTIONS.into_iter().enumerate().take(if group { 3 } else { 6 }) {
        if (action == Action::Pause && paused) || (action == Action::Resume && !paused) {
            continue;
        }
        let label = if many { format!("{} all", action.label()) } else { action.label().into() };
        let mut item = Item::action(&format!("container.{idx}"), &label);
        if !rows.iter().any(|r| action.allows(r.state)) {
            item = item.disabled("No container is in the required state.");
        }
        items.push(item);
    }
    if !group {
        items.push(Item::sep());
        let label = if many { "Delete containers" } else { "Delete container" };
        let mut item = Item::action("container.delete", label);
        if !rows.iter().any(|r| Action::Delete.allows(r.state)) {
            item = item.disabled("No container can be deleted.");
        }
        items.push(item);
    }
    st.containers.context = chosen;
    refresh(ui, st);
    st.ctx_target = CtxTarget::None;
    open_context(ui, st, items, x, y);
}

pub fn context_action(ui: &MainWindow, st: &mut State, id: &str) {
    let chosen = std::mem::take(&mut st.containers.context);
    if chosen.is_empty() {
        return;
    }
    let mut rows = members(st, &chosen);
    let name = match chosen.as_slice() {
        [only] => target_name(st, only).unwrap_or_default(),
        _ => format!("{} selected items", chosen.len()),
    };
    match id {
        "name" => {
            let names: Vec<String> = chosen.iter().filter_map(|t| target_name(st, t)).collect();
            ui.invoke_copy_to_clipboard(names.join("\n").into());
        }
        "id" => {
            let ids: Vec<String> = chosen
                .iter()
                .filter_map(|t| match t {
                    Target::Row(k) => Some(k.id.clone()),
                    Target::Group(_) => None,
                })
                .collect();
            ui.invoke_copy_to_clipboard(ids.join("\n").into());
        }
        "logs" if chosen.len() == 1 => {
            if let Some(row) = rows.pop() {
                logs(ui, st, row);
            }
        }
        "config" if chosen.len() == 1 => {
            if let Some(row) = rows.pop() {
                config(ui, st, row);
            }
        }
        "delete" if chosen.iter().all(|t| matches!(t, Target::Row(_))) => request_delete(ui, st, rows),
        _ => {
            let Some(action) = id.parse::<usize>().ok().and_then(|i| ACTIONS.get(i)).copied()
            else {
                return;
            };
            let total = rows.len();
            rows.retain(|r| action.allows(r.state));
            if rows.is_empty() {
                return;
            }
            let group = chosen.iter().any(|t| matches!(t, Target::Group(_)));
            if group || (action == Action::Kill && st.settings.confirm_destructive) {
                let skipped = total - rows.len();
                let mut body =
                    format!("{} {} container(s) in: {name}?", action.label(), rows.len());
                if skipped > 0 {
                    body.push_str(&format!(
                        "\n{skipped} container(s) will be skipped because of their state."
                    ));
                }
                st.containers.pending = Some((rows, action));
                show_confirm(ui, "Container action", &body, action.label());
            } else {
                perform(ui, st, (rows, action));
            }
        }
    }
}

pub fn confirmed(ui: &MainWindow, st: &mut State, ok: bool) {
    if let Some(batch) = st.containers.pending.take().filter(|_| ok) {
        perform(ui, st, batch);
    }
}

fn work(
    ui: &MainWindow,
    st: &mut State,
    run: impl FnOnce(Arc<dyn ContainerProvider>) -> JobResult + Send + 'static,
) {
    if st.containers.busy {
        return;
    }
    let Some(provider) = st.backend.containers.clone() else { return };
    st.containers.busy = true;
    let ready = st.containers.ready.clone();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        *ready.lock().unwrap() = Some(run(provider));
        let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_container_ready());
    });
}

/// Runs `action` on one container.
pub fn act(ui: &MainWindow, st: &mut State, row: Container, action: Action) {
    perform(ui, st, (vec![row], action));
}

fn perform(ui: &MainWindow, st: &mut State, (rows, action): Batch) {
    let timeout = st.settings.container_stop_timeout;
    work(ui, st, move |p| run_batch(&*p, rows, action, timeout));
}

fn run_batch(p: &dyn ContainerProvider, rows: Vec<Container>, action: Action, timeout: i32) -> JobResult {
    let results = p.perform_many(&rows, action, timeout);
    p.refresh();
    let failures: Vec<_> = rows
        .iter()
        .zip(results)
        .filter_map(|(r, result)| result.err().map(|e| (r.name.clone(), e)))
        .collect();
    if failures.is_empty() {
        return Ok(ResultData::Action);
    }
    let verb = action.label().to_lowercase();
    if rows.len() == 1 {
        Err(error_view(&verb, &failures[0].0, "", &failures[0].1))
    } else {
        Err(batch_error_view(&verb, "containers", rows.len(), &failures))
    }
}

/// Confirms with the desktop's dialog when there is one, otherwise with the in-app dialog.
fn request_delete(ui: &MainWindow, st: &mut State, mut rows: Vec<Container>) {
    rows.retain(|r| Action::Delete.allows(r.state));
    if rows.is_empty() {
        return;
    }
    let (title, subject) = match rows.as_slice() {
        [only] => ("Delete container", format!("{}/{}", only.runtime.label(), only.name)),
        _ => ("Delete containers", format!("{} containers", rows.len())),
    };
    let mut body = format!("Permanently delete {subject}? This cannot be undone.");
    let live = [ContainerState::Running, ContainerState::Paused, ContainerState::Restarting];
    if rows.iter().any(|r| live.contains(&r.state)) {
        body.push_str("\nContainers that are still running will be stopped.");
    }
    let timeout = st.settings.container_stop_timeout;
    let Some(confirm) = st.backend.confirm.clone() else {
        st.containers.pending = Some((rows, Action::Delete));
        show_confirm(ui, title, &body, "Delete");
        return;
    };
    work(ui, st, move |p| {
        let answer = confirm.confirm(title, &body, "Delete");
        match answer {
            Some(true) => run_batch(&*p, rows, Action::Delete, timeout),
            Some(false) => Ok(ResultData::Action),
            None => Ok(ResultData::Confirm((rows, Action::Delete), body)),
        }
    });
}

fn inspect_error(what: &str, row: &Container, error: &ActionError) -> ErrorView {
    error_view(what, &row.name, "", error)
}

fn logs(ui: &MainWindow, st: &mut State, row: Container) {
    if st.containers.busy {
        return;
    }
    st.containers.service_log_key = None;
    st.containers.dialog_row = Some(row.clone());
    ui.set_dialog_title(format!("Logs: {}", row.name).into());
    if ui.get_dialog() != 6 {
        set_logs(ui, st, "Loading…".into());
    }
    ui.set_dialog(6);
    work(ui, st, move |p| {
        p.logs(&row, crate::dialogs_ui::LOG_LINES)
            .map(ResultData::Logs)
            .map_err(|e| inspect_error("read the logs of", &row, &e))
    });
}

fn config(ui: &MainWindow, st: &mut State, row: Container) {
    if st.containers.busy {
        return;
    }
    ui.set_dialog_title(format!("Config: {}", row.name).into());
    ui.set_container_fields(vec_model(vec![vec_model(vec!["Loading…".into(), "".into()])]));
    ui.set_dialog(7);
    work(ui, st, move |p| {
        p.config(&row).map(ResultData::Config).map_err(|e| inspect_error("inspect", &row, &e))
    });
}

fn set_logs(ui: &MainWindow, st: &mut State, text: String) {
    st.logs_text = if text.trim().is_empty() { "No log entries were found.".into() } else { text };
    ui.set_logs_text(st.logs_text.as_str().into());
}

pub fn service_logs(st: &mut State, key: &str) {
    st.containers.dialog_row = None;
    st.containers.service_log_key = Some(key.into());
}

pub fn close(ui: &MainWindow, st: &mut State) {
    st.containers.dialog_row = None;
    st.containers.service_log_key = None;
    ui.set_container_fields(ModelRc::default());
    ui.set_logs_text("".into());
    st.logs_text.clear();
}

pub fn wire(ui: &MainWindow, st: &Shared) {
    {
        let mut s = st.borrow_mut();
        s.containers.collapsed = s
            .store
            .load_expanded(VIEW)
            .into_iter()
            .filter_map(|k| k.split_once('\n').map(|(a, b)| (a.into(), b.into())))
            .collect();
        ui.set_container_rows(ModelRc::from(s.containers.model.clone()));
        ui.set_container_widths(ModelRc::from(s.containers.widths.clone()));
    }
    on!(ui, st, on_container_select, |ui, s, i, ctrl, shift| {
        let Some(target) = s.containers.targets.get(i as usize).cloned() else { return };
        s.containers.selection.click(target.clone(), ctrl, shift);
        if let Target::Group(key) = target {
            if s.settings.single_click_expand && !ctrl && !shift {
                toggle_group(&mut s, key);
            }
        }
        refresh(&ui, &mut s);
    });
    on!(ui, st, on_container_toggle, |ui, s, i| {
        if let Some(Target::Group(key)) = s.containers.targets.get(i as usize).cloned() {
            toggle_group(&mut s, key);
            refresh(&ui, &mut s);
        }
    });
    on!(ui, st, on_container_double_click, |ui, s, i| {
        if s.settings.single_click_expand {
            return;
        }
        if let Some(Target::Group(key)) = s.containers.targets.get(i as usize).cloned() {
            toggle_group(&mut s, key);
            refresh(&ui, &mut s);
        }
    });
    on!(ui, st, on_container_context, |ui, s, i, x, y| {
        open_menu(&ui, &mut s, i as usize, x, y);
    });
    on!(ui, st, on_container_sort, |ui, s, i| {
        let Some(column) = HEADERS.get(i as usize).copied().flatten() else { return };
        let descending = s.containers.sort.map_or(
            matches!(column, Column::Cpu | Column::Memory | Column::Disk | Column::Network),
            |(c, d)| c == column && !d,
        );
        s.containers.sort = Some((column, descending));
        ui.set_container_sort_column(i);
        ui.set_container_sort_direction(if descending { 2 } else { 1 });
        refresh(&ui, &mut s);
    });
    let state = st.clone();
    ui.on_container_resize(move |i, w| {
        if (0..10).contains(&i) {
            state.borrow().containers.widths.set_row_data(i as usize, w.clamp(50., 600.));
        }
    });
    let state = st.clone();
    ui.on_container_viewport(move |first, count| {
        let state = state.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            let mut s = state.borrow_mut();
            s.containers.viewport = (first.max(0) as usize, count.max(0) as usize);
            s.containers.selection.page_rows = count.max(1) as usize;
            publish_viewport(&s);
        });
    });
    on!(ui, st, on_container_copy, |ui, _s, selected| {
        let text = ui
            .get_container_fields()
            .iter()
            .enumerate()
            .filter(|(i, _)| selected < 0 || *i == selected as usize)
            .map(|(_, row)| row.iter().map(|cell| cell.to_string()).collect::<Vec<_>>().join("\t"))
            .collect::<Vec<_>>()
            .join("\n");
        ui.invoke_copy_to_clipboard(text.into());
    });
    on!(ui, st, on_logs_refresh, |ui, s| {
        if let Some(row) = s.containers.dialog_row.clone() {
            logs(&ui, &mut s, row);
        } else if let Some(key) = s.containers.service_log_key.clone() {
            crate::dialogs_ui::service_logs(&ui, &mut s, &key);
        }
    });
    on!(ui, st, on_container_ready, |ui, s| {
        let result = s.containers.ready.lock().unwrap().take();
        s.containers.busy = false;
        match result {
            Some(Ok(ResultData::Logs(text)))
                if s.containers.dialog_row.is_some() && ui.get_dialog() == 6 =>
            {
                set_logs(&ui, &mut s, text)
            }
            Some(Ok(ResultData::Config(fields))) if ui.get_dialog() == 7 => ui
                .set_container_fields(vec_model(
                    fields
                        .into_iter()
                        .map(|(name, value)| vec_model(vec![name.into(), value.into()]))
                        .collect(),
                )),
            Some(Ok(ResultData::Action)) => s.handle.refresh_now(),
            Some(Ok(ResultData::Confirm(batch, body))) => {
                let title = if batch.0.len() == 1 { "Delete container" } else { "Delete containers" };
                s.containers.pending = Some(batch);
                show_confirm(&ui, title, &body, "Delete");
            }
            Some(Err(err)) => {
                s.handle.refresh_now();
                crate::dialogs_ui::show_error(&ui, &mut s, err);
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_rows_use_process_heat_bands_and_expansion_state() {
        let metrics =
            Metrics { cpu: Some(7.5), memory: Some(600 * 1024 * 1024), ..Metrics::default() };
        let group = line(Default::default(), metrics, Some(true), 1);
        assert!(group.group && group.expanded);
        assert_eq!(group.bands.iter().collect::<Vec<_>>(), [2, 2, 0, 0]);
        let child = line(Default::default(), metrics, None, 1);
        assert!(!child.group && !child.expanded);
    }
}
