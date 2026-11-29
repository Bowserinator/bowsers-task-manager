//! Refresh state for the Systemd tab.
use crate::{app::{CtxTarget, State}, pages::sync_model, util::format_local_datetime, JournalRow, MainWindow};
use btm_core::journal::{JournalBatch, JournalFilter};
use btm_core::settings::UpdateSpeed;
use btm_core::traits::Result;
use btm_core::{Tab, window::WindowMode};
use slint::Model;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(30);

pub(crate) struct JournalView {
    filter: JournalFilter,
    pub search: String,
    pub search_open: bool,
    rows: Vec<JournalRow>,
    elevated: bool,
    revision: u64,
    pending: bool,
    last_attempt: Option<Instant>,
    loading: Option<(u64, Receiver<Result<JournalBatch>>)>,
}

impl Default for JournalView {
    fn default() -> Self {
        Self {
            filter: JournalFilter::default(), search: String::new(), search_open: false,
            rows: Vec::new(), elevated: false, revision: 0,
            pending: true, last_attempt: None, loading: None,
        }
    }
}

impl JournalView {
    fn due(&self, now: Instant, visible: bool, auto: bool) -> bool {
        visible && self.loading.is_none()
            && (self.pending || auto && self.last_attempt.is_none_or(|t| now.duration_since(t) >= INTERVAL))
    }
}

pub(crate) fn is_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Systemd
}

pub(crate) fn visible(st: &State) -> bool {
    st.window_visible && is_view(st)
}

fn matches_search(row: &JournalRow, query: &str) -> bool {
    query.is_empty() || [&row.timestamp, &row.level, &row.source, &row.message, &row.pid]
        .iter().any(|field| crate::util::contains_folded(field, query))
}

pub(crate) fn apply_search(ui: &MainWindow, st: &State) {
    let query = st.journal.search.trim().to_lowercase();
    let selected = st.models.journal.row_data(ui.get_journal_selected_row() as usize);
    let rows: Vec<_> = st.journal.rows.iter().filter(|row| matches_search(row, &query)).cloned().collect();
    let index = selected.and_then(|row| rows.iter().position(|entry| *entry == row));
    ui.set_journal_selected_row(index.map_or(-1, |i| i as i32));
    ui.set_journal_empty_text(if rows.is_empty() && !query.is_empty() { "No matches" } else { "" }.into());
    sync_model(&st.models.journal, rows);
}

pub(crate) fn refresh(ui: &MainWindow, st: &mut State, manual: bool) {
    let shown = visible(st);
    let Some(provider) = &st.backend.journal else { return };
    let view = &mut st.journal;
    let elevated = st.backend.privilege.state().is_elevated();
    if elevated != view.elevated {
        if st.ctx_target == CtxTarget::Journal {
            st.ctx_target = CtxTarget::None;
        }
        view.elevated = elevated;
        view.revision += 1;
        view.pending = true;
        view.rows.clear();
        ui.set_journal_selected_row(-1);
        st.models.journal.set_vec(vec![]);
        ui.set_journal_status("Journal access changed.".into());
    }
    view.pending |= shown && manual;

    let now = Instant::now();
    let mut rows_changed = false;
    if let Some((revision, rx)) = &view.loading {
        let result = match rx.try_recv() {
            Ok(result) => Some(result.map_err(|e| e.to_string())),
            Err(TryRecvError::Disconnected) => Some(Err("The journal reader stopped.".into())),
            Err(TryRecvError::Empty) => None,
        };
        if let Some(result) = result {
            if *revision == view.revision {
                view.last_attempt = Some(now);
                match result {
                    Ok(batch) => {
                        let status = match (batch.entries.len(), batch.truncated) {
                            (0, false) => "No matching entries available.".to_string(),
                            (_, true) => "Results were limited.".to_string(),
                            (_, false) => String::new(),
                        };
                        view.rows = batch.entries.into_iter().map(|entry| JournalRow {
                            timestamp: format_local_datetime(entry.epoch_secs).into(),
                            priority: i32::from(entry.priority),
                            level: JournalFilter::LEVELS.get(usize::from(entry.priority)).copied().unwrap_or("Unknown").into(),
                            source: entry.source.into(),
                            message: entry.message.into(),
                            pid: entry.pid.map(|pid| pid.to_string()).unwrap_or_default().into(),
                        }).collect();
                        rows_changed = true;
                        ui.set_journal_status(status.into());
                    }
                    Err(e) => ui.set_journal_status(format!("Could not read the journal: {e}").into()),
                }
            }
            view.loading = None;
        }
    }
    if rows_changed {
        apply_search(ui, st);
    }
    let view = &mut st.journal;
    if !view.due(now, shown, st.settings.update_speed != UpdateSpeed::Paused) {
        return;
    }
    view.pending = false;
    let provider = provider.clone();
    let filter = view.filter;
    let (tx, rx) = mpsc::channel();
    match std::thread::Builder::new().name("btm-journal".into()).spawn(move || {
        let _ = tx.send(provider.read(filter, elevated));
    }) {
        Ok(_) => {
            view.loading = Some((view.revision, rx));
            ui.set_journal_status("Reading the journal…".into());
        }
        Err(e) => {
            view.last_attempt = Some(now);
            ui.set_journal_status(format!("Could not start the journal reader: {e}").into());
        }
    }
}

