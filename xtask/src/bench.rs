//! `cargo xtask bench`: times the collector over a generated process table and fails when a tick
//! takes longer than the budget. The table is synthetic so results compare across machines.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str = "usage: cargo xtask bench [--procs N] [--ticks N] [--max-median-ms MS]";

const DEFAULT_PROCS: u32 = 2000;
const DEFAULT_TICKS: u32 = 50;
/// Keeps the process table within the idle CPU budget at the Normal update speed.
const DEFAULT_MAX_MEDIAN_MS: u64 = 15;

struct Options {
    procs: u32,
    ticks: u32,
    max_median_ms: u64,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        procs: DEFAULT_PROCS,
        ticks: DEFAULT_TICKS,
        max_median_ms: DEFAULT_MAX_MEDIAN_MS,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut number = |name: &str| -> Result<u64, String> {
            it.next()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| format!("{name} needs a number\n{USAGE}"))
        };
        match arg.as_str() {
            "--procs" => {
                o.procs = number("--procs")?.try_into().map_err(|_| "--procs is too large")?
            }
            "--ticks" => {
                o.ticks = number("--ticks")?.try_into().map_err(|_| "--ticks is too large")?
            }
            "--max-median-ms" => o.max_median_ms = number("--max-median-ms")?,
            other => return Err(format!("unknown argument: {other}\n{USAGE}")),
        }
    }
    Ok(o)
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, text)
}

/// Writes a machine with `procs` processes in a shallow tree under `root/proc`.
fn generate(root: &Path, procs: u32) -> io::Result<()> {
    let proc = root.join("proc");
    write(&proc.join("stat"), "cpu  1000 0 0 9000 0 0 0 0 0 0\ncpu0 500 0 0 4500 0 0 0 0 0 0\n")?;
    write(&proc.join("meminfo"), "MemTotal:  16384000 kB\nMemFree: 1 kB\n")?;
    for pid in 1..=procs {
        let ppid = if pid == 1 { 0 } else { (pid / 4).max(1) };
        let dir = proc.join(pid.to_string());
        let stat = format!(
            "{pid} (proc{pid}) S {ppid} 0 0 0 0 0 0 0 0 {} 0 0 0 20 0 2 0 {} 0 0 0\n",
            pid % 500,
            u64::from(pid) * 10
        );
        write(&dir.join("stat"), &stat)?;
        write(&dir.join("status"), "Name:\tproc\nUid:\t1000\t1000\n")?;
        write(&dir.join("statm"), "5000 1000 400 0 0 0 0\n")?;
        write(&dir.join("cmdline"), &format!("/usr/bin/proc{pid}\0--flag\0"))?;
    }
    Ok(())
}

fn fixture_dir() -> PathBuf {
    std::env::temp_dir().join(format!("btm-bench-{}", std::process::id()))
}

#[path = "../../crates/btm-ui/src/sunburst.rs"]
mod sunburst;

fn diskmap() -> bool {
    use btm_core::diskmap::*;
    use std::{collections::HashMap, hint::black_box, time::Instant};

    let start = Instant::now();
    let tree = btm_platform_fake::diskscan::synthetic(7, "/".into(), 1_000_000, 16, false);
    let build_ms = start.elapsed().as_secs_f64() * 1000.0;
    let p = Params::new(1000.0);
    let (a, b) = (View::of(&tree, 0), View::of(&tree, tree.children(0)[0]));
    let cache = FileCache::default();
    let (mut slices, mut want) = (Vec::new(), Vec::new());
    let mut union = HashMap::new();
    let mut collect_ms = 0.0_f64;
    for view in [a, b] {
        for _ in 0..20 {
            let start = Instant::now();
            collect(&tree, &cache, &view, &p, &mut slices, &mut want);
            collect_ms = collect_ms.max(start.elapsed().as_secs_f64() * 1000.0);
            union.extend(slices.iter().map(|s| (s.key, *s)));
        }
    }
    let mut buffer = String::new();
    let mut frame_ms = 0.0_f64;
    for frame in 0..60 {
        let start = Instant::now();
        let view = zoom(&a, &b, ease(frame as f32 / 59.0));
        for s in union.values() {
            if let Some(placed) = place(s, &view, &p) {
                sunburst::path(&mut buffer, placed, p.side);
                black_box(&buffer);
            }
        }
        frame_ms = frame_ms.max(start.elapsed().as_secs_f64() * 1000.0);
    }
    println!("Diskmap: {} folders built in {build_ms:.1} ms; collect max {collect_ms:.3} ms; frame max {frame_ms:.3} ms ({} union slices)",tree.len(),union.len());
    collect_ms < 1.0 && frame_ms < 6.0
}

pub fn run(args: &[String]) -> bool {
    if args == ["diskmap"] {
        return diskmap();
    }
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return false;
        }
    };
    let dir = fixture_dir();
    let _ = fs::remove_dir_all(&dir);
    if let Err(e) = generate(&dir, opts.procs) {
        eprintln!("cannot generate the benchmark machine in {}: {e}", dir.display());
        return false;
    }
    let ticks = opts.ticks.to_string();
    let limit_us = (opts.max_median_ms * 1000).to_string();
    let ok = Command::new("cargo")
        .args(["run", "--release", "-q", "-p", "btm-cli", "--", "--recorded"])
        .arg(&dir)
        .args(["--bench", "--ticks", &ticks, "--max-median-us", &limit_us])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = fs::remove_dir_all(&dir);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_parsing() {
        let args = |v: &[&str]| parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let o = args(&[]).unwrap();
        assert_eq!(
            (o.procs, o.ticks, o.max_median_ms),
            (DEFAULT_PROCS, DEFAULT_TICKS, DEFAULT_MAX_MEDIAN_MS)
        );
        let o = args(&["--procs", "10", "--ticks", "3", "--max-median-ms", "7"]).unwrap();
        assert_eq!((o.procs, o.ticks, o.max_median_ms), (10, 3, 7));
        assert!(args(&["--procs"]).is_err());
        assert!(args(&["--bogus"]).is_err());
    }

    #[test]
    fn generates_a_process_table() {
        let dir = std::env::temp_dir().join(format!("btm-bench-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        generate(&dir, 5).unwrap();
        assert!(dir.join("proc/stat").exists());
        assert!(dir.join("proc/5/cmdline").exists());
        assert!(!dir.join("proc/6").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
