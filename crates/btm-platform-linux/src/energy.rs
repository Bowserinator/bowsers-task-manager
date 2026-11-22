//! System power: processor energy counters, battery and a load-based estimate.
use crate::error::OrDefaultLogged;
use crate::delta::Interval;
use crate::cpu::StatTimes;
use crate::fs::Fs;
use crate::helper::PrivilegedReader;
use crate::probe;
use btm_core::demand::Demand;
use btm_core::model::{Device, DeviceId, DeviceKind, InfoField, Scale, SeriesDesc, Unit};
use btm_core::traits::{EnergySource, MetricSource, Probe, ProbeCtx, Result, SampleSink};
use std::sync::Arc;
use std::time::Instant;

const DEVICE_ID: &str = "energy";
const DEFAULT_LAPTOP_WATTS: f32 = 15.0;
const DEFAULT_DESKTOP_WATTS: f32 = 65.0;

/// Package power implied by processor load, relative to an assumed idle and full-load envelope.
pub fn estimate_watts(util_pct: f32, freq_ratio: f32, tdp_watts: f32) -> f32 {
    let idle = (tdp_watts * 0.12).max(2.0);
    let util = (util_pct / 100.0).clamp(0.0, 1.0);
    let freq = freq_ratio.clamp(0.0, 1.0);
    idle + (tdp_watts - idle).max(0.0) * util * (0.5 + 0.5 * freq)
}

#[derive(Clone, Debug)]
enum Channel {
    Rapl { series: &'static str, path: String, max_range: u64 },
    Estimate,
    BatteryPercent(String),
    BatteryRate(String),
}

struct Rapl {
    last: Option<u64>,
}

pub struct LinuxEnergySource {
    fs: Fs,
    channels: Vec<Channel>,
    rapl: Vec<Rapl>,
    tdp: f32,
    estimating: bool,
    interval: Interval,
    prev_stat: Option<StatTimes>,
    privileged: Option<Arc<dyn PrivilegedReader>>,
}

fn battery_name(fs: &Fs) -> Option<String> {
    fs.list_sys("class/power_supply").or_default_logged().into_iter().find(|n| {
        fs.read_sys_opt(&format!("class/power_supply/{n}/type")).is_some_and(|t| t == "Battery")
            && fs.read_sys_opt(&format!("class/power_supply/{n}/present")).is_none_or(|p| p != "0")
    })
}

fn battery_watts(fs: &Fs, name: &str) -> Option<f32> {
    let base = format!("class/power_supply/{name}");
    if let Some(uw) = fs.sys_u64(&format!("{base}/power_now")) {
        return Some(uw as f32 / 1e6);
    }
    let ua = fs.sys_i64(&format!("{base}/current_now"))?;
    let uv = fs.sys_u64(&format!("{base}/voltage_now"))?;
    Some((ua.unsigned_abs() as f64 * uv as f64 / 1e12) as f32)
}

impl LinuxEnergySource {
    pub fn new(fs: Fs) -> Self {
        LinuxEnergySource {
            fs,
            channels: Vec::new(),
            rapl: Vec::new(),
            tdp: DEFAULT_DESKTOP_WATTS,
            estimating: false,
            interval: Interval::default(),
            prev_stat: None,
            privileged: None,
        }
    }

    /// Reads counters the account cannot read itself through `reader`.
    pub fn with_privileged(mut self, reader: Option<Arc<dyn PrivilegedReader>>) -> Self {
        self.privileged = reader;
        self
    }

    fn counter(&self, path: &str) -> Option<u64> {
        self.fs.sys_u64(path).or_else(|| self.privileged.as_ref().and_then(|r| r.energy_counter(path)))
    }

    fn rapl_channels(&self) -> Vec<Channel> {
        let mut out = Vec::new();
        for dom in self.fs.list_sys("class/powercap").or_default_logged() {
            if !dom.starts_with("intel-rapl:") || dom.matches(':').count() != 1 {
                continue;
            }
            let base = format!("class/powercap/{dom}");
            let name = self.fs.read_sys_opt(&format!("{base}/name")).unwrap_or_default();
            if name.starts_with("package") && !out.iter().any(|c| matches!(c, Channel::Rapl { series: "power.pkg", .. })) {
                out.push(self.rapl_channel("power.pkg", &base));
            }
            for sub in self.fs.list_sys(&format!("class/powercap/{dom}")).or_default_logged() {
                if !sub.starts_with(&format!("{dom}:")) {
                    continue;
                }
                let sub_base = format!("{base}/{sub}");
                let series = match self.fs.read_sys_opt(&format!("{sub_base}/name")).as_deref() {
                    Some("core") => "power.cores",
                    Some("uncore") => "power.uncore",
                    Some("dram") => "power.dram",
                    _ => continue,
                };
                out.push(self.rapl_channel(series, &sub_base));
            }
        }
        out.retain(|c| match c {
            Channel::Rapl { path, .. } => self.counter(path).is_some(),
            _ => true,
        });
        out
    }

