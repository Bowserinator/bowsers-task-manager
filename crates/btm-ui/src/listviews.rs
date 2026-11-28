//! Startup, Services and Crontab tab view-models: sorting, filtering, selection and per-state actions. Pure.
use crate::selection::Selection;
use crate::util::{icon_letter, name_tint};
use btm_core::cron::CronEntry;
use btm_core::providers::{ServiceAction, ServiceCaps, ServiceInfo, ServiceScope, ServiceState, StartupEntry, StartupType};
use btm_store::ColumnPref;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Asc,
    Desc,
}

impl Dir {
    fn key(self, text: String) -> (Option<String>, Option<std::cmp::Reverse<String>>) {
        match self {
            Self::Asc => (Some(text), None),
            Self::Desc => (None, Some(std::cmp::Reverse(text))),
        }
    }
}

/// Click on a header: same column flips, a new column starts ascending.
fn clicked(cur: (usize, Dir), col: usize) -> (usize, Dir) {
    if cur.0 == col {
        (col, if cur.1 == Dir::Asc { Dir::Desc } else { Dir::Asc })
    } else {
        (col, Dir::Asc)
    }
}

fn sorts(cur: (usize, Dir), n: usize) -> Vec<i32> {
    (0..n).map(|i| if i != cur.0 { 0 } else if cur.1 == Dir::Asc { 1 } else { 2 }).collect()
}

fn ord(o: Ordering, d: Dir) -> Ordering {
    if d == Dir::Desc {
        o.reverse()
    } else {
        o
    }
}

const MIN_COLUMN_WIDTH: f32 = 40.0;
const MAX_COLUMN_WIDTH: f32 = 800.0;

/// User-adjustable column widths of a list, kept in column order and saved by column id.
pub struct ColumnWidths {
    ids: &'static [&'static str],
    widths: Vec<f32>,
}

impl ColumnWidths {
    pub fn new(ids: &'static [&'static str], defaults: &[f32]) -> Self {
        ColumnWidths { ids, widths: defaults.to_vec() }
    }

    pub fn widths(&self) -> &[f32] {
        &self.widths
    }

    pub fn resize(&mut self, col: usize, width: f32) {
        if let Some(w) = self.widths.get_mut(col) {
            *w = width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
        }
    }

    pub fn load(&mut self, prefs: &[ColumnPref]) {
        for p in prefs {
            if let Some(i) = self.ids.iter().position(|id| *id == p.col) {
                self.widths[i] = (p.width as f32).clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
            }
        }
    }

    pub fn to_prefs(&self) -> Vec<ColumnPref> {
        self.ids.iter().zip(&self.widths).enumerate().map(|(i, (id, w))| ColumnPref { col: (*id).to_string(), pos: i as i64, width: f64::from(*w), visible: true }).collect()
    }
}

// ---- Startup ----------------------------------------------------------------------------------

pub const STARTUP_VIEW: &str = "startup";

#[derive(Clone, Debug, PartialEq)]
pub struct StartupLine {
    pub key: String,
    pub name: String,
    pub source: String,
    pub status: String,
    pub command: String,
    pub icon: String,
    pub icon_tint: i32,
    pub selected: bool,
    pub enabled: bool,
}

pub fn startup_key(e: &StartupEntry) -> String {
    format!("{}|{}", e.name, e.path)
}

pub struct StartupView {
    pub filter: String,
    pub search_open: bool,
    pub sort: (usize, Dir),
    selection: Selection<String>,
    pub cols: ColumnWidths,
}

impl Default for StartupView {
    fn default() -> Self {
        StartupView { filter: String::new(), search_open: false, sort: (0, Dir::Asc), selection: Selection::default(), cols: ColumnWidths::new(&["name", "source", "status", "command"], &[220.0, 140.0, 90.0, 300.0]) }
    }
}

impl Deref for StartupView {
    type Target = Selection<String>;
    fn deref(&self) -> &Selection<String> {
        &self.selection
    }
}

impl DerefMut for StartupView {
    fn deref_mut(&mut self) -> &mut Selection<String> {
        &mut self.selection
    }
}

impl StartupView {
    pub fn click_header(&mut self, col: usize) {
        self.sort = clicked(self.sort, col);
    }
    pub fn sort_marks(&self) -> Vec<i32> {
        sorts(self.sort, 4)
    }

