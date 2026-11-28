//! Dialogs and actions: confirmation, error, priority, affinity, signal picker, details, logs,
//! plus the context-menu actions that trigger them.
use crate::app::{begin_authentication, push_demand, select_tab, show_confirm, show_modal, CtxTarget, DetailsState, LastKnown, Pending, RetryAction, Shared, State, DETAIL_SECTIONS};
use crate::dialogs::*;
use crate::listviews::{action_label, apply_action, parse_action};
use crate::pages::{self, sync_model};
use crate::{AffinityCpu, ErrRow, MainWindow, SignalRow};
use btm_core::demand::{DetailSection, Tab};
use btm_core::model::CoreClass;
use btm_core::process::{ProcKey, ProcessRow};
use btm_core::providers::{ServiceInfo, ServiceScope};
use btm_core::error::PrivilegeState;
use btm_core::traits::{CpuSet, DetailBody, Signal};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

macro_rules! on {
    ($ui:expr, $state:expr, $reg:ident, |$w:ident, $st:pat_param $(, $arg:ident)*| $body:block) => {{
        let (weak, s) = ($ui.as_weak(), $state.clone());
        $ui.$reg(move |$($arg),*| {
            let Some($w) = weak.upgrade() else { return };
            let $st = s.borrow_mut();
            $body
        });
    }};
}

fn ss(s: &str) -> SharedString {
    SharedString::from(s)
}

fn vec_model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

pub fn is_context_action(id: &str) -> bool {
    ["ctx.", "st.", "svc.", "g.", "col.", "journal.", "container.", "cron."].iter().any(|p| id.starts_with(p))
}

fn label_of(r: &ProcessRow) -> String {
    format!("{} (PID {})", if r.name.is_empty() { "process" } else { r.name.as_str() }, r.key.pid)
}

fn details_title(name: &str, pid: u32, gone: bool) -> String {
    if gone {
        format!("Details: {name} (PID: PID NO LONGER EXISTS)")
    } else {
        format!("Details: {name} (PID {pid})")
    }
}

fn descendants(rows: &[ProcessRow], pid: u32) -> std::collections::HashSet<u32> {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![pid];
    while let Some(p) = stack.pop() {
        for r in rows.iter().filter(|r| r.ppid == p && r.key.pid != p) {
            if seen.insert(r.key.pid) {
                stack.push(r.key.pid);
            }
        }
    }
    seen
}

pub fn close_dialog(ui: &MainWindow, st: &mut State) {
    crate::containerview::close(ui, st);
    ui.set_dialog(0);
    st.details = None;
    st.dialog_target = None;
    st.dialog_group.clear();
    push_demand(st);
    ui.invoke_refocus();
}

/// Checks permission before opening an action; shows why it is refused.
fn allowed(ui: &MainWindow, st: &State, row: &ProcessRow) -> bool {
    match st.backend.controller.can_act_on(row, st.privilege) {
        btm_core::error::Allowed::Yes => true,
        btm_core::error::Allowed::No(why) => {
            show_modal(ui, "Not allowed", &format!("{}: {why}.", label_of(row)));
            false
        }
    }
}

// ---- errors -----------------------------------------------------------------------------------------

pub fn show_error(ui: &MainWindow, st: &mut State, v: ErrorView) {
    show_error_with(ui, st, v, None);
}

/// Shows an error whose action can be repeated as administrator through `retry`.
pub fn show_error_with(ui: &MainWindow, st: &mut State, v: ErrorView, retry: Option<RetryAction>) {
    let rows = v.rows.iter().map(|(p, t, f)| ErrRow { pid: ss(p), text: ss(t), failed: *f }).collect();
    sync_model(&st.models.err_rows, rows);
    ui.set_dialog_title(ss(&v.title));
    ui.set_err_detail(ss(&v.detail));
    ui.set_err_hint(ss(&v.hint));
    ui.set_err_detailed(v.detailed);
    let can_authenticate = matches!(st.privilege, PrivilegeState::Standard | PrivilegeState::Lost);
    ui.set_err_can_retry(v.can_retry && retry.is_some() && can_authenticate);
    st.retry = retry;
    st.error_copy = v.copy_text;
    ui.set_dialog(4);
}

// ---- signals ----------------------------------------------------------------------------------------

fn system_process_warning(services: &[ServiceInfo], mut pids: impl Iterator<Item = u32>) -> &'static str {
    if pids.any(|pid| pid == 1 || services.iter().any(|s| s.scope == ServiceScope::System && s.pid == Some(pid))) {
        "\nWARNING: this is a system process, killing it may cause system instability or crashes"
    } else {
        ""
    }
}

