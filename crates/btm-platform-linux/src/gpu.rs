//! Graphics devices found through DRM, with vendor sysfs data where it exists.
use crate::error::OrDefaultLogged;
use crate::drm::{engine_series_id, DrmTracker};
use crate::fs::Fs;
use crate::nvml::Nvml;
use crate::parse::key_values;
use crate::probe;
use btm_core::demand::{Demand, Tab};
use btm_core::model::{Device, DeviceId, DeviceKind, GpuEngine, Group, InfoField, Scale, SeriesDesc, Unit};
use btm_core::traits::{GpuSource, MetricSource, Probe, ProbeCtx, Result, SampleSink};
use btm_core::units::format_bytes;
use std::time::Instant;

/// A graphics card as the kernel lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub name: String,
    pub pdev: String,
    pub driver: String,
    pub vendor: String,
}

fn vendor_name(id: &str) -> String {
    match id.trim_start_matches("0x").to_ascii_lowercase().as_str() {
        "1002" => "AMD".to_string(),
        "8086" => "Intel".to_string(),
        "10de" => "NVIDIA".to_string(),
        "5143" => "Qualcomm".to_string(),
        _ => "Unknown vendor".to_string(),
    }
}

/// Graphics cards in PCI address order.
pub fn discover_cards(fs: &Fs) -> Vec<Card> {
    let mut cards = Vec::new();
    for name in fs.list_sys("class/drm").or_default_logged() {
        let is_card = name.strip_prefix("card").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !is_card {
            continue;
        }
        let uevent = fs.read_sys_opt(&format!("class/drm/{name}/device/uevent")).unwrap_or_default();
        let get = |k: &str| key_values(&uevent, '=').find(|(key, _)| *key == k).map(|(_, v)| v.to_string());
        let (Some(driver), Some(pdev)) = (get("DRIVER"), get("PCI_SLOT_NAME").or_else(|| get("OF_FULLNAME"))) else { continue };
        let vendor = fs.read_sys_opt(&format!("class/drm/{name}/device/vendor")).map(|v| vendor_name(&v)).unwrap_or_else(|| "Unknown vendor".into());
        cards.push(Card { name, pdev, driver, vendor });
    }
    cards.sort_by(|a, b| a.pdev.cmp(&b.pdev));
    cards
}

/// Position of each card's PCI address in the GPU list, as used for titles and process labels.
pub fn gpu_indices(fs: &Fs) -> Vec<String> {
    discover_cards(fs).into_iter().map(|c| c.pdev).collect()
}

fn engines_for(driver: &str) -> Vec<GpuEngine> {
    match driver {
        "amdgpu" => vec![GpuEngine::ThreeD, GpuEngine::Copy, GpuEngine::VideoDecode, GpuEngine::VideoEncode],
        "i915" => vec![GpuEngine::ThreeD, GpuEngine::Copy, GpuEngine::VideoDecode, GpuEngine::VideoEnhance],
        "nvidia" => vec![GpuEngine::ThreeD, GpuEngine::VideoDecode, GpuEngine::VideoEncode],
        "xe" => vec![GpuEngine::ThreeD, GpuEngine::Compute, GpuEngine::Copy, GpuEngine::VideoDecode, GpuEngine::VideoEnhance],
        _ => vec![GpuEngine::ThreeD],
    }
}

/// Whether the card has memory of its own rather than sharing the processor's; `None` when that cannot be told.
fn is_discrete(fs: &Fs, card: &Card, dev: &str) -> Option<bool> {
    match card.vendor.as_str() {
        "NVIDIA" => Some(true),

        "AMD" => fs.read_sys_opt(&format!("{dev}/mem_info_vram_vendor")).map(|vendor| vendor != "unknown"),
        _ => None,
    }
}

fn hwmon_dir(fs: &Fs, card: &Card) -> Option<String> {
    let base = format!("class/drm/{}/device/hwmon", card.name);
    fs.list_sys(&base).or_default_logged().into_iter().find(|h| h.starts_with("hwmon")).map(|h| format!("{base}/{h}"))
}

struct Gpu {
    card: Card,
    engines: Vec<GpuEngine>,
    device: Device,
    nvml_device: Option<usize>,
    busy: String,
    vram: String,
    gtt: String,
    hwmon: Option<[String; 3]>,
}

pub struct LinuxGpuSource {
    fs: Fs,
    gpus: Vec<Gpu>,
    tracker: DrmTracker,
    nvml: Option<std::sync::Arc<Nvml>>,
}

impl LinuxGpuSource {
    pub fn new(fs: Fs) -> Self {
        let tracker = DrmTracker::new(fs.clone());
        LinuxGpuSource { fs, gpus: Vec::new(), tracker, nvml: None }
    }

    /// Also reads cards the NVML library knows, where it is installed.
    pub fn with_nvml(mut self) -> Self {
        self.nvml = Nvml::shared();
        self
    }

