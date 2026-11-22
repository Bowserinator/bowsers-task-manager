//! Processor utilization, speed and topology.
use crate::error::{CollectError, CollectResult, OrDefaultLogged};
use crate::fs::Fs;
use crate::parse::{find_value, key_values, parse_cpu_list, parse_u64};
use crate::probe;
use btm_core::demand::Demand;
use btm_core::model::{
    CoreClass, Device, DeviceId, DeviceKind, Group, InfoField, Scale, SeriesDesc, Unit,
};
use btm_core::traits::{CpuSource, MetricSource, Probe, ProbeCtx, Result, SampleSink};
use btm_core::units::{format_bytes, format_mhz};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;

const DEVICE_ID: &str = "cpu";
/// Reason shown when the processor statistics list no logical processors.
const NO_CPUS: &str = "no logical processors are listed";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
    pub kernel: u64,
}

impl CpuTimes {
    fn from_fields(f: &[u64]) -> Option<CpuTimes> {
        if f.len() < 4 {
            return None;
        }
        let get = |i: usize| f.get(i).copied().unwrap_or(0);
        let total = (0..8).fold(0u64, |a, i| a.saturating_add(get(i)));
        let kernel = get(2).saturating_add(get(5)).saturating_add(get(6));
        Some(CpuTimes { total, idle: get(3).saturating_add(get(4)), kernel })
    }

    fn busy(&self) -> u64 {
        self.total.saturating_sub(self.idle)
    }
}

/// Cumulative cpu time of the machine and of each online logical processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatTimes {
    pub all: CpuTimes,
    pub cpus: Vec<(u32, CpuTimes)>,
}

impl StatTimes {
    pub fn parse(text: &str) -> CollectResult<StatTimes> {
        let mut all = None;
        let mut cpus = Vec::new();
        for line in text.lines() {
            let mut it = line.split_ascii_whitespace();
            let Some(label) = it.next() else { continue };
            let Some(rest) = label.strip_prefix("cpu") else { continue };
            let fields: Vec<u64> = it.map_while(parse_u64).collect();
            let Some(times) = CpuTimes::from_fields(&fields) else { continue };
            if rest.is_empty() {
                all = Some(times);
            } else if let Some(id) = parse_u64(rest).and_then(|n| u32::try_from(n).ok()) {
                cpus.push((id, times));
            }
        }
        let all = all.ok_or_else(|| CollectError::parse("cpu statistics", "no aggregate line"))?;
        Ok(StatTimes { all, cpus })
    }
}

fn percent(delta: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (delta as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32
    }
}

/// A cache size such as `48K` or `32M` in bytes.
pub fn parse_cache_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1024),
        'M' | 'm' => (&s[..s.len() - 1], 1024 * 1024),
        'G' | 'g' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    parse_u64(num.trim())?.checked_mul(mult)
}

/// Performance and efficiency classes of the given logical processors. Machines without
/// distinct core types give `Unknown` for every processor.
pub fn detect_classes(fs: &Fs, cpus: &[u32]) -> HashMap<u32, CoreClass> {
    let list = |rel: &str| fs.read_sys_opt(rel).and_then(|t| parse_cpu_list(&t).ok()).unwrap_or_default();
    let perf = list("devices/cpu_core/cpus");
    let mut eff = list("devices/cpu_atom/cpus");
    eff.extend(list("devices/cpu_lowpower/cpus"));
    if !perf.is_empty() && !eff.is_empty() {
        return cpus
            .iter()
            .map(|&c| {
                let class = if perf.contains(&c) {
                    CoreClass::Performance
                } else if eff.contains(&c) {
                    CoreClass::Efficiency
                } else {
                    CoreClass::Unknown
                };
                (c, class)
            })
            .collect();
    }
    let caps: Vec<(u32, u64)> = cpus
        .iter()
        .filter_map(|&c| Some((c, fs.sys_u64(&format!("devices/system/cpu/cpu{c}/cpu_capacity"))?)))
        .collect();
    let max = caps.iter().map(|c| c.1).max().unwrap_or(0);
    let min = caps.iter().map(|c| c.1).min().unwrap_or(0);
    if caps.len() == cpus.len() && max > min {
        let threshold = (max + min) / 2;
        return caps
            .into_iter()
            .map(|(c, cap)| (c, if cap > threshold { CoreClass::Performance } else { CoreClass::Efficiency }))
            .collect();
    }
    cpus.iter().map(|&c| (c, CoreClass::Unknown)).collect()
}

