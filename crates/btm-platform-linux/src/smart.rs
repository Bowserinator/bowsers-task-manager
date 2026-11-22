//! Drive health from the SMART data that UDisks2 exposes over D-Bus.
use btm_core::error::PrivilegeState;
use btm_core::extras::{DeviceExtras, DeviceExtrasProvider, ExtraTable, Verdict};
use btm_core::model::{Device, DeviceKind, InfoField};
use std::collections::HashMap;
use std::time::Duration;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const HEALTH: &str = "Health";
const DEST: &str = "org.freedesktop.UDisks2";
const IFACE_BLOCK: &str = "org.freedesktop.UDisks2.Block";
const IFACE_ATA: &str = "org.freedesktop.UDisks2.Drive.Ata";
const IFACE_NVME: &str = "org.freedesktop.UDisks2.NVMe.Controller";
const TEMPERATURE_WARNING_C: f32 = 70.0;

#[derive(Clone, Debug, PartialEq)]
struct AtaAttr {
    id: u8,
    name: String,
    prefail: bool,
    value: i32,
    worst: i32,
    threshold: i32,
    raw: i64,
}

impl AtaAttr {
    /// An attribute whose normalized value has fallen to its threshold.
    fn failing(&self) -> bool {
        self.threshold > 0 && self.value > 0 && self.value <= self.threshold
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct NvmeLog {
    percent_used: Option<u64>,
    avail_spare: Option<u64>,
    spare_thresh: Option<u64>,
    data_read: Option<u64>,
    data_written: Option<u64>,
    power_cycles: Option<u64>,
    unsafe_shutdowns: Option<u64>,
    media_errors: Option<u64>,
    error_log_entries: Option<u64>,
    critical_warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Report {
    Ata { failing: bool, attrs: Vec<AtaAttr> },
    Nvme(NvmeLog),
}

#[derive(Clone, Debug, PartialEq)]
struct Smart {
    report: Report,
    temp_c: Option<f32>,
    power_on_hours: Option<u64>,
    selftest: Option<String>,
    /// The drive was asleep, so the values are from the last time it was read.
    stale: bool,
}

const ATA_REALLOCATED: u8 = 5;
const ATA_POWER_CYCLES: u8 = 12;
const ATA_REPORTED_UNCORRECT: u8 = 187;
const ATA_PENDING: u8 = 197;
const ATA_OFFLINE_UNCORRECTABLE: u8 = 198;

fn attr(attrs: &[AtaAttr], id: u8) -> Option<&AtaAttr> {
    attrs.iter().find(|a| a.id == id)
}

fn assess(s: &Smart) -> Verdict {
    let hot = s.temp_c.is_some_and(|t| t >= TEMPERATURE_WARNING_C);
    match &s.report {
        Report::Ata { failing, attrs } => {
            if *failing || attrs.iter().any(|a| a.prefail && a.failing()) {
                Verdict::Failing
            } else if [ATA_REALLOCATED, ATA_REPORTED_UNCORRECT, ATA_PENDING, ATA_OFFLINE_UNCORRECTABLE]
                .iter()
                .any(|id| attr(attrs, *id).is_some_and(|a| a.raw > 0))
                || attrs.iter().any(|a| a.failing())
                || hot
            {
                Verdict::Caution
            } else {
                Verdict::Good
            }
        }
        Report::Nvme(n) => {
            let spare_low = matches!((n.avail_spare, n.spare_thresh), (Some(a), Some(t)) if a < t);
            if !n.critical_warnings.is_empty() || spare_low || n.percent_used.is_some_and(|p| p >= 100) {
                Verdict::Failing
            } else if n.percent_used.is_some_and(|p| p >= 90) || n.media_errors.is_some_and(|m| m > 0) || hot {
                Verdict::Caution
            } else {
                Verdict::Good
            }
        }
    }
}

fn hours_text(h: u64) -> String {
    if h >= 48 {
        format!("{h} hours ({} days)", h / 24)
    } else {
        format!("{h} hours")
    }
}

fn bytes_text(b: u64) -> String {
    btm_core::units::format_bytes(b)
}

fn build(s: &Smart) -> DeviceExtras {
    let verdict = assess(s);
    let mut f: Vec<InfoField> = Vec::new();
    let mut add = |label: &str, value: String| f.push(InfoField::new(label, value).in_group(HEALTH));
    add("SMART status", verdict.label().into());
    if let Some(t) = s.temp_c {
        add("Temperature", format!("{t:.0} \u{b0}C"));
    }
    if let Some(h) = s.power_on_hours {
        add("Power-on time", hours_text(h));
    }
    match &s.report {
        Report::Ata { attrs, .. } => {
            if let Some(a) = attr(attrs, ATA_POWER_CYCLES) {
                add("Power cycles", a.raw.to_string());
            }
            if let Some(a) = attr(attrs, ATA_REALLOCATED) {
                add("Reallocated sectors", a.raw.to_string());
            }
            if let Some(a) = attr(attrs, ATA_PENDING) {
                add("Pending sectors", a.raw.to_string());
            }
            if let Some(a) = attr(attrs, ATA_OFFLINE_UNCORRECTABLE) {
                add("Uncorrectable sectors", a.raw.to_string());
            }
        }
        Report::Nvme(n) => {
            if let Some(p) = n.percent_used {
                add("Wear (percentage used)", format!("{p}%"));
            }
            if let Some(a) = n.avail_spare {
                add("Available spare", format!("{a}%"));
            }
            if let Some(d) = n.data_read {
                add("Data read", bytes_text(d));
            }
            if let Some(d) = n.data_written {
                add("Data written", bytes_text(d));
            }
            if let Some(c) = n.power_cycles {
                add("Power cycles", c.to_string());
            }
            if let Some(u) = n.unsafe_shutdowns {
                add("Unsafe shutdowns", u.to_string());
            }
            if let Some(m) = n.media_errors {
                add("Media errors", m.to_string());
            }
            if let Some(e) = n.error_log_entries {
                add("Error log entries", e.to_string());
            }
            if !n.critical_warnings.is_empty() {
                add("Critical warnings", n.critical_warnings.join(", "));
            }
        }
    }
    if let Some(t) = &s.selftest {
        add("Last self-test", t.clone());
    }
    let mut tables = Vec::new();
    if let Report::Ata { attrs, .. } = &s.report {
        if !attrs.is_empty() {
            tables.push(ExtraTable {
                title: "SMART attributes".into(),
                columns: ["ID", "Attribute", "Value", "Worst", "Threshold", "Raw", "Status"].map(String::from).to_vec(),
                rows: attrs
                    .iter()
                    .map(|a| {
                        vec![
                            a.id.to_string(),
                            a.name.clone(),
                            a.value.to_string(),
                            a.worst.to_string(),
                            a.threshold.to_string(),
                            a.raw.to_string(),
                            if a.failing() { "Failing" } else { "OK" }.into(),
                        ]
                    })
                    .collect(),
            });
        }
    }
    let notice = s.stale.then(|| "The drive is asleep, so these values are from the last time it was read".to_string());
    DeviceExtras { fields: f, tables, verdict: Some(verdict), notice }
}

fn pretty_attr_name(name: &str) -> String {
    let mut out = String::new();
    for (i, w) in name.split('-').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let mut c = w.chars();
        if let Some(h) = c.next() {
            out.push(h.to_ascii_uppercase());
            out.push_str(c.as_str());
        }
    }
    out
}

type RawAttr = (u8, String, u16, i32, i32, i32, i64, i32, HashMap<String, OwnedValue>);

fn as_u64(v: &OwnedValue) -> Option<u64> {
    let v: &Value = v;
    match v {
        Value::U8(x) => Some(u64::from(*x)),
        Value::U16(x) => Some(u64::from(*x)),
        Value::U32(x) => Some(u64::from(*x)),
        Value::U64(x) => Some(*x),
        Value::I32(x) => u64::try_from(*x).ok(),
        Value::I64(x) => u64::try_from(*x).ok(),
        _ => None,
    }
}

fn nvme_log(map: &HashMap<String, OwnedValue>, warnings: Vec<String>) -> NvmeLog {
    let get = |k: &str| map.get(k).and_then(as_u64);
    NvmeLog {
        percent_used: get("percent_used"),
        avail_spare: get("avail_spare"),
        spare_thresh: get("spare_thresh"),
        data_read: get("total_data_read"),
        data_written: get("total_data_written"),
        power_cycles: get("power_cycles"),
        unsafe_shutdowns: get("unsafe_shutdowns"),
        media_errors: get("media_errors"),
        error_log_entries: get("num_err_log_entries"),
        critical_warnings: warnings,
    }
}

fn kelvin_to_c(k: f64) -> Option<f32> {
    (k > 1.0).then_some((k - 273.15) as f32)
}

fn no_options() -> HashMap<&'static str, Value<'static>> {
    HashMap::new()
}

fn wake_options() -> HashMap<&'static str, Value<'static>> {
    HashMap::from([("nowakeup", Value::Bool(true))])
}

fn proxy<'a>(conn: &Connection, path: &'a str, iface: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(conn, DEST, path, iface)
}

enum Outcome {
    Data(Smart),
    Unsupported,
    Denied,
    Asleep,
    Failed(String),
}

fn error_text(e: &zbus::Error) -> String {
    e.to_string()
}

fn read_drive(conn: &Connection, disk: &str) -> Outcome {
    let block = format!("/org/freedesktop/UDisks2/block_devices/{disk}");
    let drive: OwnedObjectPath = match proxy(conn, &block, IFACE_BLOCK).and_then(|p| p.get_property("Drive")) {
        Ok(d) => d,
        Err(e) if is_denied(&e) => return Outcome::Denied,
        Err(_) => return Outcome::Unsupported,
    };
    if drive.as_str() == "/" {
        return Outcome::Unsupported;
    }
    let path = drive.as_str();
    if let Ok(p) = proxy(conn, path, IFACE_ATA) {
        if let Ok(supported) = p.get_property::<bool>("SmartSupported") {
            return read_ata(&p, supported);
        }
    }
    // The NVMe controller object is separate from the block device's drive on some versions.
    if let Ok(p) = proxy(conn, path, IFACE_NVME) {
        if p.get_property::<u64>("SmartUpdated").is_ok() {
            return read_nvme(&p);
        }
    }
    Outcome::Unsupported
}

fn error_name_ends_with(e: &zbus::Error, suffix: &str) -> bool {
    matches!(e, zbus::Error::MethodError(name, ..) if name.as_str().ends_with(suffix))
}

fn is_denied(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(f) => matches!(**f, zbus::fdo::Error::AccessDenied(_)),
        _ => error_name_ends_with(e, ".NotAuthorized") || error_name_ends_with(e, ".AccessDenied"),
    }
}

