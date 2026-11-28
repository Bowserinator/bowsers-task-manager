use crate::demand::{Demand, DetailSection};
use crate::error::{ActionError, Allowed, PrivilegeState};
use crate::extras::DeviceExtrasProvider;
use crate::journal::{JournalBatch, JournalFilter};
use crate::model::Device;
use crate::model::DeviceId;
use crate::process::{Pid, ProcKey, ProcessGroup, ProcessRow, ProcessSnapshot};
use crate::providers::{
    Availability, ColumnDesc, PortEntry, ServiceAction, ServiceBackendId, ServiceCaps, ServiceEvent, ServiceInfo, ServiceScope, StartupEntry,
    SystemInfo,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};
use crate::diskmap::{DiskTree, FileList};
use std::time::Instant;

pub type Result<T, E = SourceError> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SourceError(pub String);

impl From<String> for SourceError {
    fn from(s: String) -> Self {
        SourceError(s)
    }
}
impl From<&str> for SourceError {
    fn from(s: &str) -> Self {
        SourceError(s.to_string())
    }
}

/// What this machine can do right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlatformCaps {
    pub services: bool,
    pub startup: bool,
    pub privileged_helper: bool,
    pub always_on_top: bool,
    pub tray: bool,
}

pub struct ProbeCtx {
    pub privilege: PrivilegeState,
}

pub enum Probe {
    Available(Vec<Device>),
    /// Hidden or placeholder until the helper is available; the string names the feature.
    NeedsPrivilege(String),
    Unsupported(String),
}

/// Collects `(device, values)` rows for one tick.
#[derive(Debug, Default)]
pub struct SampleSink {
    pub t: f32,
    pub rows: Vec<(DeviceId, Vec<f32>)>,
}

impl SampleSink {
    pub fn new(t: f32) -> Self {
        SampleSink { t, rows: Vec::new() }
    }
    pub fn push(&mut self, device: &DeviceId, values: Vec<f32>) {
        self.rows.push((device.clone(), values));
    }
}

pub trait MetricSource: Send {
    fn probe(&mut self, ctx: &ProbeCtx) -> Probe;
    fn sample(&mut self, now: Instant, demand: &Demand, out: &mut SampleSink) -> Result<()>;
    /// UI prefixes values with `~` when true.
    fn estimated(&self) -> bool {
        false
    }
}

macro_rules! source_kinds {
    ($($name:ident),*) => { $( pub trait $name: MetricSource {} )* };
}
source_kinds!(CpuSource, MemorySource, GpuSource, NpuSource, DiskSource, NetworkSource, EnergySource, ThermalSource);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Signal {
    Hup,
    Int,
    Quit,
    Term,
    Kill,
    Stop,
    Cont,
    Tstp,
    Usr1,
    Usr2,
    Winch,
    Pipe,
    Alrm,
    /// Any other signal number (including realtime).
    Other(i32),
}