/// Ask for confirmation when needed, then send.
pub fn request_signal(ui: &MainWindow, st: &mut State, key: ProcKey, sig: Signal, tree: bool) {
    let Some(row) = pages::row_for(st, key) else { return };
    if !allowed(ui, st, &row) {
        return;
    }
    let p = Pending { key, sig, tree };
    if st.settings.confirm_destructive {
        let label = label_of(&row);
        if tree {
            let children = descendants(&st.snap.processes.rows, key.pid);
            let warning = system_process_warning(&st.snap.services, std::iter::once(key.pid).chain(children.iter().copied()));
            let n = children.len();
            st.pending = Some(p);
            show_confirm(ui, "End process tree", &format!("Send {} to {label} and its {n} descendant process(es)?{warning}", sig.name()), "End tree");
            return;
        }
        let warning = if matches!(sig, Signal::Kill | Signal::Term) { system_process_warning(&st.snap.services, std::iter::once(key.pid)) } else { "" };
        if sig.is_destructive() || !warning.is_empty() {
            let body = if sig == Signal::Kill { "SIGKILL ends the process immediately; unsaved data is lost.".to_string() } else { format!("Send {} to the process?", sig.name()) };
            st.pending = Some(p);
            show_confirm(ui, &format!("Send {} to {label}?", sig.name()), &format!("{body}{warning}"), "Send");
            return;
        }
    }
    perform_signal(ui, st, p);
}

/// Signals every selected process, asking for confirmation first when needed.
pub fn request_signal_selected(ui: &MainWindow, st: &mut State, sig: Signal) {
    let (ports, users) = (pages::is_ports_view(st), pages::is_users_view(st));
    let keys = if ports {
        pages::selected_port_keys(st)
    } else if users {
        st.users.selected_keys()
    } else {
        st.proc.selected_keys()
    };
    let focused = if ports {
        None
    } else if users {
        st.users.selected
    } else {
        st.proc.selected
    };
    if keys.len() > 1 {
        request_signals(ui, st, keys, sig);
    } else if let Some(key) = keys.first().copied().or(focused) {
        request_signal(ui, st, key, sig, false);
    }
}

fn request_signals(ui: &MainWindow, st: &mut State, keys: Vec<ProcKey>, sig: Signal) {
    let permitted: Vec<ProcKey> = keys
        .into_iter()
        .filter(|k| pages::row_for(st, *k).is_some_and(|r| st.backend.controller.can_act_on(&r, st.privilege).is_yes()))
        .collect();
    if permitted.is_empty() {
        show_modal(ui, "Not allowed", "None of the selected processes can be signalled.");
        return;
    }
    if st.settings.confirm_destructive {
        let warning = if matches!(sig, Signal::Kill | Signal::Term) { system_process_warning(&st.snap.services, permitted.iter().map(|k| k.pid)) } else { "" };
        if sig.is_destructive() || !warning.is_empty() {
            let n = permitted.len();
            let body = if sig == Signal::Kill { "SIGKILL ends the processes immediately; unsaved data is lost.".to_string() } else { format!("Send {} to the selected processes?", sig.name()) };
            st.pending_many = Some((permitted, sig));
            show_confirm(ui, &format!("Send {} to {n} processes?", sig.name()), &format!("{body}{warning}"), "Send");
            return;
        }
    }
    perform_signals(ui, st, permitted, sig);
}

pub fn perform_signals(ui: &MainWindow, st: &mut State, keys: Vec<ProcKey>, sig: Signal) {
    let results: Vec<_> = keys.iter().map(|k| (k.pid, st.backend.controller.signal(*k, sig))).collect();
    let label = format!("{} selected processes", keys.len());
    if let Some(v) = tree_error_view(&sig.name(), &label, &results) {
        show_error_with(ui, st, v, None);
    }
    st.handle.refresh_now();
}

pub fn perform_signal(ui: &MainWindow, st: &mut State, p: Pending) {
    let Some(row) = pages::row_for(st, p.key) else { return };
    let label = label_of(&row);
    if p.tree {
        let res = st.backend.controller.signal_tree(p.key, p.sig);
        if let Some(v) = tree_error_view(&p.sig.name(), &label, &res) {
            show_error_with(ui, st, v, Some(RetryAction::Signal(p)));
        }
    } else if let Err(e) = st.backend.controller.signal(p.key, p.sig) {
        let v = error_view(&format!("send {} to", p.sig.name()), &label, &format!("{}, {}", p.key.pid, p.sig.name()), &e);
        show_error_with(ui, st, v, Some(RetryAction::Signal(p)));
    }
    st.handle.refresh_now();
}

fn open_signal_picker(ui: &MainWindow, st: &mut State, key: ProcKey) {
    let Some(row) = pages::row_for(st, key) else { return };
    if !allowed(ui, st, &row) {
        return;
    }
    st.dialog_target = Some(key);
    ui.set_dialog_title(ss(&format!("Send signal to {}", label_of(&row))));
    ui.set_signal_rows(vec_model(all_signals().into_iter().map(|(n, name, desc)| SignalRow { number: n, name: ss(&name), desc: ss(&desc) }).collect()));
    ui.set_dialog(3);
}

// ---- priority / affinity -----------------------------------------------------------------------------

pub fn open_nice(ui: &MainWindow, st: &mut State, key: ProcKey) {
    let Some(row) = pages::row_for(st, key) else { return };
    if !allowed(ui, st, &row) {
        return;
    }
    st.dialog_target = Some(key);
    ui.set_dialog_title(ss(&format!("Set priority: {}", label_of(&row))));
    ui.set_nice_initial(row.nice);
    ui.set_dialog(1);
}