pub(crate) fn copy_entry(ui: &MainWindow, st: &State, field: &str) {
    if !visible(st) || st.journal.elevated != st.backend.privilege.state().is_elevated() {
        return;
    }
    let Some(row) = st.models.journal.row_data(ui.get_journal_selected_row() as usize) else { return };
    let text = match field {
        "row" => format!("{}\t{}\t{}\t{}\t{}", row.timestamp, row.level, row.source, row.message, row.pid).into(),
        "message" => row.message.clone(),
        "pid" if !row.pid.is_empty() => row.pid,
        _ => return,
    };
    ui.invoke_copy_to_clipboard(text);
}

pub(crate) fn set_filter(ui: &MainWindow, st: &mut State, priority: i32, range: i32) {
    let Some(&hours) = JournalFilter::HOURS.get(range as usize) else { return };
    let Ok(priority) = u8::try_from(priority) else { return };
    let filter = JournalFilter { priority, hours };
    if !filter.is_valid() || st.journal.filter == filter || !visible(st) {
        return;
    }
    st.journal.filter = filter;
    st.journal.revision += 1;
    st.journal.rows.clear();
    ui.set_journal_selected_row(-1);
    st.models.journal.set_vec(vec![]);
    ui.set_journal_status("Reading the journal…".into());
    refresh(ui, st, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_each_displayed_column() {
        let row = JournalRow {
            timestamp: "2025-09-15 09:20:00".into(),
            priority: 4,
            level: "Warning".into(),
            source: "NetworkManager".into(),
            message: "Link is UP".into(),
            pid: "2567".into(),
        };
        for query in ["", "09:20", "warning", "manager", "is up", "567"] {
            assert!(matches_search(&row, query), "{query}");
        }
        assert!(!matches_search(&row, "manager link"));
        assert!(!matches_search(&row, "4"));
    }

    #[test]
    fn refresh_is_visible_and_first_visit_or_manual_works_when_paused() {
        let now = Instant::now();
        let mut view = JournalView::default();
        assert!(!view.due(now, false, true));
        assert!(view.due(now, true, false));
        view.pending = false;
        view.last_attempt = Some(now);
        assert!(!view.due(now + INTERVAL - Duration::from_millis(1), true, true));
        assert!(view.due(now + INTERVAL, true, true));
        assert!(!view.due(now + INTERVAL, false, true));
        assert!(!view.due(now + INTERVAL, true, false));
        view.pending = true;
        assert!(view.due(now, true, false));
        view.loading = Some((0, mpsc::channel().1));
        assert!(!view.due(now, true, false));
    }
}
