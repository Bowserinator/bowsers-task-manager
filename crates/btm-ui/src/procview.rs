//! Processes tab view-model: columns, display rows, filtering, selection and expand state.
//! Pure (no Slint types) so the behavior is unit-tested.
use btm_core::heat::{heat_band, HeatMetric, PowerBucket};
use btm_core::process::{state_name, Pid, ProcKey, ProcessGroup, ProcessRow, ProcessSnapshot};
use btm_core::tree::{build_visible, ExpandState, Metrics, SortColumn, SortSpec, TreeOptions, VisibleKind, VisibleRow};
use btm_core::units::{format_bytes, format_percent, format_rate_bits, format_rate_bytes, format_runtime};
use crate::selection::Vis;
use crate::util::{format_local_datetime, icon_letter, ICON_TINTS};
use btm_store::ColumnPref;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};

pub use crate::selection::{NavKey, NavOutcome, Selection};

pub const DASH: &str = "\u{2014}";
pub const VIEW_NAME: &str = "processes";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Col {
    Name,
    Cpu,
    Pid,
    Memory,
    Disk,
    Network,
    Gpu,
    GpuEngine,
    Time,
    User,
    Power,
    PowerTrend,
    State,
    Threads,
    Nice,
    GroupId,
    Tty,
    StartTime,
    Command,
}

impl Col {
    pub const ALL: [Col; 19] = [
        Col::Name,
        Col::Cpu,
        Col::Pid,
        Col::Memory,
        Col::Disk,
        Col::Network,
        Col::Gpu,
        Col::GpuEngine,
        Col::Time,
        Col::User,
        Col::Power,
        Col::PowerTrend,
        Col::State,
        Col::Threads,
        Col::Nice,
        Col::GroupId,
        Col::Tty,
        Col::StartTime,
        Col::Command,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Col::Name => "name",
            Col::Cpu => "cpu",
            Col::Pid => "pid",
            Col::Memory => "memory",
            Col::Disk => "disk",
            Col::Network => "network",
            Col::Gpu => "gpu",
            Col::GpuEngine => "gpu_engine",
            Col::Power => "power",
            Col::PowerTrend => "power_trend",
            Col::Time => "time",
            Col::Command => "command",
            Col::User => "user",
            Col::State => "state",
            Col::Threads => "threads",
            Col::Nice => "nice",
            Col::GroupId => "group_id",
            Col::Tty => "tty",
            Col::StartTime => "start_time",
        }
    }
    pub fn parse(s: &str) -> Option<Col> {
        Col::ALL.into_iter().find(|c| c.id() == s)
    }
    pub fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Cpu => "CPU",
            Col::Pid => "PID",
            Col::Memory => "Memory",
            Col::Disk => "Disk",
            Col::Network => "Network",
            Col::Gpu => "GPU",
            Col::GpuEngine => "GPU engine",
            Col::Power => "Power usage",
            Col::PowerTrend => "Power usage trend",
            Col::Time => "Time",
            Col::Command => "Command",
            Col::User => "User",
            Col::State => "State",
            Col::Threads => "Threads",
            Col::Nice => "Nice",
            Col::GroupId => "Group ID",
            Col::Tty => "TTY",
            Col::StartTime => "Start time",
        }
    }
    /// The sort column of this column's values.
    pub fn sort_column(self) -> Option<SortColumn> {
        SortColumn::parse(self.id())
    }
    pub fn right_aligned(self) -> bool {
        matches!(
            self,
            Col::Cpu | Col::Pid | Col::Memory | Col::Disk | Col::Network | Col::Gpu | Col::Time | Col::Threads | Col::Nice | Col::GroupId
        )
    }
    pub fn default_width(self) -> f32 {
        match self {
            Col::Name => 200.0,
            Col::Cpu => 64.0,
            Col::Pid => 56.0,
            Col::Memory => 84.0,
            Col::Disk => 80.0,
            Col::Network => 80.0,
            Col::Gpu => 64.0,
            Col::GpuEngine => 100.0,
            Col::Power => 96.0,
            Col::PowerTrend => 120.0,
            Col::Time => 96.0,
            Col::Command => 300.0,
            Col::User => 90.0,
            Col::State => 120.0,
            Col::Threads => 66.0,
            Col::Nice => 50.0,
            Col::GroupId => 76.0,
            Col::Tty => 70.0,
            Col::StartTime => 160.0,
        }
    }
    /// Columns that are always shown.
    pub fn required(self) -> bool {
        self == Col::Name
    }
    pub fn default_visible(self) -> bool {
        !matches!(self, Col::Command | Col::User | Col::State | Col::Threads | Col::Nice | Col::GroupId | Col::Tty | Col::StartTime)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnState {
    pub col: Col,
    pub visible: bool,
    pub width: f32,
}

pub fn default_columns() -> Vec<ColumnState> {
    Col::ALL.iter().map(|c| ColumnState { col: *c, visible: c.default_visible(), width: c.default_width() }).collect()
}

/// Header data for one visible column.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub aggregate: String,
    pub width: f32,
    pub right: bool,
    /// 0 none, 1 ascending, 2 descending
    pub sort: i32,
    pub is_name: bool,
    /// The last visible column takes the space left over by the others.
    pub stretch: bool,
    pub sortable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DispRow {
    /// 0 process, 1 group header
    pub kind: i32,
    pub key: String,
    pub depth: i32,
    pub has_children: bool,
    pub expanded: bool,
    pub selected: bool,
    pub name: String,
    pub icon: String,
    pub icon_owner: Option<ProcKey>,
    pub icon_tint: i32,
    pub cells: Vec<String>,
    pub bands: Vec<i32>,
}

pub fn key_string(k: ProcKey) -> String {
    format!("{}:{}", k.pid, k.starttime)
}

pub fn parse_key(s: &str) -> Option<ProcKey> {
    let (a, b) = s.split_once(':')?;
    Some(ProcKey::new(a.parse().ok()?, b.parse().ok()?))
}

enum GroupKey<'a> {
    Category(ProcessGroup),
    Name(&'a str),
}

impl<'a> GroupKey<'a> {
    fn category_id(group: ProcessGroup) -> &'static str {
        match group {
            ProcessGroup::App => "group:apps",
            ProcessGroup::Background => "group:background",
        }
    }

    fn id(&self) -> String {
        match self {
            Self::Category(group) => Self::category_id(*group).into(),
            Self::Name(name) => format!("name:{name}"),
        }
    }

    fn parse(id: &'a str) -> Option<Self> {
        [ProcessGroup::App, ProcessGroup::Background].into_iter()
            .find(|group| Self::category_id(*group) == id)
            .map(Self::Category)
            .or_else(|| id.strip_prefix("name:").map(Self::Name))
    }
}

