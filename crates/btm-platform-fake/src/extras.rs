//! Made-up device details so the details panels can be shown without real hardware.
use btm_core::error::PrivilegeState;
use btm_core::extras::{DeviceExtras, DeviceExtrasProvider, ExtraTable, Verdict};
use btm_core::model::{Device, DeviceKind, InfoField};
use std::time::Duration;

pub struct FakeExtras;

fn grouped(group: &str, rows: &[(&str, &str)]) -> Vec<InfoField> {
    rows.iter().map(|(l, v)| InfoField::new(l, *v).in_group(group)).collect()
}

fn network(device: &Device) -> DeviceExtras {
    let mut fields = grouped(
        "Addressing",
        &[
            ("MAC address", "02:00:5e:10:00:01"),
            ("MTU", "1500 bytes"),
            ("IPv4 address", "192.168.1.20/24"),
            ("Subnet mask", "255.255.255.0"),
            ("IPv6 address", "fe80::1/64 (link-local)\n2001:db8::20/64 (global)"),
            ("Default gateway", "192.168.1.1"),
            ("DNS servers", "192.168.1.1, 1.1.1.1"),
        ],
    );
    fields.extend(grouped("Link", &[("Operational state", "up"), ("Duplex", "Full"), ("Auto-negotiation", "On")]));
    if device.id.as_str().contains("wlan") {
        fields.extend(grouped(
            "Wi-Fi",
            &[("SSID", "Fake Network"), ("BSSID", "00:11:22:33:44:55"), ("Band and channel", "5 GHz, channel 36 (5180 MHz)"), ("Signal strength", "-58 dBm (84%)"), ("Transmit rate", "866 Mbps"), ("Receive rate", "780 Mbps")],
        ));
    }
    DeviceExtras { fields, ..Default::default() }
}

fn disk(device: &Device) -> DeviceExtras {
    if device.id.as_str().ends_with("sdb") {
        return DeviceExtras::notice("Reading drive health needs administrator permission");
    }
    let fields = grouped("Health", &[("SMART status", "Good"), ("Temperature", "36 \u{b0}C"), ("Power-on time", "3120 hours (130 days)"), ("Power cycles", "412"), ("Wear (percentage used)", "4%")]);
    let rows = [("1", "Raw Read Error Rate", "100", "100", "16", "0", "OK"), ("5", "Reallocated Sector Count", "100", "100", "10", "0", "OK"), ("9", "Power On Hours", "97", "97", "0", "3120", "OK")];
    let table = ExtraTable {
        title: "SMART attributes".into(),
        columns: ["ID", "Attribute", "Value", "Worst", "Threshold", "Raw", "Status"].map(String::from).to_vec(),
        rows: rows.iter().map(|r| vec![r.0, r.1, r.2, r.3, r.4, r.5, r.6].into_iter().map(String::from).collect()).collect(),
    };
    DeviceExtras { fields, tables: vec![table], verdict: Some(Verdict::Good), notice: None }
}

impl DeviceExtrasProvider for FakeExtras {
    fn handles(&self, device: &Device) -> bool {
        matches!(device.kind, DeviceKind::Network | DeviceKind::Disk)
    }
    fn ttl(&self, _device: &Device) -> Duration {
        Duration::from_secs(5)
    }
    fn read(&mut self, device: &Device, _privilege: PrivilegeState) -> DeviceExtras {
        if device.kind == DeviceKind::Network {
            network(device)
        } else {
            disk(device)
        }
    }
}