    /// `enabled_of` supplies the effective state (after local changes).
    pub fn lines(&self, entries: &[StartupEntry], enabled_of: &dyn Fn(&StartupEntry) -> bool) -> Vec<StartupLine> {
        let q = self.filter.trim().to_lowercase();
        let mut v: Vec<StartupLine> = entries
            .iter()
            .filter(|e| q.is_empty() || crate::util::contains_folded(&e.name, &q) || crate::util::contains_folded(&e.command, &q) || crate::util::contains_folded(e.source.label(), &q))
            .map(|e| {
                let en = enabled_of(e);
                let key = startup_key(e);
                StartupLine {
                    selected: self.selection.is_selected(&key),
                    key,
                    icon: icon_letter(&e.name),
                    icon_tint: name_tint(&e.name),
                    name: e.name.clone(),
                    source: e.source.label().to_string(),
                    status: if en { "Enabled" } else { "Disabled" }.to_string(),
                    command: e.command.clone(),
                    enabled: en,
                }
            })
            .collect();
        let (col, dir) = self.sort;
        if col == 0 || col == 3 {
            v.sort_by_cached_key(|r| (dir.key(if col == 0 { r.name.to_lowercase() } else { r.command.to_lowercase() }), r.name.clone()));
        } else {
            v.sort_by(|a, b| {
                let o = if col == 1 { a.source.cmp(&b.source) } else { a.status.cmp(&b.status) };
                ord(o, dir).then_with(|| a.name.cmp(&b.name))
            });
        }
        v
    }
}

// ---- Services ---------------------------------------------------------------------------------

pub const SERVICES_VIEW: &str = "services";

#[derive(Clone, Debug, PartialEq)]
pub struct ServiceLine {
    pub key: String,
    pub name: String,
    pub pid: String,
    pub description: String,
    pub status: String,
    pub startup: String,
    pub group: String,
    /// 0 running, 1 stopped, 2 failed, 3 activating
    pub tint: i32,
    pub selected: bool,
}

pub fn service_key(s: &ServiceInfo) -> String {
    format!("{}|{}", if s.scope == ServiceScope::System { "system" } else { "user" }, s.name)
}

pub fn status_text(s: ServiceState) -> &'static str {
    match s {
        ServiceState::Running => "Running",
        ServiceState::Stopped => "Stopped",
        ServiceState::Failed => "Failed",
        ServiceState::Activating => "Starting",
        ServiceState::Unknown => "–",
    }
}

pub fn status_tint(s: ServiceState) -> i32 {
    match s {
        ServiceState::Running => 0,
        ServiceState::Stopped => 1,
        ServiceState::Failed => 2,
        ServiceState::Activating => 3,
        ServiceState::Unknown => 4,
    }
}

pub struct ServicesView {
    pub filter: String,
    pub search_open: bool,
    pub scope: ServiceScope,
    pub sort: (usize, Dir),
    selection: Selection<String>,
    pub cols: ColumnWidths,
}

impl Default for ServicesView {
    fn default() -> Self {
        ServicesView {
            filter: String::new(),
            search_open: false,
            scope: ServiceScope::System,
            sort: (0, Dir::Asc),
            selection: Selection::default(),
            cols: ColumnWidths::new(&["name", "pid", "description", "status", "startup", "group"], &[200.0, 60.0, 300.0, 90.0, 100.0, 140.0]),
        }
    }
}

impl Deref for ServicesView {
    type Target = Selection<String>;
    fn deref(&self) -> &Selection<String> {
        &self.selection
    }
}

impl DerefMut for ServicesView {
    fn deref_mut(&mut self) -> &mut Selection<String> {
        &mut self.selection
    }
}

impl ServicesView {
    pub fn click_header(&mut self, col: usize) {
        self.sort = clicked(self.sort, col);
    }
    pub fn sort_marks(&self) -> Vec<i32> {
        sorts(self.sort, 6)
    }

