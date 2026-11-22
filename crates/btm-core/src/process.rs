//! Process model. A process is identified by `(pid, starttime)` so PID reuse never mixes histories.
use serde::{Deserialize, Serialize};

pub type Pid = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProcKey {
    pub pid: Pid,
    /// Kernel start time in clock ticks since boot (or any value stable for the process lifetime).
    pub starttime: u64,
}

impl ProcKey {
    pub fn new(pid: Pid, starttime: u64) -> Self {
        ProcKey { pid, starttime }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProcessGroup {
    App,
    Background,
}

impl ProcessGroup {
    pub fn label(self) -> &'static str {
        match self {
            ProcessGroup::App => "Apps",
            ProcessGroup::Background => "Background processes",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProcessRow {
    pub key: ProcKey,
    pub ppid: Pid,
    pub name: String,
    pub cmdline: String,
    pub exe: Option<String>,
    pub user: String,
    pub uid: u32,
    /// Real group id; `u32::MAX` when unreadable.
    #[serde(default)]
    pub gid: u32,
    /// Controlling terminal such as `pts/3`; empty when there is none.
    #[serde(default)]
    pub tty: String,
    /// Start time as seconds since the Unix epoch; 0 when unknown.
    #[serde(default)]
    pub start_epoch_secs: u64,
    pub state: char,
    pub threads: u32,
    pub nice: i32,
    /// Percent of total machine CPU capacity, `0..=100`.
    pub cpu_pct: f32,
    pub cpu_time_secs: u64,
    /// Wall-clock seconds since the process started.
    #[serde(default)]
    pub runtime_secs: u64,
    pub mem_bytes: u64,
    /// `None` renders as an em dash (unreadable without privilege, or unsupported).
    pub disk_bps: Option<f64>,
    pub net_bps: Option<f64>,
    pub gpu_pct: Option<f32>,
    pub gpu_engine: Option<String>,
    /// Estimated power as a fraction of total system power.
    pub power_fraction: Option<f32>,
    pub power_trend_fraction: Option<f32>,
    pub is_kernel_thread: bool,
    pub group: ProcessGroup,
}

/// Readable name of a one-letter process state; an unknown code is returned unchanged.
pub fn state_name(code: &str) -> &str {
    match code {
        "R" => "Running",
        "S" => "Sleeping",
        "D" => "Waiting for I/O",
        "T" => "Stopped",
        "t" => "Stopped by debugger",
        "Z" => "Zombie",
        "X" | "x" => "Dead",
        "I" => "Idle",
        "K" => "Killable",
        "W" => "Waking",
        "P" => "Parked",
        other => other,
    }
}

impl ProcessRow {
    /// Minimal row for tests and generators.
    pub fn basic(pid: Pid, ppid: Pid, name: &str) -> Self {
        ProcessRow {
            key: ProcKey::new(pid, pid as u64 * 100),
            ppid,
            name: name.to_string(),
            cmdline: name.to_string(),
            exe: None,
            user: "user".to_string(),
            uid: 1000,
            gid: 1000,
            tty: String::new(),
            start_epoch_secs: 0,
            state: 'S',
            threads: 1,
            nice: 0,
            cpu_pct: 0.0,
            cpu_time_secs: 0,
            runtime_secs: 0,
            mem_bytes: 0,
            disk_bps: None,
            net_bps: None,
            gpu_pct: None,
            gpu_engine: None,
            power_fraction: None,
            power_trend_fraction: None,
            is_kernel_thread: false,
            group: ProcessGroup::Background,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessSnapshot {
    pub t: f32,
    pub rows: Vec<ProcessRow>,
    pub total_threads: u32,
    /// Aggregate machine utilization shown in column headers.
    pub total_cpu_pct: f32,
    pub total_mem_pct: f32,
    /// Memory used by all processes and the machine's total memory, in bytes; 0 when not collected.
    pub total_mem_bytes: u64,
    pub machine_mem_bytes: u64,
    /// `None` when the source does not report the aggregate.
    pub total_disk_pct: Option<f32>,
    pub total_net_pct: Option<f32>,
    pub total_gpu_pct: Option<f32>,
}
