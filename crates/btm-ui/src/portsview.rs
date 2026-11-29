//! Ports tab view-model: processes grouped by the port they hold, shown like the Processes table
//! with Port and Address columns in front.
use crate::listviews::ColumnWidths;
use crate::procview::{cell, header_cell, row_matches, Col, DispRow, HeadInfo, ProcTable};
use crate::selection::{Selection, Vis};
use crate::util::{icon_letter, ICON_TINTS};
use btm_core::process::{Pid, ProcKey, ProcessRow, ProcessSnapshot};
use btm_core::providers::PortEntry;
use btm_core::tree::{build_visible, ExpandState, Metrics, SortDir, SortSpec, TreeOptions};
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};

pub const PORTS_VIEW: &str = "ports";
const GROUP_PREFIX: &str = "port:";

/// Columns of the table that are not process columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortCol {
    Port,
    Address,
}

static PORT_COLS: [(PortCol, &str, &str); 2] = [(PortCol::Port, "port", "Port"), (PortCol::Address, "address", "Address")];

pub struct PortsView {
    pub sort: SortSpec,
    /// The table's own column it is sorted by; `None` when sorted by a process column.
    own_sort: Option<PortCol>,
    selection: Selection<String>,
    /// Every port starts folded (unfolded after `set_all_expanded(true)`); ports clicked since are the exceptions.
    all_expanded: bool,
    flipped: HashSet<u16>,
    pub widths: ColumnWidths,
}

impl Deref for PortsView {
    type Target = Selection<String>;
    fn deref(&self) -> &Selection<String> {
        &self.selection
    }
}

impl DerefMut for PortsView {
    fn deref_mut(&mut self) -> &mut Selection<String> {
        &mut self.selection
    }
}

impl Default for PortsView {
    fn default() -> Self {
        PortsView {
            sort: SortSpec::default(),
            own_sort: Some(PortCol::Port),
            selection: Selection::default(),
            all_expanded: false,
            flipped: HashSet::new(),
            widths: ColumnWidths::new(&["port", "address"], &[64.0, 110.0]),
        }
    }
}

/// Process that owns the port of a row.
pub fn key_pid(key: &str) -> Option<Pid> {
    key.split('|').next()?.parse().ok()
}

#[derive(Clone)]
struct Binding<'a> {
    port: u16,
    addresses: Vec<&'a str>,
    owner: &'a ProcessRow,
}

impl PortsView {
    /// Whether `id` named a column that can be sorted by.
    pub fn click_header(&mut self, id: &str) -> bool {
        if let Some((col, _, _)) = PORT_COLS.iter().find(|(_, c, _)| *c == id) {
            self.sort.dir = if self.own_sort == Some(*col) && self.sort.dir == SortDir::Asc { SortDir::Desc } else { SortDir::Asc };
            self.own_sort = Some(*col);
            return true;
        }
        let Some(column) = Col::parse(id).and_then(|c| c.sort_column()) else { return false };
        self.sort = if self.own_sort.is_some() { SortSpec { column, dir: column.default_dir() } } else { self.sort.clicked(column) };
        self.own_sort = None;
        true
    }

    /// Resizes one of the table's own columns; false when `id` is not one of them.
    pub fn resize(&mut self, id: &str, width: f32) -> bool {
        let found = PORT_COLS.iter().position(|(_, c, _)| *c == id);
        if let Some(i) = found {
            self.widths.resize(i, width);
        }
        found.is_some()
    }

    /// Clicking a port row folds or unfolds it when `expand` is set; any other row is selected as in the Processes table.
    pub fn click(&mut self, key: &str, ctrl: bool, shift: bool, expand: bool) {
        if is_port_row(key) {
            self.selection.focus_group(key);
            if expand {
                self.toggle(key);
            }
        } else {
            self.selection.click(key.to_string(), ctrl, shift);
        }
    }

    /// Folds or unfolds a port row. False when `key` is not a port row.
    pub fn toggle(&mut self, key: &str) -> bool {
        let Some(port) = key.strip_prefix(GROUP_PREFIX).and_then(|p| p.parse().ok()) else { return false };
        if !self.flipped.remove(&port) {
            self.flipped.insert(port);
        }
        true
    }

    /// Selects the next process row whose name starts with `ch`; returns its row.
    pub fn select_starting_with(&mut self, ch: char, backwards: bool, rows: &[DispRow]) -> Option<usize> {
        let names: HashMap<String, &str> = rows.iter().map(|r| (r.key.clone(), r.name.as_str())).collect();
        self.selection.select_by_initial(ch, backwards, &names)
    }

    pub fn set_all_expanded(&mut self, expanded: bool) {
        self.all_expanded = expanded;
        self.flipped.clear();
    }

