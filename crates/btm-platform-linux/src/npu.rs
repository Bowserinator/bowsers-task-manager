//! Neural processing units exposed through the `accel` class.
use crate::error::OrDefaultLogged;
use crate::delta::CounterRate;
use crate::probe;
use crate::fs::Fs;
use crate::parse::key_values;
use btm_core::demand::Demand;
use btm_core::model::{Device, DeviceId, DeviceKind, InfoField, Scale, SeriesDesc, Unit};
use btm_core::traits::{MetricSource, NpuSource, Probe, ProbeCtx, Result, SampleSink};
use std::collections::HashMap;
use std::time::Instant;

/// Busy microseconds per second that correspond to one percent utilization.
const BUSY_US_PER_PERCENT: f64 = 10_000.0;

const SUPPORTED_DRIVERS: [&str; 1] = ["intel_vpu"];

struct Npu {
    dir: String,
    device: Device,
}

pub struct LinuxNpuSource {
    fs: Fs,
    npus: Vec<Npu>,
    prev: HashMap<String, CounterRate>,
}

impl LinuxNpuSource {
    pub fn new(fs: Fs) -> Self {
        LinuxNpuSource { fs, npus: Vec::new(), prev: HashMap::new() }
    }
}

impl MetricSource for LinuxNpuSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let mut npus = Vec::new();
        let mut others = Vec::new();
        for name in self.fs.list_sys("class/accel").or_default_logged() {
            if !name.starts_with("accel") {
                continue;
            }
            let dir = format!("class/accel/{name}/device");
            let uevent = self.fs.read_sys_opt(&format!("{dir}/uevent")).unwrap_or_default();
            let get = |k: &str| key_values(&uevent, '=').find(|(key, _)| *key == k).map(|(_, v)| v.to_string());
            let driver = get("DRIVER").unwrap_or_default();
            if !SUPPORTED_DRIVERS.contains(&driver.as_str()) {
                others.push(if driver.is_empty() { "unknown".to_string() } else { driver });
                continue;
            }
            let pdev = get("PCI_SLOT_NAME").unwrap_or_else(|| name.clone());
            let index = npus.len();
            let device = Device {
                id: DeviceId::scoped("npu", &pdev),
                kind: DeviceKind::Npu,
                title: format!("NPU {index}"),
                subtitle: "Neural processing unit".to_string(),
                sort_key: (DeviceKind::Npu.order(), false, index as u32),
                info: vec![InfoField::new("Driver", driver)],
                series: vec![
                    SeriesDesc::new("util", "Utilization", Unit::Percent, Scale::Fixed(0.0, 100.0)),
                    SeriesDesc::new("mem", "Memory", Unit::Bytes, Scale::Auto),
                    SeriesDesc::new("freq", "Frequency", Unit::Mhz, Scale::Auto),
                ],
            };
            npus.push(Npu { dir, device });
        }
        if npus.is_empty() {
            let reason = if others.is_empty() {
                "No neural processing units were found".to_string()
            } else {
                format!("No usage data is available for the {} driver", others.join(", "))
            };
            return probe::unsupported(&reason);
        }
        let devices = npus.iter().map(|n| n.device.clone()).collect();
        self.npus = npus;
        Probe::Available(devices)
    }

    fn sample(&mut self, now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        for npu in &self.npus {
            let busy = self.fs.sys_u64(&format!("{}/npu_busy_time_us", npu.dir));
            // Busy time accrues in microseconds per second of wall time. A device whose counter
            // could not be read keeps its previous reading so the next rate spans the whole gap.
            let util = match busy {
                Some(cur) => {
                    let rate = self.prev.entry(npu.dir.clone()).or_default().update(cur, now);
                    rate.map_or(0.0, |us_per_sec| (us_per_sec / BUSY_US_PER_PERCENT).clamp(0.0, 100.0) as f32)
                }
                None => f32::NAN,
            };
            let mem = self.fs.sys_u64(&format!("{}/npu_memory_utilization", npu.dir)).map_or(f32::NAN, |v| v as f32);
            let freq = self.fs.sys_u64(&format!("{}/npu_current_frequency_mhz", npu.dir)).map_or(f32::NAN, |v| v as f32);
            out.push(&npu.device.id, vec![util, mem, freq]);
        }
        Ok(())
    }
}

impl NpuSource for LinuxNpuSource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;
    use std::time::Duration;

    fn write(dir: &tempfile::TempDir, rel: &str, text: &str) {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn utilization_from_busy_time() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir, "sys/class/accel/accel0/device/uevent", "DRIVER=intel_vpu\nPCI_SLOT_NAME=0000:00:0b.0\n");
        write(&dir, "sys/class/accel/accel0/device/npu_busy_time_us", "1000000\n");
        write(&dir, "sys/class/accel/accel0/device/npu_current_frequency_mhz", "1100\n");
        let mut src = LinuxNpuSource::new(Fs::fixture(dir.path()));
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no npu") };
        assert_eq!(devs[0].id.as_str(), "npu:0000:00:0b.0");
        let t0 = Instant::now();
        let mut out = SampleSink::new(0.0);
        src.sample(t0, &Demand::default(), &mut out).unwrap();
        assert_eq!(out.rows[0].1[0], 0.0);
        write(&dir, "sys/class/accel/accel0/device/npu_busy_time_us", "1500000\n");
        let mut out = SampleSink::new(1.0);
        src.sample(t0 + Duration::from_secs(2), &Demand::default(), &mut out).unwrap();
        assert!((out.rows[0].1[0] - 25.0).abs() < 1e-3);
        assert!(out.rows[0].1[1].is_nan());
        assert_eq!(out.rows[0].1[2], 1100.0);
    }

    #[test]
    fn other_drivers_and_no_devices_are_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = LinuxNpuSource::new(Fs::fixture(dir.path()));
        assert!(matches!(src.probe(&ctx()), Probe::Unsupported(_)));
        write(&dir, "sys/class/accel/accel0/device/uevent", "DRIVER=amdxdna\n");
        assert!(matches!(src.probe(&ctx()), Probe::Unsupported(r) if r.contains("amdxdna")));
    }
}
