//! Addressing, link and Wi-Fi details of the selected network adapter.
use crate::fs::Fs;
use btm_core::error::PrivilegeState;
use btm_core::extras::{DeviceExtras, DeviceExtrasProvider};
use btm_core::model::{Device, DeviceKind, InfoField};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

const ADDRESSING: &str = "Addressing";
const LINK: &str = "Link";
const WIFI: &str = "Wi-Fi";

struct V6 {
    addr: Ipv6Addr,
    prefix: u8,
    temporary: bool,
    deprecated: bool,
    tentative: bool,
}

#[derive(Default)]
struct WifiFacts {
    ssid: Option<String>,
    bssid: Option<String>,
    freq_mhz: Option<u32>,
    signal_dbm: Option<i32>,
    tx_mbps: Option<f32>,
    rx_mbps: Option<f32>,
}

#[derive(Default)]
struct NetFacts {
    mac: Option<String>,
    mtu: Option<u32>,
    oper_state: Option<&'static str>,
    default_route: bool,
    ipv4: Vec<(Ipv4Addr, u8)>,
    ipv6: Vec<V6>,
    gateway: Vec<IpAddr>,
    gateway_mac: Option<String>,
    dns: Vec<IpAddr>,
    auto_negotiate: Option<bool>,
    duplex: Option<String>,
    carrier_changes: Option<u64>,
    wifi: Option<WifiFacts>,
}

fn netmask(prefix: u8) -> Ipv4Addr {
    let bits = if prefix == 0 { 0 } else { u32::MAX << (32 - u32::from(prefix.min(32))) };
    Ipv4Addr::from(bits)
}

fn v6_scope(a: &Ipv6Addr) -> &'static str {
    let first = a.segments()[0];
    if a.is_loopback() {
        "host"
    } else if first & 0xffc0 == 0xfe80 {
        "link-local"
    } else if first & 0xfe00 == 0xfc00 {
        "unique local"
    } else {
        "global"
    }
}

fn v6_text(a: &V6) -> String {
    let mut notes = vec![v6_scope(&a.addr)];
    if a.temporary {
        notes.push("temporary");
    }
    if a.deprecated {
        notes.push("deprecated");
    }
    if a.tentative {
        notes.push("tentative");
    }
    format!("{}/{} ({})", a.addr, a.prefix, notes.join(", "))
}

/// Band and channel number for a centre frequency.
fn band_and_channel(mhz: u32) -> Option<(&'static str, u32)> {
    match mhz {
        2412..=2472 => Some(("2.4 GHz", (mhz - 2407) / 5)),
        2484 => Some(("2.4 GHz", 14)),
        5150..=5895 => Some(("5 GHz", (mhz - 5000) / 5)),
        5955..=7115 => Some(("6 GHz", (mhz - 5950) / 5)),
        _ => None,
    }
}

/// Signal quality in percent from a level in dBm.
fn quality_percent(dbm: i32) -> u32 {
    (2 * (dbm + 100)).clamp(0, 100) as u32
}

fn mbps(v: f32) -> String {
    if v >= 1000.0 {
        format!("{:.1} Gbps", v / 1000.0)
    } else {
        format!("{v:.0} Mbps")
    }
}

fn join<T: ToString>(items: impl IntoIterator<Item = T>) -> String {
    items.into_iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
}