    /// The Port and Address columns followed by the columns of the Processes table.
    pub fn headers(&self, procs: &ProcTable, snap: &ProcessSnapshot) -> Vec<HeadInfo> {
        let mut heads = procs.with_sort(self.sort).headers(snap);
        if self.own_sort.is_some() {
            heads.iter_mut().for_each(|h| h.sort = 0);
        }
        let mark = if self.sort.dir == SortDir::Asc { 1 } else { 2 };
        let own = PORT_COLS.iter().enumerate().map(|(i, (col, id, title))| HeadInfo {
            id,
            title,
            aggregate: String::new(),
            width: self.widths.widths()[i],
            right: false,
            sort: if self.own_sort == Some(*col) { mark } else { 0 },
            is_name: false,
            stretch: false,
            sortable: true,
        });
        own.chain(heads).collect()
    }

    /// Ports held by a running process, in the order the table shows them.
    fn ordered<'a>(&self, ports: &'a [PortEntry], snap: &'a ProcessSnapshot, query: Option<&str>) -> Vec<Binding<'a>> {
        let by_pid: HashMap<Pid, &ProcessRow> = snap.rows.iter().map(|r| (r.key.pid, r)).collect();
        let mut pairs: Vec<_> = ports.iter().filter_map(|e| Some((e, *by_pid.get(&e.pid)?))).filter(|(e, r)| query.is_none_or(|q| e.port.to_string().contains(q) || row_matches(r, q))).collect();
        pairs.sort_by_key(|(e, _)| (e.port, &e.address, e.protocol, e.pid));
        let mut bindings: Vec<Binding> = Vec::new();
        let mut indices = HashMap::new();
        for (entry, owner) in pairs {
            let i = *indices.entry((entry.port, entry.pid)).or_insert(bindings.len());
            if let Some(binding) = bindings.get_mut(i) {
                if binding.addresses.last().copied() != Some(entry.address.as_str()) {
                    binding.addresses.push(&entry.address);
                }
            } else {
                bindings.push(Binding { port: entry.port, addresses: vec![&entry.address], owner });
            }
        }
        match self.own_sort {
            Some(PortCol::Address) => bindings.sort_by(|a, b| a.addresses.cmp(&b.addresses)),
            Some(PortCol::Port) => {}
            None => {
                let owners: Vec<ProcessRow> = bindings.iter().map(|b| b.owner.clone()).collect();
                let opts = TreeOptions { group_by_type: false, tree: false, show_kernel_threads: true, include_children: true, sort: self.sort };
                return build_visible(&owners, &opts, &ExpandState::default()).iter().filter_map(|v| v.row).map(|i| bindings[i].clone()).collect();
            }
        }
        if self.sort.dir == SortDir::Desc {
            bindings.reverse();
        }
        bindings
    }

    pub fn group_processes(&self, ports: &[PortEntry], procs: &ProcTable, snap: &ProcessSnapshot, key: &str) -> Vec<ProcKey> {
        let Some(port) = key.strip_prefix(GROUP_PREFIX).and_then(|p| p.parse::<u16>().ok()) else { return Vec::new() };
        self.ordered(ports, snap, procs.query().as_deref()).into_iter()
            .filter(|b| b.port == port)
            .map(|b| b.owner.key)
            .collect()
    }

