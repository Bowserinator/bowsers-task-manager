//! Collector thread: one thread owns every source, publishes `Arc<Snapshot>` via `arc_swap` and
//! wakes subscribers through a bounded channel. Update speeds 0.5 / 1 / 4 s / Paused, refresh-now,
//! demand-driven collection, and periodic re-probing so hardware changes show up.
use arc_swap::ArcSwap;
use crate::extras::ExtrasHub;
use btm_core::demand::{Demand, Tab};
use btm_core::extras::DeviceExtras;
use btm_core::error::PrivilegeState;
use btm_core::history::HistorySet;
use btm_core::model::{sort_devices, Device, DeviceId, DeviceKind, Group, SeriesDesc};
use btm_core::process::ProcessSnapshot;
use btm_core::providers::{PortEntry, ServiceInfo, StartupEntry};
use btm_core::settings::UpdateSpeed;
use btm_core::snapshot::{Snapshot, TickTiming};
use btm_core::traits::*;
use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Slow tier (services, startup) refreshes every this many ticks.
pub const SLOW_TIER_EVERY: u64 = 10;
/// Sources are probed again every this many ticks to notice added and removed hardware.
pub const REPROBE_EVERY: u64 = 60;

#[derive(PartialEq)]
enum Probed {
    Active(Vec<Device>),
    Hidden(String),
}

struct Slot {
    source: Box<dyn MetricSource>,
    probed: Probed,
    last_sample_error: Option<Instant>,
}

fn probe_slot(source: &mut dyn MetricSource, ctx: &ProbeCtx) -> Probed {
    match source.probe(ctx) {
        Probe::Available(devices) => Probed::Active(devices),
        Probe::NeedsPrivilege(f) => Probed::Hidden(format!("needs privilege: {f}")),
        Probe::Unsupported(r) => Probed::Hidden(format!("unsupported: {r}")),
    }
}

pub struct CollectorCore {
    slots: Vec<Slot>,
    privilege: Box<dyn PrivilegeBroker>,
    last_privilege: PrivilegeState,
    devices: Arc<Vec<Device>>,
    series_len: HashMap<DeviceId, usize>,
    estimated: Arc<Vec<DeviceId>>,
    extras: ExtrasHub,
    device_extras: Arc<HashMap<DeviceId, DeviceExtras>>,
    procs: Box<dyn ProcessSource>,
    history: Arc<RwLock<HistorySet>>,
    services_provider: Option<Box<dyn ServiceProvider>>,
    startup_provider: Option<Box<dyn StartupProvider>>,
    ports_provider: Option<Box<dyn PortProvider>>,
    containers: Option<Arc<dyn ContainerProvider>>,
    services: Arc<Vec<ServiceInfo>>,
    startup: Arc<Vec<StartupEntry>>,
    ports: Arc<Vec<PortEntry>>,
    last_tab: Tab,
    slow_dirty: bool,
    last_processes: Arc<ProcessSnapshot>,
    /// Sources that were dropped at probe time, with the reason (for the debug overlay / CLI).
    pub hidden: Vec<String>,
    seq: u64,
}