fn build(f: &NetFacts) -> DeviceExtras {
    let mut out = Vec::new();
    let mut add = |group: &str, label: &str, value: String| out.push(InfoField::new(label, value).in_group(group));
    if let Some(m) = &f.mac {
        add(ADDRESSING, "MAC address", m.clone());
    }
    if let Some(m) = f.mtu {
        add(ADDRESSING, "MTU", format!("{m} bytes"));
    }
    if !f.ipv4.is_empty() {
        add(ADDRESSING, "IPv4 address", join(f.ipv4.iter().map(|(a, p)| format!("{a}/{p}"))));
        add(ADDRESSING, "Subnet mask", join(f.ipv4.iter().map(|(_, p)| netmask(*p))));
    }
    if !f.ipv6.is_empty() {
        add(ADDRESSING, "IPv6 address", f.ipv6.iter().map(v6_text).collect::<Vec<_>>().join("\n"));
    }
    if !f.gateway.is_empty() {
        add(ADDRESSING, "Default gateway", join(&f.gateway));
    }
    if let Some(m) = &f.gateway_mac {
        add(ADDRESSING, "Gateway MAC", m.clone());
    }
    if !f.dns.is_empty() {
        add(ADDRESSING, "DNS servers", join(&f.dns));
    }
    if f.default_route {
        add(ADDRESSING, "Default route", "Yes".into());
    }
    if let Some(s) = f.oper_state {
        add(LINK, "Operational state", s.to_string());
    }
    if let Some(d) = &f.duplex {
        add(LINK, "Duplex", d.clone());
    }
    if let Some(a) = f.auto_negotiate {
        add(LINK, "Auto-negotiation", if a { "On" } else { "Off" }.into());
    }
    if let Some(c) = f.carrier_changes {
        add(LINK, "Carrier changes", c.to_string());
    }
    if let Some(w) = &f.wifi {
        if let Some(s) = &w.ssid {
            add(WIFI, "SSID", s.clone());
        }
        if let Some(b) = &w.bssid {
            add(WIFI, "BSSID", b.clone());
        }
        if let Some(freq) = w.freq_mhz {
            let text = match band_and_channel(freq) {
                Some((band, ch)) => format!("{band}, channel {ch} ({freq} MHz)"),
                None => format!("{freq} MHz"),
            };
            add(WIFI, "Band and channel", text);
        }
        if let Some(d) = w.signal_dbm {
            add(WIFI, "Signal strength", format!("{d} dBm ({}%)", quality_percent(d)));
        }
        if let Some(t) = w.tx_mbps {
            add(WIFI, "Transmit rate", mbps(t));
        }
        if let Some(r) = w.rx_mbps {
            add(WIFI, "Receive rate", mbps(r));
        }
    }
    DeviceExtras { fields: out, ..Default::default() }
}

fn mac_text(m: &netdev::MacAddr) -> Option<String> {
    let t = m.to_string();
    (t != "00:00:00:00:00:00").then_some(t)
}

fn bytes_mac(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(":")
}

fn read_wifi(name: &str) -> Option<WifiFacts> {
    let mut sock = neli_wifi::Socket::connect().ok()?;
    let ifaces = sock.get_interfaces_info().ok()?;
    let me = ifaces.into_iter().find(|i| i.name.as_deref() == Some(name.as_bytes()))?;
    let mut w = WifiFacts {
        ssid: me.ssid.as_deref().map(|s| String::from_utf8_lossy(s).into_owned()),
        freq_mhz: me.frequency,
        ..Default::default()
    };
    if let Some(index) = me.index {
        if let Some(st) = sock.get_station_info(index).ok().and_then(|v| v.into_iter().next()) {
            w.bssid = st.bssid.as_deref().map(bytes_mac);
            w.signal_dbm = st.signal.map(i32::from);
            // nl80211 reports rates in units of 100 kbit/s.
            w.tx_mbps = st.tx_bitrate.map(|r| r as f32 / 10.0);
            w.rx_mbps = st.rx_bitrate.map(|r| r as f32 / 10.0);
        }
    }
    Some(w)
}

