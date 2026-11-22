//! Dev tool: prints platform snapshots, history stats; records/replays. Used throughout later phases.
use btm_core::demand::Demand;
use btm_core::model::{Device, Unit};
use btm_core::snapshot::{Frame, Snapshot};
use btm_core::units::*;
use btm_platform::{CollectorCore, PlatformChoice};
use btm_platform_fake::replay::Recorder;
use clap::Parser;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(version, args_override_self = true)]
struct Args {
    #[arg(long)]
    fake: bool,
    /// Use the live platform (the default).
    #[arg(long, overrides_with_all = ["replay", "recorded"])]
    linux: bool,
    /// Override the detected service manager.
    #[arg(long, value_name = "ID")]
    service_backend: Option<String>,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Replay process and performance data captured with --record for debugging.
    #[arg(long, overrides_with = "recorded", value_name = "FILE")]
    replay: Option<PathBuf>,
    #[arg(long, value_name = "DIR")]
    recorded: Option<PathBuf>,
    #[arg(long, default_value_t = 3)]
    ticks: u32,
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    interval: f32,
    #[arg(long)]
    dump: bool,
    /// Record process and performance data for debugging.
    #[arg(long, value_name = "FILE")]
    record: Option<PathBuf>,
    /// Print timing statistics instead of every snapshot.
    #[arg(long)]
    bench: bool,
    /// With `--bench`: fail when the median tick takes longer than this many microseconds.
    #[arg(long)]
    max_median_us: Option<u64>,
}

impl Args {
    fn choice(&self) -> PlatformChoice {
        if self.fake {
            PlatformChoice::Fake { seed: self.seed, cpus: None }
        } else if let Some(path) = &self.replay {
            PlatformChoice::Replay(path.clone())
        } else if let Some(path) = &self.recorded {
            PlatformChoice::Recorded(path.clone())
        } else {
            PlatformChoice::Auto
        }
    }
}

fn fmt_value(u: Unit, v: f32) -> String {
    match u {
        Unit::Percent => format_percent(v),
        Unit::Bytes => format_bytes(v.max(0.0) as u64),
        Unit::BytesPerSec => format_rate_bytes(v as f64),
        Unit::Watts => format_watts(v),
        Unit::Celsius => format_celsius(v),
        Unit::Rpm => format!("{v:.0} RPM"),
        Unit::Mhz => format_mhz(v),
        Unit::Count => format!("{v:.1}"),
    }
}

fn print_snapshot(s: &Snapshot, dump: bool) {
    println!("== tick {} (t = {:.1}s, collect {} us: metrics {} us, processes {} us)", s.seq, s.t, s.timing.total_us, s.timing.metrics_us, s.timing.processes_us);
    let p = &s.processes;
    println!(
        "   processes: {}  threads: {}  CPU {}  Memory {}  Disk {}  Network {}  GPU {}",
        p.rows.len(), p.total_threads, format_percent(p.total_cpu_pct), format_percent(p.total_mem_pct),
        format_percent(p.total_disk_pct.unwrap_or(0.0)), format_percent(p.total_net_pct.unwrap_or(0.0)), format_percent(p.total_gpu_pct.unwrap_or(0.0))
    );
    let mut top: Vec<_> = p.rows.iter().collect();
    top.sort_by(|a, b| b.cpu_pct.total_cmp(&a.cpu_pct));
    for r in top.iter().take(5) {
        println!("     {:>6} {:<22} cpu {:>6} mem {:>10}", r.key.pid, r.name, format_percent(r.cpu_pct), format_bytes(r.mem_bytes));
    }
    println!("   services: {}  startup entries: {}", s.services.len(), s.startup.len());
    for d in s.devices.iter() {
        let est = if s.estimated.contains(&d.id) { "~" } else { "" };
        let vals = s.latest_for(&d.id);
        let first = vals.and_then(|v| v.first().map(|x| fmt_value(d.series[0].unit, *x))).unwrap_or_else(|| "-".into());
        println!("   [{:<8}] {:<26} {}{}", format!("{:?}", d.kind), d.title, est, first);
        if dump {
            dump_device(d, vals.unwrap_or(&[]));
        }
    }
    let h = s.history.read().unwrap();
    println!("   history: {} devices, {} points", h.len(), h.total_points());
}