    fn rapl_channel(&self, series: &'static str, base: &str) -> Channel {
        Channel::Rapl {
            series,
            path: format!("{base}/energy_uj"),
            max_range: self.fs.sys_u64(&format!("{base}/max_energy_range_uj")).unwrap_or(0),
        }
    }

    fn load(&self) -> (f32, f32) {
        let util = match (&self.prev_stat, self.fs.read_proc_opt("stat").and_then(|t| StatTimes::parse(&t).ok())) {
            (Some(p), Some(n)) => {
                let total = n.all.total.saturating_sub(p.all.total);
                let idle = n.all.idle.saturating_sub(p.all.idle);
                if total == 0 { 0.0 } else { (total.saturating_sub(idle)) as f32 / total as f32 * 100.0 }
            }
            _ => 0.0,
        };
        let cur = self.fs.sys_u64("devices/system/cpu/cpu0/cpufreq/scaling_cur_freq");
        let max = self.fs.sys_u64("devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq");
        let ratio = match (cur, max) {
            (Some(c), Some(m)) if m > 0 => c as f32 / m as f32,
            _ => 1.0,
        };
        (util, ratio)
    }
}

impl MetricSource for LinuxEnergySource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let mut channels = self.rapl_channels();
        let battery = battery_name(&self.fs);
        let has_cpufreq = self.fs.sys_exists("devices/system/cpu/cpu0/cpufreq/scaling_cur_freq");
        self.estimating = channels.is_empty();
        if self.estimating {
            if battery.is_none() && !has_cpufreq {
                return probe::unsupported("No power sensors or frequency information were found");
            }
            channels.push(Channel::Estimate);
        }
        self.tdp = self
            .fs
            .sys_u64("class/powercap/intel-rapl:0/constraint_0_power_limit_uw")
            .filter(|uw| *uw > 0)
            .map(|uw| uw as f32 / 1e6)
            .unwrap_or(if battery.is_some() { DEFAULT_LAPTOP_WATTS } else { DEFAULT_DESKTOP_WATTS });

        let mut info = vec![InfoField::new("Source", if self.estimating { "Estimated from processor load" } else { "Processor energy counters" })];
        if let Some(b) = &battery {
            channels.push(Channel::BatteryPercent(b.clone()));
            channels.push(Channel::BatteryRate(b.clone()));
            let status = self.fs.read_sys_opt(&format!("class/power_supply/{b}/status")).unwrap_or_else(|| "Unknown".to_string());
            info.push(InfoField::new("Battery status", status));
        }
        let series = channels
            .iter()
            .map(|c| match c {
                Channel::Rapl { series, .. } => {
                    let label = match *series {
                        "power.pkg" => "Package",
                        "power.cores" => "Cores",
                        "power.uncore" => "Uncore",
                        _ => "Memory",
                    };
                    SeriesDesc::new(series, label, Unit::Watts, Scale::Auto)
                }
                Channel::Estimate => SeriesDesc::new("power.pkg", "Package", Unit::Watts, Scale::Auto),
                Channel::BatteryPercent(_) => SeriesDesc::new("battery.percent", "Battery", Unit::Percent, Scale::Fixed(0.0, 100.0)),
                Channel::BatteryRate(_) => SeriesDesc::new("battery.rate", "Battery rate", Unit::Watts, Scale::Auto),
            })
            .collect();
        self.rapl = channels.iter().filter(|c| matches!(c, Channel::Rapl { .. })).map(|_| Rapl { last: None }).collect();
        self.channels = channels;
        self.interval.reset();
        self.prev_stat = None;
        probe::single(Device {
            id: DeviceId::new(DEVICE_ID),
            kind: DeviceKind::Energy,
            title: "Energy".to_string(),
            subtitle: if battery.is_some() { "Battery and package power" } else { "Package power" }.to_string(),
            sort_key: (DeviceKind::Energy.order(), false, 0),
            info,
            series,
        })
    }

    fn sample(&mut self, now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        if self.channels.is_empty() {
            return Ok(());
        }
        let secs = self.interval.advance(now).unwrap_or(0.0);
        let (util, ratio) = self.load();
        let mut values = Vec::with_capacity(self.channels.len());
        let mut rapl_i = 0;
        for c in &self.channels {
            values.push(match c {
                Channel::Rapl { path, max_range, .. } => {
                    let state = &mut self.rapl[rapl_i];
                    rapl_i += 1;
                    let cur = match self.fs.sys_u64(path) {
                        Some(v) => Some(v),
                        None => self.privileged.as_ref().and_then(|r| r.energy_counter(path)),
                    };
                    let watts = match (state.last, cur) {
                        (Some(prev), Some(cur)) if secs > 0.0 => {
                            let delta = if cur >= prev { cur - prev } else { cur.saturating_add(*max_range).saturating_sub(prev) };
                            (delta as f64 / 1e6 / secs) as f32
                        }
                        _ => 0.0,
                    };
                    state.last = cur;
                    watts
                }
                Channel::Estimate => estimate_watts(util, ratio, self.tdp),
                Channel::BatteryPercent(n) => self.fs.sys_u64(&format!("class/power_supply/{n}/capacity")).unwrap_or(0) as f32,
                Channel::BatteryRate(n) => battery_watts(&self.fs, n).unwrap_or(0.0),
            });
        }
        out.push(&DeviceId::new(DEVICE_ID), values);
        self.prev_stat = self.fs.read_proc_opt("stat").and_then(|t| StatTimes::parse(&t).ok());
        Ok(())
    }

    fn estimated(&self) -> bool {
        self.estimating
    }
}