/// What the table needs from the settings.
#[derive(Clone, Copy, Debug)]
pub struct ViewOpts {
    pub group_by_type: bool,
    pub tree: bool,
    pub show_kernel: bool,
    pub include_children: bool,
    /// "Fewer details": apps only, flat of headers.
    pub compact: bool,
}

/// Whether a process's name, PID or command line contains `query` (already lowercase).
pub(crate) fn row_matches(r: &ProcessRow, query: &str) -> bool {
    crate::util::contains_folded(&r.name, query)
        || crate::util::contains_folded(&r.cmdline, query)
        || (query.bytes().all(|b| b.is_ascii_digit()) && r.key.pid.to_string().contains(query))
}

pub struct ProcTable {
    pub columns: Vec<ColumnState>,
    pub sort: SortSpec,
    pub expand: ExpandState,
    selection: Selection<ProcKey>,
    pub filter: String,
    persisted: HashSet<String>,
    restored: bool,
}

impl Deref for ProcTable {
    type Target = Selection<ProcKey>;
    fn deref(&self) -> &Selection<ProcKey> {
        &self.selection
    }
}

impl DerefMut for ProcTable {
    fn deref_mut(&mut self) -> &mut Selection<ProcKey> {
        &mut self.selection
    }
}

impl Default for ProcTable {
    fn default() -> Self {
        ProcTable {
            columns: default_columns(),
            sort: SortSpec::default(),
            expand: ExpandState::default(),
            selection: Selection::default(),
            filter: String::new(),
            persisted: HashSet::new(),
            restored: false,
        }
    }
}

fn stable_key(r: &ProcessRow) -> String {
    r.exe.clone().unwrap_or_else(|| r.name.clone())
}

fn parents_with_children(rows: &[ProcessRow]) -> HashSet<Pid> {
    rows.iter().map(|r| r.ppid).collect()
}

impl ProcTable {
    // ---- columns ----------------------------------------------------------------------------

    /// A table with the same columns, sorted as `sort`.
    pub fn with_sort(&self, sort: SortSpec) -> ProcTable {
        ProcTable { columns: self.columns.clone(), sort, ..ProcTable::default() }
    }