fn apply_nice(ui: &MainWindow, st: &mut State, nice: i32, set_io: bool, class: i32, level: i32) {
    let io = set_io.then(|| (class, level.clamp(0, 7) as u8));
    if !st.dialog_group.is_empty() {
        apply_to_group(ui, st, "set the priority of", |controller, key| {
            controller.set_nice(key, nice)?;
            if let Some((class, level)) = io {
                controller.set_ioprio(key, io_class_from_index(class), level)?;
            }
            Ok(())
        });
        return;
    }
    let Some(key) = st.dialog_target else { return };
    let Some(row) = pages::row_for(st, key) else { return };
    let label = label_of(&row);
    let retry = RetryAction::Nice { key, nice, io };
    if let Err(e) = st.backend.controller.set_nice(key, nice) {
        let v = error_view("set the priority of", &label, &format!("{}, {}", key.pid, nice), &e);
        show_error_with(ui, st, v, Some(retry));
        return;
    }
    if set_io {
        if let Err(e) = st.backend.controller.set_ioprio(key, io_class_from_index(class), level.clamp(0, 7) as u8) {
            let v = error_view("set the I/O priority of", &label, &format!("{}, {}", key.pid, level), &e);
            show_error_with(ui, st, v, Some(retry));
            return;
        }
    }
    close_dialog(ui, st);
    st.handle.refresh_now();
}

fn sync_affinity(ui: &MainWindow, st: &State) {
    let rows = st
        .affinity
        .iter()
        .map(|c| AffinityCpu {
            index: c.index as i32,
            label: ss(&format!("CPU {}", c.index)),
            badge: ss(&c.class.badge().map(|b| b.to_string()).unwrap_or_default()),
            tint: match c.class {
                CoreClass::Performance => 8,
                CoreClass::Efficiency => 9,
                CoreClass::Unknown => 0,
            },
            checked: c.checked,
        })
        .collect();
    sync_model(&st.models.affinity, rows);
    ui.set_affinity_count(selected_count(&st.affinity) as i32);
    ui.set_affinity_classes(has_classes(&st.affinity));
}

pub fn open_affinity(ui: &MainWindow, st: &mut State, key: ProcKey) {
    let Some(row) = pages::row_for(st, key) else { return };
    if !allowed(ui, st, &row) {
        return;
    }
    let Some(cpu) = st.snap.devices.iter().find(|d| d.kind == btm_core::model::DeviceKind::Cpu) else {
        show_modal(ui, "Set affinity", "No processor information is available.");
        return;
    };
    st.affinity = cpu_choices(cpu);
    st.dialog_target = Some(key);
    ui.set_dialog_title(ss(&format!("Set affinity: {}", label_of(&row))));
    sync_affinity(ui, st);
    ui.set_dialog(2);
}

fn apply_affinity(ui: &MainWindow, st: &mut State) {
    let Some(set) = to_cpuset(&st.affinity) else { return };
    if !st.dialog_group.is_empty() {
        apply_to_group(ui, st, "set the affinity of", |controller, key| controller.set_affinity(key, &set));
        return;
    }
    let Some(key) = st.dialog_target else { return };
    set_affinity_of(ui, st, key, set);
}

fn set_affinity_of(ui: &MainWindow, st: &mut State, key: ProcKey, set: CpuSet) {
    let Some(row) = pages::row_for(st, key) else { return };
    if let Err(e) = st.backend.controller.set_affinity(key, &set) {
        let v = error_view("set the affinity of", &label_of(&row), &format!("{}, {:?}", key.pid, set.0), &e);
        show_error_with(ui, st, v, Some(RetryAction::Affinity { key, cpus: set }));
        return;
    }
    close_dialog(ui, st);
}

fn apply_to_group(
    ui: &MainWindow,
    st: &mut State,
    action: &str,
    apply: impl Fn(&dyn btm_core::traits::ProcessController, ProcKey) -> Result<(), btm_core::error::ActionError>,
) {
    let keys = std::mem::take(&mut st.dialog_group);
    let failures: Vec<_> = keys.iter().filter_map(|&key| {
        let failure = match pages::row_for(st, key) {
            Some(row) => match st.backend.controller.can_act_on(&row, st.privilege) {
                btm_core::error::Allowed::Yes => apply(st.backend.controller.as_ref(), key).err(),
                btm_core::error::Allowed::No(why) => Some(btm_core::error::ActionError::new(action, None, Some(key.pid), why)),
            },
            None => Some(btm_core::error::ActionError::new(action, None, Some(key.pid), "Process is no longer running")),
        };
        failure.map(|err| (format!("PID {}", key.pid), err))
    }).collect();
    close_dialog(ui, st);
    if !failures.is_empty() {
        show_error(ui, st, batch_error_view(action, "processes", keys.len(), &failures));
    }
    st.handle.refresh_now();
}