fn read_ata(p: &Proxy<'_>, supported: bool) -> Outcome {
    if !supported || !p.get_property::<bool>("SmartEnabled").unwrap_or(false) {
        return Outcome::Unsupported;
    }
    let mut stale = false;
    if let Err(e) = p.call::<_, _, ()>("SmartUpdate", &(wake_options(),)) {
        if is_denied(&e) {
            return Outcome::Denied;
        }
        stale = error_name_ends_with(&e, ".WouldWakeup");
        if !stale {
            return Outcome::Failed(error_text(&e));
        }
    }
    let raw: Vec<RawAttr> = match p.call("SmartGetAttributes", &(no_options(),)) {
        Ok(r) => r,
        Err(e) if is_denied(&e) => return Outcome::Denied,
        Err(_) if stale => return Outcome::Asleep,
        Err(e) => return Outcome::Failed(error_text(&e)),
    };
    let attrs = raw
        .into_iter()
        .map(|(id, name, flags, value, worst, threshold, pretty, _, _)| AtaAttr {
            id,
            name: pretty_attr_name(&name),
            prefail: flags & 1 != 0,
            value,
            worst,
            threshold,
            raw: pretty,
        })
        .collect();
    let selftest = p.get_property::<String>("SmartSelftestStatus").ok().filter(|s| !s.is_empty()).map(|s| pretty_attr_name(&s));
    Outcome::Data(Smart {
        report: Report::Ata { failing: p.get_property("SmartFailing").unwrap_or(false), attrs },
        temp_c: p.get_property::<f64>("SmartTemperature").ok().and_then(kelvin_to_c),
        power_on_hours: p.get_property::<u64>("SmartPowerOnSeconds").ok().map(|s| s / 3600),
        selftest,
        stale,
    })
}