    pub fn visible_columns(&self) -> Vec<ColumnState> {
        self.columns.iter().copied().filter(|c| c.visible).collect()
    }

    pub fn set_visible(&mut self, col: Col, on: bool) {
        if col.required() {
            return;
        }
        if let Some(c) = self.columns.iter_mut().find(|c| c.col == col) {
            c.visible = on;
        }
    }

    pub fn toggle_visible(&mut self, col: Col) {
        let on = self.columns.iter().find(|c| c.col == col).map(|c| !c.visible).unwrap_or(false);
        self.set_visible(col, on);
    }

    pub fn resize(&mut self, col: Col, width: f32) {
        if let Some(c) = self.columns.iter_mut().find(|c| c.col == col) {
            c.width = width.clamp(40.0, 800.0);
        }
    }

    /// Move a visible column past its visible neighbour. Name always stays first.
    pub fn move_column(&mut self, col: Col, delta: i32) {
        if col == Col::Name {
            return;
        }
        let vis: Vec<usize> = (0..self.columns.len()).filter(|&i| self.columns[i].visible).collect();
        let Some(pos) = vis.iter().position(|&i| self.columns[i].col == col) else { return };
        let target = pos as i32 + delta;
        if target < 1 || target >= vis.len() as i32 {
            return;
        }
        self.columns.swap(vis[pos], vis[target as usize]);
    }

    pub fn reset_columns(&mut self) {
        self.columns = default_columns();
    }

    pub fn to_prefs(&self) -> Vec<ColumnPref> {
        self.columns
            .iter()
            .enumerate()
            .map(|(i, c)| ColumnPref { col: c.col.id().to_string(), pos: i as i64, width: c.width as f64, visible: c.visible })
            .collect()
    }

    /// Apply saved preferences; unknown columns are ignored, missing ones keep their defaults at the end.
    pub fn load_prefs(&mut self, prefs: &[ColumnPref]) {
        if prefs.is_empty() {
            return;
        }
        let mut out: Vec<ColumnState> = Vec::new();
        for p in prefs {
            if let Some(col) = Col::parse(&p.col) {
                if !out.iter().any(|c| c.col == col) {
                    out.push(ColumnState { col, visible: p.visible || col.required(), width: (p.width as f32).clamp(40.0, 800.0) });
                }
            }
        }
        for c in default_columns() {
            if !out.iter().any(|x| x.col == c.col) {
                out.push(c);
            }
        }
        if let Some(i) = out.iter().position(|c| c.col == Col::Name) {
            let name = out.remove(i);
            out.insert(0, name);
        }
        self.columns = out;
    }

    // ---- sort / selection / expand ------------------------------------------------------------

    pub fn click_header(&mut self, col: Col) -> bool {
        match col.sort_column() {
            Some(sc) => {
                self.sort = self.sort.clicked(sc);
                true
            }
            None => false,
        }
    }

    /// Forget selected processes that no longer exist.
    pub fn prune_selection(&mut self, rows: &[ProcessRow]) {
        let live: HashSet<ProcKey> = rows.iter().map(|r| r.key).collect();
        self.selection.retain_live(&live);
    }

    /// Turn "expand all" into an explicit set so single nodes can be collapsed afterwards.
    fn materialize(&mut self, rows: &[ProcessRow]) {
        if !self.expand.expand_all {
            return;
        }
        let parents = parents_with_children(rows);
        self.expand.expanded = rows.iter().filter(|r| parents.contains(&r.key.pid)).map(|r| r.key).collect();
        self.expand.expanded_names = rows.iter().map(|r| r.name.clone()).collect();
        self.expand.expand_all = false;
    }

    pub fn set_expanded(&mut self, key: ProcKey, on: bool, rows: &[ProcessRow]) {
        self.materialize(rows);
        if on {
            self.expand.expanded.insert(key);
        } else {
            self.expand.expanded.remove(&key);
        }
    }

    pub fn toggle(&mut self, key: ProcKey, rows: &[ProcessRow]) {
        self.materialize(rows);
        self.expand.toggle(key);
    }

    pub fn toggle_group(&mut self, key: &str, rows: &[ProcessRow]) {
        match GroupKey::parse(key) {
            Some(GroupKey::Category(group)) => self.expand.toggle_group(group),
            Some(GroupKey::Name(name)) => {
                self.materialize(rows);
                self.expand.toggle_name(name);
            }
            None => {}
        }
    }

