//! How much of each logical processor one process is using.
use crate::cpu::StatTimes;
use crate::details::denied;
use crate::fs::Fs;
use crate::parse::{find_value, parse_cpu_list, parse_u64, StatLine};
use btm_core::process::ProcKey;
use btm_core::traits::{CoreUsage, DetailBody};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

/// Readings closer together than this show the previous result, which keeps rates steady.
const MIN_WINDOW: Duration = Duration::from_millis(250);

struct Sample {
    key: ProcKey,
    at: Instant,
    /// Cpu time of each thread, in clock ticks.
    ticks: HashMap<u64, u64>,
    shown: Vec<CoreUsage>,
}

/// Turns successive readings of a process into per-processor usage.
#[derive(Default)]
pub struct CoreUsageTracker {
    last: RefCell<Option<Sample>>,
}

impl CoreUsageTracker {
    pub fn sample(&self, fs: &Fs, clk_tck: u64, key: ProcKey) -> DetailBody {
        let pid = key.pid;
        let status = match fs.read_proc(&format!("{pid}/status")) {
            Ok(s) => s,
            Err(e) => return denied("The processor affinity", &e),
        };
        let allowed = find_value(&status, "Cpus_allowed_list").and_then(|l| parse_cpu_list(l).ok()).unwrap_or_default();
        let names = match fs.list_proc(&format!("{pid}/task")) {
            Ok(n) => n,
            Err(e) => return denied("The processor affinity", &e),
        };
        // (thread, cpu time in ticks, processor it last ran on)
        let threads: Vec<(u64, u64, u32)> = names
            .iter()
            .filter_map(|n| parse_u64(n))
            .filter_map(|tid| {
                let text = fs.read_proc_opt(&format!("{pid}/task/{tid}/stat"))?;
                let line = StatLine::parse(&text)?;
                let f: Vec<&str> = line.fields().collect();
                let ticks = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
                Some((tid, ticks, f.get(36)?.parse().ok()?))
            })
            .collect();

        let now = Instant::now();
        let mut last = self.last.borrow_mut();
        let prev = last.as_ref().filter(|p| p.key == key);
        if let Some(p) = prev.filter(|p| now.duration_since(p.at) < MIN_WINDOW) {
            return DetailBody::CoreUsage(p.shown.clone());
        }
        let window = prev.map(|p| now.duration_since(p.at).as_secs_f64() * clk_tck.max(1) as f64);
        let mut busy: HashMap<u32, f64> = HashMap::new();
        for &(tid, ticks, cpu) in &threads {
            let used = prev.and_then(|p| p.ticks.get(&tid)).map_or(0, |before| ticks.saturating_sub(*before));
            *busy.entry(cpu).or_default() += window.map_or(0.0, |w| used as f64 / w * 100.0);
        }

        let online: BTreeSet<u32> = match fs.read_proc("stat").and_then(|t| StatTimes::parse(&t)) {
            Ok(times) => times.cpus.iter().map(|c| c.0).collect(),
            Err(_) => allowed.iter().copied().chain(busy.keys().copied()).collect(),
        };
        let shown: Vec<CoreUsage> = online
            .into_iter()
            .map(|cpu| {
                let bound = allowed.contains(&cpu) || busy.contains_key(&cpu);
                CoreUsage { cpu, percent: bound.then(|| busy.get(&cpu).copied().unwrap_or(0.0).min(100.0) as f32) }
            })
            .collect();
        *last = Some(Sample { key, at: now, ticks: threads.iter().map(|&(tid, ticks, _)| (tid, ticks)).collect(), shown: shown.clone() });
        DetailBody::CoreUsage(shown)
    }
}