/// Repeats an action that was refused, now that the session is elevated.
pub fn run_retry(ui: &MainWindow, st: &mut State, action: RetryAction) {
    match action {
        RetryAction::Signal(p) => perform_signal(ui, st, p),
        RetryAction::Nice { key, nice, io } => {
            st.dialog_target = Some(key);
            apply_nice(ui, st, nice, io.is_some(), io.map_or(0, |i| i.0), io.map_or(0, |i| i32::from(i.1)));
        }
        RetryAction::Affinity { key, cpus } => set_affinity_of(ui, st, key, cpus),
        RetryAction::Service { keys, action } => {
            let targets = keys.iter().filter_map(|k| pages::selected_service(st, k)).collect();
            perform_services(ui, st, targets, action);
        }
    }
}

// ---- details -----------------------------------------------------------------------------------------

pub fn open_details(ui: &MainWindow, st: &mut State, key: ProcKey) {
    let Some(row) = pages::row_for(st, key) else { return };
    let name = if row.name.is_empty() { "process".to_string() } else { row.name.clone() };
    st.details = Some(DetailsState {
        key,
        section: 0,
        search: String::new(),
        shown: vec![],
        titles: vec![],
        col_widths: vec![],
        name: name.clone(),
        gone: false,
        last: Default::default(),
    });
    st.prev_det.clear();
    while st.models.det_rows.row_count() > 0 {
        st.models.det_rows.remove(st.models.det_rows.row_count() - 1);
    }
    ui.set_dialog_title(ss(&details_title(&name, key.pid, false)));
    ui.set_det_gone(false);
    ui.set_det_sections(vec_model(DETAIL_SECTIONS.iter().map(|(_, l)| ss(l)).collect()));
    ui.set_det_section(0);
    ui.set_det_search(SharedString::default());
    ui.set_dialog(5);
    push_demand(st);
    refresh_details(ui, st);
}

/// Live refresh of the open details dialog (only the active section is collected).
pub fn refresh_details(ui: &MainWindow, st: &mut State) {
    if ui.get_dialog() != 5 {
        return;
    }
    let Some(d) = &st.details else { return };
    let (key, section, search) = (d.key, d.section.min(DETAIL_SECTIONS.len() - 1), d.search.to_lowercase());
    let sec = DETAIL_SECTIONS[section].0;
    // The process id alone could now belong to a newer process, so identity comes from the snapshot.
    let process = st.snap.processes.rows.iter().find(|r| r.key == key);
    let res = if process.is_some() { st.backend.details.details(key.pid, &[sec]) } else { Vec::new() };
    let mut rows: Vec<Vec<String>> = vec![];
    let mut columns: Vec<String> = vec![];
    let mut muted: Vec<bool> = vec![];
    let (mut kind, mut placeholder, mut can_auth) = (0, String::new(), false);
    let mut gone = false;
    match res.into_iter().next().map(|s| s.body) {
        None => {
            gone = true;
            let last = st.details.as_ref().and_then(|d| d.last.get(&section)).cloned();
            if let Some(last) = last {
                kind = last.kind;
                columns = last.columns;
                rows = last.rows;
                muted = last.muted;
            } else {
                kind = 2;
                placeholder = "The process no longer exists.".into();
            }
        }
        Some(DetailBody::Fields(f)) => {
            rows = f.into_iter().map(|(k, v)| vec![k, v]).collect();
            if let Some(process) = process.filter(|_| sec == DetailSection::General) {
                let (path, source) = st.icons.process_details(process);
                rows.push(vec!["Icon path".into(), path]);
                rows.push(vec!["Icon source".into(), source]);
            }
        }
        Some(DetailBody::Table { columns: c, rows: r }) => {
            kind = 1;
            columns = c;
            rows = r;
        }
        Some(DetailBody::CoreUsage(cores)) => {
            kind = 1;
            columns = vec!["Core".into(), "Usage".into()];
            muted = cores.iter().map(|c| c.percent.is_none()).collect();
            rows = cores
                .into_iter()
                .map(|c| vec![format!("CPU{}", c.cpu), c.percent.map_or("--".to_string(), |p| format!("{p:.0}%"))])
                .collect();
        }
        Some(DetailBody::NeedsPrivilege(msg)) => {
            kind = 2;
            placeholder = format!("{msg}\nRequires administrator rights.");
            can_auth = true;
        }
        Some(DetailBody::Unavailable(msg)) => {
            kind = 2;
            placeholder = format!("Not available: {msg}");
        }
    }
    if !gone && kind != 2 {
        if let Some(d) = &mut st.details {
            d.last.insert(section, LastKnown { kind, columns: columns.clone(), rows: rows.clone(), muted: muted.clone() });
        }
    }
    if !search.is_empty() {
        rows.retain(|r| r.iter().any(|c| crate::util::contains_folded(c, &search)));
    }
    let m = &st.models.det_rows;
    for (i, r) in rows.iter().enumerate() {
        if st.prev_det.get(i) != Some(r) {
            let cells = vec_model(r.iter().map(|c| ss(c)).collect());
            if i < m.row_count() {
                m.set_row_data(i, cells);
            } else {
                m.push(cells);
            }
        }
    }
    while m.row_count() > rows.len() {
        m.remove(m.row_count() - 1);
    }
    st.prev_det = rows.clone();
    let titles: Vec<String> = if kind == 0 { vec!["Property".into(), "Value".into()] } else { columns.clone() };
    let mut widths_changed = false;
    if let Some(d) = &mut st.details {
        if d.titles != titles {
            d.col_widths = default_col_widths(sec, &titles);
            d.titles = titles;
            widths_changed = true;
        }
    }
    if widths_changed {
        // Replacing the columns rebuilds the header cells, which would drop a drag in progress.
        ui.set_det_columns(vec_model(columns.iter().map(|c| ss(c)).collect()));
        push_column_widths(ui, st);
    }
    ui.set_det_muted(vec_model(muted));
    ui.set_det_kind(kind);
    ui.set_det_placeholder(ss(&placeholder));
    ui.set_det_can_auth(can_auth);
    ui.set_det_searchable(sec == btm_core::demand::DetailSection::Environment);
    ui.set_det_gone(gone);
    if let Some(d) = &mut st.details {
        d.shown = rows;
        if d.gone != gone {
            d.gone = gone;
            ui.set_dialog_title(ss(&details_title(&d.name, d.key.pid, gone)));
        }
    }
}