impl Signal {
    pub fn number(self) -> i32 {
        match self {
            Signal::Hup => 1,
            Signal::Int => 2,
            Signal::Quit => 3,
            Signal::Kill => 9,
            Signal::Usr1 => 10,
            Signal::Usr2 => 12,
            Signal::Pipe => 13,
            Signal::Alrm => 14,
            Signal::Term => 15,
            Signal::Cont => 18,
            Signal::Stop => 19,
            Signal::Tstp => 20,
            Signal::Winch => 28,
            Signal::Other(n) => n,
        }
    }
    pub fn name(self) -> String {
        match self {
            Signal::Hup => "SIGHUP".into(),
            Signal::Int => "SIGINT".into(),
            Signal::Quit => "SIGQUIT".into(),
            Signal::Term => "SIGTERM".into(),
            Signal::Kill => "SIGKILL".into(),
            Signal::Stop => "SIGSTOP".into(),
            Signal::Cont => "SIGCONT".into(),
            Signal::Tstp => "SIGTSTP".into(),
            Signal::Usr1 => "SIGUSR1".into(),
            Signal::Usr2 => "SIGUSR2".into(),
            Signal::Winch => "SIGWINCH".into(),
            Signal::Pipe => "SIGPIPE".into(),
            Signal::Alrm => "SIGALRM".into(),
            Signal::Other(n) => format!("SIG{n}"),
        }
    }
    /// Needs a confirmation dialog (unless disabled in Options).
    pub fn is_destructive(self) -> bool {
        matches!(self, Signal::Kill | Signal::Stop)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoClass {
    RealTime,
    BestEffort,
    Idle,
}

/// Set of logical CPU indices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuSet(pub Vec<u32>);

impl CpuSet {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// How busy a process keeps one logical processor.
#[derive(Clone, Debug, PartialEq)]
pub struct CoreUsage {
    pub cpu: u32,
    /// Share of the processor in use; `None` when the process is not bound to it at all.
    pub percent: Option<f32>,
}

#[derive(Clone, Debug)]
pub enum DetailBody {
    Fields(Vec<(String, String)>),
    Table { columns: Vec<String>, rows: Vec<Vec<String>> },
    CoreUsage(Vec<CoreUsage>),
    NeedsPrivilege(String),
    Unavailable(String),
}

#[derive(Clone, Debug)]
pub struct DetailsSnapshot {
    pub key: ProcKey,
    pub section: DetailSection,
    pub body: DetailBody,
}

pub trait ProcessSource: Send {
    fn tick(&mut self, now: Instant, t: f32, demand: &Demand) -> ProcessSnapshot;
    fn details(&mut self, pid: Pid, sections: &[DetailSection]) -> Vec<DetailsSnapshot>;
}

pub trait ProcessController: Send + Sync {
    fn signal(&self, key: ProcKey, sig: Signal) -> Result<(), ActionError>;
    /// Leaves first by default. One result per pid.
    fn signal_tree(&self, root: ProcKey, sig: Signal) -> Vec<(Pid, Result<(), ActionError>)>;
    fn set_nice(&self, key: ProcKey, nice: i32) -> Result<(), ActionError>;
    fn set_ioprio(&self, key: ProcKey, class: IoClass, level: u8) -> Result<(), ActionError>;
    fn set_affinity(&self, key: ProcKey, cpus: &CpuSet) -> Result<(), ActionError>;
    /// Drives greyed-out menu items.
    fn can_act_on(&self, row: &ProcessRow, privilege: PrivilegeState) -> Allowed;
}

pub trait ServiceProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn probe(&self) -> Availability;
    fn caps(&self) -> ServiceCaps;
    fn scopes(&self) -> Vec<ServiceScope> { self.caps().scopes }
    fn needs_admin(&self, _s: &ServiceInfo, _a: ServiceAction) -> bool { false }
    fn columns(&self) -> Vec<ColumnDesc>;
    fn list(&self, scope: ServiceScope) -> Result<Vec<ServiceInfo>, ActionError>;
    fn watch(&self, tx: crossbeam_free::Sender<ServiceEvent>);
    fn actions(&self, s: &ServiceInfo) -> Vec<ServiceAction>;
    fn perform(&self, s: &ServiceInfo, a: ServiceAction, auth: &dyn PrivilegeBroker) -> Result<(), ActionError>;
    /// The file or directory that defines the service, if it has one.
    fn config_path(&self, _s: &ServiceInfo) -> Option<String> { None }
    /// The most recent `lines` log lines of the unit.
    fn logs(&self, _s: &ServiceInfo, _lines: usize) -> Result<String, ActionError> {
        Err(ActionError::new("logs", None, None, "logs are not available for this service manager"))
    }
}

pub trait StartupProvider: Send + Sync {
    fn list(&self) -> Result<Vec<StartupEntry>, ActionError>;
    fn set_enabled(&self, e: &StartupEntry, enabled: bool) -> Result<(), ActionError>;
    fn open_location(&self, e: &StartupEntry) -> Result<(), ActionError>;
}

pub trait PortProvider: Send + Sync {
    /// Every port in use that an inspectable process holds.
    fn list(&self) -> Vec<PortEntry>;
}

pub trait SystemInfoProvider: Send + Sync {
    fn read(&self) -> SystemInfo;
}

pub struct ClassifyCtx<'a> {
    pub all: &'a [ProcessRow],
}

pub trait TaskLauncher: Send + Sync {
    /// Opens a file, folder or web address with the application the user's desktop picks for it.
    fn open(&self, _target: &str) -> Result<(), ActionError> {
        Err(ActionError::new("open", None, None, "opening files and addresses is not supported on this platform"))
    }