    pub fn expand_all(&mut self) {
        self.expand.expand_all();
    }

    pub fn collapse_all(&mut self) {
        self.expand.collapse_all();
    }

    /// Select `pid`, expanding its ancestors and group so it is visible. Returns the key when found.
    pub fn reveal_pid(&mut self, pid: Pid, rows: &[ProcessRow]) -> Option<ProcKey> {
        let target = rows.iter().find(|r| r.key.pid == pid)?;
        self.materialize(rows);
        self.filter.clear();
        self.expand.collapsed_groups.remove(&target.group);
        self.expand.expanded_names.insert(target.name.clone());
        let by_pid: HashMap<Pid, &ProcessRow> = rows.iter().map(|r| (r.key.pid, r)).collect();
        let mut cur = target.ppid;
        let mut guard = 0;
        while let Some(p) = by_pid.get(&cur) {
            if guard > rows.len() || p.key.pid == cur && p.ppid == cur {
                break;
            }
            self.expand.expanded.insert(p.key);
            cur = p.ppid;
            guard += 1;
        }
        self.select(Some(target.key));
        self.selected
    }

    /// Keys saved between runs: a stable id per expanded process plus collapsed groups.
    pub fn persist_keys(&self, rows: &[ProcessRow]) -> Vec<String> {
        let mut out: Vec<String> = self.expand.collapsed_groups.iter().map(|g| GroupKey::Category(*g).id()).collect();
        if !self.expand.expand_all {
            let live: HashSet<String> =
                rows.iter().filter(|r| self.expand.expanded.contains(&r.key)).map(stable_key).collect();
            out.extend(live.into_iter().map(|s| format!("proc:{s}")));
            // Keep entries for processes that are not running right now.
            out.extend(self.persisted.iter().filter(|s| !rows.iter().any(|r| format!("proc:{}", stable_key(r)) == **s)).cloned());
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn load_persisted(&mut self, keys: Vec<String>) {
        for k in keys {
            if let Some(GroupKey::Category(g)) = GroupKey::parse(&k) {
                self.expand.collapsed_groups.insert(g);
            }
        }
        self.restored = false;
    }

    fn restore_expanded(&mut self, rows: &[ProcessRow]) {
        if self.restored || rows.is_empty() {
            return;
        }
        self.restored = true;
        let parents = parents_with_children(rows);
        for r in rows {
            if parents.contains(&r.key.pid) && self.persisted.contains(&format!("proc:{}", stable_key(r))) {
                self.expand.expanded.insert(r.key);
            }
        }
    }

    // ---- building rows -------------------------------------------------------------------------

    /// The search text in lowercase; `None` when nothing is being searched for.
    pub fn query(&self) -> Option<String> {
        let q = self.filter.trim().to_lowercase();
        (!q.is_empty()).then_some(q)
    }

    /// Rows that match the filter plus their ancestors, so matches keep their tree context.
    pub(crate) fn filtered<'a>(&self, rows: &'a [ProcessRow], compact: bool) -> Cow<'a, [ProcessRow]> {
        let q = self.filter.trim().to_lowercase();
        if q.is_empty() && !compact {
            return Cow::Borrowed(rows);
        }
        let base: Vec<&ProcessRow> = rows.iter().filter(|r| !compact || r.group == ProcessGroup::App).collect();
        if q.is_empty() {
            return Cow::Owned(base.into_iter().cloned().collect());
        }
        let by_pid: HashMap<Pid, &ProcessRow> = base.iter().map(|r| (r.key.pid, *r)).collect();
        let mut keep: HashSet<ProcKey> = HashSet::new();
        for r in &base {
            if !row_matches(r, &q) {
                continue;
            }
            keep.insert(r.key);
            let mut cur = r.ppid;
            let mut guard = 0;
            while let Some(p) = by_pid.get(&cur) {
                if !keep.insert(p.key) || guard > base.len() {
                    break;
                }
                cur = p.ppid;
                guard += 1;
            }
        }
        Cow::Owned(base.into_iter().filter(|r| keep.contains(&r.key)).cloned().collect())
    }

    /// Number of shown processes whose name, PID or command line contains the search text.
    pub fn match_count(&self, rows: &[ProcessRow]) -> usize {
        self.count_matching(self.shown_keys(), rows)
    }

