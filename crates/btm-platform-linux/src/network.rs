//! Network interfaces: throughput, link state and addressing.
use crate::delta::Interval;
use crate::fs::Fs;
use crate::parse::{basename, parse_u64};
use crate::probe;
use btm_core::demand::Demand;
use btm_core::model::{Device, DeviceId, DeviceKind, InfoField, Scale, SeriesDesc, Unit};
use btm_core::traits::{MetricSource, NetworkSource, Probe, ProbeCtx, Result, SampleSink};
use std::collections::HashMap;
use std::time::Instant;

/// Received and transmitted bytes by interface from `/proc/net/dev`.
pub fn parse_net_dev(text: &str) -> HashMap<String, (u64, u64)> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(':') else { continue };
        let f: Vec<u64> = rest.split_ascii_whitespace().map_while(parse_u64).collect();
        if f.len() >= 9 {
            out.insert(name.trim().to_string(), (f[0], f[8]));
        }
    }
    out
}

fn format_link_speed(mbps: u64) -> String {
    if mbps >= 1000 {
        format!("{:.1} Gbps", mbps as f64 / 1000.0)
    } else {
        format!("{mbps} Mbps")
    }
}

/// Whether `name` is a software interface (bridge, tunnel, VPN, container network...) rather than an adapter.
pub(crate) fn is_virtual(fs: &Fs, name: &str) -> bool {
    fs.sys_exists(&format!("devices/virtual/net/{name}"))
        || fs.read_sys_link(&format!("class/net/{name}")).is_some_and(|target| {
            target.parent().is_some_and(|p| p.ends_with("devices/virtual/net"))
        })
}

fn connection_type(fs: &Fs, name: &str, virtual_: bool) -> &'static str {
    if name == "lo" {
        "Loopback"
    } else if fs.sys_exists(&format!("class/net/{name}/wireless")) || fs.sys_exists(&format!("class/net/{name}/phy80211")) {
        "Wi-Fi"
    } else if virtual_ {
        "Virtual"
    } else {
        "Ethernet"
    }
}

struct Iface {
    name: String,
    speed_mbps: Option<u64>,
}

pub struct LinuxNetworkSource {
    fs: Fs,
    ifaces: Vec<Iface>,
    prev: HashMap<String, (u64, u64)>,
    interval: Interval,
}

impl LinuxNetworkSource {
    pub fn new(fs: Fs) -> Self {
        LinuxNetworkSource { fs, ifaces: Vec::new(), prev: HashMap::new(), interval: Interval::default() }
    }

    fn describe(&self, name: &str, index: u32) -> (Device, Option<u64>) {
        let fs = &self.fs;
        let virtual_ = is_virtual(fs, name);
        let kind = connection_type(fs, name, virtual_);
        let up = fs.read_sys_opt(&format!("class/net/{name}/operstate")).is_some_and(|s| s == "up" || s == "unknown");
        let speed = fs.sys_i64(&format!("class/net/{name}/speed")).filter(|s| *s > 0).map(|s| s as u64);
        let driver = fs
            .read_sys_link(&format!("class/net/{name}/device/driver"))
            .map(|p| basename(&p.to_string_lossy()).to_string());

        let mut info = vec![
            InfoField::new("Adapter name", name),
            InfoField::new("Connection type", kind),
            InfoField::new("State", if up { "Connected" } else { "Disconnected" }),
        ];
        if let Some(d) = &driver {
            info.push(InfoField::new("Driver", d.as_str()));
        }
        if let Some(s) = speed {
            info.push(InfoField::new("Link speed", format_link_speed(s)));
        }

        let title = match kind {
            "Ethernet" | "Wi-Fi" => format!("{kind} ({name})"),
            _ => name.to_string(),
        };
        let device = Device {
            id: DeviceId::scoped("net", name),
            kind: DeviceKind::Network,
            title,
            subtitle: driver.unwrap_or_else(|| kind.to_string()),
            sort_key: (DeviceKind::Network.order(), virtual_, index),
            info,
            series: vec![
                SeriesDesc::new("send", "Send", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("recv", "Receive", Unit::BytesPerSec, Scale::Auto),
                SeriesDesc::new("util", "Link utilization", Unit::Percent, Scale::Fixed(0.0, 100.0)),
            ],
        };
        (device, speed)
    }
}

impl MetricSource for LinuxNetworkSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let counters = match self.fs.read_proc("net/dev") {
            Ok(t) => parse_net_dev(&t),
            Err(e) => return probe::from_error("Network statistics", &e),
        };
        let mut names: Vec<String> = counters.keys().cloned().collect();
        names.sort();
        let (mut physical, mut virtual_index) = (0u32, 0u32);
        let mut devices = Vec::new();
        let mut ifaces = Vec::new();
        for name in names {
            let virt = is_virtual(&self.fs, &name);
            let index = if virt { &mut virtual_index } else { &mut physical };
            let (device, speed_mbps) = self.describe(&name, *index);
            *index += 1;
            devices.push(device);
            ifaces.push(Iface { name, speed_mbps });
        }
        self.ifaces = ifaces;
        probe::from_devices(devices, "No network interfaces were found")
    }

    fn sample(&mut self, now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        let counters = parse_net_dev(&self.fs.read_proc("net/dev")?);
        let secs = self.interval.advance(now);
        for iface in &self.ifaces {
            let Some(&(rx, tx)) = counters.get(&iface.name) else { continue };
            let values = match (secs, self.prev.get(&iface.name)) {
                (Some(secs), Some(&(prx, ptx))) => {
                    let recv = rx.saturating_sub(prx) as f64 / secs;
                    let send = tx.saturating_sub(ptx) as f64 / secs;
                    let util = match iface.speed_mbps {
                        Some(mbps) => (recv.max(send) * 8.0 / (mbps as f64 * 1_000_000.0) * 100.0).clamp(0.0, 100.0),
                        None => 0.0,
                    };
                    vec![send as f32, recv as f32, util as f32]
                }
                _ => vec![0.0; 3],
            };
            out.push(&DeviceId::scoped("net", &iface.name), values);
        }
        self.prev = counters;
        Ok(())
    }
}

