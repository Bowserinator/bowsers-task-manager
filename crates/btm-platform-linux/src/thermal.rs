//! Temperature sensors and fans.
use crate::error::OrDefaultLogged;
use crate::fs::Fs;
use crate::probe;
use btm_core::demand::Demand;
use btm_core::model::{Device, DeviceId, DeviceKind, Scale, SeriesDesc, Unit};
use btm_core::traits::{MetricSource, Probe, ProbeCtx, Result, SampleSink, ThermalSource};
use std::collections::HashSet;
use std::time::Instant;

const DEVICE_ID: &str = "thermal";
/// Readings outside this range come from sensors that are not connected.
const PLAUSIBLE_CELSIUS: std::ops::RangeInclusive<f32> = -40.0..=150.0;
const MAX_TEMPERATURES: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Reading {
    Temp(String),
    Fan(String),
}

#[derive(Clone, Debug)]
struct Sensor {
    id: String,
    label: String,
    reading: Reading,
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

fn chip_title(name: &str) -> String {
    match name {
        "coretemp" | "k10temp" | "zenpower" => "CPU".to_string(),
        "nvme" => "NVMe".to_string(),
        "amdgpu" => "GPU".to_string(),
        "acpitz" => "ACPI".to_string(),
        "iwlwifi" | "iwlwifi_1" => "Wi-Fi".to_string(),
        other => other.to_string(),
    }
}

/// Every temperature and fan under `class/hwmon`, with stable ids.
fn hwmon_sensors(fs: &Fs) -> Vec<Sensor> {
    let mut out = Vec::new();
    let mut chips_seen: Vec<String> = Vec::new();
    for hw in fs.list_sys("class/hwmon").or_default_logged() {
        let base = format!("class/hwmon/{hw}");
        let Some(name) = fs.read_sys_opt(&format!("{base}/name")) else { continue };
        let nth = chips_seen.iter().filter(|c| **c == name).count();
        chips_seen.push(name.clone());
        let chip = if nth == 0 { slug(&name) } else { format!("{}{}", slug(&name), nth + 1) };
        let title = chip_title(&name);
        let files = fs.list_sys(&base).or_default_logged();
        for file in &files {
            let (kind_fan, stem) = if let Some(stem) = file.strip_suffix("_input") {
                if stem.starts_with("temp") {
                    (false, stem)
                } else if stem.starts_with("fan") {
                    (true, stem)
                } else {
                    continue;
                }
            } else {
                continue;
            };
            let label = fs.read_sys_opt(&format!("{base}/{stem}_label")).filter(|l| !l.is_empty()).unwrap_or_else(|| stem.to_string());
            let path = format!("{base}/{file}");
            let (prefix, reading) = if kind_fan { ("fan", Reading::Fan(path)) } else { ("temp", Reading::Temp(path)) };
            out.push(Sensor {
                id: format!("{prefix}.{chip}.{}", slug(&label)),
                label: format!("{title} {label}"),
                reading,
            });
        }
    }
    out
}

/// Thermal zones, used only where no hardware monitor reports temperatures.
fn zone_sensors(fs: &Fs) -> Vec<Sensor> {
    let mut out = Vec::new();
    for zone in fs.list_sys("class/thermal").or_default_logged() {
        if !zone.starts_with("thermal_zone") {
            continue;
        }
        let kind = fs.read_sys_opt(&format!("class/thermal/{zone}/type")).unwrap_or_else(|| zone.clone());
        out.push(Sensor {
            id: format!("temp.{}.{}", slug(&kind), slug(&zone)),
            label: format!("{kind} ({zone})"),
            reading: Reading::Temp(format!("class/thermal/{zone}/temp")),
        });
    }
    out
}

fn read_value(fs: &Fs, s: &Sensor) -> Option<f32> {
    match &s.reading {
        Reading::Temp(path) => {
            let c = fs.sys_i64(path)? as f32 / 1000.0;
            PLAUSIBLE_CELSIUS.contains(&c).then_some(c)
        }
        Reading::Fan(path) => fs.sys_u64(path).map(|r| r as f32),
    }
}

pub struct LinuxThermalSource {
    fs: Fs,
    sensors: Vec<Sensor>,
}

impl LinuxThermalSource {
    pub fn new(fs: Fs) -> Self {
        LinuxThermalSource { fs, sensors: Vec::new() }
    }