    /// How many of the `shown` processes, which are among `rows`, match the search text.
    pub fn count_matching<'a>(&self, shown: impl Iterator<Item = &'a ProcKey>, rows: &[ProcessRow]) -> usize {
        let q = self.filter.trim().to_lowercase();
        let by_key: HashMap<ProcKey, &ProcessRow> = rows.iter().map(|r| (r.key, r)).collect();
        shown.filter(|k| by_key.get(*k).is_some_and(|r| row_matches(r, &q))).count()
    }

    pub fn headers(&self, snap: &ProcessSnapshot) -> Vec<HeadInfo> {
        let cols = self.visible_columns();
        let last = cols.len().saturating_sub(1);
        cols.into_iter()
            .enumerate()
            .map(|(i, c)| {
                let aggregate = match c.col {
                    Col::Cpu => pct0(snap.total_cpu_pct),
                    Col::Memory => pct0(snap.total_mem_pct),
                    Col::Disk => pct0(snap.total_disk_pct.unwrap_or(0.0)),
                    Col::Network => pct0(snap.total_net_pct.unwrap_or(0.0)),
                    Col::Gpu => pct0(snap.total_gpu_pct.unwrap_or(0.0)),
                    _ => String::new(),
                };
                let sort = match c.col.sort_column() {
                    Some(sc) if sc == self.sort.column => {
                        if self.sort.dir == btm_core::tree::SortDir::Asc {
                            1
                        } else {
                            2
                        }
                    }
                    _ => 0,
                };
                HeadInfo {
                    id: c.col.id(),
                    title: c.col.title(),
                    aggregate,
                    width: c.width,
                    right: c.col.right_aligned(),
                    sort,
                    is_name: c.col == Col::Name,
                    stretch: i == last,
                    sortable: c.col.sort_column().is_some(),
                }
            })
            .collect()
    }

    fn tree_options(&self, o: &ViewOpts) -> TreeOptions {
        TreeOptions {
            group_by_type: o.group_by_type && !o.compact,
            tree: o.tree || o.compact,
            show_kernel_threads: o.show_kernel,
            include_children: o.include_children,
            sort: self.sort,
        }
    }

    pub fn group_processes(&self, snap: &ProcessSnapshot, o: &ViewOpts, key: &str) -> Vec<ProcKey> {
        let Some(GroupKey::Name(name)) = GroupKey::parse(key) else { return Vec::new() };
        let rows = self.filtered(&snap.rows, o.compact);
        let expand = ExpandState { expand_all: true, ..Default::default() };
        let tree = build_visible(&rows, &self.tree_options(o), &expand);
        let Some(start) = tree.iter().position(|row| row.name_group.as_ref().is_some_and(|(n, _)| n == name)) else {
            return Vec::new();
        };
        tree[start + 1..].iter()
            .take_while(|row| row.depth > tree[start].depth)
            .filter_map(|row| row.key)
            .collect()
    }

    pub fn build(&mut self, snap: &ProcessSnapshot, o: &ViewOpts) -> Vec<DispRow> {
        self.restore_expanded(&snap.rows);
        let rows = self.filtered(&snap.rows, o.compact);
        let searching = !self.filter.trim().is_empty();
        let opts = self.tree_options(o);
        let mut expand = self.expand.clone();
        if searching {
            expand.expand_all = true;
        }
        let visible = build_visible(&rows, &opts, &expand);
        let cols = if o.compact { compact_columns(&self.columns) } else { self.visible_columns() };
        let mut out = Vec::with_capacity(visible.len());
        let mut vis: Vec<Vis<ProcKey>> = Vec::with_capacity(visible.len());
        self.display(&rows, &visible, &cols, &mut out, &mut vis);
        self.selection.set_rows(vis);
        self.mark_selected_parents(&mut out);
        out
    }

    /// Shows a row as selected when everything below it is selected.
    pub(crate) fn mark_selected_parents(&self, out: &mut [DispRow]) {
        for (i, row) in out.iter_mut().enumerate() {
            if !row.selected && row.has_children && self.selection.parent_selected(i) {
                row.selected = true;
            }
        }
    }

    /// Appends the table rows for `visible` (built from `rows`) to `out`, and what the selection needs to `vis`.
    pub(crate) fn display(&self, rows: &[ProcessRow], visible: &[VisibleRow], cols: &[ColumnState], out: &mut Vec<DispRow>, vis: &mut Vec<Vis<ProcKey>>) {
        for v in visible {
            match &v.kind {
                VisibleKind::GroupHeader { group, count, collapsed } => {
                    let id = GroupKey::Category(*group).id();
                    let cells: Vec<String> = cols.iter().map(|c| header_cell(c.col, &v.metrics)).collect();
                    out.push(DispRow {
                        kind: 1,
                        selected: self.is_group_focused(&id),
                        key: id.clone(),
                        depth: 0,
                        has_children: *count > 0,
                        expanded: !*collapsed,
                        name: format!("{} ({})", group.label(), count),
                        icon: String::new(),
                        icon_owner: None,
                        icon_tint: 0,
                        bands: cols.iter().map(|c| heat_of(c.col, &v.metrics)).collect(),
                        cells,
                    });
                    vis.push(Vis { key: None, group: Some(id), hidden: v.hidden.clone(), depth: 0, has_children: *count > 0, expanded: !*collapsed });
                }
                VisibleKind::Process => {
                    let Some(r) = v.row.map(|i| &rows[i]) else { continue };
                    if let Some((name, count)) = &v.name_group {
                        let id = GroupKey::Name(name).id();
                        let mut cells = Vec::with_capacity(cols.len());
                        let mut bands = Vec::with_capacity(cols.len());
                        for c in cols {
                            let (_, b) = cell(c.col, r, &v.metrics, true);
                            cells.push(header_cell(c.col, &v.metrics));
                            bands.push(b);
                        }
                        out.push(DispRow {
                            kind: 0,
                            selected: self.is_group_focused(&id),
                            key: id.clone(),
                            depth: v.depth as i32,
                            has_children: true,
                            expanded: v.expanded,
                            name: format!("{name} ({count})"),
                            icon: icon_letter(&r.name),
                            icon_owner: Some(r.key),
                            icon_tint: (r.key.pid % ICON_TINTS) as i32,
                            cells,
                            bands,
                        });
                        vis.push(Vis { key: None, group: Some(id), hidden: v.hidden.clone(), depth: v.depth, has_children: true, expanded: v.expanded });
                        continue;
                    }
                    let agg = v.aggregated;
                    let mut cells = Vec::with_capacity(cols.len());
                    let mut bands = Vec::with_capacity(cols.len());
                    for c in cols {
                        let (t, b) = cell(c.col, r, &v.metrics, agg);
                        cells.push(t);
                        bands.push(b);
                    }
                    out.push(DispRow {
                        kind: 0,
                        key: key_string(r.key),
                        depth: v.depth as i32,
                        has_children: v.has_children,
                        expanded: v.expanded,
                        selected: self.is_selected(&r.key),
                        name: crate::util::process_name(r),
                        icon: icon_letter(&r.name),
                        icon_owner: Some(r.key),
                        icon_tint: (r.key.pid % ICON_TINTS) as i32,
                        cells,
                        bands,
                    });
                    vis.push(Vis { key: Some(r.key), group: None, hidden: v.hidden.clone(), depth: v.depth, has_children: v.has_children, expanded: v.expanded });
                }
            }
        }
    }

    /// Selects the next shown process after the current one, or the previous one when `backwards`,
    /// wrapping around, whose name starts with `ch` regardless of case. Returns its row, or `None`
    /// when no shown process matches.
    pub fn select_starting_with(&mut self, ch: char, backwards: bool, rows: &[ProcessRow]) -> Option<usize> {
        let names: HashMap<ProcKey, &str> = rows.iter().map(|r| (r.key, r.name.as_str())).collect();
        self.selection.select_by_initial(ch, backwards, &names)
    }
}