impl CollectorCore {
    pub fn new(platform: &dyn Platform) -> Self {
        let privilege = platform.privilege();
        let ctx = ProbeCtx { privilege: privilege.state() };
        let mut raw: Vec<Box<dyn MetricSource>> = Vec::new();
        if let Some(s) = platform.cpu() {
            raw.push(s);
        }
        if let Some(s) = platform.memory() {
            raw.push(s);
        }
        raw.extend(platform.gpus().into_iter().map(|s| s as Box<dyn MetricSource>));
        raw.extend(platform.npus().into_iter().map(|s| s as Box<dyn MetricSource>));
        if let Some(s) = platform.disks() {
            raw.push(s);
        }
        if let Some(s) = platform.networks() {
            raw.push(s);
        }
        if let Some(s) = platform.energy() {
            raw.push(s);
        }
        if let Some(s) = platform.thermals() {
            raw.push(s);
        }
        let slots = raw
            .into_iter()
            .map(|mut source| {
                let probed = probe_slot(&mut *source, &ctx);
                Slot { source, probed, last_sample_error: None }
            })
            .collect();

        let services_provider = platform.service_provider().filter(|p| matches!(p.probe(), btm_core::providers::Availability::Available));
        let startup_provider = platform.startup_provider();
        let mut core = CollectorCore {
            slots,
            last_privilege: privilege.state(),
            privilege,
            devices: Arc::new(vec![]),
            series_len: HashMap::new(),
            estimated: Arc::new(vec![]),
            extras: ExtrasHub::new(platform.extras_providers()),
            device_extras: Arc::new(HashMap::new()),
            procs: platform.processes(),
            history: Arc::new(RwLock::new(HistorySet::new())),
            services_provider,
            startup_provider,
            ports_provider: platform.port_provider(),
            containers: platform.container_provider(),
            services: Arc::new(vec![]),
            startup: Arc::new(vec![]),
            ports: Arc::new(vec![]),
            last_tab: Tab::Processes,
            slow_dirty: false,
            last_processes: Arc::new(ProcessSnapshot::default()),
            hidden: Vec::new(),
            seq: 0,
        };
        core.rebuild();
        core.refresh_slow(None);
        core
    }

    /// Recomputes the device list and what depends on it from the slots' latest probe results.
    fn rebuild(&mut self) {
        let mut devices: Vec<Device> = Vec::new();
        let mut estimated = Vec::new();
        let mut hidden = Vec::new();
        for slot in &self.slots {
            match &slot.probed {
                Probed::Active(devs) => {
                    if slot.source.estimated() {
                        estimated.extend(devs.iter().map(|d| d.id.clone()));
                    }
                    devices.extend(devs.iter().cloned());
                }
                Probed::Hidden(reason) => hidden.push(reason.clone()),
            }
        }
        sort_devices(&mut devices);
        let series_len: HashMap<DeviceId, usize> =
            devices.iter().map(|d| (d.id.clone(), d.series.len())).collect();
        {
            let mut history = self.history.write().unwrap_or_else(|e| e.into_inner());
            for old in self.devices.iter() {
                if series_len.get(&old.id) != Some(&old.series.len()) {
                    history.remove(&old.id);
                }
            }
        }
        self.devices = Arc::new(devices);
        self.series_len = series_len;
        self.estimated = Arc::new(estimated);
        self.hidden = hidden;
    }

    /// Probes every source again. Returns true when devices appeared, vanished or changed.
    pub fn reprobe(&mut self) -> bool {
        let ctx = ProbeCtx { privilege: self.privilege.state() };
        let mut changed = false;
        for slot in &mut self.slots {
            let now = probe_slot(&mut *slot.source, &ctx);
            if now != slot.probed {
                slot.probed = now;
                changed = true;
            }
        }
        if changed {
            self.rebuild();
        }
        changed
    }

    pub fn devices(&self) -> Arc<Vec<Device>> {
        self.devices.clone()
    }
    pub fn has_services(&self) -> bool {
        self.services_provider.is_some()
    }
    pub fn has_startup(&self) -> bool {
        self.startup_provider.is_some()
    }

    /// Makes the next tick reload services and startup entries, for after an action changed them.
    pub fn mark_slow_dirty(&mut self) {
        self.slow_dirty = true;
    }

    /// Reloads what `tab` shows, or everything when `tab` is `None`.
    fn refresh_slow(&mut self, tab: Option<Tab>) {
        let wants = |t: Tab| tab.is_none_or(|x| x == t);
        if let Some(p) = self.services_provider.as_ref().filter(|_| wants(Tab::Services)) {
            let mut all = Vec::new();
            for scope in p.scopes() {
                if let Ok(mut v) = p.list(scope) {
                    all.append(&mut v);
                }
            }
            self.services = Arc::new(all);
        }
        if let Some(p) = self.startup_provider.as_ref().filter(|_| wants(Tab::Startup)) {
            if let Ok(v) = p.list() {
                self.startup = Arc::new(v);
            }
        }
    }

