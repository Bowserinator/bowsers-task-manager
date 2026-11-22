//! Reads slow device details on a worker thread, only for the device being looked at.
use btm_core::error::PrivilegeState;
use btm_core::extras::{DeviceExtras, DeviceExtrasProvider};
use btm_core::model::{Device, DeviceId};
use crossbeam_channel::{unbounded, Sender};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Entry {
    extras: DeviceExtras,
    read_at: Instant,
    ttl: Duration,
}

#[derive(Default)]
struct Shared {
    entries: HashMap<DeviceId, Entry>,
    pending: HashSet<DeviceId>,
    version: u64,
}

struct Job {
    device: Device,
    privilege: PrivilegeState,
}

pub struct ExtrasHub {
    tx: Option<Sender<Job>>,
    shared: Arc<Mutex<Shared>>,
    published: u64,
    privilege: Option<PrivilegeState>,
}

fn lock(s: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl ExtrasHub {
    pub fn new(mut providers: Vec<Box<dyn DeviceExtrasProvider>>) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        if providers.is_empty() {
            return ExtrasHub { tx: None, shared, published: 0, privilege: None };
        }
        let (tx, rx) = unbounded::<Job>();
        let worker = shared.clone();
        let spawned = std::thread::Builder::new().name("btm-extras".into()).spawn(move || {
            while let Ok(job) = rx.recv() {
                let id = job.device.id.clone();
                let found = providers.iter_mut().find(|p| p.handles(&job.device));
                let result = found.map(|p| (p.read(&job.device, job.privilege), p.ttl(&job.device)));
                let mut s = lock(&worker);
                s.pending.remove(&id);
                if let Some((extras, ttl)) = result {
                    s.entries.insert(id, Entry { extras, read_at: Instant::now(), ttl });
                    s.version += 1;
                }
            }
        });
        ExtrasHub { tx: spawned.ok().map(|_| tx), shared, published: 0, privilege: None }
    }

    /// Asks for fresh details of `device` when the last read has expired.
    pub fn request(&mut self, device: &Device, privilege: PrivilegeState, now: Instant) {
        let Some(tx) = &self.tx else { return };
        let mut s = lock(&self.shared);
        if self.privilege != Some(privilege) {
            self.privilege = Some(privilege);
            s.entries.clear();
            s.version += 1;
        }
        if s.pending.contains(&device.id) {
            return;
        }
        let fresh = s.entries.get(&device.id).is_some_and(|e| now.saturating_duration_since(e.read_at) < e.ttl);
        if fresh {
            return;
        }
        s.pending.insert(device.id.clone());
        if tx.send(Job { device: device.clone(), privilege }).is_err() {
            s.pending.remove(&device.id);
        }
    }

    /// The details read so far when they changed since the last call.
    pub fn take_changes(&mut self, devices: &[Device]) -> Option<Arc<HashMap<DeviceId, DeviceExtras>>> {
        let s = lock(&self.shared);
        if s.version == self.published {
            return None;
        }
        self.published = s.version;
        let map = s.entries.iter().filter(|(id, _)| devices.iter().any(|d| &d.id == *id)).map(|(id, e)| (id.clone(), e.extras.clone())).collect();
        Some(Arc::new(map))
    }
}
