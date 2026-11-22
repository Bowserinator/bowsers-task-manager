//! System memory composition and swap.
use crate::error::CollectResult;
use crate::fs::Fs;
use crate::helper::PrivilegedReader;
use crate::parse::{key_values, parse_size_bytes};
use crate::probe;
use crate::smbios::parse_memory_modules;
use btm_core::demand::Demand;
use btm_core::model::{Device, DeviceId, DeviceKind, InfoField, Scale, SeriesDesc, Unit};
use btm_core::traits::{MemorySource, MetricSource, Probe, ProbeCtx, Result, SampleSink};
use btm_core::units::format_bytes;
use std::sync::Arc;
use std::time::Instant;

const DEVICE_ID: &str = "memory";
const UNKNOWN: &str = "\u{2014}";

/// Memory figures from `/proc/meminfo`, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub buffers: u64,
    pub cached: u64,
    pub reclaimable: u64,
    pub dirty: u64,
    pub writeback: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub commit_limit: u64,
    pub committed: u64,
    pub slab: u64,
}

impl MemInfo {
    pub fn parse(text: &str) -> CollectResult<MemInfo> {
        let mut m = MemInfo::default();
        let mut have_available = false;
        for (key, value) in key_values(text, ':') {
            let Some(bytes) = parse_size_bytes(value) else { continue };
            match key {
                "MemTotal" => m.total = bytes,
                "MemFree" => m.free = bytes,
                "MemAvailable" => {
                    m.available = bytes;
                    have_available = true;
                }
                "Buffers" => m.buffers = bytes,
                "Cached" => m.cached = bytes,
                "SReclaimable" => m.reclaimable = bytes,
                "Dirty" => m.dirty = bytes,
                "Writeback" => m.writeback = bytes,
                "SwapTotal" => m.swap_total = bytes,
                "SwapFree" => m.swap_free = bytes,
                "CommitLimit" => m.commit_limit = bytes,
                "Committed_AS" => m.committed = bytes,
                "Slab" => m.slab = bytes,
                _ => {}
            }
        }
        if m.total == 0 {
            return Err(crate::error::CollectError::parse("memory information", "no MemTotal"));
        }
        if !have_available {
            m.available = m.free.saturating_add(m.buffers).saturating_add(m.cached);
        }
        Ok(m)
    }

    /// Memory that cannot be handed out without writing something back or killing something.
    pub fn in_use(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    pub fn modified(&self) -> u64 {
        self.dirty.saturating_add(self.writeback)
    }

    /// Reclaimable memory that is not free: file cache and similar.
    pub fn standby(&self) -> u64 {
        self.available.saturating_sub(self.free)
    }

    pub fn swap_used(&self) -> u64 {
        self.swap_total.saturating_sub(self.swap_free)
    }
}

pub struct LinuxMemorySource {
    fs: Fs,
    privileged: Option<Arc<dyn PrivilegedReader>>,
}

impl LinuxMemorySource {
    pub fn new(fs: Fs) -> Self {
        LinuxMemorySource { fs, privileged: None }
    }

    /// Reads the hardware table the account cannot read itself through `reader`.
    pub fn with_privileged(mut self, reader: Option<Arc<dyn PrivilegedReader>>) -> Self {
        self.privileged = reader;
        self
    }

    fn dmi_table(&self) -> Option<Vec<u8>> {
        std::fs::read(self.fs.sys_path("firmware/dmi/tables/DMI"))
            .ok()
            .or_else(|| self.privileged.as_ref().and_then(|r| r.dmi_table()))
    }

    /// Speed, slot use and form factor of the installed modules.
    fn module_info(&self) -> [InfoField; 3] {
        let modules = self.dmi_table().map(|t| parse_memory_modules(&t)).unwrap_or_default();
        if modules.is_empty() {
            return [InfoField::new("Speed", UNKNOWN), InfoField::new("Slots used", UNKNOWN), InfoField::new("Form factor", UNKNOWN)];
        }
        let used: Vec<_> = modules.iter().filter(|m| m.populated()).collect();
        let speed = used.iter().filter_map(|m| m.speed_mts).max().map_or(UNKNOWN.to_string(), |s| format!("{s} MT/s"));
        let form = used.iter().find_map(|m| m.form_factor).unwrap_or(UNKNOWN);
        [
            InfoField::new("Speed", speed),
            InfoField::new("Slots used", format!("{} of {}", used.len(), modules.len())),
            InfoField::new("Form factor", form),
        ]
    }

