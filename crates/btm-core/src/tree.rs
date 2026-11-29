//! Process tree builder: PPID tree, Apps / Background sections, subtree aggregation, sorting and
//! flattening to visible rows. Pure; no I/O.
use crate::process::{state_name, ProcKey, ProcessGroup, ProcessRow};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortColumn {
    Name,
    Cpu,
    Pid,
    Memory,
    Disk,
    Network,
    Gpu,
    GpuEngine,
    Power,
    PowerTrend,
    Time,
    Command,
    User,
    State,
    Threads,
    Nice,
    GroupId,
    Tty,
    StartTime,
}

impl SortColumn {
    pub const DEFAULT_COLUMNS: [SortColumn; 19] = [
        SortColumn::Name,
        SortColumn::Cpu,
        SortColumn::Pid,
        SortColumn::Memory,
        SortColumn::Disk,
        SortColumn::Network,
        SortColumn::Gpu,
        SortColumn::GpuEngine,
        SortColumn::Power,
        SortColumn::PowerTrend,
        SortColumn::Time,
        SortColumn::Command,
        SortColumn::User,
        SortColumn::State,
        SortColumn::Threads,
        SortColumn::Nice,
        SortColumn::GroupId,
        SortColumn::Tty,
        SortColumn::StartTime,
    ];