/// Debug output: the current details tab and the width of each of its columns, on one line.
fn print_details_layout(st: &State) {
    if !st.debug {
        return;
    }
    let Some(d) = &st.details else { return };
    let tab = DETAIL_SECTIONS[d.section.min(DETAIL_SECTIONS.len() - 1)].1;
    let cols: Vec<String> = d.titles.iter().zip(&d.col_widths).map(|(t, w)| format!("{t}: {w:.0}px")).collect();
    println!("[Details modal: {tab}] {}", cols.join(", "));
}

/// Starting column widths in pixels for each details section, from the first column on. Columns
/// that are not listed are sized to fit their title. The last column fills any remaining space.
const DEFAULT_COL_WIDTHS: &[(btm_core::demand::DetailSection, &[f32])] = &[
    (btm_core::demand::DetailSection::General, &[154.0]),
    (btm_core::demand::DetailSection::Environment, &[190.0]),
    (btm_core::demand::DetailSection::OpenFiles, &[75.0, 60.0]),
    (btm_core::demand::DetailSection::Network, &[70.0, 127.0]),
    (btm_core::demand::DetailSection::Threads, &[66.0, 250.0, 100.0]),
    (btm_core::demand::DetailSection::Memory, &[108.0]),
    (btm_core::demand::DetailSection::Limits, &[145.0]),
    (btm_core::demand::DetailSection::Namespaces, &[100.0, 170.0]),
    (btm_core::demand::DetailSection::Cgroup, &[121.0]),
    (btm_core::demand::DetailSection::CpuAffinity, &[100.0]),
    (btm_core::demand::DetailSection::FileLocks, &[60.0, 70.0, 70.0, 80.0, 85.0]),
];

fn default_col_widths(section: btm_core::demand::DetailSection, titles: &[String]) -> Vec<f32> {
    let preset = DEFAULT_COL_WIDTHS.iter().find(|(s, _)| *s == section).map_or(&[][..], |(_, w)| *w);
    titles.iter().enumerate().map(|(i, t)| preset.get(i).copied().unwrap_or_else(|| title_fit_width(t))).collect()
}

/// Narrowest width in pixels at which a column title fits without being cut off.
fn title_fit_width(title: &str) -> f32 {
    const TEXT_SIZE: f32 = 12.0;
    const CELL_PADDING: f32 = 8.0;
    const HANDLE: f32 = 6.0;
    let em: f32 = title
        .chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | 'I' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | '(' | ')' | '[' | ']' => 0.32,
            'm' | 'w' | 'M' | 'W' => 0.88,
            '@' | '%' | '&' => 0.9,
            ' ' => 0.3,
            c if c.is_ascii_uppercase() => 0.64,
            c if c.is_ascii_digit() => 0.56,
            _ => 0.58,
        })
        .sum();
    (em * TEXT_SIZE + 2.0 * CELL_PADDING + HANDLE).ceil()
}

fn push_column_widths(ui: &MainWindow, st: &State) {
    let Some(d) = &st.details else { return };
    ui.set_det_col_widths(vec_model(d.col_widths.clone()));
    ui.set_det_columns_width(d.col_widths.iter().sum());
}

// ---- startup / services ------------------------------------------------------------------------------

/// Enables or disables every selected startup entry, to the opposite of the focused one's state.
pub fn toggle_startup(ui: &MainWindow, st: &mut State) {
    let Some(lead) = pages::selected_startup(st) else { return };
    let Some(p) = st.backend.startup.as_ref() else { return };
    let new = !pages::effective_startup_enabled(st, &lead);
    let mut targets = pages::selected_startups(st);
    if targets.is_empty() {
        targets.push(lead);
    }
    let multi = targets.len() > 1;
    let (mut changed, mut attempted) = (false, 0);
    let mut failures = Vec::new();
    for e in &targets {
        if multi && pages::effective_startup_enabled(st, e) == new {
            continue;
        }
        attempted += 1;
        match p.set_enabled(e, new) {
            Ok(()) => {
                st.startup_overrides.insert(crate::listviews::startup_key(e), new);
                changed = true;
            }
            Err(err) => failures.push((e.name.clone(), err)),
        }
    }
    if changed {
        st.handle.refresh_slow();
        pages::refresh_startup(ui, st);
        pages::refresh_action(ui, st);
    }
    let v = match failures.as_slice() {
        [] => return,
        [(name, err)] if attempted == 1 => error_view("change", &format!("the startup entry \u{201C}{name}\u{201D}"), "", err),
        _ => batch_error_view(if new { "enable" } else { "disable" }, "startup entries", attempted, &failures),
    };
    show_error(ui, st, v);
}