    fn describe(&self, index: usize, card: &Card) -> Gpu {
        let fs = &self.fs;
        let engines = engines_for(&card.driver);
        let mut series: Vec<SeriesDesc> = engines
            .iter()
            .map(|e| SeriesDesc::new(engine_series_id(*e), e.label(), Unit::Percent, Scale::Fixed(0.0, 100.0)).with_group(Group::Engine(*e)))
            .collect();
        let dev = format!("class/drm/{}/device", card.name);
        let nv = self.nvml.as_ref().and_then(|n| n.device(&card.pdev).map(|d| (n, d)));
        let vram_total = fs.sys_u64(&format!("{dev}/mem_info_vram_total")).or_else(|| nv.and_then(|(n, d)| n.total_memory(d)));
        let dedicated_scale = match vram_total {
            Some(total) if total > 0 => Scale::Fixed(0.0, total as f32),
            _ => Scale::Auto,
        };
        series.push(SeriesDesc::new("mem.dedicated", "Dedicated memory", Unit::Bytes, dedicated_scale));
        series.push(SeriesDesc::new("mem.shared", "Shared memory", Unit::Bytes, Scale::Auto));
        series.push(SeriesDesc::new("temp", "Temperature", Unit::Celsius, Scale::Auto));
        series.push(SeriesDesc::new("power", "Power", Unit::Watts, Scale::Auto));

        let model = fs.read_sys_opt(&format!("{dev}/product_name")).filter(|s| !s.is_empty()).or_else(|| nv.and_then(|(n, d)| n.model(d)));
        let mut info = vec![InfoField::new("Driver", card.driver.as_str()), InfoField::new("Vendor", card.vendor.as_str())];
        if let Some(discrete) = is_discrete(fs, card, &dev) {
            info.push(InfoField::new("Type", if discrete { "Discrete" } else { "Integrated" }));
        }
        if let Some(total) = vram_total {
            info.push(InfoField::new("Dedicated memory", format_bytes(total)));
        }
        if let Some(total) = fs.sys_u64(&format!("{dev}/mem_info_gtt_total")) {
            info.push(InfoField::new("Shared memory", format_bytes(total)));
        }
        let device = Device {
            id: DeviceId::scoped("gpu", &card.pdev),
            kind: DeviceKind::Gpu,
            title: format!("GPU {index}"),
            subtitle: model.unwrap_or_else(|| format!("{} graphics", card.vendor)),
            sort_key: (DeviceKind::Gpu.order(), false, index as u32),
            info,
            series,
        };
        Gpu {
            card: card.clone(), engines, device, nvml_device: nv.map(|(_, d)| d),
            busy: format!("{dev}/gpu_busy_percent"),
            vram: format!("{dev}/mem_info_vram_used"),
            gtt: format!("{dev}/mem_info_gtt_used"),
            hwmon: hwmon_dir(fs, card).map(|h| ["temp1_input", "power1_average", "power1_input"].map(|f| format!("{h}/{f}"))),
        }
    }

    fn sysfs_values(&self, gpu: &Gpu) -> (Option<f32>, f32, f32, f32, f32) {
        let fs = &self.fs;
        let busy = fs.sys_u64(&gpu.busy).map(|v| v as f32);
        let mem = |path: &str| fs.sys_u64(path).map(|v| v as f32).unwrap_or(f32::NAN);
        let (vram, gtt) = (mem(&gpu.vram), mem(&gpu.gtt));
        let (mut temp, mut power) = (f32::NAN, f32::NAN);
        if let Some([temp_path, average, input]) = &gpu.hwmon {
            if let Some(mc) = fs.sys_i64(temp_path) {
                temp = mc as f32 / 1000.0;
            }
            let uw = fs.sys_u64(average).or_else(|| fs.sys_u64(input));
            if let Some(uw) = uw {
                power = uw as f32 / 1e6;
            }
        }
        (busy, vram, gtt, temp, power)
    }
}

impl MetricSource for LinuxGpuSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let cards = discover_cards(&self.fs);
        if cards.is_empty() {
            return probe::unsupported("No graphics devices were found");
        }
        self.gpus = cards.iter().enumerate().map(|(i, c)| self.describe(i, c)).collect();
        probe::from_devices(self.gpus.iter().map(|g| g.device.clone()).collect(), "No supported graphics devices were found")
    }

    fn sample(&mut self, now: Instant, demand: &Demand, out: &mut SampleSink) -> Result<()> {
        let scan = demand.window_visible && demand.tab == Tab::Performance;
        let usage = if scan { Some(self.tracker.tick(now)) } else { None };
        for gpu in &self.gpus {
            let (busy, vram, gtt, temp, power) = self.sysfs_values(gpu);
            let nv = self.nvml.as_ref().zip(gpu.nvml_device).map(|(n, d)| n.read(d));
            let or_nvml = |own: f32, theirs: fn(&crate::nvml::Reading) -> f32| if own.is_nan() { nv.as_ref().map_or(f32::NAN, theirs) } else { own };
            let (vram, temp, power) = (or_nvml(vram, |r| r.vram_used), or_nvml(temp, |r| r.temp), or_nvml(power, |r| r.power));
            let found = usage.as_ref().and_then(|u| u.per_gpu.get(&gpu.card.pdev));
            let mut values = Vec::with_capacity(gpu.device.series.len());
            for e in &gpu.engines {
                let from_sysfs = if *e == GpuEngine::ThreeD { busy } else { None };
                let from_clients = found.and_then(|u| u.engines.get(e).copied());
                let from_nvml = nv.as_ref().and_then(|r| r.engine(*e));
                values.push(from_sysfs.or(from_nvml).or(from_clients).unwrap_or(f32::NAN));
            }
            values.push(if vram.is_nan() { found.map_or(f32::NAN, |u| u.dedicated as f32) } else { vram });
            values.push(if gtt.is_nan() { found.map_or(f32::NAN, |u| u.shared as f32) } else { gtt });
            values.push(temp);
            values.push(power);
            out.push(&gpu.device.id, values);
        }
        Ok(())
    }
}