fn collect(fs: &Fs, name: &str) -> Option<NetFacts> {
    let iface = netdev::get_interfaces().into_iter().find(|i| i.name == name)?;
    let mut f = NetFacts {
        mac: iface.mac_addr.as_ref().and_then(mac_text),
        mtu: iface.mtu,
        oper_state: Some(iface.oper_state.as_str()),
        default_route: iface.default,
        ipv4: iface.ipv4.iter().map(|n| (n.addr(), n.prefix_len())).collect(),
        auto_negotiate: iface.auto_negotiate,
        dns: iface.dns_servers.clone(),
        ..Default::default()
    };
    for (n, net) in iface.ipv6.iter().enumerate() {
        let flags = iface.ipv6_addr_flags.get(n).copied().unwrap_or_default();
        f.ipv6.push(V6 { addr: net.addr(), prefix: net.prefix_len(), temporary: flags.temporary, deprecated: flags.deprecated, tentative: flags.tentative });
    }
    if let Some(g) = &iface.gateway {
        f.gateway = g.ipv4.iter().map(|a| IpAddr::V4(*a)).chain(g.ipv6.iter().map(|a| IpAddr::V6(*a))).collect();
        f.gateway_mac = mac_text(&g.mac_addr);
    }
    f.duplex = fs.read_sys_opt(&format!("class/net/{name}/duplex")).filter(|d| d == "full" || d == "half").map(|d| {
        let mut c = d.chars();
        c.next().map(|h| h.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
    });
    f.carrier_changes = fs.sys_u64(&format!("class/net/{name}/carrier_changes"));
    if fs.sys_exists(&format!("class/net/{name}/wireless")) || fs.sys_exists(&format!("class/net/{name}/phy80211")) {
        f.wifi = read_wifi(name);
    }
    Some(f)
}

pub struct NetworkExtras {
    fs: Fs,
}

impl NetworkExtras {
    pub fn new(fs: Fs) -> Self {
        NetworkExtras { fs }
    }
}

impl DeviceExtrasProvider for NetworkExtras {
    fn handles(&self, device: &Device) -> bool {
        device.kind == DeviceKind::Network
    }

    fn ttl(&self, _device: &Device) -> Duration {
        Duration::from_secs(5)
    }

    fn read(&mut self, device: &Device, _privilege: PrivilegeState) -> DeviceExtras {
        let name = device.id.name().unwrap_or(device.id.as_str());
        match collect(&self.fs, name) {
            Some(f) => build(&f),
            None => DeviceExtras::notice("This adapter could not be read"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(e: &DeviceExtras, label: &str) -> Option<String> {
        e.fields.iter().find(|f| f.label == label).map(|f| f.value.clone())
    }

    #[test]
    fn masks_bands_and_quality() {
        assert_eq!(netmask(24), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(netmask(0), Ipv4Addr::UNSPECIFIED);
        assert_eq!(netmask(32), Ipv4Addr::BROADCAST);
        assert_eq!(band_and_channel(2437), Some(("2.4 GHz", 6)));
        assert_eq!(band_and_channel(5180), Some(("5 GHz", 36)));
        assert_eq!(band_and_channel(5975), Some(("6 GHz", 5)));
        assert_eq!(band_and_channel(900), None);
        assert_eq!(quality_percent(-50), 100);
        assert_eq!(quality_percent(-70), 60);
        assert_eq!(quality_percent(-120), 0);
    }

    #[test]
    fn addressing_is_grouped() {
        let f = NetFacts {
            mac: Some("aa:bb:cc:00:11:22".into()),
            mtu: Some(1500),
            ipv4: vec![(Ipv4Addr::new(192, 168, 1, 5), 24)],
            ipv6: vec![
                V6 { addr: "fe80::1".parse().unwrap(), prefix: 64, temporary: false, deprecated: false, tentative: false },
                V6 { addr: "2001:db8::2".parse().unwrap(), prefix: 64, temporary: true, deprecated: false, tentative: false },
            ],
            gateway: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))],
            dns: vec![IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))],
            duplex: Some("Full".into()),
            ..Default::default()
        };
        let e = build(&f);
        assert_eq!(value(&e, "IPv4 address").as_deref(), Some("192.168.1.5/24"));
        assert_eq!(value(&e, "Subnet mask").as_deref(), Some("255.255.255.0"));
        assert_eq!(value(&e, "IPv6 address").unwrap(), "fe80::1/64 (link-local)\n2001:db8::2/64 (global, temporary)");
        assert_eq!(value(&e, "Default gateway").as_deref(), Some("192.168.1.1"));
        assert!(e.fields.iter().all(|f| f.group.is_some()));
        assert_eq!(e.fields.iter().find(|f| f.label == "Duplex").unwrap().group.as_deref(), Some("Link"));
        assert!(value(&e, "SSID").is_none());
    }

    #[test]
    fn wifi_fields() {
        let f = NetFacts {
            wifi: Some(WifiFacts {
                ssid: Some("Home".into()),
                bssid: Some("00:11:22:33:44:55".into()),
                freq_mhz: Some(5180),
                signal_dbm: Some(-60),
                tx_mbps: Some(866.7),
                rx_mbps: Some(1201.0),
            }),
            ..Default::default()
        };
        let e = build(&f);
        assert_eq!(value(&e, "Band and channel").as_deref(), Some("5 GHz, channel 36 (5180 MHz)"));
        assert_eq!(value(&e, "Signal strength").as_deref(), Some("-60 dBm (80%)"));
        assert_eq!(value(&e, "Transmit rate").as_deref(), Some("867 Mbps"));
        assert_eq!(value(&e, "Receive rate").as_deref(), Some("1.2 Gbps"));
    }

    #[test]
    fn mac_bytes_are_formatted() {
        assert_eq!(bytes_mac(&[0, 1, 0xab, 0xff, 2, 3]), "00:01:ab:ff:02:03");
    }

    #[test]
    fn live_adapters_can_be_read() {
        let fs = Fs::system();
        if let Some(i) = netdev::get_interfaces().into_iter().find(|i| i.is_loopback()) {
            assert!(collect(&fs, &i.name).is_some());
        }
    }
}