    /// One collection pass. Deterministic given `t` and the sources; unit-testable without a thread.
    pub fn tick(&mut self, t: f32, now: Instant, demand: &Demand) -> Snapshot {
        let started = Instant::now();
        self.seq += 1;
        let tab_changed = demand.tab != self.last_tab;
        self.last_tab = demand.tab;
        if demand.window_visible && (self.slow_dirty || tab_changed || self.seq % SLOW_TIER_EVERY == 0) {
            self.slow_dirty = false;
            self.refresh_slow(Some(demand.tab));
        }
        // Gaining or losing administrator rights changes what the sources can read.
        let privilege = self.privilege.state();
        if privilege != self.last_privilege {
            self.last_privilege = privilege;
            self.reprobe();
        } else if self.seq % REPROBE_EVERY == 0 && demand.window_visible {
            self.reprobe();
        }
        if demand.window_visible && demand.tab == Tab::Performance {
            if let Some(dev) = demand.selected_device.as_ref().and_then(|id| self.devices.iter().find(|d| &d.id == id)) {
                self.extras.request(dev, privilege, now);
            }
        }
        if demand.window_visible && demand.tab == Tab::Ports {
            if let Some(p) = &self.ports_provider {
                self.ports = Arc::new(p.list());
            }
        }
        if let Some(map) = self.extras.take_changes(&self.devices) {
            self.device_extras = map;
        }
        let mut sink = SampleSink::new(t);
        for slot in &mut self.slots {
            if let Probed::Active(devices) = &slot.probed {
                if let Err(error) = slot.source.sample(now, demand, &mut sink) {
                    if slot.last_sample_error.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(60)) {
                        slot.last_sample_error = Some(now);
                        eprintln!("Could not sample {}: {error}", devices.first().map_or("metrics", |d| d.title.as_str()));
                    }
                }
            }
        }
        let metrics_us = started.elapsed().as_micros() as u64;

        let p_start = Instant::now();
        if demand.window_visible {
            let mut snapshot = self.procs.tick(now, t, demand);
            fill_device_totals(&mut snapshot, &self.devices, &sink.rows);
            self.last_processes = Arc::new(snapshot);
        }
        let processes_us = p_start.elapsed().as_micros() as u64;

        {
            let mut h = self.history.write().unwrap_or_else(|e| e.into_inner());
            for (id, vals) in &sink.rows {
                if let Some(&n) = self.series_len.get(id) {
                    h.ensure(id, n).push(t, vals);
                }
            }
        }
        Snapshot {
            containers: self.containers.as_ref().map(|p| {
                if demand.window_visible && !demand.compact && demand.tab == Tab::Containers { p.refresh(); }
                p.listing()
            }).unwrap_or_default(),
            seq: self.seq,
            t,
            machine_uptime: machine_uptime_secs(),
            devices: self.devices.clone(),
            latest: Arc::new(sink.rows),
            processes: self.last_processes.clone(),
            services: self.services.clone(),
            startup: self.startup.clone(),
            ports: self.ports.clone(),
            estimated: self.estimated.clone(),
            device_extras: self.device_extras.clone(),
            history: self.history.clone(),
            timing: TickTiming { total_us: started.elapsed().as_micros() as u64, processes_us, metrics_us },
        }
    }
}

/// Highest value of the matching series of one kind of device in this tick.
fn peak(devices: &[Device], rows: &[(DeviceId, Vec<f32>)], kind: DeviceKind, wanted: impl Fn(&SeriesDesc) -> bool) -> f32 {
    let mut best = 0.0f32;
    for (id, values) in rows {
        let Some(device) = devices.iter().find(|d| d.id == *id && d.kind == kind) else { continue };
        for (series, v) in device.series.iter().zip(values) {
            if wanted(series) && v.is_finite() {
                best = best.max(*v);
            }
        }
    }
    best.clamp(0.0, 100.0)
}