    fn discover(&self) -> Vec<Sensor> {
        let mut sensors = hwmon_sensors(&self.fs);
        if !sensors.iter().any(|s| matches!(s.reading, Reading::Temp(_))) {
            sensors.extend(zone_sensors(&self.fs));
        }
        let mut seen = HashSet::new();
        sensors.retain(|s| read_value(&self.fs, s).is_some() && seen.insert(s.id.clone()));
        let mut temps = 0;
        sensors.retain(|s| match s.reading {
            Reading::Temp(_) => {
                temps += 1;
                temps <= MAX_TEMPERATURES
            }
            Reading::Fan(_) => true,
        });
        sensors.sort_by_key(|s| matches!(s.reading, Reading::Fan(_)));
        sensors
    }
}

impl MetricSource for LinuxThermalSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        self.sensors = self.discover();
        if self.sensors.is_empty() {
            return probe::unsupported("No temperature sensors or fans were found");
        }
        let series = self
            .sensors
            .iter()
            .map(|s| match s.reading {
                Reading::Temp(_) => SeriesDesc::new(&s.id, &s.label, Unit::Celsius, Scale::Auto),
                Reading::Fan(_) => SeriesDesc::new(&s.id, &s.label, Unit::Rpm, Scale::Auto),
            })
            .collect();
        probe::single(Device {
            id: DeviceId::new(DEVICE_ID),
            kind: DeviceKind::Thermal,
            title: "Thermals".to_string(),
            subtitle: "Sensors and fans".to_string(),
            sort_key: (DeviceKind::Thermal.order(), false, 0),
            info: Vec::new(),
            series,
        })
    }

    fn sample(&mut self, _now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        if self.sensors.is_empty() {
            return Ok(());
        }
        let values = self.sensors.iter().map(|s| read_value(&self.fs, s).unwrap_or(f32::NAN)).collect();
        out.push(&DeviceId::new(DEVICE_ID), values);
        Ok(())
    }
}

impl ThermalSource for LinuxThermalSource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;

    use crate::fs::Machine;

    impl Machine {
        fn thermal_source(&self) -> LinuxThermalSource {
            LinuxThermalSource::new(self.fs())
        }
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Package id 0"), "package_id_0");
        assert_eq!(slug("  Sensor 1 "), "sensor_1");
        assert_eq!(slug("Tctl"), "tctl");
    }

    #[test]
    fn hwmon_temperatures_and_fans() {
        let m = Machine::new();
        m.write("sys/class/hwmon/hwmon0/name", "coretemp\n");
        m.write("sys/class/hwmon/hwmon0/temp1_input", "55000\n");
        m.write("sys/class/hwmon/hwmon0/temp1_label", "Package id 0\n");
        m.write("sys/class/hwmon/hwmon1/name", "thinkpad\n");
        m.write("sys/class/hwmon/hwmon1/fan1_input", "2400\n");
        m.write("sys/class/hwmon/hwmon2/name", "nvme\n");
        m.write("sys/class/hwmon/hwmon2/temp1_input", "41850\n");
        m.write("sys/class/hwmon/hwmon3/name", "nvme\n");
        m.write("sys/class/hwmon/hwmon3/temp1_input", "-274000\n");
        m.write("sys/class/thermal/thermal_zone0/type", "x86_pkg_temp\n");
        m.write("sys/class/thermal/thermal_zone0/temp", "60000\n");
        let mut src = m.thermal_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no sensors") };
        let ids: Vec<&str> = devs[0].series.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, ["temp.coretemp.package_id_0", "temp.nvme.temp1", "fan.thinkpad.fan1"]);
        assert_eq!(devs[0].series[0].label, "CPU Package id 0");
        assert_eq!(devs[0].series[2].unit, Unit::Rpm);
        let mut out = SampleSink::new(0.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        assert_eq!(out.rows[0].1, vec![55.0, 41.85, 2400.0]);
    }

    #[test]
    fn thermal_zones_are_a_fallback() {
        let m = Machine::new();
        m.write("sys/class/thermal/thermal_zone0/type", "acpitz\n");
        m.write("sys/class/thermal/thermal_zone0/temp", "47000\n");
        let mut src = m.thermal_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no sensors") };
        assert_eq!(devs[0].series.len(), 1);
        assert_eq!(devs[0].series[0].id.0, "temp.acpitz.thermal_zone0");
    }

    #[test]
    fn duplicate_chips_get_distinct_ids() {
        let m = Machine::new();
        for n in 0..2 {
            m.write(&format!("sys/class/hwmon/hwmon{n}/name"), "nvme\n");
            m.write(&format!("sys/class/hwmon/hwmon{n}/temp1_input"), "40000\n");
        }
        let mut src = m.thermal_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no sensors") };
        let ids: Vec<&str> = devs[0].series.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, ["temp.nvme.temp1", "temp.nvme2.temp1"]);
    }

    #[test]
    fn nothing_found_is_unsupported() {
        let m = Machine::new();
        let mut src = m.thermal_source();
        assert!(matches!(src.probe(&ctx()), Probe::Unsupported(_)));
    }
}
