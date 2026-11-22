//! The immutable value the collector publishes each tick.
use crate::extras::DeviceExtras;
use crate::history::HistorySet;
use crate::model::{Device, DeviceId};
use crate::process::ProcessSnapshot;
use crate::providers::{PortEntry, ServiceInfo, StartupEntry};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TickTiming {
    /// Wall time spent collecting this tick, microseconds.
    pub total_us: u64,
    pub processes_us: u64,
    pub metrics_us: u64,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub containers: crate::container_tree::Listing,
    pub seq: u64,
    /// Seconds since the collector started.
    pub t: f32,
    /// Seconds the machine has been running, including time spent suspended.
    pub machine_uptime: u64,
    pub devices: Arc<Vec<Device>>,
    /// Latest value rows, aligned with `devices[i].series`.
    pub latest: Arc<Vec<(DeviceId, Vec<f32>)>>,
    pub processes: Arc<ProcessSnapshot>,
    pub services: Arc<Vec<ServiceInfo>>,
    pub startup: Arc<Vec<StartupEntry>>,
    pub ports: Arc<Vec<PortEntry>>,
    /// Devices whose values are estimates (UI prefixes `~`).
    pub estimated: Arc<Vec<DeviceId>>,
    /// Slow-to-read details of the devices that were looked at recently.
    pub device_extras: Arc<HashMap<DeviceId, DeviceExtras>>,
    pub history: Arc<RwLock<HistorySet>>,
    pub timing: TickTiming,
}

impl Snapshot {
    pub fn empty() -> Snapshot {
        Snapshot {
            seq: 0,
            t: 0.0,
            machine_uptime: 0,
            devices: Arc::new(vec![]),
            latest: Arc::new(vec![]),
            processes: Arc::new(ProcessSnapshot::default()),
            services: Arc::new(vec![]),
            startup: Arc::new(vec![]),
            ports: Arc::new(vec![]),
            containers: Default::default(),
            estimated: Arc::new(vec![]),
            device_extras: Arc::new(HashMap::new()),
            history: Arc::new(RwLock::new(HistorySet::new())),
            timing: TickTiming::default(),
        }
    }

    pub fn latest_for(&self, id: &DeviceId) -> Option<&[f32]> {
        self.latest.iter().find(|(d, _)| d == id).map(|(_, v)| v.as_slice())
    }

    pub fn device(&self, id: &DeviceId) -> Option<&Device> {
        self.devices.iter().find(|d| &d.id == id)
    }
}

/// One recorded tick for replay files (JSONL).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub t: f32,
    pub samples: Vec<(DeviceId, Vec<f32>)>,
    pub processes: ProcessSnapshot,
}

/// First line of a replay file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayHeader {
    pub version: u32,
    pub devices: Vec<Device>,
    pub services: Vec<ServiceInfo>,
    pub startup: Vec<StartupEntry>,
}

pub const REPLAY_VERSION: u32 = 1;
