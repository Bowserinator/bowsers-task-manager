//! Physical storage devices: activity, throughput and identity.
use crate::delta::Interval;
use crate::error::{CollectResult, OrDefaultLogged};
use crate::fs::Fs;
use crate::parse::{basename, parse_u64};
use crate::probe;
use btm_core::demand::Demand;
use btm_core::model::{Device, DeviceId, DeviceKind, InfoField, Scale, SeriesDesc, Unit};
use btm_core::traits::{DiskSource, MetricSource, Probe, ProbeCtx, Result, SampleSink};
use btm_core::units::format_bytes;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

const SECTOR_BYTES: u64 = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskCounters {
    pub reads: u64,
    pub sectors_read: u64,
    pub read_ms: u64,
    pub writes: u64,
    pub sectors_written: u64,
    pub write_ms: u64,
    pub busy_ms: u64,
}

/// Counters by device name from `/proc/diskstats`. Lines with too few fields are skipped.
pub fn parse_diskstats(text: &str) -> HashMap<String, DiskCounters> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let mut it = line.split_ascii_whitespace();
        let (Some(_major), Some(_minor), Some(name)) = (it.next(), it.next(), it.next()) else { continue };
        let f: Vec<u64> = it.map_while(parse_u64).collect();
        if f.len() < 10 {
            continue;
        }
        out.insert(
            name.to_string(),
            DiskCounters {
                reads: f[0],
                sectors_read: f[2],
                read_ms: f[3],
                writes: f[4],
                sectors_written: f[6],
                write_ms: f[7],
                busy_ms: f[9],
            },
        );
    }
    out
}

/// Best guess at the whole disk for a partition name. Names that do not look like a partition are
/// returned unchanged, since a trailing digit can be part of a whole-disk name.
fn strip_partition_suffix(name: &str) -> String {
    let digits = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if digits.len() == name.len() {
        return name.to_string();
    }
    if let Some(base) = digits.strip_suffix('p') {
        if base.ends_with(|c: char| c.is_ascii_digit()) {
            return base.to_string();
        }
    }
    const LETTER_DISKS: [&str; 4] = ["sd", "hd", "vd", "xvd"];
    if LETTER_DISKS.iter().any(|p| digits.strip_prefix(p).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase()))) {
        return digits.to_string();
    }
    name.to_string()
}

/// The whole disk a block device belongs to.
fn whole_disk(fs: &Fs, name: &str) -> String {
    if fs.sys_exists(&format!("block/{name}")) {
        return name.to_string();
    }
    let parent = fs
        .canonical_sys(&format!("class/block/{name}"))
        .and_then(|p| p.parent().and_then(|d| d.file_name()).map(|f| f.to_string_lossy().into_owned()));
    match parent {
        Some(p) if fs.sys_exists(&format!("block/{p}")) => p,
        _ => strip_partition_suffix(name),
    }
}

/// Physical disks that back a block device, looking through volume managers and RAID.
fn backing_disks(fs: &Fs, name: &str, depth: u32, out: &mut BTreeSet<String>) {
    if depth > 6 {
        return;
    }
    let slaves = fs.list_sys(&format!("block/{name}/slaves")).or_default_logged();
    if slaves.is_empty() {
        out.insert(whole_disk(fs, name));
        return;
    }
    for s in slaves {
        backing_disks(fs, &s, depth + 1, out);
    }
}

fn device_name(fs: &Fs, source: &str) -> Option<String> {
    let rel = source.strip_prefix("/dev/")?;
    let resolved = std::fs::canonicalize(fs.dev_path(rel))
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
    Some(resolved.unwrap_or_else(|| basename(rel).to_string()))
}

fn disks_of_sources<'a>(fs: &Fs, sources: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for source in sources {
        if let Some(name) = device_name(fs, source) {
            backing_disks(fs, &name, 0, &mut out);
        }
    }
    out
}

fn system_disks(fs: &Fs) -> BTreeSet<String> {
    let mounts = fs.read_proc_opt("mounts").unwrap_or_default();
    let root = mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_ascii_whitespace();
            let (source, point) = (f.next()?, f.next()?);
            (point == "/").then_some(source)
        })
        .next_back();
    disks_of_sources(fs, root.into_iter())
}

fn swap_disks(fs: &Fs) -> BTreeSet<String> {
    let swaps = fs.read_proc_opt("swaps").unwrap_or_default();
    disks_of_sources(fs, swaps.lines().skip(1).filter_map(|l| l.split_ascii_whitespace().next()))
}

fn media_type(fs: &Fs, name: &str) -> &'static str {
    let subsystem = fs.read_sys_link(&format!("block/{name}/device/subsystem"));
    match subsystem.as_deref().and_then(|p| p.file_name()).and_then(|s| s.to_str()) {
        Some("nvme") => "NVMe",
        Some("mmc") => "Flash storage",
        _ if fs.sys_u64(&format!("block/{name}/removable")) == Some(1) => "Removable",
        _ => match fs.sys_u64(&format!("block/{name}/queue/rotational")) {
            Some(1) => "HDD",
            Some(0) => "SSD",
            _ => "Unknown",
        },
    }
}