    fn open_path(&self, path: &Path) -> Result<(), ActionError> {
        let target = path.to_str().ok_or_else(|| ActionError::new("open", None, None, "The path is not valid UTF-8."))?;
        self.open(target)
    }
}

pub trait AppClassifier: Send + Sync {
    fn classify(&self, p: &ProcessRow, ctx: &ClassifyCtx<'_>) -> ProcessGroup;
}

#[derive(Clone, Debug)]
pub struct ProcessIcon {
    pub path: PathBuf,
    pub source: String,
}

/// Finds the picture files that represent installed applications.
pub trait AppIcons: Send + Sync {
    fn set_prioritize_icon_theme_dirs(&mut self, _on: bool) {}
    /// Icon of the application a process belongs to.
    fn for_process(&self, p: &ProcessRow) -> Option<PathBuf>;
    /// How the process icon was found.
    fn process_icon(&self, p: &ProcessRow) -> Option<ProcessIcon> {
        self.for_process(p).map(|path| ProcessIcon { path, source: "Unknown".into() })
    }
    /// Icon of the application an autostart entry launches.
    fn for_startup(&self, e: &StartupEntry) -> Option<PathBuf>;
}

pub trait PrivilegeBroker: Send + Sync {
    fn state(&self) -> PrivilegeState;
    /// Starts the authentication flow without blocking; `state` reports the outcome. No-op where
    /// unsupported.
    fn authenticate(&self) -> Result<(), ActionError>;
    /// Why the last authentication attempt failed, once; `None` when there is nothing new.
    fn take_notice(&self) -> Option<String> {
        None
    }
    /// Performs a system service action as an administrator, for when no authentication agent
    /// can prompt.
    fn service_op(&self, _backend: ServiceBackendId, _unit: &str, _action: ServiceAction) -> Result<(), ActionError> {
        Err(ActionError::new("systemctl", None, None, "administrator service actions are not available"))
    }
}

pub struct ScanRequest { pub root: PathBuf, pub gen: u64 }

pub enum ScanEvent {
    Partial { gen: u64, tree: Arc<DiskTree> },
    Done { gen: u64, tree: Arc<DiskTree> },
    FilesReady { gen: u64, folder: u32, list: Arc<FileList> },
    Failed { gen: u64, message: String },
}

#[derive(Clone, Debug)]
pub struct DiskMount { pub root: PathBuf, pub source: String, pub fs_type: String }

pub trait DiskScanProvider: Send + Sync {
    fn scan(&self, req: ScanRequest, cancel: Arc<AtomicBool>, tx: crossbeam_free::Sender<ScanEvent>);
    fn files(&self, gen: u64, folder: u32) -> Option<FileList>;
    fn mounts(&self) -> Result<Vec<DiskMount>, ActionError>;
    /// Pauses progress snapshots, not the scan itself.
    fn set_visible(&self, _visible: bool) {}
}

pub trait FolderPicker: Send + Sync {
    fn pick_folder(&self, start: Option<&Path>) -> Result<Option<PathBuf>, ActionError>;
}

pub trait SystemConfirm: Send + Sync {
    /// Asks with the desktop's own dialog; `None` when none can be shown.
    fn confirm(&self, title: &str, body: &str, ok_text: &str) -> Option<bool>;
}

pub trait JournalProvider: Send + Sync {
    fn read(&self, filter: JournalFilter, elevated: bool) -> Result<JournalBatch>;
}

pub trait CronProvider: Send + Sync {
    /// Every crontab entry the caller may see; `elevated` adds those of other users.
    fn read(&self, elevated: bool) -> Result<Vec<crate::cron::CronEntry>>;
}

pub trait ContainerProvider: Send + Sync {
    fn listing(&self) -> crate::container_tree::Listing;
    fn refresh(&self);
    fn set_visible(&self, visible: bool);
    fn set_stats_rows(&self, _rows: Vec<crate::container_tree::Key>) {}
    fn perform(&self, row: &crate::container_tree::Container, action: crate::container_tree::Action, timeout: i32) -> Result<(), ActionError>;
    fn perform_many(&self, rows: &[crate::container_tree::Container], action: crate::container_tree::Action, timeout: i32) -> Vec<Result<(), ActionError>> {
        rows.iter().map(|row| self.perform(row, action, timeout)).collect()
    }
    fn logs(&self, row: &crate::container_tree::Container, lines: usize) -> Result<String, ActionError>;
    fn config(&self, row: &crate::container_tree::Container) -> Result<Vec<(String, String)>, ActionError>;
}

pub trait Platform: Send + Sync {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> PlatformCaps;

