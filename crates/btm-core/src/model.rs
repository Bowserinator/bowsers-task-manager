//! Generic device model: collectors describe devices and series, the UI renders templates.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl DeviceId {
    pub fn new(s: impl Into<String>) -> Self {
        DeviceId(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// An id for the device called `name` within the family `scope`, such as `disk:sda`.
    pub fn scoped(scope: &str, name: &str) -> Self {
        DeviceId(format!("{scope}:{name}"))
    }

    /// The family of a scoped id.
    pub fn scope(&self) -> Option<&str> {
        self.0.split_once(':').map(|(scope, _)| scope)
    }

    /// The device name of a scoped id.
    pub fn name(&self) -> Option<&str> {
        self.0.split_once(':').map(|(_, name)| name)
    }
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SeriesId(pub String);

impl SeriesId {
    pub fn new(s: impl Into<String>) -> Self {
        SeriesId(s.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceKind {
    Cpu,
    Memory,
    Gpu,
    Npu,
    Disk,
    Network,
    Energy,
    Thermal,
}

impl DeviceKind {
    /// Sidebar order: CPU, Memory, GPU, NPU, Disk, Energy, Thermals, Network.
    pub fn order(self) -> u8 {
        match self {
            DeviceKind::Cpu => 0,
            DeviceKind::Memory => 1,
            DeviceKind::Gpu => 2,
            DeviceKind::Npu => 3,
            DeviceKind::Disk => 4,
            DeviceKind::Energy => 5,
            DeviceKind::Thermal => 6,
            DeviceKind::Network => 7,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CoreClass {
    Performance,
    Efficiency,
    Unknown,
}

impl CoreClass {
    /// Badge letter shown on logical-processor tiles; `None` for homogeneous CPUs.
    pub fn badge(self) -> Option<char> {
        match self {
            CoreClass::Performance => Some('P'),
            CoreClass::Efficiency => Some('E'),
            CoreClass::Unknown => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GpuEngine {
    ThreeD,
    Compute,
    Copy,
    VideoDecode,
    VideoEncode,
    VideoEnhance,
}

impl GpuEngine {
    pub fn label(self) -> &'static str {
        match self {
            GpuEngine::ThreeD => "3D",
            GpuEngine::Compute => "Compute",
            GpuEngine::Copy => "Copy",
            GpuEngine::VideoDecode => "Video Decode",
            GpuEngine::VideoEncode => "Video Encode",
            GpuEngine::VideoEnhance => "Video Enhance",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Group {
    Core(CoreClass),
    Engine(GpuEngine),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Unit {
    Percent,
    Bytes,
    BytesPerSec,
    Watts,
    Celsius,
    Rpm,
    Mhz,
    Count,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Scale {
    Fixed(f32, f32),
    /// At least `lo..hi`; the top grows in steps of a quarter of the range when the data exceeds it.
    AtLeast(f32, f32),
    Auto,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeriesDesc {
    pub id: SeriesId,
    pub label: String,
    pub unit: Unit,
    pub group: Option<Group>,
    pub scale: Scale,
}

impl SeriesDesc {
    pub fn new(id: &str, label: &str, unit: Unit, scale: Scale) -> Self {
        SeriesDesc { id: SeriesId::new(id), label: label.into(), unit, group: None, scale }
    }
    pub fn with_group(mut self, g: Group) -> Self {
        self.group = Some(g);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InfoField {
    pub label: String,
    pub value: String,
    /// Heading the field is listed under; ungrouped fields come first.
    #[serde(default)]
    pub group: Option<String>,
}

impl InfoField {
    pub fn new(label: &str, value: impl Into<String>) -> Self {
        InfoField { label: label.into(), value: value.into(), group: None }
    }
    pub fn in_group(mut self, group: &str) -> Self {
        self.group = Some(group.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    /// Stable across runs: `cpu`, `gpu:0000:03:00.0`, `disk:nvme0n1`, `net:enp5s0`.
    pub id: DeviceId,
    pub kind: DeviceKind,
    pub title: String,
    pub subtitle: String,
    /// `(kind order, is_virtual, index)`: virtual NICs sort last within their kind.
    pub sort_key: (u8, bool, u32),
    pub info: Vec<InfoField>,
    pub series: Vec<SeriesDesc>,
}

impl Device {
    pub fn series_index(&self, id: &str) -> Option<usize> {
        self.series.iter().position(|s| s.id.0 == id)
    }
    pub fn is_virtual(&self) -> bool {
        self.sort_key.1
    }
}

/// Sort devices into sidebar order.
pub fn sort_devices(devices: &mut [Device]) {
    devices.sort_by(|a, b| a.sort_key.cmp(&b.sort_key).then_with(|| a.id.cmp(&b.id)));
}

/// One timestamped row of values, aligned with `Device::series`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Seconds since app start.
    pub t: f32,
    pub values: Vec<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, kind: DeviceKind, virt: bool, idx: u32) -> Device {
        Device {
            id: DeviceId::new(id),
            kind,
            title: id.into(),
            subtitle: String::new(),
            sort_key: (kind.order(), virt, idx),
            info: vec![],
            series: vec![],
        }
    }

    #[test]
    fn virtual_nics_sort_last_within_kind() {
        let mut v = vec![
            dev("net:docker0", DeviceKind::Network, true, 0),
            dev("disk:a", DeviceKind::Disk, false, 0),
            dev("net:enp5s0", DeviceKind::Network, false, 1),
            dev("cpu", DeviceKind::Cpu, false, 0),
            dev("net:wlan0", DeviceKind::Network, false, 0),
        ];
        sort_devices(&mut v);
        let ids: Vec<_> = v.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["cpu", "disk:a", "net:wlan0", "net:enp5s0", "net:docker0"]);
    }

    #[test]
    fn badges() {
        assert_eq!(CoreClass::Performance.badge(), Some('P'));
        assert_eq!(CoreClass::Efficiency.badge(), Some('E'));
        assert_eq!(CoreClass::Unknown.badge(), None);
    }
}