fn compact_columns(all: &[ColumnState]) -> Vec<ColumnState> {
    all.iter().copied().filter(|c| matches!(c.col, Col::Name | Col::Cpu | Col::Memory | Col::Disk | Col::Network)).map(|mut c| {
        c.visible = true;
        c
    }).collect()
}

/// Header info for the compact (Fewer details) list.
pub fn compact_headers(t: &ProcTable, snap: &ProcessSnapshot) -> Vec<HeadInfo> {
    let mut c = ProcTable { columns: compact_columns(&t.columns), sort: t.sort, ..ProcTable::default() };
    c.page_rows = t.page_rows;
    let mut heads = c.headers(snap);
    for h in &mut heads {
        h.stretch = h.is_name;
    }
    heads
}

pub(crate) fn pct0(p: f32) -> String {
    format!("{:.0}%", if p.is_finite() { p } else { 0.0 })
}

pub fn header_cell(c: Col, m: &Metrics) -> String {
    match c {
        Col::Cpu => format_percent(m.cpu_pct as f32),
        Col::Memory => format_bytes(m.mem_bytes as u64),
        Col::Disk => format_rate_bytes(m.disk_bps),
        Col::Network => format_rate_bits(m.net_bps),
        Col::Gpu => format_percent(m.gpu_pct as f32),
        _ => String::new(),
    }
}