fn read_nvme(p: &Proxy<'_>) -> Outcome {
    if let Err(e) = p.call::<_, _, ()>("SmartUpdate", &(no_options(),)) {
        if is_denied(&e) {
            return Outcome::Denied;
        }
        return Outcome::Failed(error_text(&e));
    }
    let map: HashMap<String, OwnedValue> = match p.call("SmartGetAttributes", &(no_options(),)) {
        Ok(m) => m,
        Err(e) if is_denied(&e) => return Outcome::Denied,
        Err(e) => return Outcome::Failed(error_text(&e)),
    };
    let warnings: Vec<String> = p.get_property("SmartCriticalWarning").unwrap_or_default();
    let selftest = p.get_property::<String>("SmartSelftestStatus").ok().filter(|s| !s.is_empty()).map(|s| pretty_attr_name(&s));
    Outcome::Data(Smart {
        report: Report::Nvme(nvme_log(&map, warnings)),
        temp_c: p.get_property::<u16>("SmartTemperature").ok().and_then(|k| kelvin_to_c(f64::from(k))),
        power_on_hours: p.get_property::<u64>("SmartPowerOnHours").ok(),
        selftest,
        stale: false,
    })
}

/// Reads drive health for the selected physical disk.
#[derive(Default)]
pub struct SmartExtras {
    conn: Option<Connection>,
}

