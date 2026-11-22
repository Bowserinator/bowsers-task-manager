//! The process table: every process with its cpu, memory and disk use.
use crate::delta::CounterRate;
use crate::core_usage::CoreUsageTracker;
use crate::details::{collect as collect_details, DetailCtx};
use crate::drm::{DrmTick, DrmTracker, ProcessGpu};
use crate::fs::Fs;
use crate::gpu::gpu_indices;
use crate::helper::PrivilegedReader;
use crate::lazy::{read_cmdline, read_exe};
use crate::nvml::Nvml;
use crate::parse::basename;
use crate::procnet::NetTracker;
use crate::procfs::{
    parse_boot_time, parse_io_bytes, parse_mem_total, parse_pss_bytes, parse_status_gid, parse_status_uid, tty_name,
    CpuTotals, PidStat, Statm,
    SysConf,
};
use crate::users::UserDb;
use btm_core::demand::{Demand, DetailSection};
use btm_core::heat::PowerTrendWindow;
use btm_core::model::GpuEngine;
use btm_core::process::{Pid, ProcKey, ProcessGroup, ProcessRow, ProcessSnapshot};
use btm_core::settings::MemoryMetric;
use btm_core::traits::{AppClassifier, ClassifyCtx, DetailsSnapshot, ProcessSource};
use btm_core::tree::SortColumn;
use btm_ipc::ProcFile;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a process keeps its last non-zero NVML reading while the driver reports it idle.
const NVML_HOLD: Duration = Duration::from_secs(5);
/// Ticks between searches for added or removed graphics devices.
const GPU_INDEX_REFRESH: u64 = 60;
/// Share of the full-load power envelope that fully loading the machine adds on top of idle.
const DYNAMIC_POWER_SHARE: f32 = 0.88;