impl NetworkSource for LinuxNetworkSource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;
    use std::time::Duration;

    const NET_DEV: &str = "Inter-|   Receive                                                |  Transmit\n \
        face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    \
        lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0\n  \
        eth0: {RX} 10 0 0 0 0 0 0 {TX} 10 0 0 0 0 0 0\n wlan0: 5 1 0 0 0 0 0 0 7 1 0 0 0 0 0 0\n";

    fn net_dev(rx: u64, tx: u64) -> String {
        NET_DEV.replace("{RX}", &rx.to_string()).replace("{TX}", &tx.to_string())
    }

    use crate::fs::Machine;

    impl Machine {
        fn with_network() -> Self {
            let m = Machine::new();
            m.write("proc/net/dev", &net_dev(0, 0));
            m.write("proc/net/wireless", "Inter-| sta-|   Quality\n face | tus | link level noise\n wlan0: 0000   35.  -60.  -256\n");
            m.write("sys/class/net/eth0/operstate", "up\n");
            m.write("sys/class/net/eth0/speed", "1000\n");
            m.write("sys/class/net/wlan0/operstate", "up\n");
            m.write("sys/class/net/wlan0/wireless/link", "35\n");
            m.write("sys/class/net/lo/operstate", "unknown\n");
            m.write("sys/devices/virtual/net/lo/operstate", "unknown\n");
            m
        }
        fn network_source(&self) -> LinuxNetworkSource {
            LinuxNetworkSource::new(self.fs())
        }
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn parses_counters() {
        let m = parse_net_dev(&net_dev(10, 20));
        assert_eq!(m["eth0"], (10, 20));
        assert_eq!(m["lo"], (1000, 1000));
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn describes_interfaces_and_orders_virtual_last() {
        let m = Machine::with_network();
        let mut src = m.network_source();
        let Probe::Available(mut devs) = src.probe(&ctx()) else { panic!("no interfaces") };
        btm_core::model::sort_devices(&mut devs);
        let ids: Vec<&str> = devs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["net:eth0", "net:wlan0", "net:lo"]);
        let eth = &devs[0];
        assert_eq!(eth.title, "Ethernet (eth0)");
        let info = |l: &str| eth.info.iter().find(|f| f.label == l).map(|f| f.value.clone());
        assert_eq!(info("Link speed").as_deref(), Some("1.0 Gbps"));
        assert_eq!(info("Connection type").as_deref(), Some("Ethernet"));
        assert_eq!(devs[1].title, "Wi-Fi (wlan0)");
        assert_eq!(devs[2].title, "lo");
    }

    #[test]
    fn throughput_and_utilization() {
        let m = Machine::with_network();
        let mut src = m.network_source();
        assert!(matches!(src.probe(&ctx()), Probe::Available(_)));
        let t0 = Instant::now();
        let mut out = SampleSink::new(0.0);
        src.sample(t0, &Demand::default(), &mut out).unwrap();
        assert!(out.rows.iter().all(|(_, v)| v == &vec![0.0; 3]));

        m.write("proc/net/dev", &net_dev(25_000_000, 1_000_000));
        let mut out = SampleSink::new(1.0);
        src.sample(t0 + Duration::from_secs(2), &Demand::default(), &mut out).unwrap();
        let eth = &out.rows.iter().find(|(id, _)| id.as_str() == "net:eth0").unwrap().1;
        assert_eq!(eth[0], 500_000.0);
        assert_eq!(eth[1], 12_500_000.0);
        assert!((eth[2] - 10.0).abs() < 1e-3, "{eth:?}");
        let wlan = &out.rows.iter().find(|(id, _)| id.as_str() == "net:wlan0").unwrap().1;
        assert_eq!(wlan[2], 0.0);
    }

    #[test]
    fn virtual_interfaces_are_recognised() {
        let m = Machine::with_network();
        let fs = m.fs();
        let class = m.dir.path().join("sys/class/net");
        std::os::unix::fs::symlink("../../devices/virtual/net/foo0", class.join("foo0")).unwrap();
        std::os::unix::fs::symlink("../../devices/pci0000:00/0000:00:1c.0/net/bar0", class.join("bar0")).unwrap();
        assert!(is_virtual(&fs, "foo0"));
        assert!(!is_virtual(&fs, "bar0"));
        assert!(is_virtual(&fs, "lo"));
        assert!(!is_virtual(&fs, "docker0"));
        assert!(!is_virtual(&fs, "enp5s0"));
    }

    #[test]
    fn link_speeds() {
        assert_eq!(format_link_speed(100), "100 Mbps");
        assert_eq!(format_link_speed(2500), "2.5 Gbps");
    }

    #[test]
    fn missing_statistics_are_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = LinuxNetworkSource::new(Fs::fixture(dir.path()));
        assert!(matches!(src.probe(&ctx()), Probe::Unsupported(_)));
    }
}