    pub fn lines(&self, services: &[ServiceInfo]) -> Vec<ServiceLine> {
        let q = self.filter.trim().to_lowercase();
        let matches = |s: &ServiceInfo| {
            q.is_empty() || [s.name.as_str(), s.description.as_str(), s.group.as_str(), startup_text(s)].iter().any(|f| crate::util::contains_folded(f, &q)) || s.pid.is_some_and(|p| p.to_string().contains(&q))
        };
        let mut v: Vec<&ServiceInfo> = services.iter().filter(|s| s.scope == self.scope && matches(s)).collect();
        let (col, dir) = self.sort;
        if col == 0 || col == 2 {
            v.sort_by_cached_key(|r| (dir.key(if col == 0 { r.name.to_lowercase() } else { r.description.to_lowercase() }), r.name.as_str()));
        } else {
            v.sort_by(|a, b| {
                let o = match col {
                    1 => a.pid.unwrap_or(0).cmp(&b.pid.unwrap_or(0)),
                    3 => status_text(a.state).cmp(status_text(b.state)),
                    4 => startup_text(a).cmp(startup_text(b)),
                    _ => a.group.cmp(&b.group),
                };
                ord(o, dir).then_with(|| a.name.cmp(&b.name))
            });
        }
        v.into_iter()
            .map(|s| {
                let key = service_key(s);
                ServiceLine {
                    selected: self.selection.is_selected(&key),
                    key,
                    name: s.name.clone(),
                    pid: s.pid.map(|p| p.to_string()).unwrap_or_default(),
                    description: s.description.clone(),
                    status: status_text(s.state).to_string(),
                    startup: startup_text(s).to_string(),
                    group: s.group.clone(),
                    tint: status_tint(s.state),
                }
            })
            .collect()
    }
}

fn startup_text(s: &ServiceInfo) -> &str {
    s.startup_label.as_deref().unwrap_or_else(|| s.startup_type.label())
}

/// Which actions make sense for a unit right now. `provider` is what the provider itself offers.
pub fn available_actions(s: &ServiceInfo, caps: &ServiceCaps, provider: &[ServiceAction]) -> Vec<ServiceAction> {
    let running = matches!(s.state, ServiceState::Running | ServiceState::Activating);
    let masked = s.startup_type == StartupType::Masked;
    let mut v = Vec::new();
    let mut offer = |a: ServiceAction, ok: bool| {
        if ok && caps.actions.contains(&a) && provider.contains(&a) {
            v.push(a);
        }
    };
    offer(ServiceAction::Start, !running && !masked);
    offer(ServiceAction::Stop, running);
    offer(ServiceAction::Restart, running);
    offer(ServiceAction::Reload, running);
    offer(ServiceAction::Enable, !masked && s.startup_type != StartupType::Automatic);
    offer(ServiceAction::Disable, !masked && s.startup_type != StartupType::Disabled);
    offer(ServiceAction::Mask, !masked);
    offer(ServiceAction::Unmask, masked);
    offer(ServiceAction::ViewLogs, caps.logs);
    v
}

/// What a unit looks like after `a` succeeded (the list is refreshed by the collector later).
pub fn apply_action(s: &mut ServiceInfo, a: ServiceAction) {
    match a {
        ServiceAction::Start | ServiceAction::Restart => s.state = ServiceState::Running,
        ServiceAction::Stop => s.state = ServiceState::Stopped,
        ServiceAction::Enable => s.startup_type = StartupType::Automatic,
        ServiceAction::Disable => s.startup_type = StartupType::Disabled,
        ServiceAction::Mask => s.startup_type = StartupType::Masked,
        ServiceAction::Unmask => s.startup_type = StartupType::Manual,
        ServiceAction::Reload | ServiceAction::ViewLogs => {}
    }
    if matches!(a, ServiceAction::Enable | ServiceAction::Disable | ServiceAction::Mask | ServiceAction::Unmask) {
        s.startup_label = None;
    }
    if matches!(a, ServiceAction::Stop) {
        s.pid = None;
    }
}

pub fn action_label(a: ServiceAction) -> &'static str {
    match a {
        ServiceAction::Start => "Start",
        ServiceAction::Stop => "Stop",
        ServiceAction::Restart => "Restart",
        ServiceAction::Reload => "Reload",
        ServiceAction::Enable => "Enable",
        ServiceAction::Disable => "Disable",
        ServiceAction::Mask => "Mask",
        ServiceAction::Unmask => "Unmask",
        ServiceAction::ViewLogs => "View logs\u{2026}",
    }
}

pub fn action_id(a: ServiceAction) -> &'static str {
    match a {
        ServiceAction::Start => "start",
        ServiceAction::Stop => "stop",
        ServiceAction::Restart => "restart",
        ServiceAction::Reload => "reload",
        ServiceAction::Enable => "enable",
        ServiceAction::Disable => "disable",
        ServiceAction::Mask => "mask",
        ServiceAction::Unmask => "unmask",
        ServiceAction::ViewLogs => "logs",
    }
}