/// A process's estimated power as a fraction of the full-load envelope, from its share of
/// the machine's processor capacity.
pub fn power_fraction(machine_share: f32) -> f32 {
    (machine_share * DYNAMIC_POWER_SHARE).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessOptions {
    /// Cpu use as a share of one core, so a busy multi-threaded process can exceed 100%.
    pub per_core_relative: bool,
}

/// What is remembered about a process between refreshes.
struct Tracked {
    key: ProcKey,
    uid: Option<u32>,
    gid: Option<u32>,
    cmdline: String,
    argv0: String,
    exe: Option<String>,
    last_ticks: Option<u64>,
    last_mem: u64,
    last_io: CounterRate,
    io_denied: bool,
    io_via_helper: bool,
    power: PowerTrendWindow,
    seen: u64,
}

impl Tracked {
    fn load(fs: &Fs, key: ProcKey, stat: &PidStat) -> Self {
        let pid = key.pid;
        let kernel = stat.is_kernel_thread();
        let status = fs.read_proc_opt(&format!("{pid}/status"));
        let uid = status.as_deref().and_then(parse_status_uid);
        let gid = status.as_deref().and_then(parse_status_gid);
        let mut cmdline = if kernel { String::new() } else { read_cmdline(fs, pid) };
        let argv0 = cmdline.split_whitespace().next().map(basename).unwrap_or("").to_string();
        if cmdline.is_empty() {
            cmdline = stat.comm.clone();
        }
        let exe = if kernel { None } else { read_exe(fs, pid) };
        Tracked {
            key,
            uid,
            gid,
            cmdline,
            argv0,
            exe,
            last_ticks: None,
            last_mem: 0,
            last_io: CounterRate::default(),
            io_denied: false,
            io_via_helper: false,
            power: PowerTrendWindow::two_minutes(),
            seen: 0,
        }
    }
}

/// The kernel truncates process names to 15 characters; the program name is used when it
/// extends the truncated one.
fn display_name<'a>(comm: &'a str, argv0: &'a str) -> &'a str {
    if argv0.len() > comm.len() && argv0.starts_with(comm) {
        argv0
    } else {
        comm
    }
}

fn read_memory(fs: &Fs, sys: &SysConf, metric: MemoryMetric, pid: Pid) -> Option<u64> {
    let private = || {
        let text = fs.read_proc(&format!("{pid}/statm")).ok()?;
        Statm::parse(&text).ok().map(|m| m.private_bytes(sys.page_size))
    };
    match metric {
        MemoryMetric::Private => private(),
        MemoryMetric::Rss => {
            let text = fs.read_proc(&format!("{pid}/statm")).ok()?;
            Statm::parse(&text).ok().map(|m| m.rss_bytes(sys.page_size))
        }
        MemoryMetric::Pss => fs
            .read_proc_opt(&format!("{pid}/smaps_rollup"))
            .and_then(|t| parse_pss_bytes(&t))
            .or_else(private),
    }
}

pub struct LinuxProcessSource {
    fs: Fs,
    sys: SysConf,
    users: UserDb,
    opts: ProcessOptions,
    classifier: Option<Arc<dyn AppClassifier>>,
    procs: HashMap<Pid, Tracked>,
    prev_cpu: Option<CpuTotals>,
    mem_total: u64,
    /// Boot time in seconds since the Unix epoch, read once.
    boot_time: Option<u64>,
    tick_no: u64,
    drm: Option<DrmTracker>,
    net: Option<NetTracker>,
    nvml: Option<std::sync::Arc<Nvml>>,
    nvml_tried: bool,
    /// Newest NVML sample time seen per PCI address.
    nvml_seen: HashMap<String, u64>,
    /// Latest NVML reading of each process and when it was last busy.
    nvml_held: HashMap<u32, (ProcessGpu, Instant)>,
    gpu_index: Vec<String>,
    self_uid: u32,
    privileged: Option<Arc<dyn PrivilegedReader>>,
    was_elevated: bool,
    cores: CoreUsageTracker,
}

impl LinuxProcessSource {
    pub fn new(fs: Fs, sys: SysConf, users: UserDb) -> Self {
        LinuxProcessSource {
            fs,
            sys,
            users,
            opts: ProcessOptions::default(),
            classifier: None,
            procs: HashMap::new(),
            prev_cpu: None,
            mem_total: 0,
            boot_time: None,
            tick_no: 0,
            drm: None,
            net: None,
            nvml: None,
            nvml_tried: false,
            nvml_seen: HashMap::new(),
            nvml_held: HashMap::new(),
            gpu_index: Vec::new(),
            self_uid: btm_ipc::unix::effective_uid(),
            privileged: None,
            was_elevated: false,
            cores: CoreUsageTracker::default(),
        }
    }

    /// Falls back to `reader` for the data of other users' processes.
    pub fn with_privileged(mut self, reader: Option<Arc<dyn PrivilegedReader>>) -> Self {
        self.privileged = reader;
        self
    }

    /// Per-process graphics usage, only collected while a graphics column is shown.
    fn gpu_tick(&mut self, now: Instant, demand: &Demand) -> Option<DrmTick> {
        if !(demand.wants_column(SortColumn::Gpu) || demand.wants_column(SortColumn::GpuEngine)) {
            self.drm = None;
            return None;
        }
        if self.tick_no % GPU_INDEX_REFRESH == 1 || self.drm.is_none() {
            self.gpu_index = gpu_indices(&self.fs);
        }
        if self.gpu_index.is_empty() {
            self.drm = None;
            return None;
        }
        let fs = self.fs.clone();
        let mut tick = self.drm.get_or_insert_with(|| DrmTracker::new(fs)).tick(now);
        self.add_nvidia_processes(now, &mut tick);
        Some(tick)
    }

    /// The proprietary NVIDIA driver publishes no per-client engine times, so its processes come from NVML.
    fn add_nvidia_processes(&mut self, now: Instant, tick: &mut DrmTick) {
        if !self.nvml_tried {
            self.nvml_tried = true;
            self.nvml = Nvml::shared();
        }
        let Some(nvml) = &self.nvml else { return };
        for pdev in &self.gpu_index {
            let Some(dev) = nvml.device(pdev) else { continue };
            let since = self.nvml_seen.get(pdev).copied().unwrap_or(0);
            let Some((samples, newest)) = nvml.process_utilization(dev, since) else { continue };
            self.nvml_seen.insert(pdev.clone(), newest);
            for (pid, u) in samples {
                let (engine, percent) = [(GpuEngine::ThreeD, u.sm), (GpuEngine::VideoEncode, u.encoder), (GpuEngine::VideoDecode, u.decoder)]
                    .into_iter()
                    .fold((GpuEngine::ThreeD, 0.0f32), |best, e| if e.1 > best.1 { e } else { best });
                // An idle sample never replaces a busy reading, which would make the value drop to zero between bursts.
                if percent > 0.0 || !self.nvml_held.contains_key(&pid) {
                    self.nvml_held.insert(pid, (ProcessGpu { pdev: pdev.clone(), engine, percent }, now));
                }
            }
        }
        for (pid, (gpu, busy_at)) in &self.nvml_held {
            let fresh = now.saturating_duration_since(*busy_at) < NVML_HOLD;
            let percent = if fresh { gpu.percent } else { 0.0 };
            if tick.per_process.get(pid).is_none_or(|p| percent > p.percent) {
                tick.per_process.insert(*pid, ProcessGpu { percent, ..gpu.clone() });
            }
        }
    }

    /// Per-process network throughput, only collected while the network column is shown.
    fn net_tick(&mut self, now: Instant, demand: &Demand) -> Option<HashMap<u32, f64>> {
        if !demand.wants_column(SortColumn::Network) {
            self.net = None;
            return None;
        }
        let fs = self.fs.clone();
        Some(self.net.get_or_insert_with(|| NetTracker::new(fs)).tick(now))
    }

    /// Reads the real machine.
    pub fn system() -> Self {
        LinuxProcessSource::new(
            Fs::system(),
            SysConf::system(),
            UserDb::load(Path::new("/etc/passwd")),
        )
    }

    /// Sets each row's group with this classifier.
    pub fn with_classifier(mut self, classifier: Arc<dyn AppClassifier>) -> Self {
        self.classifier = Some(classifier);
        self
    }

    pub fn set_options(&mut self, opts: ProcessOptions) {
        self.opts = opts;
    }
}

impl ProcessSource for LinuxProcessSource {
    fn tick(&mut self, now: Instant, t: f32, demand: &Demand) -> ProcessSnapshot {
        self.tick_no += 1;
        let tick_no = self.tick_no;
        let memory_metric = demand.memory_metric;
        let full_account_name = demand.full_account_name;
        let want_mem = demand.wants_column(SortColumn::Memory);
        let want_disk = demand.wants_column(SortColumn::Disk);

        let stat_text = self.fs.read_proc("stat").ok();
        let cpu = stat_text.as_deref().and_then(|s| CpuTotals::parse(s).ok());
        if self.boot_time.is_none() {
            self.boot_time = stat_text.as_deref().and_then(parse_boot_time);
        }
        let elapsed = match (&cpu, &self.prev_cpu) {
            (Some(c), Some(p)) => {
                Some((c.total.saturating_sub(p.total), c.busy().saturating_sub(p.busy())))
            }
            _ => None,
        };
        let d_total = elapsed.map_or(0, |e| e.0);
        let ncpu = cpu.or(self.prev_cpu).map_or(1, |c| c.cpus.max(1));
        let scale = if self.opts.per_core_relative { ncpu as f64 } else { 1.0 };

        if want_mem {
            if let Some(total) = self.fs.read_proc_opt("meminfo").and_then(|t| parse_mem_total(&t))
            {
                self.mem_total = total;
            }
        }

        let want_power = demand.wants_column(SortColumn::Power) || demand.wants_column(SortColumn::PowerTrend);
        let gpu = self.gpu_tick(now, demand);
        let net = self.net_tick(now, demand);
        let uptime_secs = self
            .fs
            .read_proc_opt("uptime")
            .and_then(|t| t.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
            .unwrap_or(0.0);

        let pids = self.fs.list_pids().unwrap_or_else(|e| {
            tracing::warn!("cannot list processes: {e}");
            Vec::new()
        });
        let elevated = self.privileged.as_ref().is_some_and(|r| r.elevated());
        if elevated != self.was_elevated {
            self.was_elevated = elevated;
            for tr in self.procs.values_mut() {
                tr.io_denied = false;
                tr.io_via_helper = false;
            }
        }
        let mut helper_io: Vec<(usize, ProcKey)> = Vec::new();
        let mut rows = Vec::with_capacity(pids.len());
        let mut total_threads = 0u32;
        let mut total_mem = 0u64;
        for pid in pids {
            // Processes can exit between listing and reading.
            let Ok(text) = self.fs.read_proc(&format!("{pid}/stat")) else { continue };
            let Ok(stat) = PidStat::parse(&text) else { continue };
            let key = ProcKey::new(pid, stat.starttime);
            if self.procs.get(&pid).is_none_or(|tr| tr.key != key) {
                self.procs.insert(pid, Tracked::load(&self.fs, key, &stat));
                self.nvml_held.remove(&pid);
            }
            let Some(tr) = self.procs.get_mut(&pid) else { continue };
            tr.seen = tick_no;

            let ticks = stat.cpu_ticks();
            let delta = match tr.last_ticks {
                Some(prev) => ticks.saturating_sub(prev),
                // A process first seen after the baseline started within the last interval.
                None if elapsed.is_some() => ticks,
                None => 0,
            };
            tr.last_ticks = Some(ticks);
            let cpu_pct = if d_total > 0 {
                (delta as f64 / d_total as f64 * 100.0 * scale).clamp(0.0, 100.0 * scale) as f32
            } else {
                0.0
            };

            if want_mem {
                if let Some(bytes) = read_memory(&self.fs, &self.sys, memory_metric, pid)
                {
                    tr.last_mem = bytes;
                }
            }

            let mut disk_bps = None;
            if want_disk && !tr.io_denied {
                let direct = if tr.io_via_helper { None } else { Some(self.fs.read_proc(&format!("{pid}/io"))) };
                match direct {
                    Some(Ok(text)) => {
                        if let Ok(bytes) = parse_io_bytes(&text) {
                            disk_bps = Some(tr.last_io.update(bytes, now).unwrap_or(0.0));
                        }
                    }
                    Some(Err(e)) if e.is_permission_denied() => {
                        if elevated {
                            tr.io_via_helper = true;
                            helper_io.push((rows.len(), key));
                        } else {
                            tr.io_denied = true;
                        }
                    }
                    Some(Err(_)) => {}
                    None => helper_io.push((rows.len(), key)),
                }
            }

            let power = want_power.then(|| {
                let share = if d_total > 0 { delta as f32 / d_total as f32 } else { 0.0 };
                let fraction = power_fraction(share);
                tr.power.push(t, fraction);
                (fraction, tr.power.mean())
            });

            let name = display_name(&stat.comm, &tr.argv0).to_string();
            let mut row = ProcessRow::basic(pid, stat.ppid, &name);
            row.key = key;
            row.cmdline = tr.cmdline.clone();
            row.exe = tr.exe.clone();
            row.uid = tr.uid.unwrap_or(u32::MAX);
            row.gid = tr.gid.unwrap_or(u32::MAX);
            row.tty = tty_name(stat.tty_nr);
            row.start_epoch_secs = self.boot_time.map_or(0, |boot| boot + stat.starttime / self.sys.clk_tck.max(1));
            row.user = match tr.uid {
                Some(uid) => self.users.display(uid, full_account_name),
                None => "?".to_string(),
            };
            row.state = stat.state;
            row.threads = stat.threads;
            row.nice = stat.nice;
            row.cpu_pct = cpu_pct;
            row.cpu_time_secs = ticks / self.sys.clk_tck.max(1);
            row.runtime_secs = (uptime_secs - stat.starttime as f64 / self.sys.clk_tck.max(1) as f64).max(0.0) as u64;
            row.mem_bytes = tr.last_mem;
            row.disk_bps = disk_bps;
            row.power_fraction = power.map(|p| p.0);
            row.power_trend_fraction = power.map(|p| p.1);
            if let Some(rates) = &net {
                row.net_bps = match rates.get(&pid) {
                    Some(bps) => Some(*bps),
                    None if tr.uid == Some(self.self_uid) => Some(0.0),
                    None => None,
                };
            }
            if let Some(g) = &gpu {
                match g.per_process.get(&pid) {
                    Some(p) => {
                        row.gpu_pct = Some(p.percent);
                        let index = self.gpu_index.iter().position(|d| *d == p.pdev).unwrap_or(0);
                        row.gpu_engine = Some(format!("GPU {index} \u{2013} {}", p.engine.label()));
                    }
                    None if tr.uid == Some(self.self_uid) => row.gpu_pct = Some(0.0),
                    None => {}
                }
            }
            row.is_kernel_thread = stat.is_kernel_thread();
            total_threads = total_threads.saturating_add(stat.threads);
            total_mem = total_mem.saturating_add(tr.last_mem);
            rows.push(row);
        }
        if let (false, Some(reader)) = (helper_io.is_empty(), &self.privileged) {
            let keys: Vec<ProcKey> = helper_io.iter().map(|(_, k)| *k).collect();
            let texts: HashMap<ProcKey, String> = reader.proc_files(&keys, ProcFile::Io).into_iter().collect();
            for (index, key) in helper_io {
                let Some(bytes) = texts.get(&key).and_then(|t| parse_io_bytes(t).ok()) else { continue };
                if let Some(tr) = self.procs.get_mut(&key.pid) {
                    rows[index].disk_bps = Some(tr.last_io.update(bytes, now).unwrap_or(0.0));
                }
            }
        }
        self.procs.retain(|_, tr| tr.seen == tick_no);
        self.nvml_held.retain(|pid, _| self.procs.contains_key(pid));
        if cpu.is_some() {
            self.prev_cpu = cpu;
        }

        if let Some(classifier) = &self.classifier {
            let ctx = ClassifyCtx { all: &rows };
            let groups: Vec<ProcessGroup> =
                rows.iter().map(|r| classifier.classify(r, &ctx)).collect();
            for (row, group) in rows.iter_mut().zip(groups) {
                row.group = group;
            }
        }

        let total_cpu_pct = match elapsed {
            Some((total, busy)) if total > 0 => (busy as f64 / total as f64 * 100.0) as f32,
            _ => 0.0,
        };
        let total_mem_pct = if self.mem_total > 0 {
            (total_mem as f64 / self.mem_total as f64 * 100.0).min(100.0) as f32
        } else {
            0.0
        };
        // Disk, network and GPU totals come from their device sources.
        ProcessSnapshot {
            t,
            rows,
            total_threads,
            total_cpu_pct,
            total_mem_pct,
            total_mem_bytes: total_mem,
            machine_mem_bytes: self.mem_total,
            ..ProcessSnapshot::default()
        }
    }

    fn details(&mut self, pid: Pid, sections: &[DetailSection]) -> Vec<DetailsSnapshot> {
        let Some(stat) = self
            .fs
            .read_proc(&format!("{pid}/stat"))
            .ok()
            .and_then(|text| PidStat::parse(&text).ok())
        else {
            return Vec::new();
        };
        let key = ProcKey::new(pid, stat.starttime);
        let ctx = DetailCtx {
            fs: &self.fs,
            users: &self.users,
            clk_tck: self.sys.clk_tck,
            privileged: self.privileged.as_deref(),
            starttime: stat.starttime,
            cores: &self.cores,
        };
        sections
            .iter()
            .map(|&section| DetailsSnapshot { key, section, body: collect_details(&ctx, pid, section) })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::traits::DetailBody;
    use crate::classifier::LinuxAppClassifier;
    use crate::desktop::{parse_entry, DesktopIndex};
    use std::time::Duration;

    struct Machine {
        dir: tempfile::TempDir,
    }

    impl Machine {
        fn new() -> Self {
            let m = Machine { dir: tempfile::tempdir().unwrap() };
            m.write("proc/meminfo", "MemTotal:  4096000 kB\nMemFree: 1 kB\n");
            m
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// Two logical cpus; `busy` and `idle` are totals over both.
        fn cpu(&self, busy: u64, idle: u64) {
            self.write(
                "proc/stat",
                &format!(
                    "cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\ncpu0 1 0 0 1 0 0 0 0 0 0\n\
                     cpu1 1 0 0 1 0 0 0 0 0 0\nctxt 5\n"
                ),
            );
        }

        fn process(&self, pid: u32, comm: &str, ppid: u32, flags: u64, ticks: u64, start: u64) {
            self.write(
                &format!("proc/{pid}/stat"),
                &format!(
                    "{pid} ({comm}) S {ppid} 0 0 0 0 {flags} 0 0 0 0 {ticks} 0 0 0 20 -3 4 0 \
                     {start} 0 0 0\n"
                ),
            );
            let status = format!("Name:\t{comm}\nUid:\t1000\t1000\n");
            self.write(&format!("proc/{pid}/status"), &status);
            self.write(&format!("proc/{pid}/statm"), "5000 1000 400 0 0 0 0\n");
            self.write(&format!("proc/{pid}/cmdline"), &format!("/usr/bin/{comm}\0-x\0"));
        }

        fn source(&self) -> LinuxProcessSource {
            let users = UserDb::parse("alice:x:1000:1000:Alice Doe,,,:/home/alice:/bin/sh\n");
            let sys = SysConf { clk_tck: 100, page_size: 4096 };
            LinuxProcessSource::new(Fs::fixture(self.dir.path()), sys, users)
        }
    }

    fn row(snap: &ProcessSnapshot, pid: u32) -> &ProcessRow {
        snap.rows.iter().find(|r| r.key.pid == pid).unwrap()
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name("Isolated Web Co", "Isolated Web Content"), "Isolated Web Content");
        assert_eq!(display_name("bash", "bash"), "bash");
        assert_eq!(display_name("kworker/0:1", ""), "kworker/0:1");
        assert_eq!(display_name("python3", "pythonista"), "python3");
    }

    #[test]
    fn reads_basic_fields() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(2, "kthreadd", 0, 0x0020_0000, 0, 5);
        m.process(3, "rcu_gp", 2, 0, 0, 6);
        m.process(100, "bash", 1, 0, 150, 777);
        let mut src = m.source();
        let snap = src.tick(Instant::now(), 1.5, &Demand::default());
        assert_eq!(snap.t, 1.5);
        assert_eq!(snap.rows.iter().map(|r| r.key.pid).collect::<Vec<_>>(), vec![2, 3, 100]);
        let r = row(&snap, 100);
        assert_eq!(r.key, ProcKey::new(100, 777));
        assert_eq!((r.ppid, r.state, r.threads, r.nice), (1, 'S', 4, -3));
        assert_eq!((r.user.as_str(), r.uid), ("alice", 1000));
        assert_eq!((r.cmdline.as_str(), r.cpu_time_secs), ("/usr/bin/bash -x", 1));
        assert_eq!(r.mem_bytes, 600 * 4096);
        assert!(!r.is_kernel_thread);
        assert!(row(&snap, 2).is_kernel_thread && row(&snap, 3).is_kernel_thread);
        assert_eq!(row(&snap, 3).cmdline, "rcu_gp");
        assert_eq!(snap.total_threads, 12);
        assert_eq!(r.cpu_pct, 0.0);
        let total_mem = 3.0 * 600.0 * 4096.0 / (4096000.0 * 1024.0) * 100.0;
        assert!((snap.total_mem_pct as f64 - total_mem).abs() < 1e-4);
    }

    #[test]
    fn cpu_percent_from_tick_deltas() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(100, "busy", 1, 0, 100, 10);
        let mut src = m.source();
        let t0 = Instant::now();
        src.tick(t0, 0.0, &Demand::default());
        m.cpu(200, 1800);
        m.process(100, "busy", 1, 0, 200, 10);
        m.process(101, "newcomer", 1, 0, 50, 20);
        let snap = src.tick(t0 + Duration::from_secs(1), 1.0, &Demand::default());
        assert!((row(&snap, 100).cpu_pct - 10.0).abs() < 1e-4);
        assert!((row(&snap, 101).cpu_pct - 5.0).abs() < 1e-4);
        assert!((snap.total_cpu_pct - 10.0).abs() < 1e-4);

        src.set_options(ProcessOptions { per_core_relative: true });
        m.cpu(300, 2700);
        m.process(100, "busy", 1, 0, 300, 10);
        m.process(101, "newcomer", 1, 0, 50, 20);
        let snap = src.tick(t0 + Duration::from_secs(2), 2.0, &Demand::default());
        assert!((row(&snap, 100).cpu_pct - 20.0).abs() < 1e-4);
        assert_eq!(row(&snap, 101).cpu_pct, 0.0);
    }

    #[test]
    fn reused_pid_starts_fresh() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(5, "old", 1, 0, 500, 10);
        let mut src = m.source();
        let t0 = Instant::now();
        src.tick(t0, 0.0, &Demand::default());
        m.cpu(200, 1800);
        m.process(5, "fresh", 1, 0, 10, 99);
        let snap = src.tick(t0 + Duration::from_secs(1), 1.0, &Demand::default());
        let r = row(&snap, 5);
        assert_eq!((r.key.starttime, r.name.as_str()), (99, "fresh"));
        assert_eq!(r.cmdline, "/usr/bin/fresh -x");
        assert!((r.cpu_pct - 1.0).abs() < 1e-4);
    }

    #[test]
    fn vanished_processes_are_skipped_and_forgotten() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(5, "a", 1, 0, 5, 10);
        m.process(6, "b", 1, 0, 5, 11);
        let mut src = m.source();
        let t0 = Instant::now();
        assert_eq!(src.tick(t0, 0.0, &Demand::default()).rows.len(), 2);
        std::fs::remove_file(m.dir.path().join("proc/6/stat")).unwrap();
        m.write("proc/7/status", "Uid: 0\n");
        assert_eq!(src.tick(t0, 1.0, &Demand::default()).rows.len(), 1);
        assert_eq!(src.procs.len(), 1);
    }

    #[test]
    fn memory_follows_the_metric_and_demand() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(5, "a", 1, 0, 5, 10);
        m.write("proc/5/smaps_rollup", "Rss: 9 kB\nPss: 7 kB\n");
        m.process(6, "b", 1, 0, 5, 11);
        let mut src = m.source();
        let now = Instant::now();
        let mem = |src: &mut LinuxProcessSource, metric, pid| {
            let demand = Demand { memory_metric: metric, ..Demand::default() };
            let snap = src.tick(now, 0.0, &demand);
            row(&snap, pid).mem_bytes
        };
        assert_eq!(mem(&mut src, MemoryMetric::Private, 5), 600 * 4096);
        assert_eq!(mem(&mut src, MemoryMetric::Rss, 5), 1000 * 4096);
        assert_eq!(mem(&mut src, MemoryMetric::Pss, 5), 7 * 1024);
        assert_eq!(mem(&mut src, MemoryMetric::Pss, 6), 600 * 4096);

        let mut hidden = Demand { columns: vec![SortColumn::Cpu], ..Demand::default() };
        let mut fresh = m.source();
        assert_eq!(row(&fresh.tick(now, 0.0, &hidden), 5).mem_bytes, 0);
        hidden.columns.push(SortColumn::Memory);
        assert!(row(&fresh.tick(now, 1.0, &hidden), 5).mem_bytes > 0);
    }

    #[test]
    fn disk_rate_needs_a_readable_io_file() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(5, "own", 1, 0, 5, 10);
        m.process(6, "other", 1, 0, 5, 11);
        m.write("proc/5/io", "read_bytes: 1000\nwrite_bytes: 0\n");
        let mut src = m.source();
        let t0 = Instant::now();
        let snap = src.tick(t0, 0.0, &Demand::default());
        assert_eq!(row(&snap, 5).disk_bps, Some(0.0));
        assert_eq!(row(&snap, 6).disk_bps, None);
        m.write("proc/5/io", "read_bytes: 5000\nwrite_bytes: 5000\n");
        let snap = src.tick(t0 + Duration::from_secs(2), 2.0, &Demand::default());
        assert_eq!(row(&snap, 5).disk_bps, Some(4500.0));

        let no_disk = Demand { columns: vec![SortColumn::Cpu], ..Demand::default() };
        let snap = src.tick(t0 + Duration::from_secs(3), 3.0, &no_disk);
        assert_eq!(row(&snap, 5).disk_bps, None);
    }

    #[test]
    fn full_account_names_and_unknown_users() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(5, "a", 1, 0, 5, 10);
        m.write("proc/5/status", "Uid:\t4242\n");
        m.process(6, "b", 1, 0, 5, 11);
        let mut src = m.source();
        let demand = Demand { full_account_name: true, ..Demand::default() };
        let snap = src.tick(Instant::now(), 0.0, &demand);
        assert_eq!(row(&snap, 5).user, "4242");
        assert_eq!(row(&snap, 6).user, "Alice Doe");
    }

    #[test]
    fn rows_are_classified() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(5, "editor", 1, 0, 5, 10);
        m.process(6, "cron", 1, 0, 5, 11);
        let entry = "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor\n";
        let index = DesktopIndex::from_entries(vec![parse_entry("editor", entry).unwrap()]);
        let classifier = LinuxAppClassifier::new(Fs::fixture(m.dir.path()), index);
        let mut src = m.source().with_classifier(Arc::new(classifier));
        let snap = src.tick(Instant::now(), 0.0, &Demand::default());
        assert_eq!(row(&snap, 5).group, ProcessGroup::App);
        assert_eq!(row(&snap, 6).group, ProcessGroup::Background);
    }

    #[test]
    fn hidden_columns_cost_no_reads() {
        let m = Machine::new();
        m.cpu(100, 900);
        for pid in 10..20 {
            m.process(pid, "p", 1, 0, 5, pid as u64);
            m.write(&format!("proc/{pid}/io"), "read_bytes: 1\nwrite_bytes: 1\n");
        }
        let reads_of = |demand: &Demand| {
            let mut src = m.source();
            let before = src.fs.reads();
            src.tick(Instant::now(), 0.0, demand);
            src.fs.reads() - before
        };
        let cpu_only = Demand { columns: vec![SortColumn::Cpu], ..Demand::default() };
        let with_mem = Demand { columns: vec![SortColumn::Cpu, SortColumn::Memory], ..Demand::default() };
        let with_both = Demand {
            columns: vec![SortColumn::Cpu, SortColumn::Memory, SortColumn::Disk],
            ..Demand::default()
        };
        let base = reads_of(&cpu_only);
        assert_eq!(reads_of(&with_mem), base + 10 + 1);
        assert_eq!(reads_of(&with_both), base + 10 + 1 + 10);
    }

    #[test]
    fn details_report_unavailable_sections_and_gone_processes() {
        let m = Machine::new();
        m.cpu(100, 900);
        m.process(7, "a", 1, 0, 5, 42);
        let mut src = m.source();
        let got = src.details(7, &[DetailSection::General, DetailSection::Limits]);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].key, ProcKey::new(7, 42));
        assert!(matches!(got[1].body, DetailBody::Unavailable(_)));
        assert!(src.details(8, &[DetailSection::General]).is_empty());
    }
}