pub fn go_to_process(ui: &MainWindow, st: &mut State, pid: Option<u32>) {
    let Some(pid) = pid else { return };
    select_tab(ui, st, Tab::Processes);
    let rows = st.snap.processes.rows.clone();
    if st.proc.reveal_pid(pid, &rows).is_some() {
        ui.set_search_open(false);
        st.search_open = false;
        ui.set_search_text(SharedString::default());
        pages::refresh_all(ui, st);
        pages::reveal_selection(ui, st);
    }
}

fn show_service(ui: &MainWindow, st: &mut State, s: &ServiceInfo) {
    st.services.scope = s.scope;
    st.services.select(Some(crate::listviews::service_key(s)));
    select_tab(ui, st, Tab::Services);
    pages::refresh_services(ui, st);
    pages::reveal_selection(ui, st);
}

pub fn go_to_journal_service(ui: &MainWindow, st: &mut State) {
    let Some(row) = st.models.journal.row_data(ui.get_journal_selected_row() as usize) else { return };
    match pages::service_of_journal(st, row.pid.as_str(), row.source.as_str()) {
        Some(s) => show_service(ui, st, &s),
        None => show_modal(ui, "Go to service", "The service for this entry is not available."),
    }
}

/// How many of the most recent journal lines the log dialog shows.
pub(crate) const LOG_LINES: usize = 300;

pub(crate) fn service_logs(ui: &MainWindow, st: &mut State, key: &str) {
    let Some(info) = pages::selected_service(st, key) else { return };
    let Some(p) = st.backend.services.as_ref() else { return };
    if !p.caps().logs || !p.actions(&info).contains(&btm_core::providers::ServiceAction::ViewLogs) { return; }
    match p.logs(&info, LOG_LINES) {
        Ok(text) => {
            crate::containerview::service_logs(st, key);
            st.logs_text = if text.trim().is_empty() { "No log entries were found for this service.".into() } else { text };
            ui.set_logs_text(ss(&st.logs_text));
            ui.set_dialog_title(ss(&format!("Logs: {}", info.name)));
            ui.set_dialog(6);
        }
        Err(e) => show_error(ui, st, error_view("read the logs of", &info.name, "", &e)),
    }
}

fn service_action(ui: &MainWindow, st: &mut State, key: &str, rest: &str) {
    let Some(info) = pages::selected_service(st, key) else { return };
    if rest == "go" {
        go_to_process(ui, st, info.pid);
        return;
    }
    if rest == "search" {
        open_target(ui, st, "Search online", &crate::util::search_url(st.settings.search_engine, &info.name));
        return;
    }
    if rest == "copypath" {
        match st.backend.services.as_ref().and_then(|p| p.config_path(&info)) {
            Some(path) => ui.invoke_copy_to_clipboard(ss(&path)),
            None => show_modal(ui, "Copy config path", "The service has no configuration file."),
        }
        return;
    }
    let Some(a) = parse_action(rest) else { return };
    if a == btm_core::providers::ServiceAction::ViewLogs {
        service_logs(ui, st, key);
        return;
    }
    let mut targets = pages::selected_services(st);
    if !targets.iter().any(|t| crate::listviews::service_key(t) == key) {
        targets = vec![info.clone()];
    }
    perform_services(ui, st, targets, a);
}

fn perform_services(ui: &MainWindow, st: &mut State, mut targets: Vec<ServiceInfo>, a: btm_core::providers::ServiceAction) {
    let Some(p) = st.backend.services.as_ref() else { return };
    let caps = p.caps();
    targets.retain(|t| crate::listviews::available_actions(t, &caps, &p.actions(t)).contains(&a));
    let retry = RetryAction::Service { keys: targets.iter().map(crate::listviews::service_key).collect(), action: a };
    let privilege = st.backend.privilege.state();
    if !privilege.is_elevated() && targets.iter().any(|t| p.needs_admin(t, a)) {
        st.after_auth = Some(retry);
        begin_authentication(ui, st);
        return;
    }
    let (mut changed, mut attempted) = (false, 0);
    let mut failures = Vec::new();
    for t in &targets {
        attempted += 1;
        match p.perform(t, a, &*st.backend.privilege) {
            Ok(()) => {
                let mut n = t.clone();
                apply_action(&mut n, a);
                st.service_overrides.insert(crate::listviews::service_key(t), n);
                changed = true;
            }
            Err(e) => failures.push((t.name.clone(), e)),
        }
    }
    if changed {
        st.handle.refresh_slow();
        pages::refresh_services(ui, st);
    }
    let what = action_label(a).to_lowercase();
    let v = match failures.as_slice() {
        [] => return,
        [(_, e)] if attempted == 1 => error_view(&format!("{what} the service"), &failures[0].0, "", e),
        _ => batch_error_view(&what, "services", attempted, &failures),
    };
    show_error_with(ui, st, v, Some(retry));
}

