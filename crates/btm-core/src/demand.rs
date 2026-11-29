//! What the UI can currently see. Collectors skip everything nobody is looking at.
use crate::model::DeviceId;
use crate::process::ProcKey;
use crate::settings::MemoryMetric;
use crate::tree::{SortColumn, SortSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Processes,
    Performance,
    Users,
    Startup,
    Services,
    Ports,
    Sysinfo,
    Systemd,
    Containers,
    DiskScanner,
    Crontab,
}

impl Tab {
    pub const ALL: [Tab; 11] = [Tab::Processes, Tab::Performance, Tab::Users, Tab::Startup, Tab::Services, Tab::Ports, Tab::Sysinfo, Tab::Systemd, Tab::Containers, Tab::DiskScanner, Tab::Crontab];
    pub fn can_hide(self) -> bool {
        !matches!(self, Tab::Processes | Tab::Performance)
    }
    pub fn label(self) -> &'static str {
        match self {
            Tab::Processes => "Processes",
            Tab::Performance => "Performance",
            Tab::Users => "Users",
            Tab::Startup => "Startup",
            Tab::Services => "Services",
            Tab::Ports => "Ports",
            Tab::Containers => "Containers",
            Tab::DiskScanner => "Disk scanner",
            Tab::Sysinfo => "Sysinfo",
            Tab::Systemd => "Systemd Logs",
            Tab::Crontab => "Crontab",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Tab::Processes => "processes",
            Tab::Performance => "performance",
            Tab::Users => "users",
            Tab::Startup => "startup",
            Tab::Services => "services",
            Tab::Ports => "ports",
            Tab::Containers => "containers",
            Tab::DiskScanner => "disk_scanner",
            Tab::Sysinfo => "sysinfo",
            Tab::Systemd => "systemd",
            Tab::Crontab => "crontab",
        }
    }
    /// Position in [`Tab::ALL`], which stays the same whichever tabs are shown.
    pub fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
    pub fn parse(s: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DetailSection {
    General,
    Environment,
    OpenFiles,
    Network,
    Threads,
    Memory,
    Limits,
    Namespaces,
    Cgroup,
    CpuAffinity,
    FileLocks,
}

#[derive(Clone, Debug)]
pub struct Demand {
    pub tab: Tab,
    /// False when minimized/hidden: only the cheap history tier keeps running.
    pub window_visible: bool,
    pub columns: Vec<SortColumn>,
    pub sort: SortSpec,
    /// Visible row range in the process table, if known.
    pub row_range: Option<(usize, usize)>,
    pub details: Option<(ProcKey, DetailSection)>,
    pub selected_device: Option<DeviceId>,
    pub compact: bool,
    pub memory_metric: MemoryMetric,
    pub full_account_name: bool,
}

impl Default for Demand {
    fn default() -> Self {
        Demand {
            tab: Tab::Processes,
            window_visible: true,
            columns: SortColumn::DEFAULT_COLUMNS.to_vec(),
            sort: SortSpec::default(),
            row_range: None,
            details: None,
            selected_device: None,
            compact: false,
            memory_metric: MemoryMetric::Private,
            full_account_name: false,
        }
    }
}

impl Demand {
    /// Should expensive per-process columns be collected this tick?
    pub fn wants_column(&self, c: SortColumn) -> bool {
        self.window_visible && (self.columns.contains(&c) || self.sort.column == c)
    }
}