fn dump_device(d: &Device, vals: &[f32]) {
    for (sd, v) in d.series.iter().zip(vals) {
        println!("        {:<26} {}", sd.label, fmt_value(sd.unit, *v));
    }
}

/// `p` in `0.0..=1.0` of an ascending list.
fn percentile(sorted: &[u64], p: f64) -> u64 {
    let last = sorted.len().saturating_sub(1);
    sorted.get(((last as f64) * p).round() as usize).copied().unwrap_or(0)
}

/// Collects `ticks` snapshots, prints how long they took and returns the median in microseconds.
fn bench(core: &mut CollectorCore, ticks: u32) -> u64 {
    let demand = Demand::default();
    let start = Instant::now();
    // The first tick only sets the baseline that rates are computed against.
    let mut last = core.tick(start.elapsed().as_secs_f32(), Instant::now(), &demand);
    let mut totals = Vec::new();
    let mut processes = Vec::new();
    for _ in 0..ticks {
        last = core.tick(start.elapsed().as_secs_f32(), Instant::now(), &demand);
        totals.push(last.timing.total_us);
        processes.push(last.timing.processes_us);
    }
    totals.sort_unstable();
    processes.sort_unstable();
    println!("processes: {}", last.processes.rows.len());
    println!(
        "tick us: min {} median {} p95 {} max {}",
        totals.first().copied().unwrap_or(0),
        percentile(&totals, 0.5),
        percentile(&totals, 0.95),
        totals.last().copied().unwrap_or(0)
    );
    println!("process table us: median {} p95 {}", percentile(&processes, 0.5), percentile(&processes, 0.95));
    percentile(&totals, 0.5)
}

fn main() {
    let args = Args::parse();
    let service_backend = btm_platform::service_backend(args.service_backend.as_deref()).unwrap_or_else(|e| {
        eprintln!("btm-cli: {e}");
        std::process::exit(2);
    });
    let platform = match btm_platform::detect_with_services(&args.choice(), service_backend.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("btm-cli: {e}");
            std::process::exit(1);
        }
    };
    println!("platform: {}", platform.name());
    let mut core = CollectorCore::new(&*platform);
    for h in &core.hidden {
        println!("hidden source: {h}");
    }
    if args.bench {
        let median = bench(&mut core, args.ticks.max(1));
        if let Some(limit) = args.max_median_us.filter(|limit| median > *limit) {
            eprintln!("btm-cli: median tick {median} us exceeds the limit of {limit} us");
            std::process::exit(1);
        }
        return;
    }
    let devices = core.devices();
    let mut recorder = args.record.as_ref().map(|p| {
        let svc = Vec::new();
        Recorder::create(p, devices.to_vec(), svc, Vec::new()).unwrap_or_else(|e| {
            eprintln!("btm-cli: cannot create {}: {e}", p.display());
            std::process::exit(1)
        })
    });
    let demand = Demand::default();
    let start = Instant::now();
    for _ in 0..args.ticks {
        let snap = core.tick(start.elapsed().as_secs_f32(), Instant::now(), &demand);
        print_snapshot(&snap, args.dump);
        if let Some(r) = recorder.as_mut() {
            let frame = Frame { t: snap.t, samples: snap.latest.to_vec(), processes: (*snap.processes).clone() };
            if let Err(e) = r.write_frame(&frame) {
                eprintln!("btm-cli: record failed: {e}");
                std::process::exit(1);
            }
        }
        if args.interval > 0.0 {
            std::thread::sleep(Duration::from_secs_f32(args.interval));
        }
    }
    if let Some(r) = recorder {
        let _ = r.finish();
    }
}
