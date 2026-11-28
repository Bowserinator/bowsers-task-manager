//! The Crontab tab: loading in the background, drawing the table and the copy actions.
use crate::app::{CtxTarget, State};
use crate::menus::Item;
use crate::{pages, CronRow, MainWindow};
use btm_core::cron::{self, CronEntry};
use btm_core::settings::UpdateSpeed;
use btm_core::traits::Result;
use btm_core::{window::WindowMode, Tab};
use slint::SharedString;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(30);

pub(crate) struct CronLoad {
    elevated: bool,
    revision: u64,
    pending: bool,
    loaded: bool,
    last_attempt: Option<Instant>,
    loading: Option<(u64, Receiver<Result<Vec<CronEntry>>>)>,
    /// Shown instead of the table while it has no rows.
    status: String,
}

impl Default for CronLoad {
    fn default() -> Self {
        Self { elevated: false, revision: 0, pending: true, loaded: false, last_attempt: None, loading: None, status: String::new() }
    }
}

impl CronLoad {
    fn due(&self, now: Instant, visible: bool, auto: bool) -> bool {
        visible && self.loading.is_none() && (self.pending || auto && self.last_attempt.is_none_or(|t| now.duration_since(t) >= INTERVAL))
    }
}

pub(crate) fn is_view(st: &State) -> bool {
    st.mode != WindowMode::Compact && st.tabs.current() == Tab::Crontab
}

pub(crate) fn visible(st: &State) -> bool {
    st.window_visible && is_view(st)
}

/// Draws the table from the loaded entries.
pub(crate) fn render(ui: &MainWindow, st: &mut State) {
    let lines = st.cron.lines();
    let rows = lines
        .iter()
        .map(|l| CronRow {
            key: l.key.as_str().into(),
            user: l.user.as_str().into(),
            schedule: l.schedule.as_str().into(),
            command: l.command.as_str().into(),
            tip: l.tip.as_str().into(),
            selected: l.selected,
        })
        .collect();
    pages::sync_model(&st.models.cron, rows);
    pages::set_list_rows(&mut st.cron, lines.iter().map(|l| &l.key));
    ui.set_cron_sorts(pages::vec_model(st.cron.sort_marks()));
    ui.set_cron_col_widths(pages::vec_model(st.cron.cols.widths().to_vec()));
    let status = &st.cron_load.status;
    ui.set_cron_empty_text(if status.is_empty() { "No crontab entries" } else { status.as_str() }.into());
    if is_view(st) {
        pages::show_match_count(ui, &st.cron.filter, lines.len());
    }
}

/// Collects finished reads and starts a new one when due. `manual` asks for a read right away.
pub(crate) fn refresh(ui: &MainWindow, st: &mut State, manual: bool) {
    let Some(provider) = st.backend.cron.clone() else { return };
    let shown = visible(st);
    let elevated = st.backend.privilege.state().is_elevated();
    let mut redraw = false;
    if elevated != st.cron_load.elevated {
        if st.ctx_target == CtxTarget::Cron {
            st.ctx_target = CtxTarget::None;
        }
        let load = &mut st.cron_load;
        load.elevated = elevated;
        load.revision += 1;
        load.pending = true;
        load.loaded = false;
        load.loading = None;
        st.cron.clear();
        redraw = true;
    }
    st.cron_load.pending |= shown && manual;

    let now = Instant::now();
    let finished = st.cron_load.loading.as_ref().and_then(|(revision, rx)| match rx.try_recv() {
        Ok(result) => Some((*revision, result.map_err(|e| e.to_string()))),
        Err(TryRecvError::Disconnected) => Some((*revision, Err("The crontab reader stopped.".to_string()))),
        Err(TryRecvError::Empty) => None,
    });
    if let Some((revision, result)) = finished {
        st.cron_load.loading = None;
        if revision == st.cron_load.revision {
            st.cron_load.last_attempt = Some(now);
            match result {
                Ok(entries) => {
                    st.cron.set_entries(entries);
                    st.cron_load.loaded = true;
                    st.cron_load.status.clear();
                }
                Err(e) => st.cron_load.status = format!("Could not read crontabs: {e}"),
            }
            redraw = true;
        }
    }

    if st.cron_load.due(now, shown, st.settings.update_speed != UpdateSpeed::Paused) {
        st.cron_load.pending = false;
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("btm-cron".into()).spawn(move || {
            let _ = tx.send(provider.read(elevated));
        });
        match spawned {
            Ok(_) => {
                st.cron_load.loading = Some((st.cron_load.revision, rx));
                if !st.cron_load.loaded {
                    st.cron_load.status = "Reading crontabs…".into();
                    redraw = true;
                }
            }
            Err(e) => {
                st.cron_load.last_attempt = Some(now);
                st.cron_load.status = format!("Could not start the crontab reader: {e}");
                redraw = true;
            }
        }
    }
    if redraw {
        render(ui, st);
    }
}

/// Right-click menu for the selected rows.
pub(crate) fn menu(st: &State) -> Vec<Item> {
    if st.cron.selected_keys().len() > 1 {
        vec![Item::action("cron.all", "Copy all rows"), Item::action("cron.all_user", "Copy all rows with user")]
    } else {
        vec![Item::action("cron.cron", "Copy cron"), Item::action("cron.command", "Copy command")]
    }
}

/// Copies what a menu entry asks for from the selected rows.
pub(crate) fn context_action(ui: &MainWindow, st: &State, what: &str) {
    if st.ctx_target != CtxTarget::Cron {
        return;
    }
    let entries = st.cron.selected_entries();
    let text = match (what, entries.first()) {
        ("cron", Some(e)) => e.schedule.clone(),
        ("command", Some(e)) => e.command.clone(),
        ("all", Some(_)) => cron::to_crontab(&entries),
        ("all_user", Some(_)) => cron::to_table(&entries),
        _ => return,
    };
    ui.invoke_copy_to_clipboard(SharedString::from(text));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_due_when_shown_and_pending_or_stale() {
        let now = Instant::now();
        let mut load = CronLoad::default();
        assert!(!load.due(now, false, true));
        assert!(load.due(now, true, false));
        load.pending = false;
        load.last_attempt = Some(now);
        assert!(!load.due(now + INTERVAL - Duration::from_millis(1), true, true));
        assert!(load.due(now + INTERVAL, true, true));
        assert!(!load.due(now + INTERVAL, true, false));
        load.loading = Some((0, mpsc::channel().1));
        assert!(!load.due(now + INTERVAL, true, true));
    }
}