fn power_cell(f: Option<f32>) -> (String, i32) {
    match f {
        Some(f) => {
            let b = PowerBucket::from_fraction(f);
            (b.label().to_string(), b as i32)
        }
        None => (DASH.to_string(), 0),
    }
}

/// Heat band of the usage column `c` for `m`; 0 for columns that are not heat-mapped.
pub fn heat_of(c: Col, m: &Metrics) -> i32 {
    match c {
        Col::Cpu => heat_band(HeatMetric::Cpu, m.cpu_pct) as i32,
        Col::Memory => heat_band(HeatMetric::Memory, m.mem_bytes) as i32,
        Col::Disk => heat_band(HeatMetric::Disk, m.disk_bps) as i32,
        Col::Network => heat_band(HeatMetric::Network, m.net_bps) as i32,
        Col::Gpu => heat_band(HeatMetric::Gpu, m.gpu_pct) as i32,
        _ => 0,
    }
}

/// Text and heat band for one cell. `agg` = the row is a parent showing totals of its subtree.
pub fn cell(c: Col, r: &ProcessRow, m: &Metrics, agg: bool) -> (String, i32) {
    match c {
        Col::Name => (String::new(), 0),
        Col::Cpu => (format_percent(m.cpu_pct as f32), heat_of(c, m)),
        Col::Pid => (r.key.pid.to_string(), 0),
        Col::Memory => (format_bytes(m.mem_bytes as u64), heat_of(c, m)),
        Col::Disk if r.disk_bps.is_none() && !agg => (DASH.to_string(), 0),
        Col::Disk => (format_rate_bytes(m.disk_bps), heat_of(c, m)),
        Col::Network if r.net_bps.is_none() && !agg => (DASH.to_string(), 0),
        Col::Network => (format_rate_bits(m.net_bps), heat_of(c, m)),
        Col::Gpu if r.gpu_pct.is_none() && !agg => (DASH.to_string(), 0),
        Col::Gpu => (format_percent(m.gpu_pct as f32), heat_of(c, m)),
        Col::GpuEngine => (r.gpu_engine.clone().unwrap_or_else(|| DASH.to_string()), 0),
        Col::Power if agg => power_cell(Some(m.power_fraction as f32)),
        Col::Power => power_cell(r.power_fraction),
        Col::PowerTrend if agg => power_cell(Some(m.power_trend_fraction as f32)),
        Col::PowerTrend => power_cell(r.power_trend_fraction),
        Col::Time => (format_runtime(m.runtime_secs as u64), 0),
        Col::Command => (r.cmdline.clone(), 0),
        Col::User => (r.user.clone(), 0),
        Col::State => (state_name(r.state.encode_utf8(&mut [0; 4])).to_string(), 0),
        Col::Threads if agg => ((m.threads as u64).to_string(), 0),
        Col::Threads => (r.threads.to_string(), 0),
        Col::Nice => (r.nice.to_string(), 0),
        Col::GroupId if r.gid == u32::MAX => (DASH.to_string(), 0),
        Col::GroupId => (r.gid.to_string(), 0),
        Col::Tty if r.tty.is_empty() => (DASH.to_string(), 0),
        Col::Tty => (r.tty.clone(), 0),
        Col::StartTime if r.start_epoch_secs == 0 => (DASH.to_string(), 0),
        Col::StartTime => (format_local_datetime(r.start_epoch_secs), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap() -> ProcessSnapshot {
        let mut rows = vec![ProcessRow::basic(1, 0, "init"), ProcessRow::basic(10, 1, "browser"), ProcessRow::basic(11, 10, "tab"), ProcessRow::basic(12, 10, "gpu"), ProcessRow::basic(20, 1, "shell")];
        rows[1].group = ProcessGroup::App;
        rows[2].group = ProcessGroup::App;
        rows[3].group = ProcessGroup::App;
        ProcessSnapshot { rows, ..Default::default() }
    }

    fn opts() -> ViewOpts {
        ViewOpts { group_by_type: true, tree: true, show_kernel: false, compact: false }
    }

    #[test]
    fn keys_round_trip() {
        let k = ProcKey::new(42, 9000);
        assert_eq!(parse_key(&key_string(k)), Some(k));
        assert_eq!(parse_key("group:apps"), None);
    }

    #[test]
    fn grouped_process_targets_include_collapsed_descendants_in_display_order() {
        let mut s = snap();
        let mut second = ProcessRow::basic(5, 1, "browser");
        second.group = ProcessGroup::App;
        s.rows.push(second);
        let mut t = ProcTable::default();
        t.sort = SortSpec { column: SortColumn::Pid, dir: btm_core::tree::SortDir::Asc };
        let shown = t.build(&s, &opts());
        let group = shown.iter().find(|r| r.key == "name:browser").unwrap();
        assert!(!group.expanded);
        assert_eq!(group.icon_owner, Some(ProcKey::new(5, 1)));
        let pids: Vec<_> = t.group_processes(&s, &opts(), "name:browser").into_iter().map(|k| k.pid).collect();
        assert_eq!(pids, [5, 10, 11, 12]);
        assert!(t.group_processes(&s, &opts(), "group:apps").is_empty());
    }

    #[test]
    fn rows_have_one_cell_per_visible_column() {
        let mut t = ProcTable::default();
        let rows = t.build(&snap(), &opts());
        let n = t.visible_columns().len();
        assert!(rows.iter().all(|r| r.cells.len() == n && r.bands.len() == n));
        assert_eq!(rows[0].kind, 1);
        assert_eq!(rows[0].name, "Apps (3)");
    }

    #[test]
    fn expand_and_navigate() {
        let mut t = ProcTable::default();
        let s = snap();
        t.build(&s, &opts());
        let browser = ProcKey::new(10, 1000);
        t.select(Some(browser));
        t.build(&s, &opts());
        assert_eq!(t.navigate(NavKey::Right), NavOutcome::SetExpanded(browser, true));
        t.set_expanded(browser, true, &s.rows);
        t.build(&s, &opts());
        assert!(matches!(t.navigate(NavKey::Right), NavOutcome::Moved(_)));
        assert!(matches!(t.navigate(NavKey::Left), NavOutcome::Moved(_)));
        assert_eq!(t.selected, Some(browser));
        assert_eq!(t.navigate(NavKey::Left), NavOutcome::SetExpanded(browser, false));
    }

    #[test]
    fn filter_keeps_ancestors_and_expands() {
        let mut t = ProcTable::default();
        t.filter = "tab".into();
        let rows = t.build(&snap(), &opts());
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"browser") && names.contains(&"tab"));
        assert!(!names.contains(&"shell") && !names.contains(&"gpu"));
    }

    #[test]
    fn compact_is_apps_only_without_headers() {
        let mut t = ProcTable::default();
        let rows = t.build(&snap(), &ViewOpts { compact: true, ..opts() });
        assert!(rows.iter().all(|r| r.kind == 0));
        assert!(!rows.iter().any(|r| r.name == "shell"));
        assert_eq!(rows[0].cells.len(), 5);
    }

    #[test]
    fn columns_move_resize_persist() {
        let mut t = ProcTable::default();
        t.move_column(Col::Memory, -1);
        let order: Vec<_> = t.visible_columns().iter().map(|c| c.col).collect();
        assert_eq!(&order[..4], &[Col::Name, Col::Cpu, Col::Memory, Col::Pid]);
        t.move_column(Col::Name, 1);
        assert_eq!(t.columns[0].col, Col::Name);
        t.resize(Col::Cpu, 5.0);
        assert_eq!(t.columns[1].width, 40.0);
        let mut u = ProcTable::default();
        u.load_prefs(&t.to_prefs());
        assert_eq!(u.columns, t.columns);
    }

    #[test]
    fn sort_click_only_for_sortable() {
        let mut t = ProcTable::default();
        assert!(t.click_header(Col::Cpu));
        assert_eq!(t.sort.column, SortColumn::Cpu);
        assert!(!t.click_header(Col::User));
    }

    #[test]
    fn reveal_expands_ancestors() {
        let mut t = ProcTable::default();
        let s = snap();
        assert_eq!(t.reveal_pid(11, &s.rows), Some(ProcKey::new(11, 1100)));
        let rows = t.build(&s, &opts());
        assert!(rows.iter().any(|r| r.name == "tab" && r.selected));
    }
}
