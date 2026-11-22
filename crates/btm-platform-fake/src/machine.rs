//! The synthetic machine's static description: devices and series.
use btm_core::model::*;

pub const LOGICAL_CPUS: usize = 24;
pub const TOTAL_MEM: u64 = 32 * 1024 * 1024 * 1024;

pub struct Machine {
    pub cpu: Vec<Device>,
    pub memory: Vec<Device>,
    pub gpus: Vec<Device>,
    pub npus: Vec<Device>,
    pub disks: Vec<Device>,
    pub networks: Vec<Device>,
    pub energy: Vec<Device>,
    pub thermals: Vec<Device>,
}

impl Machine {
    pub fn all_devices(&self) -> Vec<Device> {
        let mut v = Vec::new();
        for list in [&self.cpu, &self.memory, &self.gpus, &self.npus, &self.disks, &self.networks, &self.energy, &self.thermals] {
            v.extend(list.iter().cloned());
        }
        sort_devices(&mut v);
        v
    }
}

fn dev(id: &str, kind: DeviceKind, title: &str, subtitle: &str, virt: bool, idx: u32, info: Vec<InfoField>, series: Vec<SeriesDesc>) -> Device {
    Device {
        id: DeviceId::new(id),
        kind,
        title: title.into(),
        subtitle: subtitle.into(),
        sort_key: (kind.order(), virt, idx),
        info,
        series,
    }
}

fn pct(id: &str, label: &str) -> SeriesDesc {
    SeriesDesc::new(id, label, Unit::Percent, Scale::Fixed(0.0, 100.0))
}

/// Performance threads of a hybrid CPU with `cpus` logical processors (two thirds, the rest are efficiency cores).
fn performance_threads(cpus: usize) -> usize {
    cpus - cpus / 3
}

/// The default synthetic machine.
pub fn build() -> Machine {
    build_with(LOGICAL_CPUS)
}

