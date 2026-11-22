//! Keeps a selected process in the table for a moment after it exits, so the selection does not
//! jump away the instant the process disappears.
use btm_core::process::{ProcKey, ProcessRow, ProcessSnapshot};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const GHOST_TTL: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Ghost {
    last_seen: Option<ProcessRow>,
    gone_since: Option<Instant>,
}

impl Ghost {
    /// The snapshot to display. Clears `selected` once the process has been gone for `GHOST_TTL`.
    pub fn apply(
        &mut self,
        selected: &mut Option<ProcKey>,
        snap: &Arc<ProcessSnapshot>,
        now: Instant,
    ) -> Arc<ProcessSnapshot> {
        let Some(key) = *selected else {
            *self = Ghost::default();
            return snap.clone();
        };
        if let Some(row) = snap.rows.iter().find(|r| r.key == key) {
            self.last_seen = Some(row.clone());
            self.gone_since = None;
            return snap.clone();
        }
        let Some(last) = self.last_seen.as_ref().filter(|r| r.key == key) else {
            *selected = None;
            *self = Ghost::default();
            return snap.clone();
        };
        let since = *self.gone_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= GHOST_TTL {
            *selected = None;
            *self = Ghost::default();
            return snap.clone();
        }
        let mut row = last.clone();
        row.cpu_pct = 0.0;
        row.state = 'X';
        let mut shown = (**snap).clone();
        shown.rows.push(row);
        Arc::new(shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(pids: &[u32]) -> Arc<ProcessSnapshot> {
        let rows = pids.iter().map(|p| ProcessRow::basic(*p, 1, "p")).collect();
        Arc::new(ProcessSnapshot { rows, ..ProcessSnapshot::default() })
    }

    #[test]
    fn exited_process_lingers_then_selection_clears() {
        let mut ghost = Ghost::default();
        let t0 = Instant::now();
        let key = ProcessRow::basic(5, 1, "p").key;
        let mut selected = Some(key);
        assert_eq!(ghost.apply(&mut selected, &snapshot(&[1, 5]), t0).rows.len(), 2);

        let shown = ghost.apply(&mut selected, &snapshot(&[1]), t0 + Duration::from_secs(1));
        assert_eq!(selected, Some(key));
        let row = shown.rows.iter().find(|r| r.key == key).unwrap();
        assert_eq!(row.state, 'X');

        let later = t0 + Duration::from_secs(1) + GHOST_TTL;
        assert_eq!(ghost.apply(&mut selected, &snapshot(&[1]), later).rows.len(), 1);
        assert_eq!(selected, None);
    }

    #[test]
    fn returning_process_cancels_the_countdown() {
        let mut ghost = Ghost::default();
        let t0 = Instant::now();
        let key = ProcessRow::basic(5, 1, "p").key;
        let mut selected = Some(key);
        ghost.apply(&mut selected, &snapshot(&[5]), t0);
        ghost.apply(&mut selected, &snapshot(&[]), t0 + Duration::from_secs(2));
        ghost.apply(&mut selected, &snapshot(&[5]), t0 + Duration::from_secs(3));
        let shown = ghost.apply(&mut selected, &snapshot(&[]), t0 + Duration::from_secs(4));
        assert_eq!(selected, Some(key));
        assert_eq!(shown.rows.len(), 1);
    }

    #[test]
    fn selection_of_an_unseen_process_is_dropped() {
        let mut ghost = Ghost::default();
        let mut selected = Some(ProcessRow::basic(9, 1, "p").key);
        ghost.apply(&mut selected, &snapshot(&[1]), Instant::now());
        assert_eq!(selected, None);
    }
}