/// Fills the disk, network and graphics header totals from device samples, for sources that did
/// not report them.
fn fill_device_totals(p: &mut ProcessSnapshot, devices: &[Device], rows: &[(DeviceId, Vec<f32>)]) {
    if p.total_disk_pct.is_none() {
        p.total_disk_pct = Some(peak(devices, rows, DeviceKind::Disk, |s| s.id.0 == "active"));
    }
    if p.total_net_pct.is_none() {
        p.total_net_pct = Some(peak(devices, rows, DeviceKind::Network, |s| s.id.0 == "util"));
    }
    if p.total_gpu_pct.is_none() {
        p.total_gpu_pct = Some(peak(devices, rows, DeviceKind::Gpu, |s| matches!(s.group, Some(Group::Engine(_)))));
    }
}

/// Seconds since the machine booted, including time spent suspended, so a suspend shows up as a
/// gap in the history instead of squeezing the timeline.
fn boot_seconds() -> f64 {
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } == 0 {
            return ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9;
        }
    }
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Seconds the machine has been up, as reported by the operating system. Zero where unknown.
fn machine_uptime_secs() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let from_proc = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|t| t.split_ascii_whitespace().next().and_then(|v| v.parse::<f64>().ok()));
        if let Some(up) = from_proc {
            return up as u64;
        }
        boot_seconds() as u64
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

struct Clock {
    origin: f64,
}

impl Clock {
    fn start() -> Self {
        Clock { origin: boot_seconds() }
    }

    /// Seconds since the clock started.
    fn elapsed(&self) -> f32 {
        (boot_seconds() - self.origin) as f32
    }
}

pub enum Command {
    SetSpeed(UpdateSpeed),
    RefreshNow,
    /// Refresh now and reload services and startup entries.
    RefreshSlow,
    SetDemand(Box<Demand>),
    Shutdown,
}

pub struct CollectorHandle {
    tx: Sender<Command>,
    latest: Arc<ArcSwap<Snapshot>>,
    wake_rx: Receiver<()>,
    join: Option<JoinHandle<()>>,
}

/// Cheap, `Send` view of the latest snapshot for other threads.
#[derive(Clone)]
pub struct SnapshotReader(Arc<ArcSwap<Snapshot>>);

impl SnapshotReader {
    pub fn load(&self) -> Arc<Snapshot> {
        self.0.load_full()
    }
}

impl CollectorHandle {
    pub fn reader(&self) -> SnapshotReader {
        SnapshotReader(self.latest.clone())
    }