impl SmartExtras {
    pub fn new() -> Self {
        SmartExtras::default()
    }

    fn connection(&mut self) -> Option<&Connection> {
        if self.conn.is_none() {
            self.conn = Connection::system().ok();
        }
        self.conn.as_ref()
    }
}

impl DeviceExtrasProvider for SmartExtras {
    fn handles(&self, device: &Device) -> bool {
        device.kind == DeviceKind::Disk
    }

    fn ttl(&self, _device: &Device) -> Duration {
        Duration::from_secs(300)
    }

    fn read(&mut self, device: &Device, _privilege: PrivilegeState) -> DeviceExtras {
        let name = device.id.name().unwrap_or(device.id.as_str()).to_string();
        let Some(conn) = self.connection() else {
            return DeviceExtras::notice("Drive health needs the UDisks2 service, which is not available");
        };
        match read_drive(conn, &name) {
            Outcome::Data(s) => build(&s),
            Outcome::Unsupported => DeviceExtras::notice("This drive does not report SMART health data"),
            Outcome::Denied => DeviceExtras::notice("Reading drive health needs administrator permission"),
            Outcome::Asleep => DeviceExtras::notice("The drive is asleep and has no earlier health data to show"),
            Outcome::Failed(e) => DeviceExtras::notice(format!("Drive health could not be read: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(id: u8, value: i32, threshold: i32, raw: i64, prefail: bool) -> AtaAttr {
        AtaAttr { id, name: format!("Attr {id}"), prefail, value, worst: value, threshold, raw }
    }

    fn ata(failing: bool, attrs: Vec<AtaAttr>, temp: Option<f32>) -> Smart {
        Smart { report: Report::Ata { failing, attrs }, temp_c: temp, power_on_hours: Some(100), selftest: None, stale: false }
    }

    #[test]
    fn ata_verdicts() {
        assert_eq!(assess(&ata(false, vec![a(5, 100, 10, 0, true)], Some(35.0))), Verdict::Good);
        assert_eq!(assess(&ata(false, vec![a(5, 100, 10, 3, true)], None)), Verdict::Caution);
        assert_eq!(assess(&ata(false, vec![a(9, 100, 0, 0, false)], Some(75.0))), Verdict::Caution);
        assert_eq!(assess(&ata(true, vec![], None)), Verdict::Failing);
        assert_eq!(assess(&ata(false, vec![a(1, 5, 10, 0, true)], None)), Verdict::Failing);
        assert_eq!(assess(&ata(false, vec![a(1, 5, 10, 0, false)], None)), Verdict::Caution);
    }

    #[test]
    fn nvme_verdicts() {
        let mk = |log: NvmeLog| Smart { report: Report::Nvme(log), temp_c: Some(40.0), power_on_hours: Some(5), selftest: None, stale: false };
        let ok = NvmeLog { percent_used: Some(3), avail_spare: Some(100), spare_thresh: Some(10), ..Default::default() };
        assert_eq!(assess(&mk(ok.clone())), Verdict::Good);
        assert_eq!(assess(&mk(NvmeLog { percent_used: Some(92), ..ok.clone() })), Verdict::Caution);
        assert_eq!(assess(&mk(NvmeLog { media_errors: Some(1), ..ok.clone() })), Verdict::Caution);
        assert_eq!(assess(&mk(NvmeLog { avail_spare: Some(5), ..ok.clone() })), Verdict::Failing);
        assert_eq!(assess(&mk(NvmeLog { critical_warnings: vec!["spare".into()], ..ok })), Verdict::Failing);
    }

    #[test]
    fn ata_report_has_table_and_fields() {
        let e = build(&ata(false, vec![a(5, 100, 10, 0, true), a(12, 99, 0, 1234, false)], Some(38.0)));
        assert_eq!(e.verdict, Some(Verdict::Good));
        let field = |l: &str| e.fields.iter().find(|f| f.label == l).map(|f| f.value.clone());
        assert_eq!(field("SMART status").as_deref(), Some("Good"));
        assert_eq!(field("Temperature").as_deref(), Some("38 \u{b0}C"));
        assert_eq!(field("Power cycles").as_deref(), Some("1234"));
        assert_eq!(e.tables[0].rows.len(), 2);
        assert_eq!(e.tables[0].rows[0][6], "OK");
        assert!(e.fields.iter().all(|f| f.group.as_deref() == Some("Health")));
    }

    #[test]
    fn stale_reads_carry_a_notice() {
        let mut s = ata(false, vec![], None);
        s.stale = true;
        assert!(build(&s).notice.is_some());
    }

    #[test]
    fn names_and_units() {
        assert_eq!(pretty_attr_name("power-on-hours"), "Power On Hours");
        assert_eq!(hours_text(10), "10 hours");
        assert_eq!(hours_text(72), "72 hours (3 days)");
        assert_eq!(kelvin_to_c(0.0), None);
        assert!((kelvin_to_c(300.15).unwrap() - 27.0).abs() < 0.01);
    }

    #[test]
    fn nvme_values_are_read_from_variants() {
        let mut m: HashMap<String, OwnedValue> = HashMap::new();
        m.insert("percent_used".into(), OwnedValue::from(7u8));
        m.insert("total_data_written".into(), OwnedValue::from(4096u64));
        let log = nvme_log(&m, vec![]);
        assert_eq!(log.percent_used, Some(7));
        assert_eq!(log.data_written, Some(4096));
        assert_eq!(log.media_errors, None);
    }
}