fn model_of(fs: &Fs, name: &str) -> String {
    let read = |f: &str| fs.read_sys_opt(&format!("block/{name}/device/{f}")).filter(|s| !s.is_empty());
    let parts: Vec<String> = [read("vendor"), read("model")].into_iter().flatten().collect();
    if parts.is_empty() {
        name.to_string()
    } else {
        parts.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

pub struct LinuxDiskSource {
    fs: Fs,
    names: Vec<String>,
    prev: HashMap<String, DiskCounters>,
    interval: Interval,
}

impl LinuxDiskSource {
    pub fn new(fs: Fs) -> Self {
        LinuxDiskSource { fs, names: Vec::new(), prev: HashMap::new(), interval: Interval::default() }
    }

    fn describe(&self, index: usize, name: &str, system: &BTreeSet<String>, swap: &BTreeSet<String>) -> Device {
        let fs = &self.fs;
        let capacity = fs.sys_u64(&format!("block/{name}/size")).unwrap_or(0).saturating_mul(SECTOR_BYTES);
        let yes_no = |b: bool| if b { "Yes" } else { "No" };
        let mut info = vec![
            InfoField::new("Type", media_type(fs, name)),
            InfoField::new("Capacity", format_bytes(capacity)),
            InfoField::new("System disk", yes_no(system.contains(name))),
            InfoField::new("Swap", yes_no(swap.contains(name))),
        ];
        if let Some(pretty) = fs.sys_u64(&format!("block/{name}/queue/logical_block_size")) {
            info.push(InfoField::new("Sector size", format!("{pretty} B")));
        }
        Device {
            id: DeviceId::scoped("disk", name),
            kind: DeviceKind::Disk,
            title: format!("Disk {index} ({name})"),
            subtitle: model_of(fs, name),
            sort_key: (DeviceKind::Disk.order(), false, index as u32),
            info,
            series: vec![
                SeriesDesc::new("active", "Active time", Unit::Percent, Scale::Fixed(0.0, 100.0)),
                SeriesDesc::new("read", "Read speed", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("write", "Write speed", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("response", "Average response time", Unit::Count, Scale::Auto),
            ],
        }
    }

    fn read_counters(&self) -> CollectResult<HashMap<String, DiskCounters>> {
        Ok(parse_diskstats(&self.fs.read_proc("diskstats")?))
    }
}

impl MetricSource for LinuxDiskSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let counters = match self.read_counters() {
            Ok(c) => c,
            Err(e) => return probe::from_error("Disk statistics", &e),
        };
        let virtual_devices: BTreeSet<_> = self.fs.list_sys("devices/virtual/block").or_default_logged().into_iter().collect();
        let mut names: Vec<String> = self
            .fs
            .list_sys("block")
            .or_default_logged()
            .into_iter()
            .filter(|n| !virtual_devices.contains(n) && counters.contains_key(n))
            .filter(|n| self.fs.sys_u64(&format!("block/{n}/size")).unwrap_or(0) > 0)
            .collect();
        names.sort();
        let (system, swap) = (system_disks(&self.fs), swap_disks(&self.fs));
        let devices: Vec<Device> = names.iter().enumerate().map(|(i, n)| self.describe(i, n, &system, &swap)).collect();
        self.names = names;
        probe::from_devices(devices, "No physical disks were found")
    }

    fn sample(&mut self, now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        let counters = self.read_counters()?;
        let secs = self.interval.advance(now);
        for name in &self.names {
            let Some(cur) = counters.get(name) else { continue };
            let values = match (secs, self.prev.get(name)) {
                (Some(secs), Some(prev)) => {
                    let delta = |a: u64, b: u64| a.saturating_sub(b);
                    let rate = |a: u64, b: u64| (delta(a, b).saturating_mul(SECTOR_BYTES) as f64 / secs) as f32;
                    let ios = delta(cur.reads, prev.reads).saturating_add(delta(cur.writes, prev.writes));
                    let wait_ms = delta(cur.read_ms, prev.read_ms).saturating_add(delta(cur.write_ms, prev.write_ms));
                    let active = (delta(cur.busy_ms, prev.busy_ms) as f64 / (secs * 1000.0) * 100.0).clamp(0.0, 100.0);
                    vec![
                        active as f32,
                        rate(cur.sectors_read, prev.sectors_read),
                        rate(cur.sectors_written, prev.sectors_written),
                        if ios > 0 { wait_ms as f32 / ios as f32 } else { 0.0 },
                    ]
                }
                _ => vec![0.0; 4],
            };
            out.push(&DeviceId::scoped("disk", name), values);
        }
        self.prev = counters;
        Ok(())
    }
}

impl DiskSource for LinuxDiskSource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;
    use std::time::Duration;

    use crate::fs::Machine;

    impl Machine {
        fn with_disk() -> Self {
            let m = Machine::new();
            m.disk("sda", 2_000_000, 1, "ATA", "Big Spinner");
            m.disk("nvme0n1", 1_000_000, 0, "", "Fast Drive");
            m.write("sys/block/loop0/size", "100\n");
            m.write("sys/devices/virtual/block/loop0/size", "100\n");
            std::os::unix::fs::symlink("../../../../class/nvme", m.dir.path().join("sys/block/nvme0n1/device/subsystem")).unwrap();
            m.write("proc/mounts", "tmpfs /run tmpfs rw 0 0\n/dev/nvme0n1p2 / ext4 rw 0 0\n");
            m.write("proc/swaps", "Filename Type Size Used Priority\n/dev/sda1 partition 100 0 -2\n");
            m.stats(0, 0);
            m
        }
        fn disk(&self, name: &str, sectors: u64, rotational: u8, vendor: &str, model: &str) {
            self.write(&format!("sys/block/{name}/size"), &format!("{sectors}\n"));
            self.write(&format!("sys/block/{name}/queue/rotational"), &format!("{rotational}\n"));
            self.write(&format!("sys/block/{name}/removable"), "0\n");
            self.write(&format!("sys/block/{name}/device/model"), &format!("{model}  \n"));
            if !vendor.is_empty() {
                self.write(&format!("sys/block/{name}/device/vendor"), &format!("{vendor}     \n"));
            }
        }
        /// `/proc/diskstats` for sda; `n` grows the counters of nvme0n1 by that many units.
        fn stats(&self, sda_busy: u64, n: u64) {
            self.write(
                "proc/diskstats",
                &format!(
                    "   8   0 sda {n} 0 {} {n} {n} 0 {} {n} 0 {sda_busy} 0\n 259 0 nvme0n1 0 0 0 0 0 0 0 0 0 0 0\n   7   0 loop0 0 0 0 0 0 0 0 0 0 0 0\n   8   1 sda1 1 2\n",
                    n * 2048,
                    n * 1024
                ),
            );
        }
        fn disk_source(&self) -> LinuxDiskSource {
            LinuxDiskSource::new(self.fs())
        }
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn diskstats_lines() {
        let m = parse_diskstats("8 0 sda 10 0 200 30 20 0 400 50 0 60 0\n8 1 sda1 1 2\n");
        assert_eq!(m.len(), 1);
        let c = m["sda"];
        assert_eq!((c.reads, c.sectors_read, c.read_ms, c.writes, c.sectors_written, c.write_ms, c.busy_ms), (10, 200, 30, 20, 400, 50, 60));
    }

    #[test]
    fn partition_fallback_and_unknown_media() {
        let m = Machine::with_disk();
        assert_eq!(media_type(&m.fs(), "nvme-looking-name"), "Unknown");
        assert_eq!(strip_partition_suffix("nvme0n1p2"), "nvme0n1");
        assert_eq!(strip_partition_suffix("sda12"), "sda");
        assert_eq!(strip_partition_suffix("mmcblk0p1"), "mmcblk0");
    }

    #[test]
    fn describes_physical_disks_only() {
        let m = Machine::with_disk();
        let mut src = m.disk_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no disks") };
        let ids: Vec<&str> = devs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["disk:nvme0n1", "disk:sda"]);
        let nvme = &devs[0];
        let info = |d: &Device, l: &str| d.info.iter().find(|f| f.label == l).map(|f| f.value.clone()).unwrap();
        assert_eq!(nvme.title, "Disk 0 (nvme0n1)");
        assert_eq!(info(nvme, "Type"), "NVMe");
        assert_eq!(info(nvme, "System disk"), "Yes");
        assert_eq!(info(nvme, "Swap"), "No");
        let sda = &devs[1];
        assert_eq!(sda.subtitle, "ATA Big Spinner");
        assert_eq!(info(sda, "Type"), "HDD");
        assert_eq!(info(sda, "Swap"), "Yes");
        assert_eq!(info(sda, "Capacity"), "976.6 MB");
    }

    #[test]
    fn rates_and_response_time() {
        let m = Machine::with_disk();
        let mut src = m.disk_source();
        assert!(matches!(src.probe(&ctx()), Probe::Available(_)));
        let t0 = Instant::now();
        let mut out = SampleSink::new(0.0);
        src.sample(t0, &Demand::default(), &mut out).unwrap();
        assert_eq!(out.rows.len(), 2);
        assert!(out.rows.iter().all(|(_, v)| v.iter().all(|x| *x == 0.0)));

        m.stats(500, 10);
        let mut out = SampleSink::new(1.0);
        src.sample(t0 + Duration::from_secs(2), &Demand::default(), &mut out).unwrap();
        let sda = &out.rows.iter().find(|(id, _)| id.as_str() == "disk:sda").unwrap().1;
        assert!((sda[0] - 25.0).abs() < 1e-3, "{sda:?}");
        assert!((sda[1] - 10.0 * 2048.0 * 512.0 / 2.0).abs() < 1.0, "{sda:?}");
        assert!((sda[2] - 10.0 * 1024.0 * 512.0 / 2.0).abs() < 1.0);
        assert!((sda[3] - 1.0).abs() < 1e-3, "{sda:?}");
    }

    #[test]
    fn missing_diskstats_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = LinuxDiskSource::new(Fs::fixture(dir.path()));
        assert!(matches!(src.probe(&ctx()), Probe::Unsupported(_)));
    }
}