// ---- context menu dispatch ----------------------------------------------------------------------------

/// Opens a file, folder or web address with the desktop's default application.
fn open_target(ui: &MainWindow, st: &State, title: &str, target: &str) {
    let result = match st.backend.launcher.as_ref() {
        Some(launcher) => launcher.open(target),
        None => Err(btm_core::error::ActionError::new("open", None, None, "Opening is not supported on this platform.")),
    };
    if let Err(e) = result {
        show_modal(ui, title, &e.summary);
    }
}

pub fn context_action(ui: &MainWindow, st: &mut State, id: &str) {
    if pages::page_context_action(ui, st, id) {
        return;
    }
    let target = st.ctx_target.clone();
    if let Some(rest) = id.strip_prefix("svc.") {
        if let CtxTarget::Service(key) = target {
            service_action(ui, st, &key, rest);
        }
        return;
    }
    if let Some(rest) = id.strip_prefix("st.") {
        let Some(e) = pages::selected_startup(st) else { return };
        match rest {
            "toggle" => toggle_startup(ui, st),
            "open" => {
                if let Some(Err(err)) = st.backend.startup.as_ref().map(|p| p.open_location(&e)) {
                    let v = error_view("open the location of", &format!("\u{201C}{}\u{201D}", e.name), "", &err);
                    show_error(ui, st, v);
                }
            }
            "search" => open_target(ui, st, "Search online", &crate::util::search_url(st.settings.search_engine, &e.name)),
            _ => show_modal(
                ui,
                &format!("Properties: {}", e.name),
                &format!("Source: {}\nPath: {}\nCommand: {}\nStatus: {}", e.source.label(), e.path, e.command, if pages::effective_startup_enabled(st, &e) { "Enabled" } else { "Disabled" }),
            ),
        }
        return;
    }
    let rest = id.strip_prefix("ctx.").unwrap_or("");
    if let CtxTarget::ProcessGroup(keys) = target {
        let Some(&key) = keys.first() else { return };
        match rest {
            "end" | "tree" | "kill" => {
                let sig = if rest == "kill" { Signal::Kill } else { Signal::Term };
                request_signals(ui, st, keys.into_iter().rev().collect(), sig);
            }
            "sig.other" | "nice" | "affinity" => {
                st.dialog_target = None;
                st.dialog_group.clear();
                match rest {
                    "sig.other" => open_signal_picker(ui, st, key),
                    "nice" => open_nice(ui, st, key),
                    _ => open_affinity(ui, st, key),
                }
                if st.dialog_target == Some(key) {
                    let title = match rest {
                        "sig.other" => "Send signal to",
                        "nice" => "Set priority for",
                        _ => "Set affinity for",
                    };
                    ui.set_dialog_title(ss(&format!("{title} {} processes", keys.len())));
                    st.dialog_group = keys;
                }
            }
            "search" => {
                if let Some(row) = pages::row_for(st, key) {
                    open_target(ui, st, "Search online", &crate::util::search_url(st.settings.search_engine, &row.name));
                }
            }
            other => {
                if let Some(n) = other.strip_prefix("sig.").and_then(|n| n.parse::<i32>().ok()) {
                    request_signals(ui, st, keys.into_iter().rev().collect(), signal_from_number(n));
                }
            }
        }
        return;
    }
    let CtxTarget::Process(key) = target else { return };
    let Some(row) = pages::row_for(st, key) else { return };
    match rest {
        "end" => request_signal_selected(ui, st, Signal::Term),
        "kill" => request_signal_selected(ui, st, Signal::Kill),
        "tree" => request_signal(ui, st, key, Signal::Term, true),
        "sig.other" => open_signal_picker(ui, st, key),
        "nice" => open_nice(ui, st, key),
        "affinity" => open_affinity(ui, st, key),
        "details" => open_details(ui, st, key),
        "endsvc" => {
            if let Some(service) = pages::service_of(st, &row) {
                perform_services(ui, st, vec![service], btm_core::providers::ServiceAction::Stop);
            }
        }
        "endctr" => {
            if let Some(container) = pages::container_of(st, &row) {
                crate::containerview::act(ui, st, container, btm_core::container_tree::Action::Stop);
            }
        }
        "copypid" => ui.invoke_copy_to_clipboard(ss(&row.key.pid.to_string())),
        "copycmd" => ui.invoke_copy_to_clipboard(ss(if row.cmdline.is_empty() { &row.name } else { &row.cmdline })),
        "open" => {
            if let Some(dir) = row.exe.as_deref().and_then(|e| std::path::Path::new(e).parent()) {
                open_target(ui, st, "Open file location", &dir.to_string_lossy());
            }
        }
        "search" => open_target(ui, st, "Search online", &crate::util::search_url(st.settings.search_engine, &row.name)),
        "service" => {
            if let Some(s) = pages::effective_services(st).into_iter().find(|s| s.pid == Some(row.key.pid)) {
                show_service(ui, st, &s);
            }
        }
        other => {
            if let Some(n) = other.strip_prefix("sig.").and_then(|n| n.parse::<i32>().ok()) {
                request_signal_selected(ui, st, signal_from_number(n));
            }
        }
    }
}