    fn read(&self) -> CollectResult<MemInfo> {
        MemInfo::parse(&self.fs.read_proc("meminfo")?)
    }
}

impl MetricSource for LinuxMemorySource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let m = match self.read() {
            Ok(m) => m,
            Err(e) => return probe::from_error("Memory information", &e),
        };
        let mut info = self.module_info().to_vec();
        if m.swap_total > 0 {
            info.push(InfoField::new("Swap total", format_bytes(m.swap_total)));
        }
        if m.commit_limit > 0 {
            info.push(InfoField::new("Commit limit", format_bytes(m.commit_limit)));
        }
        let device = Device {
            id: DeviceId::new(DEVICE_ID),
            kind: DeviceKind::Memory,
            title: "Memory".to_string(),
            subtitle: format_bytes(m.total),
            sort_key: (DeviceKind::Memory.order(), false, 0),
            info,
            series: vec![
                SeriesDesc::new("in_use", "In use", Unit::Bytes, Scale::Fixed(0.0, m.total as f32)),
                SeriesDesc::new("modified", "Modified", Unit::Bytes, Scale::Auto),
                SeriesDesc::new("cached", "Standby (cache)", Unit::Bytes, Scale::Auto),
                SeriesDesc::new("free", "Free", Unit::Bytes, Scale::Auto),
                SeriesDesc::new("swap_used", "Swap in use", Unit::Bytes, Scale::Auto),
                SeriesDesc::new("committed", "Committed", Unit::Bytes, Scale::Auto),
            ],
        };
        probe::single(device)
    }

    fn sample(&mut self, _now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        let m = self.read()?;
        out.push(
            &DeviceId::new(DEVICE_ID),
            vec![
                m.in_use() as f32,
                m.modified() as f32,
                m.standby() as f32,
                m.free as f32,
                m.swap_used() as f32,
                m.committed as f32,
            ],
        );
        Ok(())
    }
}

impl MemorySource for LinuxMemorySource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;

    const MEMINFO: &str = "MemTotal:       16000000 kB\nMemFree:         2000000 kB\nMemAvailable:    9000000 kB\n\
        Buffers:          100000 kB\nCached:          6000000 kB\nSwapTotal:       4000000 kB\nSwapFree:        3000000 kB\n\
        Dirty:               400 kB\nWriteback:           100 kB\nSlab:             500000 kB\nSReclaimable:     300000 kB\n\
        CommitLimit:    12000000 kB\nCommitted_AS:    8000000 kB\n";

    fn machine(text: &str) -> (tempfile::TempDir, LinuxMemorySource) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("proc")).unwrap();
        std::fs::write(dir.path().join("proc/meminfo"), text).unwrap();
        let src = LinuxMemorySource::new(Fs::fixture(dir.path()));
        (dir, src)
    }

    #[test]
    fn parses_composition() {
        let m = MemInfo::parse(MEMINFO).unwrap();
        assert_eq!(m.in_use(), 7_000_000 * 1024);
        assert_eq!(m.standby(), 7_000_000 * 1024);
        assert_eq!(m.modified(), 500 * 1024);
        assert_eq!(m.swap_used(), 1_000_000 * 1024);
        assert_eq!(m.committed, 8_000_000 * 1024);
    }

    #[test]
    fn old_kernels_without_available() {
        let m = MemInfo::parse("MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 50 kB\nCached: 150 kB\n").unwrap();
        assert_eq!(m.available, 300 * 1024);
        assert!(MemInfo::parse("MemFree: 1 kB\n").is_err());
    }

    #[test]
    fn device_and_samples() {
        let (_d, mut src) = machine(MEMINFO);
        let ctx = ProbeCtx { privilege: PrivilegeState::Standard };
        let Probe::Available(devs) = src.probe(&ctx) else { panic!("memory not found") };
        let d = &devs[0];
        assert_eq!(d.series[0].scale, Scale::Fixed(0.0, 16_000_000.0 * 1024.0));
        assert!(d.info.iter().any(|f| f.label == "Swap total"));
        let mut out = SampleSink::new(1.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        let v = &out.rows[0].1;
        assert_eq!(v.len(), d.series.len());
        assert_eq!(v[3], 2_000_000.0 * 1024.0);
        assert_eq!(v[4], 1_000_000.0 * 1024.0);
    }

    #[test]
    fn unreadable_meminfo_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = LinuxMemorySource::new(Fs::fixture(dir.path()));
        let ctx = ProbeCtx { privilege: PrivilegeState::Standard };
        assert!(matches!(src.probe(&ctx), Probe::Unsupported(_)));
    }
}