pub fn parse_action(id: &str) -> Option<ServiceAction> {
    [
        ServiceAction::Start,
        ServiceAction::Stop,
        ServiceAction::Restart,
        ServiceAction::Reload,
        ServiceAction::Enable,
        ServiceAction::Disable,
        ServiceAction::Mask,
        ServiceAction::Unmask,
        ServiceAction::ViewLogs,
    ]
    .into_iter()
    .find(|a| action_id(*a) == id)
}

// ---- Crontab ----------------------------------------------------------------------------------

pub const CRON_VIEW: &str = "crontab";

#[derive(Clone, Debug, PartialEq)]
pub struct CronLine {
    pub key: String,
    pub user: String,
    pub schedule: String,
    pub command: String,
    /// What the schedule means in words; empty when there is nothing to explain.
    pub tip: String,
    pub selected: bool,
}

struct CronItem {
    key: String,
    entry: CronEntry,
    tip: String,
}

pub struct CronView {
    pub filter: String,
    pub search_open: bool,
    pub sort: (usize, Dir),
    selection: Selection<String>,
    pub cols: ColumnWidths,
    items: Vec<CronItem>,
}

impl Default for CronView {
    fn default() -> Self {
        CronView {
            filter: String::new(),
            search_open: false,
            sort: (0, Dir::Asc),
            selection: Selection::default(),
            cols: ColumnWidths::new(&["user", "schedule", "command"], &[125.0, 125.0, 300.0]),
            items: Vec::new(),
        }
    }
}

impl Deref for CronView {
    type Target = Selection<String>;
    fn deref(&self) -> &Selection<String> {
        &self.selection
    }
}

impl DerefMut for CronView {
    fn deref_mut(&mut self) -> &mut Selection<String> {
        &mut self.selection
    }
}

impl CronView {
    pub fn click_header(&mut self, col: usize) {
        self.sort = clicked(self.sort, col);
    }
    pub fn sort_marks(&self) -> Vec<i32> {
        sorts(self.sort, 3)
    }

    /// Replaces the entries. Identical entries get distinct keys so each can be selected.
    pub fn set_entries(&mut self, entries: Vec<CronEntry>) {
        let mut seen: HashMap<(String, String, String), usize> = HashMap::new();
        self.items = entries
            .into_iter()
            .map(|entry| {
                let n = seen.entry((entry.user.clone(), entry.schedule.clone(), entry.command.clone())).or_insert(0);
                *n += 1;
                let key = format!("{}\t{}\t{}\t{n}", entry.user, entry.schedule, entry.command);
                let tip = btm_core::cron::describe(&entry.schedule).unwrap_or_default();
                CronItem { key, entry, tip }
            })
            .collect();
        let live: HashSet<String> = self.items.iter().map(|i| i.key.clone()).collect();
        self.selection.retain_live(&live);
    }

    pub fn clear(&mut self) {
        self.set_entries(Vec::new());
    }

    pub fn lines(&self) -> Vec<CronLine> {
        let q = self.filter.trim().to_lowercase();
        let mut v: Vec<&CronItem> = self
            .items
            .iter()
            .filter(|i| {
                let e = &i.entry;
                q.is_empty() || [&e.user, &e.schedule, &e.command].into_iter().any(|f| crate::util::contains_folded(f, &q))
            })
            .collect();
        let (col, dir) = self.sort;
        v.sort_by_cached_key(|i| {
            let e = &i.entry;
            dir.key(match col {
                0 => e.user.to_lowercase(),
                1 => e.schedule.to_lowercase(),
                _ => e.command.to_lowercase(),
            })
        });
        v.into_iter()
            .map(|i| CronLine {
                key: i.key.clone(),
                user: i.entry.user.clone(),
                schedule: i.entry.schedule.clone(),
                command: i.entry.command.clone(),
                tip: i.tip.clone(),
                selected: self.selection.is_selected(&i.key),
            })
            .collect()
    }