    pub fn is_text(self) -> bool {
        matches!(self, SortColumn::Name | SortColumn::GpuEngine | SortColumn::Command | SortColumn::User | SortColumn::State | SortColumn::Tty)
    }
    /// First click: numeric columns descending, text ascending.
    pub fn default_dir(self) -> SortDir {
        if self.is_text() {
            SortDir::Asc
        } else {
            SortDir::Desc
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            SortColumn::Name => "name",
            SortColumn::Cpu => "cpu",
            SortColumn::Pid => "pid",
            SortColumn::Memory => "memory",
            SortColumn::Disk => "disk",
            SortColumn::Network => "network",
            SortColumn::Gpu => "gpu",
            SortColumn::GpuEngine => "gpu_engine",
            SortColumn::Power => "power",
            SortColumn::PowerTrend => "power_trend",
            SortColumn::Time => "time",
            SortColumn::Command => "command",
            SortColumn::User => "user",
            SortColumn::State => "state",
            SortColumn::Threads => "threads",
            SortColumn::Nice => "nice",
            SortColumn::GroupId => "group_id",
            SortColumn::Tty => "tty",
            SortColumn::StartTime => "start_time",
        }
    }
    pub fn parse(s: &str) -> Option<SortColumn> {
        SortColumn::DEFAULT_COLUMNS.into_iter().find(|c| c.as_str() == s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    pub fn as_str(self) -> &'static str {
        match self {
            SortDir::Asc => "asc",
            SortDir::Desc => "desc",
        }
    }
    pub fn parse(s: &str) -> Option<SortDir> {
        match s {
            "asc" => Some(SortDir::Asc),
            "desc" => Some(SortDir::Desc),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortSpec {
    pub column: SortColumn,
    pub dir: SortDir,
}

impl Default for SortSpec {
    fn default() -> Self {
        SortSpec { column: SortColumn::Name, dir: SortDir::Asc }
    }
}

impl SortSpec {
    /// Header click: same column flips direction, a new column starts at its default direction.
    pub fn clicked(self, col: SortColumn) -> SortSpec {
        if self.column == col {
            SortSpec {
                column: col,
                dir: if self.dir == SortDir::Asc { SortDir::Desc } else { SortDir::Asc },
            }
        } else {
            SortSpec { column: col, dir: col.default_dir() }
        }
    }
}

/// Summable per-process metrics (a parent row shows the totals of its whole subtree).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub cpu_pct: f64,
    pub mem_bytes: f64,
    pub disk_bps: f64,
    pub net_bps: f64,
    pub gpu_pct: f64,
    pub power_fraction: f64,
    pub power_trend_fraction: f64,
    pub threads: f64,
    pub cpu_time_secs: f64,
    /// Age of the oldest process in the subtree.
    pub runtime_secs: f64,
}

impl Metrics {
    pub fn of(r: &ProcessRow) -> Metrics {
        Metrics {
            cpu_pct: r.cpu_pct as f64,
            mem_bytes: r.mem_bytes as f64,
            disk_bps: r.disk_bps.unwrap_or(0.0),
            net_bps: r.net_bps.unwrap_or(0.0),
            gpu_pct: r.gpu_pct.unwrap_or(0.0) as f64,
            power_fraction: r.power_fraction.unwrap_or(0.0) as f64,
            power_trend_fraction: r.power_trend_fraction.unwrap_or(0.0) as f64,
            threads: r.threads as f64,
            cpu_time_secs: r.cpu_time_secs as f64,
            runtime_secs: r.runtime_secs as f64,
        }
    }
    pub fn add(&mut self, o: &Metrics) {
        self.cpu_pct += o.cpu_pct;
        self.mem_bytes += o.mem_bytes;
        self.disk_bps += o.disk_bps;
        self.net_bps += o.net_bps;
        self.gpu_pct += o.gpu_pct;
        self.power_fraction += o.power_fraction;
        self.power_trend_fraction += o.power_trend_fraction;
        self.threads += o.threads;
        self.cpu_time_secs += o.cpu_time_secs;
        self.runtime_secs = self.runtime_secs.max(o.runtime_secs);
    }
}

#[derive(Clone, Debug)]
pub struct TreeOptions {
    pub group_by_type: bool,
    /// `false` = flat list (every process is a root).
    pub tree: bool,
    pub show_kernel_threads: bool,
    /// Whether a parent row shows the totals of its whole subtree rather than only its own values.
    pub include_children: bool,
    pub sort: SortSpec,
}

impl Default for TreeOptions {
    fn default() -> Self {
        TreeOptions { group_by_type: true, tree: true, show_kernel_threads: false, include_children: true, sort: SortSpec::default() }
    }
}

/// Which nodes are expanded. Default is collapsed (like Windows).
#[derive(Clone, Debug, Default)]
pub struct ExpandState {
    pub expanded: HashSet<ProcKey>,
    pub expand_all: bool,
    pub collapsed_groups: HashSet<ProcessGroup>,
    /// Expanded nodes that group same-named top-level processes.
    pub expanded_names: HashSet<String>,
}

impl ExpandState {
    pub fn is_expanded(&self, k: &ProcKey) -> bool {
        self.expand_all || self.expanded.contains(k)
    }
    pub fn toggle(&mut self, k: ProcKey) {
        if self.expand_all {
            // leave "expand all": materialise is not possible without the tree, so just clear.
            self.expand_all = false;
        }
        if !self.expanded.remove(&k) {
            self.expanded.insert(k);
        }
    }
    pub fn collapse_all(&mut self) {
        self.expand_all = false;
        self.expanded.clear();
        self.expanded_names.clear();
    }
    pub fn expand_all(&mut self) {
        self.expand_all = true;
    }
    pub fn is_name_expanded(&self, name: &str) -> bool {
        self.expand_all || self.expanded_names.contains(name)
    }
    pub fn toggle_name(&mut self, name: &str) {
        if !self.expanded_names.remove(name) {
            self.expanded_names.insert(name.to_string());
        }
    }
    pub fn toggle_group(&mut self, g: ProcessGroup) {
        if !self.collapsed_groups.remove(&g) {
            self.collapsed_groups.insert(g);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VisibleKind {
    GroupHeader { group: ProcessGroup, count: usize, collapsed: bool },
    Process,
}

#[derive(Clone, Debug)]
pub struct VisibleRow {
    pub kind: VisibleKind,
    /// Index into the input slice. For a name group, this is its first child in sort order.
    pub row: Option<usize>,
    pub key: Option<ProcKey>,
    pub depth: u16,
    pub has_children: bool,
    pub expanded: bool,
    /// Values to display for this row.
    pub metrics: Metrics,
    /// Whether `metrics` add up several processes.
    pub aggregated: bool,
    /// Number of processes in the subtree including this one.
    pub subtree_size: usize,
    /// Set when this row stands for several processes with the same name; holds the name and how
    /// many processes it groups. Such a row has no key of its own.
    pub name_group: Option<(String, usize)>,
    /// The processes folded away below this row, in display order.
    pub hidden: Vec<ProcKey>,
}

struct Node {
    idx: usize,
    parent: Option<usize>,
    children: Vec<usize>,
    agg: Metrics,
    /// Values shown for the node and used to order it among its siblings.
    shown: Metrics,
    size: usize,
    /// Name shared by the children of a node that only groups processes.
    group_name: Option<String>,
}

/// Build the visible, sorted rows.
/// Keys of the processes below `start` (and `start` itself when `include_self`), in display order.
fn subtree_keys(rows: &[ProcessRow], nodes: &[Node], sorted_children: &[Vec<usize>], start: usize, include_self: bool) -> Vec<ProcKey> {
    let mut out = Vec::new();
    let mut stack = vec![start];
    while let Some(n) = stack.pop() {
        if (include_self || n != start) && nodes[n].group_name.is_none() {
            out.push(rows[nodes[n].idx].key);
        }
        stack.extend(sorted_children[n].iter().rev().copied());
    }
    out
}

pub fn build_visible(rows: &[ProcessRow], opts: &TreeOptions, expand: &ExpandState) -> Vec<VisibleRow> {
    // 1. filter
    let kept: Vec<usize> = (0..rows.len()).filter(|&i| opts.show_kernel_threads || !rows[i].is_kernel_thread).collect();
    let mut by_pid: HashMap<u32, usize> = HashMap::new(); // pid -> node id
    let mut nodes: Vec<Node> = Vec::with_capacity(kept.len());
    for (n, &i) in kept.iter().enumerate() {
        by_pid.entry(rows[i].key.pid).or_insert(n);
        nodes.push(Node { idx: i, parent: None, children: vec![], agg: Metrics::of(&rows[i]), shown: Metrics::of(&rows[i]), size: 1, group_name: None });
    }
    // 2. parents (tree mode only)
    if opts.tree {
        for n in 0..nodes.len() {
            let r = &rows[nodes[n].idx];
            if r.ppid != r.key.pid {
                if let Some(&p) = by_pid.get(&r.ppid) {
                    if p != n {
                        nodes[n].parent = Some(p);
                    }
                }
            }
        }
        // Break cycles in O(n): the first node revisited on a walk up becomes a root.
        // state: 0 = unvisited, 1 = on the current path, 2 = finished
        let mut state = vec![0u8; nodes.len()];
        for start in 0..nodes.len() {
            if state[start] != 0 {
                continue;
            }
            let mut path = Vec::new();
            let mut cur = start;
            loop {
                match state[cur] {
                    2 => break,
                    1 => {
                        nodes[cur].parent = None;
                        break;
                    }
                    _ => {}
                }
                state[cur] = 1;
                path.push(cur);
                match nodes[cur].parent {
                    Some(p) => cur = p,
                    None => break,
                }
            }
            for n in path {
                state[n] = 2;
            }
        }
        // section split: a parent in another section makes the child a section root
        if opts.group_by_type {
            for n in 0..nodes.len() {
                if let Some(p) = nodes[n].parent {
                    if rows[nodes[p].idx].group != rows[nodes[n].idx].group {
                        nodes[n].parent = None;
                    }
                }
            }
        }
        for n in 0..nodes.len() {
            if let Some(p) = nodes[n].parent {
                nodes[p].children.push(n);
            }
        }
        // Top-level apps with the same name are gathered under one node.
        if opts.group_by_type {
            let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
            for n in 0..nodes.len() {
                let r = &rows[nodes[n].idx];
                if nodes[n].parent.is_none() && r.group == ProcessGroup::App && !r.name.is_empty() {
                    by_name.entry(r.name.as_str()).or_default().push(n);
                }
            }
            let mut shared: Vec<Vec<usize>> = by_name.into_values().filter(|m| m.len() > 1).collect();
            shared.sort_by_key(|m| m[0]);
            for members in shared {
                let g = nodes.len();
                let first = nodes[members[0]].idx;
                for &m in &members {
                    nodes[m].parent = Some(g);
                }
                nodes.push(Node {
                    idx: first,
                    parent: None,
                    children: members,
                    agg: Metrics::default(),
                    shown: Metrics::default(),
                    size: 0,
                    group_name: Some(rows[first].name.clone()),
                });
            }
        }
    }
    // 3. aggregate bottom-up (iterative pre-order then reverse)
    let roots: Vec<usize> = (0..nodes.len()).filter(|&n| nodes[n].parent.is_none()).collect();
    let mut order = Vec::with_capacity(nodes.len());
    let mut stack: Vec<usize> = roots.clone();
    while let Some(n) = stack.pop() {
        order.push(n);
        stack.extend(nodes[n].children.iter().copied());
    }
    for &n in order.iter().rev() {
        if let Some(p) = nodes[n].parent {
            let (agg, size) = (nodes[n].agg, nodes[n].size);
            nodes[p].agg.add(&agg);
            nodes[p].size += size;
        }
    }
    if opts.include_children {
        for node in &mut nodes {
            node.shown = node.agg;
        }
    } else {
        for n in 0..nodes.len() {
            if nodes[n].group_name.is_some() {
                nodes[n].shown = nodes[n].children.iter().fold(Metrics::default(), |mut total, &c| {
                    total.add(&nodes[c].shown);
                    total
                });
            }
        }
    }
    // 4. sort children and roots
    let sort = opts.sort;
    let cmp = |a: usize, b: usize, nodes: &Vec<Node>| -> std::cmp::Ordering {
        let ord = compare_nodes(rows, nodes, a, b, sort.column);
        let ord = if sort.dir == SortDir::Desc { ord.reverse() } else { ord };
        ord.then_with(|| rows[nodes[a].idx].key.pid.cmp(&rows[nodes[b].idx].key.pid))
    };
    // siblings and roots are ordered by their subtree totals
    let mut sorted_children: Vec<Vec<usize>> = vec![vec![]; nodes.len()];
    for n in 0..nodes.len() {
        if nodes[n].children.is_empty() {
            continue;
        }
        let mut ch = nodes[n].children.clone();
        ch.sort_by(|&a, &b| cmp(a, b, &nodes));
        sorted_children[n] = ch;
    }
    // 5. sections
    let sections: Vec<(Option<ProcessGroup>, Vec<usize>)> = if opts.group_by_type {
        [ProcessGroup::App, ProcessGroup::Background]
            .into_iter()
            .map(|g| (Some(g), roots.iter().copied().filter(|&n| rows[nodes[n].idx].group == g).collect()))
            .collect()
    } else {
        vec![(None, roots.clone())]
    };
    // 6. flatten
    let mut out = Vec::new();
    for (group, mut section_roots) in sections {
        section_roots.sort_by(|&a, &b| cmp(a, b, &nodes));
        let mut collapsed = false;
        if let Some(g) = group {
            collapsed = expand.collapsed_groups.contains(&g);
            let mut total = Metrics::default();
            let mut count = 0;
            for &r in &section_roots {
                total.add(&nodes[r].agg);
                count += nodes[r].size;
            }
            let hidden = if collapsed {
                section_roots.iter().flat_map(|&r| subtree_keys(rows, &nodes, &sorted_children, r, true)).collect()
            } else {
                Vec::new()
            };
            out.push(VisibleRow {
                kind: VisibleKind::GroupHeader { group: g, count, collapsed },
                row: None,
                key: None,
                depth: 0,
                has_children: count > 0,
                expanded: !collapsed,
                metrics: total,
                aggregated: true,
                subtree_size: count,
                name_group: None,
                hidden,
            });
        }
        if collapsed {
            continue;
        }
        let mut stack: Vec<(usize, u16)> = section_roots.iter().rev().map(|&n| (n, 0u16)).collect();
        while let Some((n, depth)) = stack.pop() {
            let node = &nodes[n];
            let key = rows[node.idx].key;
            let has_children = !node.children.is_empty();
            let expanded = has_children
                && match &node.group_name {
                    Some(name) => expand.is_name_expanded(name),
                    None => expand.is_expanded(&key),
                };
            out.push(VisibleRow {
                kind: VisibleKind::Process,
                row: Some(if node.group_name.is_some() { nodes[sorted_children[n][0]].idx } else { node.idx }),
                key: if node.group_name.is_some() { None } else { Some(key) },
                depth,
                has_children,
                expanded,
                metrics: node.shown,
                aggregated: has_children && (opts.include_children || node.group_name.is_some()),
                subtree_size: node.size,
                name_group: node.group_name.clone().map(|n| (n, node.children.len())),
                hidden: if has_children && !expanded { subtree_keys(rows, &nodes, &sorted_children, n, false) } else { Vec::new() },
            });
            if expanded {
                for &c in sorted_children[n].iter().rev() {
                    stack.push((c, depth + 1));
                }
            }
        }
    }
    out
}

fn text_key(r: &ProcessRow, c: SortColumn) -> String {
    match c {
        SortColumn::Name => r.name.to_lowercase(),
        SortColumn::GpuEngine => r.gpu_engine.clone().unwrap_or_default().to_lowercase(),
        SortColumn::Command => r.cmdline.to_lowercase(),
        SortColumn::User => r.user.to_lowercase(),
        SortColumn::State => state_name(r.state.encode_utf8(&mut [0; 4])).to_string(),
        SortColumn::Tty => r.tty.to_lowercase(),
        _ => String::new(),
    }
}

fn numeric(r: &ProcessRow, m: &Metrics, c: SortColumn) -> f64 {
    match c {
        SortColumn::Cpu => m.cpu_pct,
        SortColumn::Pid => r.key.pid as f64,
        SortColumn::Memory => m.mem_bytes,
        SortColumn::Disk => m.disk_bps,
        SortColumn::Network => m.net_bps,
        SortColumn::Gpu => m.gpu_pct,
        SortColumn::Power => m.power_fraction,
        SortColumn::PowerTrend => m.power_trend_fraction,
        SortColumn::Time => m.runtime_secs,
        SortColumn::Threads => m.threads,
        SortColumn::Nice => r.nice as f64,
        SortColumn::GroupId => r.gid as f64,
        SortColumn::StartTime => r.start_epoch_secs as f64,
        _ => 0.0,
    }
}

fn compare_nodes(
    rows: &[ProcessRow],
    nodes: &Vec<Node>,
    a: usize,
    b: usize,
    col: SortColumn,
) -> std::cmp::Ordering {
    let (ra, rb) = (&rows[nodes[a].idx], &rows[nodes[b].idx]);
    if col.is_text() {
        text_key(ra, col).cmp(&text_key(rb, col))
    } else {
        numeric(ra, &nodes[a].shown, col).total_cmp(&numeric(rb, &nodes[b].shown, col))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, ppid: u32, name: &str, cpu: f32, group: ProcessGroup) -> ProcessRow {
        let mut r = ProcessRow::basic(pid, ppid, name);
        r.cpu_pct = cpu;
        r.mem_bytes = (cpu as u64) * 1000;
        r.group = group;
        r
    }

    fn names(v: &[VisibleRow], rows: &[ProcessRow]) -> Vec<String> {
        v.iter()
            .map(|r| match &r.kind {
                VisibleKind::GroupHeader { group, .. } => format!("[{}]", group.label()),
                VisibleKind::Process => format!("{}{}", " ".repeat(r.depth as usize), rows[r.row.unwrap()].name),
            })
            .collect()
    }

    fn opts(col: SortColumn, dir: SortDir) -> TreeOptions {
        TreeOptions { sort: SortSpec { column: col, dir }, ..Default::default() }
    }

    #[test]
    fn sections_and_collapsed_totals() {
        let rows = vec![
            row(1, 0, "init", 0.0, ProcessGroup::Background),
            row(10, 1, "browser", 1.0, ProcessGroup::App),
            row(11, 10, "tab1", 5.0, ProcessGroup::App),
            row(12, 10, "tab2", 4.0, ProcessGroup::App),
            row(20, 1, "daemon", 2.0, ProcessGroup::Background),
        ];
        let v = build_visible(&rows, &opts(SortColumn::Name, SortDir::Asc), &ExpandState::default());
        assert_eq!(names(&v, &rows), ["[Apps]", "browser", "[Background processes]", "init"]);
        // browser collapsed: subtree totals 1+5+4 = 10
        assert_eq!(v[1].metrics.cpu_pct, 10.0);
        assert!(v[1].has_children && !v[1].expanded);
        // init is a root of Background; its child daemon is also Background
        assert_eq!(v[3].subtree_size, 2);
        match &v[0].kind {
            VisibleKind::GroupHeader { count, .. } => assert_eq!(*count, 3),
            _ => panic!(),
        }
    }

    #[test]
    fn expanded_shows_own_values_and_children_sorted() {
        let rows = vec![
            row(10, 1, "browser", 1.0, ProcessGroup::App),
            row(11, 10, "tab1", 5.0, ProcessGroup::App),
            row(12, 10, "tab2", 9.0, ProcessGroup::App),
        ];
        let mut ex = ExpandState::default();
        ex.expanded.insert(rows[0].key);
        let v = build_visible(&rows, &opts(SortColumn::Cpu, SortDir::Desc), &ex);
        assert_eq!(names(&v, &rows), ["[Apps]", "browser", " tab2", " tab1", "[Background processes]"]);
        assert_eq!(v[1].metrics.cpu_pct, 1.0);
        assert_eq!(v[2].depth, 1);
    }

    #[test]
    fn roots_sorted_by_subtree_aggregate() {
        let rows = vec![
            row(1, 0, "a", 1.0, ProcessGroup::App),
            row(2, 1, "a-child", 50.0, ProcessGroup::App),
            row(3, 0, "b", 10.0, ProcessGroup::App),
        ];
        let v = build_visible(&rows, &opts(SortColumn::Cpu, SortDir::Desc), &ExpandState::default());
        // a (51 total) floats above b (10) although a's own value is smaller
        assert_eq!(names(&v, &rows)[1], "a");
    }

    #[test]
    fn orphans_become_roots() {
        let rows = vec![row(5, 999, "orphan", 0.0, ProcessGroup::Background)];
        let v = build_visible(&rows, &TreeOptions { group_by_type: false, ..Default::default() }, &ExpandState::default());
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].depth, 0);
    }

    #[test]
    fn cycles_do_not_hang_or_lose_rows() {
        let rows = vec![
            row(1, 2, "a", 0.0, ProcessGroup::Background),
            row(2, 3, "b", 0.0, ProcessGroup::Background),
            row(3, 1, "c", 0.0, ProcessGroup::Background),
        ];
        let mut ex = ExpandState::default();
        ex.expand_all();
        let v = build_visible(&rows, &TreeOptions { group_by_type: false, ..Default::default() }, &ex);
        assert_eq!(v.len(), 3);
    }

    #[test]
    fn self_parent_is_root() {
        let rows = vec![row(7, 7, "self", 0.0, ProcessGroup::Background)];
        let v = build_visible(&rows, &TreeOptions { group_by_type: false, ..Default::default() }, &ExpandState::default());
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn child_in_other_section_becomes_section_root() {
        let rows = vec![
            row(1, 0, "launcher", 0.0, ProcessGroup::Background),
            row(2, 1, "app", 3.0, ProcessGroup::App),
        ];
        let v = build_visible(&rows, &TreeOptions::default(), &ExpandState::default());
        assert_eq!(names(&v, &rows), ["[Apps]", "app", "[Background processes]", "launcher"]);
        assert_eq!(v[1].depth, 0);
    }

    #[test]
    fn kernel_threads_hidden_by_default() {
        let mut k = row(2, 0, "kthreadd", 0.0, ProcessGroup::Background);
        k.is_kernel_thread = true;
        let rows = vec![k, row(3, 2, "kworker", 0.0, ProcessGroup::Background)];
        let mut rows = rows;
        rows[1].is_kernel_thread = true;
        let hidden = build_visible(&rows, &TreeOptions { group_by_type: false, ..Default::default() }, &ExpandState::default());
        assert!(hidden.is_empty());
        let shown = build_visible(&rows, &TreeOptions { group_by_type: false, show_kernel_threads: true, ..Default::default() }, &ExpandState::default());
        assert_eq!(shown.len(), 1); // collapsed: kworker is the child of kthreadd
    }

    #[test]
    fn flat_mode_has_no_nesting() {
        let rows = vec![row(1, 0, "a", 1.0, ProcessGroup::App), row(2, 1, "b", 2.0, ProcessGroup::App)];
        let mut ex = ExpandState::default();
        ex.expand_all();
        let v = build_visible(&rows, &TreeOptions { tree: false, ..Default::default() }, &ex);
        assert!(v.iter().all(|r| r.depth == 0 && !r.has_children));
    }

    #[test]
    fn sort_is_stable_with_pid_tiebreak() {
        let rows = vec![
            row(30, 0, "x", 1.0, ProcessGroup::App),
            row(10, 0, "x", 1.0, ProcessGroup::App),
            row(20, 0, "x", 1.0, ProcessGroup::App),
        ];
        let v = build_visible(&rows, &opts(SortColumn::Cpu, SortDir::Desc), &ExpandState::default());
        let pids: Vec<_> = v.iter().filter_map(|r| r.key.map(|k| k.pid)).collect();
        assert_eq!(pids, [10, 20, 30]);
        let v2 = build_visible(&rows, &opts(SortColumn::Cpu, SortDir::Desc), &ExpandState::default());
        let pids2: Vec<_> = v2.iter().filter_map(|r| r.key.map(|k| k.pid)).collect();
        assert_eq!(pids, pids2);
    }

    #[test]
    fn collapsed_group_hides_rows() {
        let rows = vec![row(1, 0, "a", 1.0, ProcessGroup::App)];
        let mut ex = ExpandState::default();
        ex.toggle_group(ProcessGroup::App);
        let v = build_visible(&rows, &TreeOptions::default(), &ex);
        assert_eq!(v.len(), 2); // two headers only
    }

    #[test]
    fn sort_click_semantics() {
        let s = SortSpec::default();
        let s = s.clicked(SortColumn::Cpu);
        assert_eq!((s.column, s.dir), (SortColumn::Cpu, SortDir::Desc));
        let s = s.clicked(SortColumn::Cpu);
        assert_eq!(s.dir, SortDir::Asc);
        let s = s.clicked(SortColumn::Name);
        assert_eq!(s.dir, SortDir::Asc);
    }

    #[test]
    fn deep_chain_does_not_overflow_stack() {
        let mut rows = vec![row(1, 0, "p1", 0.0, ProcessGroup::Background)];
        for i in 2..=20_000u32 {
            rows.push(row(i, i - 1, "p", 0.0, ProcessGroup::Background));
        }
        let mut ex = ExpandState::default();
        ex.expand_all();
        let v = build_visible(&rows, &TreeOptions { group_by_type: false, ..Default::default() }, &ex);
        assert_eq!(v.len(), 20_000);
    }
}