impl EnergySource for LinuxEnergySource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;
    use std::time::Duration;

    use crate::fs::Machine;

    impl Machine {
        fn energy_source(&self) -> LinuxEnergySource {
            LinuxEnergySource::new(self.fs())
        }
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn estimate_grows_with_load_and_speed() {
        let idle = estimate_watts(0.0, 1.0, 50.0);
        let busy = estimate_watts(100.0, 1.0, 50.0);
        let slow = estimate_watts(100.0, 0.2, 50.0);
        assert!((idle - 6.0).abs() < 1e-4);
        assert!((busy - 50.0).abs() < 1e-3);
        assert!(idle < slow && slow < busy);
        assert_eq!(estimate_watts(500.0, 9.0, 50.0), busy);
    }

    #[test]
    fn nothing_to_measure_is_unsupported() {
        let m = Machine::new();
        assert!(matches!(m.energy_source().probe(&ctx()), Probe::Unsupported(_)));
    }

    #[test]
    fn rapl_counters_give_exact_power_with_wraparound() {
        let m = Machine::new();
        m.write("sys/class/powercap/intel-rapl:0/name", "package-0\n");
        m.write("sys/class/powercap/intel-rapl:0/energy_uj", "1000000\n");
        m.write("sys/class/powercap/intel-rapl:0/max_energy_range_uj", "100000000\n");
        m.write("sys/class/powercap/intel-rapl:0/intel-rapl:0:0/name", "core\n");
        m.write("sys/class/powercap/intel-rapl:0/intel-rapl:0:0/energy_uj", "500000\n");
        let mut src = m.energy_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no energy device") };
        assert!(!src.estimated());
        let ids: Vec<&str> = devs[0].series.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, ["power.pkg", "power.cores"]);
        let t0 = Instant::now();
        let mut out = SampleSink::new(0.0);
        src.sample(t0, &Demand::default(), &mut out).unwrap();
        m.write("sys/class/powercap/intel-rapl:0/energy_uj", "21000000\n");
        m.write("sys/class/powercap/intel-rapl:0/intel-rapl:0:0/energy_uj", "400000\n");
        let mut out = SampleSink::new(2.0);
        src.sample(t0 + Duration::from_secs(2), &Demand::default(), &mut out).unwrap();
        assert!((out.rows[0].1[0] - 10.0).abs() < 1e-3);
        // 500000 -> 400000 wrapped around a 100000000 range: 99900000 uJ over 2 s.
        assert!((out.rows[0].1[1] - 49.95).abs() < 1e-2, "{:?}", out.rows[0].1);
    }

    #[test]
    fn battery_with_estimated_package_power() {
        let m = Machine::new();
        m.write("sys/class/power_supply/BAT0/type", "Battery\n");
        m.write("sys/class/power_supply/BAT0/capacity", "80\n");
        m.write("sys/class/power_supply/BAT0/status", "Discharging\n");
        m.write("sys/class/power_supply/BAT0/current_now", "1500000\n");
        m.write("sys/class/power_supply/BAT0/voltage_now", "12000000\n");
        m.write("sys/class/power_supply/AC/type", "Mains\n");
        let mut src = m.energy_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("no energy device") };
        assert!(src.estimated());
        let ids: Vec<&str> = devs[0].series.iter().map(|s| s.id.0.as_str()).collect();
        assert_eq!(ids, ["power.pkg", "battery.percent", "battery.rate"]);
        let mut out = SampleSink::new(0.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        let v = &out.rows[0].1;
        assert_eq!(v[1], 80.0);
        assert!((v[2] - 18.0).abs() < 1e-3);
        assert!(v[0] > 0.0);
    }
}