impl GpuSource for LinuxGpuSource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;

    use crate::fs::Machine;

    impl Machine {
        fn with_gpu() -> Self {
            let m = Machine::new();
            m.card("card0", "amdgpu", "0000:03:00.0", "0x1002");
            m.card("card1", "i915", "0000:00:02.0", "0x8086");
            m.card("card2", "nvidia", "0000:09:00.0", "0x10de");
            m.write("sys/class/drm/card0/device/gpu_busy_percent", "37\n");
            m.write("sys/class/drm/card0/device/mem_info_vram_used", "1048576\n");
            m.write("sys/class/drm/card0/device/mem_info_vram_total", "8589934592\n");
            m.write("sys/class/drm/card0/device/hwmon/hwmon4/temp1_input", "61000\n");
            m.write("sys/class/drm/card0/device/hwmon/hwmon4/power1_average", "45000000\n");
            m.write("sys/class/drm/card0-DP-1/device/uevent", "DRIVER=amdgpu\n");
            m
        }
        fn card(&self, name: &str, driver: &str, pdev: &str, vendor: &str) {
            self.write(&format!("sys/class/drm/{name}/device/uevent"), &format!("DRIVER={driver}\nPCI_SLOT_NAME={pdev}\n"));
            self.write(&format!("sys/class/drm/{name}/device/vendor"), &format!("{vendor}\n"));
        }
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn large_vram_alone_does_not_identify_an_amd_discrete_gpu() {
        let m = Machine::with_gpu();
        let fs = m.fs();
        let card = &discover_cards(&fs)[1];
        assert_eq!(is_discrete(&fs, card, "class/drm/card0/device"), None);
    }

    #[test]
    fn cards_are_found_in_pci_order_without_connectors() {
        let m = Machine::with_gpu();
        let cards = discover_cards(&m.fs());
        let names: Vec<&str> = cards.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["card1", "card0", "card2"]);
        assert_eq!(cards[1].vendor, "AMD");
        assert_eq!(gpu_indices(&m.fs()), ["0000:00:02.0", "0000:03:00.0", "0000:09:00.0"]);
    }

    #[test]
    fn cards_are_listed_without_vendor_telemetry() {
        let m = Machine::with_gpu();
        let mut src = LinuxGpuSource::new(m.fs());
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no gpus") };
        let ids: Vec<&str> = devs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["gpu:0000:00:02.0", "gpu:0000:03:00.0", "gpu:0000:09:00.0"]);
        assert_eq!(devs[1].title, "GPU 1");
        assert!(devs[1].info.iter().any(|f| f.label == "Dedicated memory" && f.value == "8.0 GB"));

        let only_nvidia = tempfile::tempdir().unwrap();
        let m2 = Machine { dir: only_nvidia };
        m2.card("card0", "nvidia", "0000:01:00.0", "0x10de");
        let mut src = LinuxGpuSource::new(m2.fs());
        assert!(matches!(src.probe(&ctx()), Probe::Available(devices) if devices.len() == 1));
        let mut out = SampleSink::new(0.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        assert!(out.rows[0].1.iter().all(|v| v.is_nan()));
    }

    #[test]
    fn amd_values_come_from_sysfs() {
        let m = Machine::with_gpu();
        let mut src = LinuxGpuSource::new(m.fs());
        src.probe(&ctx());
        let mut out = SampleSink::new(0.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        let amd = &out.rows.iter().find(|(id, _)| id.as_str() == "gpu:0000:03:00.0").unwrap().1;
        assert_eq!(amd[0], 37.0);
        assert!(amd[1].is_nan());
        let n = amd.len();
        assert_eq!(amd[n - 4], 1048576.0);
        assert!(amd[n - 3].is_nan());
        assert_eq!(amd[n - 2], 61.0);
        assert_eq!(amd[n - 1], 45.0);
        let intel = &out.rows.iter().find(|(id, _)| id.as_str() == "gpu:0000:00:02.0").unwrap().1;
        assert!(intel.iter().all(|v| v.is_nan()));
    }
}