    /// Rows of the table: one row per port, with the processes holding it below when several do.
    /// While searching, only the processes matching the search text are listed and every port is unfolded.
    pub fn rows(&mut self, ports: &[PortEntry], procs: &ProcTable, snap: &ProcessSnapshot) -> Vec<DispRow> {
        let query = procs.query();
        let mut groups: Vec<(u16, Vec<Binding>)> = Vec::new();
        for binding in self.ordered(ports, snap, query.as_deref()) {
            match groups.iter_mut().find(|(port, _)| *port == binding.port) {
                Some((_, members)) => members.push(binding),
                None => groups.push((binding.port, vec![binding])),
            }
        }
        let columns = procs.visible_columns();
        let mut out = Vec::new();
        let mut folded: HashMap<String, Vec<String>> = HashMap::new();
        for (port, members) in groups {
            let grouped = members.len() > 1;
            let collapsed = grouped && query.is_none() && self.all_expanded == self.flipped.contains(&port);
            if grouped {
                let mut total = Metrics::default();
                members.iter().for_each(|b| total.add(&Metrics::of(b.owner)));
                let mut seen_addresses = HashSet::new();
                let addresses: Vec<&str> = members.iter().flat_map(|b| b.addresses.iter().copied()).filter(|a| seen_addresses.insert(*a)).collect();
                let mut seen = HashSet::new();
                let names: Vec<&str> = members.iter().map(|b| b.owner.name.as_str()).filter(|n| seen.insert(*n)).collect();
                let first = members[0].owner;
                let mut cells = vec![port.to_string(), addresses.join(", ")];
                let mut bands = vec![0, 0];
                for c in &columns {
                    cells.push(header_cell(c.col, &total));
                    bands.push(cell(c.col, first, &total, true).1);
                }
                let id = format!("{GROUP_PREFIX}{port}");
                out.push(DispRow {
                    kind: 0,
                    selected: self.is_group_focused(&id),
                    key: id,
                    depth: 0,
                    has_children: true,
                    expanded: !collapsed,
                    name: format!("{} ({})", names.join(", "), members.len()),
                    icon: icon_letter(&first.name),
                    icon_owner: Some(first.key),
                    icon_tint: (first.key.pid % ICON_TINTS) as i32,
                    cells,
                    bands,
                });
            }
            if collapsed {
                folded.insert(format!("{GROUP_PREFIX}{port}"), members.iter().map(|b| format!("{}|{port}", b.owner.key.pid)).collect());
                continue;
            }
            for binding in members {
                let r = binding.owner;
                let key = format!("{}|{port}", r.key.pid);
                let metrics = Metrics::of(r);
                let (mut cells, mut bands) = (vec![port.to_string(), binding.addresses.join(",")], vec![0, 0]);
                for c in &columns {
                    let (text, band) = cell(c.col, r, &metrics, false);
                    cells.push(text);
                    bands.push(band);
                }
                out.push(DispRow {
                    kind: 0,
                    selected: self.is_selected(&key),
                    key,
                    depth: grouped as i32,
                    has_children: false,
                    expanded: false,
                    name: crate::util::process_name(r),
                    icon: icon_letter(&r.name),
                    icon_owner: Some(r.key),
                    icon_tint: (r.key.pid % ICON_TINTS) as i32,
                    cells,
                    bands,
                });
            }
        }
        let vis = out
            .iter()
            .map(|r| Vis { key: (!r.key.starts_with(GROUP_PREFIX)).then(|| r.key.clone()), group: r.key.starts_with(GROUP_PREFIX).then(|| r.key.clone()), hidden: folded.remove(&r.key).unwrap_or_default(), depth: r.depth as u16, has_children: r.has_children, expanded: r.expanded })
            .collect();
        self.selection.set_rows(vis);
        for (i, row) in out.iter_mut().enumerate() {
            if !row.selected && row.has_children && self.selection.parent_selected(i) {
                row.selected = true;
            }
        }
        out
    }
}

pub fn is_port_row(key: &str) -> bool {
    key.strip_prefix(GROUP_PREFIX).is_some_and(|p| p.parse::<u16>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::providers::PortProtocol;

    #[test]
    fn multiple_addresses_of_one_owner_share_one_row_per_port() {
        let snap = ProcessSnapshot { rows: vec![ProcessRow::basic(21, 1, "syncthing")], ..Default::default() };
        let ports = [(8384, "::"), (8384, "0.0.0.0"), (8384, "::"), (9000, "::")]
            .map(|(port, address)| PortEntry { protocol: PortProtocol::Tcp, address: address.into(), port, pid: 21 });
        let mut view = PortsView::default();
        let rows = view.rows(&ports, &ProcTable::default(), &snap);
        assert_eq!(rows.len(), 2);
        let row = rows.iter().find(|r| r.cells[0] == "8384").unwrap();
        assert_eq!(row.name, "syncthing");
        assert!(!row.has_children);
        assert_eq!(row.cells[1], "0.0.0.0,::");
        assert_eq!(key_pid(&row.key), Some(21));
    }

    #[test]
    fn port_group_targets_unique_owners_in_display_order() {
        let snap = ProcessSnapshot {
            rows: vec![ProcessRow::basic(21, 1, "server"), ProcessRow::basic(20, 1, "client")],
            ..Default::default()
        };
        let ports = [(21, "127.0.0.2", 8384), (20, "127.0.0.3", 8384), (21, "127.0.0.1", 8384), (20, "127.0.0.1", 9000)]
            .map(|(pid, address, port)| PortEntry { protocol: PortProtocol::Tcp, address: address.into(), port, pid });
        let view = PortsView::default();
        let mut table = ProcTable::default();
        assert_eq!(view.group_processes(&ports, &table, &snap, "port:8384"), [snap.rows[0].key, snap.rows[1].key]);
        table.filter = "client".into();
        assert_eq!(view.group_processes(&ports, &table, &snap, "port:8384"), [snap.rows[1].key]);
    }

    #[test]
    fn port_group_uses_first_child_icon_even_when_collapsed() {
        let snap = ProcessSnapshot {
            rows: vec![ProcessRow::basic(21, 1, "syncthing"), ProcessRow::basic(20, 1, "syncthing")],
            ..Default::default()
        };
        let ports = [21, 20].map(|pid| PortEntry { protocol: PortProtocol::Tcp, address: "127.0.0.1".into(), port: 8384, pid });
        let mut view = PortsView::default();
        let table = ProcTable::default();
        let collapsed = view.rows(&ports, &table, &snap);
        assert_eq!(collapsed.len(), 1);
        assert_eq!(collapsed[0].icon_owner, Some(snap.rows[1].key));
        view.set_all_expanded(true);
        let expanded = view.rows(&ports, &table, &snap);
        assert_eq!(expanded.len(), 3);
        assert_eq!(expanded[0].icon_owner, expanded[1].icon_owner);
    }
}