    fn cpu(&self) -> Option<Box<dyn CpuSource>>;
    fn memory(&self) -> Option<Box<dyn MemorySource>>;
    fn gpus(&self) -> Vec<Box<dyn GpuSource>>;
    fn npus(&self) -> Vec<Box<dyn NpuSource>>;
    fn disks(&self) -> Option<Box<dyn DiskSource>>;
    fn networks(&self) -> Option<Box<dyn NetworkSource>>;
    fn energy(&self) -> Option<Box<dyn EnergySource>>;
    fn thermals(&self) -> Option<Box<dyn ThermalSource>>;

    fn processes(&self) -> Box<dyn ProcessSource>;
    fn process_controller(&self) -> Box<dyn ProcessController>;

    /// `None` hides the Services tab.
    fn service_provider(&self) -> Option<Box<dyn ServiceProvider>>;
    fn service_unavailable(&self) -> Option<String> { None }
    fn container_provider(&self) -> Option<Arc<dyn ContainerProvider>> { None }
    /// `None` hides the Systemd tab.
    fn journal_provider(&self) -> Option<std::sync::Arc<dyn JournalProvider>> {
        None
    }
    /// `None` hides the Crontab tab.
    fn cron_provider(&self) -> Option<std::sync::Arc<dyn CronProvider>> {
        None
    }
    fn startup_provider(&self) -> Option<Box<dyn StartupProvider>>;
    /// `None` where ports in use cannot be listed.
    fn port_provider(&self) -> Option<Box<dyn PortProvider>> {
        None
    }
    /// `None` where facts about the machine cannot be read.
    fn system_info_provider(&self) -> Option<Box<dyn SystemInfoProvider>> {
        None
    }
    fn disk_scanner(&self) -> Option<Box<dyn DiskScanProvider>> { None }
    fn folder_picker(&self) -> Option<Box<dyn FolderPicker>> { None }
    fn system_confirm(&self) -> Option<Box<dyn SystemConfirm>> { None }
    fn app_classifier(&self) -> Box<dyn AppClassifier>;

    /// `None` where application icons are not available; rows then show a letter tile.
    fn app_icons(&self) -> Option<Box<dyn AppIcons>> {
        None
    }
    fn privilege(&self) -> Box<dyn PrivilegeBroker>;

    /// Readers of slow details for the selected device; none where unsupported.
    fn extras_providers(&self) -> Vec<Box<dyn DeviceExtrasProvider>> {
        Vec::new()
    }

    /// `None` where opening files and addresses is not supported.
    fn task_launcher(&self) -> Option<Box<dyn TaskLauncher>> {
        None
    }
}

/// Tiny re-export so `btm-core` needs no channel crate: a `Sender` is just a boxed callback.
pub mod crossbeam_free {
    use std::sync::Arc;

    pub struct Sender<T>(Arc<dyn Fn(T) + Send + Sync>);

    impl<T> Clone for Sender<T> {
        fn clone(&self) -> Self {
            Sender(self.0.clone())
        }
    }

    impl<T> Sender<T> {
        pub fn new(f: impl Fn(T) + Send + Sync + 'static) -> Self {
            Sender(Arc::new(f))
        }
        pub fn send(&self, v: T) {
            (self.0)(v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_numbers() {
        assert_eq!(Signal::Kill.number(), 9);
        assert_eq!(Signal::Term.number(), 15);
        assert_eq!(Signal::Other(34).name(), "SIG34");
        assert!(Signal::Kill.is_destructive());
        assert!(!Signal::Term.is_destructive());
    }

    #[test]
    fn callback_sender() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;
        let n = Arc::new(AtomicU32::new(0));
        let n2 = n.clone();
        let tx = crossbeam_free::Sender::new(move |v: u32| {
            n2.fetch_add(v, Ordering::SeqCst);
        });
        tx.clone().send(2);
        tx.send(3);
        assert_eq!(n.load(Ordering::SeqCst), 5);
    }
}
