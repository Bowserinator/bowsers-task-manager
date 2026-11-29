//! Users tab view-model: processes grouped by the user that owns them, shown like the Processes table.
use crate::procview::{header_cell, heat_of, DispRow, HeadInfo, ProcTable};
use crate::selection::Vis;
use btm_core::process::{ProcKey, ProcessRow, ProcessSnapshot};
use btm_core::tree::{build_visible, Metrics, SortColumn, SortDir, TreeOptions};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::ops::{Deref, DerefMut};

const GROUP_PREFIX: &str = "user:";

/// What the table needs from the settings.
#[derive(Clone, Copy, Debug)]
pub struct UserOpts {
    pub tree: bool,
    pub show_kernel: bool,
    pub include_children: bool,
}

/// Processes of one user.
struct Account {
    uid: u32,
    name: String,
    rows: Vec<ProcessRow>,
    total: Metrics,
}

#[derive(Default)]
pub struct UsersView {
    /// Sorting, selection and which processes are expanded.
    table: ProcTable,
    /// Every user starts folded (unfolded after `expand_everything`); users clicked since are the exceptions.
    all_open: bool,
    flipped: HashSet<u32>,
}

impl Deref for UsersView {
    type Target = ProcTable;
    fn deref(&self) -> &ProcTable {
        &self.table
    }
}

impl DerefMut for UsersView {
    fn deref_mut(&mut self) -> &mut ProcTable {
        &mut self.table
    }
}

/// Metric a user is ordered by when the table is sorted by `column`; `None` orders users by name.
fn user_metric(total: &Metrics, column: SortColumn) -> Option<f64> {
    match column {
        SortColumn::Cpu => Some(total.cpu_pct),
        SortColumn::Memory => Some(total.mem_bytes),
        SortColumn::Disk => Some(total.disk_bps),
        SortColumn::Network => Some(total.net_bps),
        SortColumn::Gpu => Some(total.gpu_pct),
        SortColumn::Power => Some(total.power_fraction),
        SortColumn::Time => Some(total.runtime_secs),
        _ => None,
    }
}

impl UsersView {
    /// Folds or unfolds a user row when `expand` is set. False when `key` is not a user row.
    pub fn toggle_user(&mut self, key: &str, expand: bool) -> bool {
        let Some(uid) = key.strip_prefix(GROUP_PREFIX).and_then(|u| u.parse().ok()) else { return false };
        if expand && !self.flipped.remove(&uid) {
            self.flipped.insert(uid);
        }
        true
    }

    /// Shows the processes of every user and expands every process that has children.
    pub fn expand_everything(&mut self) {
        self.all_open = true;
        self.flipped.clear();
        self.table.expand_all();
    }

    /// Hides the processes of every user and collapses every process that has children.
    pub fn collapse_everything(&mut self) {
        self.all_open = false;
        self.flipped.clear();
        self.table.collapse_all();
    }

    /// The columns of the Processes table, sorted as this table is.
    pub fn headers(&self, procs: &ProcTable, snap: &ProcessSnapshot) -> Vec<HeadInfo> {
        procs.with_sort(self.table.sort).headers(snap)
    }

    /// Users with the processes of theirs that match the search text, in the order the table shows them.
    fn accounts(&self, procs: &ProcTable, snap: &ProcessSnapshot, o: &UserOpts) -> Vec<Account> {
        let mut by_uid: BTreeMap<u32, (String, Vec<ProcessRow>)> = BTreeMap::new();
        for r in snap.rows.iter().filter(|r| o.show_kernel || !r.is_kernel_thread) {
            let (name, rows) = by_uid.entry(r.uid).or_default();
            if name.is_empty() {
                *name = if r.user.is_empty() { r.uid.to_string() } else { r.user.clone() };
            }
            rows.push(r.clone());
        }
        let mut accounts: Vec<Account> = Vec::new();
        for (uid, (name, rows)) in by_uid {
            let matching = match procs.filtered(&rows, false) {
                Cow::Owned(found) => Some(found),
                Cow::Borrowed(_) => None,
            };
            let rows = matching.unwrap_or(rows);
            if rows.is_empty() {
                continue;
            }
            let mut total = Metrics::default();
            rows.iter().for_each(|r| total.add(&Metrics::of(r)));
            accounts.push(Account { uid, name, rows, total });
        }
        let sort = self.table.sort;
        if user_metric(&Metrics::default(), sort.column).is_none() {
            if sort.dir == SortDir::Desc {
                accounts.sort_by_cached_key(|a| (std::cmp::Reverse(a.name.to_lowercase()), a.uid));
            } else {
                accounts.sort_by_cached_key(|a| (a.name.to_lowercase(), a.uid));
            }
        } else {
            accounts.sort_by(|a, b| {
                let x = user_metric(&a.total, sort.column).unwrap();
                let y = user_metric(&b.total, sort.column).unwrap();
                let ord = x.total_cmp(&y);
                let ord = if sort.dir == SortDir::Desc { ord.reverse() } else { ord };
                ord.then_with(|| a.uid.cmp(&b.uid))
            });
        }
        accounts
    }

    /// Rows of the table: a row per user, followed by the processes of that user.
    /// While searching, only the processes matching the search text are listed and everything is unfolded.
    pub fn rows(&mut self, procs: &ProcTable, snap: &ProcessSnapshot, o: &UserOpts) -> Vec<DispRow> {
        let cols = procs.visible_columns();
        let opts = TreeOptions { group_by_type: false, tree: o.tree, show_kernel_threads: o.show_kernel, include_children: o.include_children, sort: self.table.sort };
        let searching = procs.query().is_some();
        let mut expand = self.table.expand.clone();
        if searching {
            expand.expand_all = true;
        }
        let mut out = Vec::new();
        let mut vis: Vec<Vis<ProcKey>> = Vec::new();
        for account in self.accounts(procs, snap, o) {
            let open = searching || self.all_open != self.flipped.contains(&account.uid);
            let id = format!("{GROUP_PREFIX}{}", account.uid);
            let cells: Vec<String> = cols.iter().map(|c| header_cell(c.col, &account.total)).collect();
            out.push(DispRow {
                kind: 1,
                selected: self.table.is_group_focused(&id),
                key: id.clone(),
                depth: 0,
                has_children: true,
                expanded: open,
                name: format!("{} ({})", account.name, account.rows.len()),
                icon: String::new(),
                icon_owner: None,
                icon_tint: 0,
                bands: cols.iter().map(|c| heat_of(c.col, &account.total)).collect(),
                cells,
            });
            let hidden = if open { Vec::new() } else { account.rows.iter().filter(|r| o.show_kernel || !r.is_kernel_thread).map(|r| r.key).collect() };
            vis.push(Vis { key: None, group: Some(id), hidden, depth: 0, has_children: true, expanded: open });
            if !open {
                continue;
            }
            let visible = build_visible(&account.rows, &opts, &expand);
            self.table.display(&account.rows, &visible, &cols, &mut out, &mut vis);
        }
        self.table.set_rows(vis);
        self.table.mark_selected_parents(&mut out);
        out
    }
}