fn cpu_model(cpuinfo: &str) -> String {
    for key in ["model name", "Model Name", "Hardware", "Model", "cpu model", "Processor"] {
        if let Some((_, v)) = key_values(cpuinfo, ':').find(|(k, v)| *k == key && !v.is_empty()) {
            return v.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    "Processor".to_string()
}

fn virtualization(cpuinfo: &str) -> &'static str {
    let flags = find_value(cpuinfo, "flags").or_else(|| find_value(cpuinfo, "Features")).unwrap_or("");
    let has = |f: &str| flags.split_whitespace().any(|x| x == f);
    if has("hypervisor") {
        "Virtual machine"
    } else if has("vmx") || has("svm") {
        "Enabled"
    } else {
        "Not available"
    }
}

/// Sizes of the L1, L2 and L3 caches, counting each shared cache once.
fn cache_totals(fs: &Fs, cpus: &[u32]) -> [u64; 3] {
    let mut seen = HashSet::new();
    let mut totals = [0u64; 3];
    for cpu in cpus {
        let dir = format!("devices/system/cpu/cpu{cpu}/cache");
        for index in fs.list_sys(&dir).or_default_logged() {
            if !index.starts_with("index") {
                continue;
            }
            let base = format!("{dir}/{index}");
            let (Some(level), Some(size)) =
                (fs.sys_u64(&format!("{base}/level")), fs.read_sys_opt(&format!("{base}/size")).and_then(|s| parse_cache_size(&s)))
            else {
                continue;
            };
            let kind = fs.read_sys_opt(&format!("{base}/type")).unwrap_or_default();
            let shared = fs.read_sys_opt(&format!("{base}/shared_cpu_list")).unwrap_or_else(|| format!("cpu{cpu}"));
            if (1..=3).contains(&level) && seen.insert((level, kind, shared)) {
                totals[level as usize - 1] += size;
            }
        }
    }
    totals
}

struct Layout {
    cpus: Vec<u32>,
    device: Device,
}

pub struct LinuxCpuSource {
    fs: Fs,
    layout: Option<Layout>,
    prev: Option<StatTimes>,
    has_cpufreq: bool,
}

impl LinuxCpuSource {
    pub fn new(fs: Fs) -> Self {
        LinuxCpuSource { fs, layout: None, prev: None, has_cpufreq: false }
    }

    fn build(&mut self, cpus: Vec<u32>) -> Device {
        let fs = &self.fs;
        let cpuinfo = fs.read_proc_opt("cpuinfo").unwrap_or_default();
        let classes = detect_classes(fs, &cpus);
        let hybrid = classes.values().any(|c| *c != CoreClass::Unknown);

        let mut series = vec![
            SeriesDesc::new("util", "Utilization", Unit::Percent, Scale::Fixed(0.0, 100.0)),
            SeriesDesc::new("kernel", "Kernel time", Unit::Percent, Scale::Fixed(0.0, 100.0)),
            SeriesDesc::new("freq", "Speed", Unit::Mhz, Scale::Auto),
            SeriesDesc::new("handles", "Open file handles", Unit::Count, Scale::Auto),
        ];
        for &c in &cpus {
            let mut s = SeriesDesc::new(&format!("util.cpu{c}"), &format!("CPU {c}"), Unit::Percent, Scale::Fixed(0.0, 100.0));
            if hybrid {
                s = s.with_group(Group::Core(classes.get(&c).copied().unwrap_or(CoreClass::Unknown)));
            }
            series.push(s);
        }

        let topo = |c: u32, name: &str| fs.sys_u64(&format!("devices/system/cpu/cpu{c}/topology/{name}"));
        let sockets: BTreeSet<u64> = cpus.iter().filter_map(|&c| topo(c, "physical_package_id")).collect();
        let cores: BTreeSet<(u64, u64)> = cpus
            .iter()
            .filter_map(|&c| Some((topo(c, "physical_package_id")?, topo(c, "core_id")?)))
            .collect();
        let freq_dir = |c: u32| format!("devices/system/cpu/cpu{c}/cpufreq");
        let first = cpus.first().copied().unwrap_or(0);
        self.has_cpufreq = fs.sys_exists(&format!("{}/scaling_cur_freq", freq_dir(first)));
        let (speed_label, speed_khz) = match fs.sys_u64(&format!("{}/base_frequency", freq_dir(first))) {
            Some(k) => ("Base speed", Some(k)),
            None => ("Maximum speed", fs.sys_u64(&format!("{}/cpuinfo_max_freq", freq_dir(first)))),
        };

        let mut info = Vec::new();
        if let Some(k) = speed_khz {
            info.push(InfoField::new(speed_label, format_mhz(k as f32 / 1000.0)));
        }
        info.push(InfoField::new("Sockets", sockets.len().max(1).to_string()));
        if !cores.is_empty() {
            info.push(InfoField::new("Cores", cores.len().to_string()));
        }
        info.push(InfoField::new("Logical processors", cpus.len().to_string()));
        info.push(InfoField::new("Virtualization", virtualization(&cpuinfo)));
        let caches = cache_totals(fs, &cpus);
        for (label, bytes) in ["L1 cache", "L2 cache", "L3 cache"].iter().zip(caches) {
            if bytes > 0 {
                info.push(InfoField::new(label, format_bytes(bytes)));
            }
        }

        Device {
            id: DeviceId::new(DEVICE_ID),
            kind: DeviceKind::Cpu,
            title: "CPU".to_string(),
            subtitle: cpu_model(&cpuinfo),
            sort_key: (DeviceKind::Cpu.order(), false, 0),
            info,
            series,
        }
    }

    fn speed_mhz(&self, cpus: &[u32]) -> f32 {
        let readings: Vec<f32> = if self.has_cpufreq {
            cpus.iter()
                .filter_map(|c| self.fs.sys_u64(&format!("devices/system/cpu/cpu{c}/cpufreq/scaling_cur_freq")))
                .map(|k| k as f32 / 1000.0)
                .collect()
        } else {
            let text = self.fs.read_proc_opt("cpuinfo").unwrap_or_default();
            key_values(&text, ':').filter(|(k, _)| *k == "cpu MHz").filter_map(|(_, v)| v.parse().ok()).collect()
        };
        if readings.is_empty() {
            0.0
        } else {
            readings.iter().sum::<f32>() / readings.len() as f32
        }
    }
}

impl MetricSource for LinuxCpuSource {
    fn probe(&mut self, _ctx: &ProbeCtx) -> Probe {
        let times = match self.fs.read_proc("stat").and_then(|t| StatTimes::parse(&t)) {
            Ok(t) => t,
            Err(e) => return probe::from_error("Processor statistics", &e),
        };
        let cpus: Vec<u32> = times.cpus.iter().map(|c| c.0).collect();
        if cpus.is_empty() {
            return probe::unsupported(NO_CPUS);
        }
        if self.layout.as_ref().is_none_or(|l| l.cpus != cpus) {
            let device = self.build(cpus.clone());
            self.layout = Some(Layout { cpus, device });
            self.prev = None;
        }
        match &self.layout {
            Some(l) => probe::single(l.device.clone()),
            None => probe::unsupported(NO_CPUS),
        }
    }

    fn sample(&mut self, _now: Instant, _demand: &Demand, out: &mut SampleSink) -> Result<()> {
        let Some(layout) = &self.layout else { return Ok(()) };
        let times = StatTimes::parse(&self.fs.read_proc("stat")?)?;
        let (util, kernel) = match &self.prev {
            Some(p) => {
                let total = times.all.total.saturating_sub(p.all.total);
                (
                    percent(times.all.busy().saturating_sub(p.all.busy()), total),
                    percent(times.all.kernel.saturating_sub(p.all.kernel), total),
                )
            }
            None => (0.0, 0.0),
        };
        let handles = self
            .fs
            .read_proc_opt("sys/fs/file-nr")
            .and_then(|t| t.split_ascii_whitespace().next().and_then(parse_u64))
            .unwrap_or(0);
        let mut values = vec![util, kernel, self.speed_mhz(&layout.cpus), handles as f32];
        let before: HashMap<u32, CpuTimes> = self.prev.iter().flat_map(|p| p.cpus.iter().copied()).collect();
        let now: HashMap<u32, CpuTimes> = times.cpus.iter().copied().collect();
        for c in &layout.cpus {
            values.push(match (before.get(c), now.get(c)) {
                (Some(b), Some(n)) => percent(n.busy().saturating_sub(b.busy()), n.total.saturating_sub(b.total)),
                _ => 0.0,
            });
        }
        out.push(&layout.device.id, values);
        self.prev = Some(times);
        Ok(())
    }
}

impl CpuSource for LinuxCpuSource {}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::PrivilegeState;

    use crate::fs::Machine;

    impl Machine {
        /// Writes `/proc/stat` for two processors; `b` is `[user, system, idle]` of the first one.
        fn stat(&self, b: [u64; 3]) {
            let line = |label: &str, v: [u64; 3]| format!("{label} {} 0 {} {} 0 0 0 0 0 0\n", v[0], v[1], v[2]);
            let half = [b[0] / 2, b[1] / 2, b[2] / 2];
            self.write("proc/stat", &format!("{}{}{}ctxt 1\n", line("cpu", b), line("cpu0", b), line("cpu1", half)));
        }
        fn cpu_source(&self) -> LinuxCpuSource {
            LinuxCpuSource::new(self.fs())
        }
    }

    fn ctx() -> ProbeCtx {
        ProbeCtx { privilege: PrivilegeState::Standard }
    }

    #[test]
    fn stat_lines() {
        let t = StatTimes::parse("cpu  100 0 50 800 40 1 2 0 0 0\ncpu0 50 0 25 400 20 0 1 0 0 0\nintr 5\n").unwrap();
        assert_eq!(t.cpus.len(), 1);
        assert_eq!(t.all.total, 993);
        assert_eq!(t.all.idle, 840);
        assert_eq!(t.all.kernel, 53);
        assert!(StatTimes::parse("cpu0 1 2 3 4\n").is_err());
    }

    #[test]
    fn cache_sizes() {
        assert_eq!(parse_cache_size("48K"), Some(48 * 1024));
        assert_eq!(parse_cache_size("32M"), Some(32 * 1024 * 1024));
        assert_eq!(parse_cache_size("512"), Some(512));
        assert_eq!(parse_cache_size("x"), None);
        assert_eq!(parse_cache_size(""), None);
    }

    #[test]
    fn hybrid_classes_from_intel_lists() {
        let m = Machine::new();
        m.write("sys/devices/cpu_core/cpus", "0-1\n");
        m.write("sys/devices/cpu_atom/cpus", "2-3\n");
        let c = detect_classes(&m.fs(), &[0, 1, 2, 3]);
        assert_eq!(c[&0], CoreClass::Performance);
        assert_eq!(c[&3], CoreClass::Efficiency);
    }

    #[test]
    fn classes_from_capacity_and_homogeneous() {
        let m = Machine::new();
        for (cpu, cap) in [(0, 1024), (1, 1024), (2, 512), (3, 300)] {
            m.write(&format!("sys/devices/system/cpu/cpu{cpu}/cpu_capacity"), &format!("{cap}\n"));
        }
        let fs = m.fs();
        let c = detect_classes(&fs, &[0, 1, 2, 3]);
        assert_eq!((c[&0], c[&2], c[&3]), (CoreClass::Performance, CoreClass::Efficiency, CoreClass::Efficiency));
        let none = detect_classes(&Fs::fixture(tempfile::tempdir().unwrap().path()), &[0, 1]);
        assert!(none.values().all(|c| *c == CoreClass::Unknown));
    }

    #[test]
    fn device_describes_the_machine() {
        let m = Machine::new();
        m.stat([100, 50, 800]);
        m.write("proc/cpuinfo", "model name\t: Test  CPU @ 3GHz\nflags\t\t: fpu vmx sse\n");
        m.write("sys/devices/cpu_core/cpus", "0\n");
        m.write("sys/devices/cpu_atom/cpus", "1\n");
        for cpu in 0..2 {
            let base = format!("sys/devices/system/cpu/cpu{cpu}");
            m.write(&format!("{base}/topology/physical_package_id"), "0\n");
            m.write(&format!("{base}/topology/core_id"), &format!("{cpu}\n"));
            m.write(&format!("{base}/cpufreq/scaling_cur_freq"), "2000000\n");
            m.write(&format!("{base}/cpufreq/cpuinfo_max_freq"), "4000000\n");
            m.write(&format!("{base}/cache/index0/level"), "1\n");
            m.write(&format!("{base}/cache/index0/type"), "Data\n");
            m.write(&format!("{base}/cache/index0/size"), "32K\n");
            m.write(&format!("{base}/cache/index3/level"), "3\n");
            m.write(&format!("{base}/cache/index3/type"), "Unified\n");
            m.write(&format!("{base}/cache/index3/size"), "8M\n");
            m.write(&format!("{base}/cache/index3/shared_cpu_list"), "0-1\n");
        }
        let mut src = m.cpu_source();
        let Probe::Available(devs) = src.probe(&ctx()) else { panic!("cpu not found") };
        let d = &devs[0];
        assert_eq!(d.subtitle, "Test CPU @ 3GHz");
        let info = |l: &str| d.info.iter().find(|f| f.label == l).map(|f| f.value.clone());
        assert_eq!(info("Logical processors").as_deref(), Some("2"));
        assert_eq!(info("Cores").as_deref(), Some("2"));
        assert_eq!(info("Maximum speed").as_deref(), Some("4.00 GHz"));
        assert_eq!(info("Virtualization").as_deref(), Some("Enabled"));
        assert_eq!(info("L1 cache").as_deref(), Some("64.0 KB"));
        assert_eq!(info("L3 cache").as_deref(), Some("8.0 MB"));
        let perf = d.series.iter().filter(|s| s.group == Some(Group::Core(CoreClass::Performance))).count();
        assert_eq!(perf, 1);
    }

    #[test]
    fn samples_follow_counter_deltas() {
        let m = Machine::new();
        m.stat([100, 0, 900]);
        m.write("proc/cpuinfo", "cpu MHz\t: 1000.0\ncpu MHz\t: 3000.0\n");
        m.write("proc/sys/fs/file-nr", "1234\t0\t99999\n");
        let mut src = m.cpu_source();
        assert!(matches!(src.probe(&ctx()), Probe::Available(_)));
        let mut out = SampleSink::new(0.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        assert_eq!(out.rows[0].1[0], 0.0);

        m.stat([300, 0, 1700]);
        let mut out = SampleSink::new(1.0);
        src.sample(Instant::now(), &Demand::default(), &mut out).unwrap();
        let v = &out.rows[0].1;
        assert!((v[0] - 20.0).abs() < 1e-3, "{v:?}");
        assert_eq!(v[2], 2000.0);
        assert_eq!(v[3], 1234.0);
        assert!((v[4] - 20.0).abs() < 1e-3);
        assert_eq!(v.len(), 4 + 2);
    }

    #[test]
    fn missing_stat_is_unsupported() {
        let m = Machine::new();
        let mut src = m.cpu_source();
        assert!(matches!(src.probe(&ctx()), Probe::Unsupported(_)));
    }
}