    /// The selected entries, in the order shown.
    pub fn selected_entries(&self) -> Vec<CronEntry> {
        let keys = self.selection.selected_keys();
        keys.iter().filter_map(|k| self.items.iter().find(|i| i.key == *k)).map(|i| i.entry.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::providers::StartupSource;

    fn svc(name: &str, scope: ServiceScope, state: ServiceState, startup: StartupType) -> ServiceInfo {
        ServiceInfo { name: name.into(), scope, pid: (state == ServiceState::Running).then_some(7), description: "d".into(), state, startup_type: startup, startup_label: None, group: "g".into() }
    }

    fn entry(name: &str, en: bool) -> StartupEntry {
        StartupEntry { name: name.into(), source: StartupSource::XdgUser, enabled: en, command: format!("/bin/{name}"), path: format!("/p/{name}") }
    }

    fn cron(user: &str, schedule: &str, command: &str) -> CronEntry {
        CronEntry { user: user.into(), schedule: schedule.into(), command: command.into() }
    }

    #[test]
    fn crontab_filter_sort_and_selection() {
        let mut v = CronView::default();
        v.set_entries(vec![cron("bob", "@reboot", "start"), cron("alice", "0 9 * * *", "backup"), cron("alice", "0 9 * * *", "backup"), cron("alice", "5 * * * *", "Sync")]);
        let lines = v.lines();
        assert_eq!(lines.iter().map(|l| l.command.as_str()).collect::<Vec<_>>(), ["backup", "backup", "Sync", "start"]);
        assert_ne!(lines[0].key, lines[1].key);
        assert!(lines[0].tip.len() > 0 && lines[3].tip.is_empty());
        v.click_header(2);
        assert_eq!(v.lines().iter().map(|l| l.command.as_str()).collect::<Vec<_>>(), ["backup", "backup", "start", "Sync"]);
        v.filter = "SYNC".into();
        assert_eq!(v.lines().len(), 1);
        v.filter.clear();
        v.sort = (0, Dir::Asc);
        let keys: Vec<String> = v.lines().iter().map(|l| l.key.clone()).collect();
        v.set_rows(keys.iter().map(|k| crate::selection::Vis { key: Some(k.clone()), group: None, hidden: Vec::new(), depth: 0, has_children: false, expanded: false }).collect());
        v.click(keys[1].clone(), false, false);
        v.click(keys[3].clone(), true, false);
        assert_eq!(v.selected_entries(), [cron("alice", "0 9 * * *", "backup"), cron("bob", "@reboot", "start")]);
        assert!(v.lines()[1].selected && !v.lines()[0].selected);
    }

    #[test]
    fn startup_sort_filter_and_toggle_state() {
        let list = vec![entry("b", true), entry("a", false), entry("c", true)];
        let mut v = StartupView::default();
        let names = |v: &StartupView| v.lines(&list, &|e| e.enabled).iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&v), ["a", "b", "c"]);
        v.click_header(0);
        assert_eq!(names(&v), ["c", "b", "a"]);
        v.filter = "/bin/b".into();
        assert_eq!(names(&v), ["b"]);
        assert_eq!(v.sort_marks(), [2, 0, 0, 0]);
    }

    #[test]
    fn services_scope_and_sort() {
        let all = vec![svc("z", ServiceScope::System, ServiceState::Running, StartupType::Automatic), svc("a", ServiceScope::System, ServiceState::Failed, StartupType::Manual), svc("u", ServiceScope::User, ServiceState::Stopped, StartupType::Manual)];
        let mut v = ServicesView::default();
        assert_eq!(v.lines(&all).iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["a", "z"]);
        v.scope = ServiceScope::User;
        assert_eq!(v.lines(&all).len(), 1);
    }

    #[test]
    fn actions_follow_state() {
        let mut caps = ServiceCaps { scopes: vec![ServiceScope::System], actions: ServiceAction::ALL.to_vec(), logs: true, group_title: "Slice", backend_name: "test" };
        let running = svc("x", ServiceScope::System, ServiceState::Running, StartupType::Automatic);
        let a = available_actions(&running, &caps, &caps.actions);
        assert!(a.contains(&ServiceAction::Stop) && !a.contains(&ServiceAction::Start) && !a.contains(&ServiceAction::Enable));
        let masked = svc("x", ServiceScope::System, ServiceState::Stopped, StartupType::Masked);
        let a = available_actions(&masked, &caps, &caps.actions);
        assert!(a.contains(&ServiceAction::Unmask) && !a.contains(&ServiceAction::Start));
        caps.actions = vec![ServiceAction::Start, ServiceAction::Stop];
        caps.logs = false;
        assert_eq!(available_actions(&running, &caps, &ServiceAction::ALL), [ServiceAction::Stop]);
    }

    #[test]
    fn applying_actions() {
        let mut s = svc("x", ServiceScope::System, ServiceState::Running, StartupType::Automatic);
        apply_action(&mut s, ServiceAction::Stop);
        assert_eq!((s.state, s.pid), (ServiceState::Stopped, None));
        apply_action(&mut s, ServiceAction::Mask);
        assert_eq!(s.startup_type, StartupType::Masked);
        assert_eq!(parse_action(action_id(ServiceAction::Restart)), Some(ServiceAction::Restart));
    }
}