/// A synthetic machine whose CPU has `cpus` logical processors.
pub fn build_with(cpus: usize) -> Machine {
    let p_threads = performance_threads(cpus);
    // CPU
    let mut cpu_series = vec![
        pct("util", "Utilization"),
        pct("kernel", "Kernel time"),
        SeriesDesc::new("freq", "Speed", Unit::Mhz, Scale::Auto),
    ];
    for i in 0..cpus {
        let class = if i < p_threads { CoreClass::Performance } else { CoreClass::Efficiency };
        cpu_series.push(pct(&format!("util.cpu{i}"), &format!("CPU {i}")).with_group(Group::Core(class)));
    }
    let cpu = dev(
        "cpu",
        DeviceKind::Cpu,
        "CPU",
        &format!("Fake Hybrid {cpus}-thread Processor"),
        false,
        0,
        vec![
            InfoField::new("Base speed", "2.40 GHz"),
            InfoField::new("Sockets", "1"),
            InfoField::new("Cores", (p_threads / 2 + (cpus - p_threads)).to_string()),
            InfoField::new("Logical processors", cpus.to_string()),
            InfoField::new("Virtualization", "Enabled"),
            InfoField::new("L1 cache", "1.4 MB"),
            InfoField::new("L2 cache", "32.0 MB"),
            InfoField::new("L3 cache", "36.0 MB"),
        ],
        cpu_series,
    );

    let memory = dev(
        "memory",
        DeviceKind::Memory,
        "Memory",
        "32.0 GB",
        false,
        0,
        vec![
            InfoField::new("Speed", "\u{2014}"),
            InfoField::new("Slots used", "\u{2014}"),
            InfoField::new("Form factor", "\u{2014}"),
        ],
        vec![
            SeriesDesc::new("in_use", "In use", Unit::Bytes, Scale::Fixed(0.0, TOTAL_MEM as f32)),
            SeriesDesc::new("modified", "Modified", Unit::Bytes, Scale::Auto),
            SeriesDesc::new("cached", "Standby (cache)", Unit::Bytes, Scale::Auto),
            SeriesDesc::new("free", "Free", Unit::Bytes, Scale::Auto),
            SeriesDesc::new("swap_used", "Swap in use", Unit::Bytes, Scale::Auto),
        ],
    );

    let gpu = |idx: u32, id: &str, title: &str, model: &str, vram: Option<u64>, engines: &[(&str, &str, GpuEngine)]| {
        let mut series: Vec<SeriesDesc> = engines
            .iter()
            .map(|(sid, label, e)| pct(sid, label).with_group(Group::Engine(*e)))
            .collect();
        let dedicated_scale = vram.map_or(Scale::Auto, |total| Scale::Fixed(0.0, total as f32));
        series.push(SeriesDesc::new("mem.dedicated", "Dedicated memory", Unit::Bytes, dedicated_scale));
        series.push(SeriesDesc::new("mem.shared", "Shared memory", Unit::Bytes, Scale::Auto));
        series.push(SeriesDesc::new("temp", "Temperature", Unit::Celsius, Scale::Auto));
        series.push(SeriesDesc::new("power", "Power", Unit::Watts, Scale::Auto));
        dev(id, DeviceKind::Gpu, title, model, false, idx, vec![InfoField::new("Driver", "fake 1.0")], series)
    };
    let gpus = vec![
        gpu(0, "gpu:0000:00:02.0", "GPU 0", "Fake Integrated Graphics", None, &[
            ("engine.3d", "3D", GpuEngine::ThreeD),
            ("engine.copy", "Copy", GpuEngine::Copy),
            ("engine.video_decode", "Video Decode", GpuEngine::VideoDecode),
        ]),
        gpu(1, "gpu:0000:03:00.0", "GPU 1", "Fake Discrete Graphics 12 GB", Some(12 * 1024 * 1024 * 1024), &[
            ("engine.3d", "3D", GpuEngine::ThreeD),
            ("engine.copy", "Copy", GpuEngine::Copy),
            ("engine.video_decode", "Video Decode", GpuEngine::VideoDecode),
            ("engine.video_encode", "Video Encode", GpuEngine::VideoEncode),
        ]),
    ];

    let npus = vec![dev(
        "npu:0000:00:0b.0",
        DeviceKind::Npu,
        "NPU 0",
        "Fake Neural Processing Unit",
        false,
        0,
        vec![InfoField::new("Driver", "fake_vpu")],
        vec![
            pct("util", "Utilization"),
            SeriesDesc::new("mem", "Memory", Unit::Bytes, Scale::Auto),
            SeriesDesc::new("freq", "Frequency", Unit::Mhz, Scale::Auto),
        ],
    )];

    let disk = |idx: u32, id: &str, title: &str, model: &str, kind: &str| {
        dev(
            id,
            DeviceKind::Disk,
            title,
            model,
            false,
            idx,
            vec![InfoField::new("Type", kind), InfoField::new("System disk", if idx == 0 { "Yes" } else { "No" })],
            vec![
                pct("active", "Active time"),
                SeriesDesc::new("read", "Read speed", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("write", "Write speed", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("response", "Average response time", Unit::Count, Scale::Auto),
            ],
        )
    };
    let disks = vec![
        disk(0, "disk:nvme0n1", "Disk 0 (nvme0n1)", "Fake NVMe 1 TB", "NVMe"),
        disk(1, "disk:sda", "Disk 1 (sda)", "Fake SATA SSD 500 GB", "SSD"),
        disk(2, "disk:sdb", "Disk 2 (sdb)", "Fake HDD 4 TB", "HDD"),
    ];

    let nic = |idx: u32, id: &str, title: &str, kind: &str, virt: bool| {
        dev(
            id,
            DeviceKind::Network,
            title,
            kind,
            virt,
            idx,
            vec![InfoField::new("Connection type", kind)],
            vec![
                SeriesDesc::new("send", "Send", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("recv", "Receive", Unit::BytesPerSec, Scale::Auto),
            ],
        )
    };
    let networks = vec![
        nic(0, "net:enp5s0", "Ethernet (enp5s0)", "Ethernet", false),
        nic(1, "net:wlan0", "Wi-Fi (wlan0)", "802.11ax", false),
        nic(0, "net:lo", "lo", "Loopback", true),
        nic(1, "net:docker0", "docker0", "Bridge", true),
        nic(2, "net:veth1a2b3c", "veth1a2b3c", "Virtual Ethernet", true),
    ];

    let energy = vec![dev(
        "energy",
        DeviceKind::Energy,
        "Energy",
        "Battery and package power",
        false,
        0,
        vec![InfoField::new("Source", "RAPL-style (fake)")],
        vec![
            SeriesDesc::new("power.pkg", "Package", Unit::Watts, Scale::Auto),
            SeriesDesc::new("power.cores", "Cores", Unit::Watts, Scale::Auto),
            SeriesDesc::new("power.gpu", "GPU", Unit::Watts, Scale::Auto),
            pct("battery.percent", "Battery"),
            SeriesDesc::new("battery.rate", "Battery rate", Unit::Watts, Scale::Auto),
        ],
    )];

    let thermals = vec![dev(
        "thermal",
        DeviceKind::Thermal,
        "Thermals",
        "Sensors and fans",
        false,
        0,
        vec![],
        vec![
            SeriesDesc::new("temp.coretemp.package", "CPU package", Unit::Celsius, Scale::Auto),
            SeriesDesc::new("temp.nvme.composite", "NVMe", Unit::Celsius, Scale::Auto),
            SeriesDesc::new("temp.amdgpu.edge", "GPU edge", Unit::Celsius, Scale::Auto),
            SeriesDesc::new("fan.cpu", "CPU fan", Unit::Rpm, Scale::Auto),
            SeriesDesc::new("fan.gpu", "GPU fan", Unit::Rpm, Scale::Auto),
        ],
    )];

    Machine { cpu: vec![cpu], memory: vec![memory], gpus, npus, disks, networks, energy, thermals }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape() {
        let m = build();
        assert_eq!(m.cpu[0].series.iter().filter(|s| s.id.0.starts_with("util.cpu")).count(), LOGICAL_CPUS);
        assert_eq!(m.gpus.len(), 2);
        assert_eq!(m.disks.len(), 3);
        assert_eq!(m.networks.iter().filter(|d| d.is_virtual()).count(), 3);
        let all = m.all_devices();
        assert_eq!(all[0].id.as_str(), "cpu");
        // virtual NICs last among networks
        let nets: Vec<_> = all.iter().filter(|d| d.kind == DeviceKind::Network).collect();
        assert!(!nets[0].is_virtual() && !nets[1].is_virtual() && nets[2].is_virtual());
        let ids: std::collections::HashSet<_> = all.iter().map(|d| d.id.clone()).collect();
        assert_eq!(ids.len(), all.len());
    }

    #[test]
    fn cpu_count_is_configurable() {
        for n in [1, 4, 7, 64] {
            let m = build_with(n);
            assert_eq!(m.cpu[0].series.iter().filter(|s| s.id.0.starts_with("util.cpu")).count(), n);
        }
    }

    #[test]
    fn hybrid_groups() {
        let m = build();
        let p = m.cpu[0].series.iter().filter(|s| s.group == Some(Group::Core(CoreClass::Performance))).count();
        let e = m.cpu[0].series.iter().filter(|s| s.group == Some(Group::Core(CoreClass::Efficiency))).count();
        assert_eq!((p, e), (16, 8));
    }
}