// ---- wiring ------------------------------------------------------------------------------------------

pub fn wire(ui: &MainWindow, state: &Shared) {
    on!(ui, state, on_dialog_close, |ui, mut st| {
        close_dialog(&ui, &mut st);
    });
    on!(ui, state, on_nice_apply, |ui, mut st, n, io, class, level| {
        apply_nice(&ui, &mut st, n, io, class, level);
    });
    on!(ui, state, on_affinity_toggle, |ui, mut st, i| {
        if let Some(c) = st.affinity.iter_mut().find(|c| c.index as i32 == i) {
            c.checked = !c.checked;
        }
        sync_affinity(&ui, &st);
    });
    on!(ui, state, on_affinity_preset, |ui, mut st, p| {
        apply_preset(&mut st.affinity, AffinityPreset::from_code(p));
        sync_affinity(&ui, &st);
    });
    on!(ui, state, on_affinity_apply, |ui, mut st| {
        apply_affinity(&ui, &mut st);
    });
    on!(ui, state, on_signal_send, |ui, mut st, n| {
        let Some(key) = st.dialog_target else { return };
        let group = std::mem::take(&mut st.dialog_group);
        close_dialog(&ui, &mut st);
        let sig = signal_from_number(n);
        if group.is_empty() {
            request_signal(&ui, &mut st, key, sig, false);
        } else {
            request_signals(&ui, &mut st, group.into_iter().rev().collect(), sig);
        }
    });
    on!(ui, state, on_err_retry, |ui, mut st| {
        close_dialog(&ui, &mut st);
        let Some(action) = st.retry.take() else { return };
        if st.backend.privilege.state().is_elevated() {
            run_retry(&ui, &mut st, action);
        } else {
            st.after_auth = Some(action);
            begin_authentication(&ui, &mut st);
        }
    });
    on!(ui, state, on_err_copy, |ui, st| {
        ui.invoke_copy_to_clipboard(ss(&st.error_copy));
    });
    on!(ui, state, on_det_section_selected, |ui, mut st, i| {
        if let Some(d) = &mut st.details {
            d.section = i.max(0) as usize;
            d.search.clear();
        }
        ui.set_det_search(SharedString::default());
        if let Some(d) = &mut st.details {
            d.titles.clear();
        }
        st.prev_det.clear();
        while st.models.det_rows.row_count() > 0 {
            st.models.det_rows.remove(st.models.det_rows.row_count() - 1);
        }
        push_demand(&st);
        refresh_details(&ui, &mut st);
    });
    on!(ui, state, on_det_column_resized, |ui, mut st, i, w| {
        if let Some(width) = st.details.as_mut().and_then(|d| d.col_widths.get_mut(i.max(0) as usize)) {
            *width = w.max(24.0);
        }
        push_column_widths(&ui, &st);

    });
    on!(ui, state, on_det_debug_dump, |_ui, st| {
        print_details_layout(&st);
    });
    on!(ui, state, on_det_search_edited, |ui, mut st, t| {
        if let Some(d) = &mut st.details {
            d.search = t.to_string();
        }
        refresh_details(&ui, &mut st);
    });
    on!(ui, state, on_det_copy_all, |ui, st| {
        let text = st.details.as_ref().map(|d| d.shown.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\n")).unwrap_or_default();
        ui.invoke_copy_to_clipboard(ss(&text));
    });
    on!(ui, state, on_det_copy_row, |ui, st, i| {
        let text = st.details.as_ref().and_then(|d| d.shown.get(i.max(0) as usize)).map(|r| r.join("\t")).unwrap_or_default();
        ui.invoke_copy_to_clipboard(ss(&text));
    });
    on!(ui, state, on_det_authenticate, |ui, mut st| {
        begin_authentication(&ui, &mut st);
    });
    on!(ui, state, on_logs_copy, |ui, st| {
        ui.invoke_copy_to_clipboard(ss(&st.logs_text));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::providers::ServiceState;

    #[test]
    fn termination_warns_for_pid_one_or_a_system_service() {
        let service = |scope, pid| ServiceInfo {
            name: "demo.service".into(),
            scope,
            pid: Some(pid),
            description: String::new(),
            state: ServiceState::Running,
            startup_type: Default::default(),
            startup_label: None,
            group: String::new(),
        };
        let services = [service(ServiceScope::System, 42), service(ServiceScope::User, 43)];
        let warning = "\nWARNING: this is a system process, killing it may cause system instability or crashes";
        assert_eq!(system_process_warning(&[], [1].into_iter()), warning);
        assert_eq!(system_process_warning(&services, [43, 42].into_iter()), warning);
        assert_eq!(system_process_warning(&services, [43, 44].into_iter()), "");
    }
}