    pub fn spawn(mut core: CollectorCore, speed: UpdateSpeed) -> CollectorHandle {
        let (tx, rx) = unbounded::<Command>();
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let latest = Arc::new(ArcSwap::from_pointee(Snapshot::empty()));
        let latest2 = latest.clone();
        let join = std::thread::Builder::new()
            .name("btm-collector".into())
            .spawn(move || {
                let clock = Clock::start();
                let mut speed = speed;
                let mut demand = Demand::default();
                let mut next_due = Instant::now();
                let containers = core.containers.clone();
                let mut do_tick = |demand: &Demand, reload_slow: bool| {
                    if reload_slow {
                        core.mark_slow_dirty();
                    }
                    let snap = core.tick(clock.elapsed(), Instant::now(), demand);
                    latest2.store(Arc::new(snap));
                    let _ = wake_tx.try_send(());
                };
                loop {
                    let timeout = match speed.interval_secs() {
                        Some(_) => next_due.saturating_duration_since(Instant::now()),
                        None => Duration::from_secs(3600),
                    };
                    match rx.recv_timeout(timeout) {
                        Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                        Ok(Command::SetSpeed(s)) => {
                            speed = s;
                            next_due = Instant::now();
                        }
                        Ok(Command::SetDemand(d)) => {
                            if let Some(p) = &containers { p.set_visible(d.window_visible && !d.compact && d.tab == Tab::Containers); }
                            demand = *d;
                        }
                        Ok(Command::RefreshNow) => {
                            do_tick(&demand, false);
                            if let Some(secs) = speed.interval_secs() {
                                next_due = Instant::now() + Duration::from_secs_f32(secs);
                            }
                        }
                        Ok(Command::RefreshSlow) => {
                            do_tick(&demand, true);
                            if let Some(secs) = speed.interval_secs() {
                                next_due = Instant::now() + Duration::from_secs_f32(secs);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if let Some(secs) = speed.interval_secs() {
                                do_tick(&demand, false);
                                next_due = Instant::now() + Duration::from_secs_f32(secs);
                            }
                        }
                    }
                }
            })
            .expect("spawn collector thread");
        CollectorHandle { tx, latest, wake_rx, join: Some(join) }
    }

    pub fn latest(&self) -> Arc<Snapshot> {
        self.latest.load_full()
    }
    /// Receives one message per published snapshot (coalesced).
    pub fn wake(&self) -> Receiver<()> {
        self.wake_rx.clone()
    }
    pub fn set_speed(&self, s: UpdateSpeed) {
        let _ = self.tx.send(Command::SetSpeed(s));
    }
    pub fn refresh_now(&self) {
        let _ = self.tx.send(Command::RefreshNow);
    }
    /// Like [`CollectorHandle::refresh_now`], and reloads services and startup entries too.
    pub fn refresh_slow(&self) {
        let _ = self.tx.send(Command::RefreshSlow);
    }
    pub fn set_demand(&self, d: Demand) {
        let _ = self.tx.send(Command::SetDemand(Box::new(d)));
    }
    pub fn shutdown(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for CollectorHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::model::{DeviceKind, Scale, SeriesDesc, Unit};
    use btm_platform_fake::FakePlatform;
    use std::sync::Mutex;

    /// A source whose devices the test can add and remove.
    struct Hotplug {
        devices: Arc<Mutex<Vec<Device>>>,
    }

    impl MetricSource for Hotplug {
        fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
            let devices = self.devices.lock().unwrap().clone();
            if devices.is_empty() {
                Probe::Unsupported("nothing plugged in".into())
            } else {
                Probe::Available(devices)
            }
        }

        fn sample(&mut self, _now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
            for d in self.devices.lock().unwrap().iter() {
                out.push(&d.id, vec![1.0; d.series.len()]);
            }
            Ok(())
        }
    }

    fn usb_disk() -> Device {
        Device {
            id: DeviceId::new("disk:sdz"),
            kind: DeviceKind::Disk,
            title: "Disk sdz".into(),
            subtitle: String::new(),
            sort_key: (DeviceKind::Disk.order(), false, 9),
            info: vec![],
            series: vec![SeriesDesc::new("busy", "Active time", Unit::Percent, Scale::Fixed(0.0, 100.0))],
        }
    }

    impl CollectorCore {
        fn add_source(&mut self, mut source: Box<dyn MetricSource>) {
            let ctx = ProbeCtx { privilege: self.privilege.state() };
            let probed = probe_slot(&mut *source, &ctx);
            self.slots.push(Slot { source, probed, last_sample_error: None });
            self.rebuild();
        }
    }

    #[test]
    fn hotplugged_devices_appear_and_vanish() {
        let p = FakePlatform::new(1);
        let mut core = CollectorCore::new(&p);
        let plugged = Arc::new(Mutex::new(Vec::new()));
        core.add_source(Box::new(Hotplug { devices: plugged.clone() }));
        let before = core.devices().len();
        assert!(!core.reprobe());
        assert!(core.hidden.iter().any(|h| h.contains("nothing plugged in")));

        plugged.lock().unwrap().push(usb_disk());
        assert!(core.reprobe());
        assert_eq!(core.devices().len(), before + 1);
        let snap = core.tick(1.0, Instant::now(), &Demand::default());
        let id = DeviceId::new("disk:sdz");
        assert!(snap.device(&id).is_some());
        assert!(snap.history.read().unwrap().get(&id).is_some());

        plugged.lock().unwrap().clear();
        assert!(core.reprobe());
        assert_eq!(core.devices().len(), before);
        let snap = core.tick(2.0, Instant::now(), &Demand::default());
        assert!(snap.device(&id).is_none());
        assert!(snap.history.read().unwrap().get(&id).is_none());
    }

    #[test]
    fn probing_runs_periodically_while_visible() {
        let p = FakePlatform::new(1);
        let mut core = CollectorCore::new(&p);
        let plugged = Arc::new(Mutex::new(Vec::new()));
        core.add_source(Box::new(Hotplug { devices: plugged.clone() }));
        plugged.lock().unwrap().push(usb_disk());
        let demand = Demand::default();
        for i in 1..REPROBE_EVERY {
            core.tick(i as f32, Instant::now(), &demand);
        }
        assert!(core.devices().iter().all(|d| d.id.as_str() != "disk:sdz"));
        let snap = core.tick(REPROBE_EVERY as f32, Instant::now(), &demand);
        assert!(snap.device(&DeviceId::new("disk:sdz")).is_some());
    }

    #[test]
    fn boot_clock_never_runs_backwards() {
        let clock = Clock::start();
        let a = clock.elapsed();
        let b = clock.elapsed();
        assert!(a >= 0.0 && b >= a);
    }

    #[test]
    fn tick_produces_consistent_snapshot_and_history() {
        let p = FakePlatform::new(1);
        let mut core = CollectorCore::new(&p);
        assert!(core.has_services() && core.has_startup());
        let d = Demand::default();
        let mut last = None;
        for i in 0..5 {
            last = Some(core.tick(i as f32, Instant::now(), &d));
        }
        let s = last.unwrap();
        assert_eq!(s.seq, 5);
        assert_eq!(s.devices.len(), s.latest.len());
        for (id, vals) in s.latest.iter() {
            assert_eq!(vals.len(), s.device(id).unwrap().series.len());
        }
        assert_eq!(s.processes.rows.len(), 500);
        assert!(!s.services.is_empty() && !s.startup.is_empty());
        let h = s.history.read().unwrap();
        assert_eq!(h.get(&DeviceId::new("cpu")).unwrap().len(), 5);
        assert!(s.estimated.iter().any(|d| d.as_str() == "energy"));
    }

    #[test]
    fn performance_history_keeps_sampling_on_other_tabs() {
        let p = FakePlatform::new(1);
        let mut core = CollectorCore::new(&p);
        let mut d = Demand { tab: Tab::Performance, ..Demand::default() };
        for (i, tab) in [Tab::Performance, Tab::Processes, Tab::Performance].into_iter().enumerate() {
            d.tab = tab;
            let snap = core.tick(i as f32, Instant::now(), &d);
            assert_eq!(snap.history.read().unwrap().get(&DeviceId::new("cpu")).unwrap().len(), i + 1);
        }
    }

    #[test]
    fn hidden_window_skips_processes() {
        let p = FakePlatform::new(1);
        let mut core = CollectorCore::new(&p);
        let mut d = Demand::default();
        let a = core.tick(1.0, Instant::now(), &d);
        d.window_visible = false;
        let b = core.tick(2.0, Instant::now(), &d);
        assert_eq!(a.processes.t, b.processes.t); // reused
        assert_eq!(b.seq, 2);
        let h = b.history.read().unwrap();
        assert_eq!(h.get(&DeviceId::new("cpu")).unwrap().len(), 2); // history keeps going
    }

    #[test]
    fn no_services_hides_provider() {
        let p = FakePlatform::new(1).without_services();
        let core = CollectorCore::new(&p);
        assert!(!core.has_services());
    }

    #[test]
    fn thread_publishes_and_obeys_speed() {
        let p = FakePlatform::new(1);
        let mut h = CollectorHandle::spawn(CollectorCore::new(&p), UpdateSpeed::High);
        let wake = h.wake();
        wake.recv_timeout(Duration::from_secs(5)).expect("first snapshot");
        assert!(h.latest().seq >= 1);
        h.set_speed(UpdateSpeed::Paused);
        std::thread::sleep(Duration::from_millis(1200));
        while wake.try_recv().is_ok() {}
        let seq = h.latest().seq;
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(h.latest().seq, seq, "paused must not tick");
        h.refresh_now();
        wake.recv_timeout(Duration::from_secs(5)).expect("refresh while paused");
        assert!(h.latest().seq > seq);
        h.shutdown();
    }
}
