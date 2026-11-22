//! Graphics engine usage reported by DRM clients through `fdinfo`.
use crate::delta::Interval;
use crate::fs::Fs;
use crate::parse::{parse_size_bytes, parse_u64};
use btm_core::model::GpuEngine;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// How many calls pass before the set of open graphics files is searched for again.
const RESCAN_EVERY: u32 = 15;

/// One graphics client (an open DRM file) of a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmClient {
    pub pdev: String,
    pub client_id: String,
    /// Busy time in nanoseconds by driver engine name.
    pub engines: Vec<(String, u64)>,
    pub dedicated: u64,
    pub shared: u64,
}

/// Parses the text of an `fdinfo` file. Files of other kinds give `None`.
pub fn parse_fdinfo(text: &str) -> Option<DrmClient> {
    let (mut driver, mut pdev, mut client_id) = (None, None, None);
    let (mut engines, mut dedicated, mut shared) = (Vec::new(), 0u64, 0u64);
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key.trim() {
            "drm-driver" => driver = Some(value.to_string()),
            "drm-pdev" => pdev = Some(value.to_string()),
            "drm-client-id" => client_id = Some(value.to_string()),
            k => {
                if let Some(name) = k.strip_prefix("drm-engine-") {
                    if !name.starts_with("capacity-") {
                        if let Some(ns) = value.split_ascii_whitespace().next().and_then(parse_u64) {
                            engines.push((name.to_string(), ns));
                        }
                    }
                } else if let Some(region) = k.strip_prefix("drm-memory-") {
                    let bytes = parse_size_bytes(value).unwrap_or(0);
                    match region {
                        "vram" | "local0" | "vram0" => dedicated += bytes,
                        "gtt" | "system" | "system0" => shared += bytes,
                        _ => {}
                    }
                }
            }
        }
    }
    driver?;
    Some(DrmClient { pdev: pdev.unwrap_or_default(), client_id: client_id.unwrap_or_default(), engines, dedicated, shared })
}

/// The engine class a driver's engine name belongs to.
pub fn normalize_engine(name: &str) -> Option<GpuEngine> {
    let eq = |word: &str| name.eq_ignore_ascii_case(word);
    let starts = |prefix: &str| name.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()));
    if eq("video-enhance") || starts("vecs") || starts("enh") {
        Some(GpuEngine::VideoEnhance)
    } else if eq("video") || starts("vcs") || starts("dec") {
        Some(GpuEngine::VideoDecode)
    } else if starts("enc") {
        Some(GpuEngine::VideoEncode)
    } else if eq("copy") || starts("bcs") || starts("dma") || eq("blitter") {
        Some(GpuEngine::Copy)
    } else if eq("compute") || starts("ccs") {
        Some(GpuEngine::Compute)
    } else if ["render", "gpu", "3d", "fragment", "vertex", "bin", "rendering"].into_iter().any(eq) || starts("gfx") || starts("rcs") {
        Some(GpuEngine::ThreeD)
    } else {
        None
    }
}

/// The id of the series that carries an engine class.
pub fn engine_series_id(e: GpuEngine) -> &'static str {
    match e {
        GpuEngine::ThreeD => "engine.3d",
        GpuEngine::Compute => "engine.compute",
        GpuEngine::Copy => "engine.copy",
        GpuEngine::VideoDecode => "engine.video_decode",
        GpuEngine::VideoEncode => "engine.video_encode",
        GpuEngine::VideoEnhance => "engine.video_enhance",
    }
}

/// Finds graphics clients among the processes this user may inspect.
struct Scanner {
    fs: Fs,
    fds: HashMap<u32, Vec<String>>,
    calls: u32,
}

impl Scanner {
    fn rescan(&mut self) {
        self.fds.clear();
        for pid in self.fs.list_pids().unwrap_or_default() {
            let mut open = Vec::new();
            for fd in self.fs.list_proc(&format!("{pid}/fd")).unwrap_or_default() {
                let is_drm = self
                    .fs
                    .read_proc_link(&format!("{pid}/fd/{fd}"))
                    .is_ok_and(|t| t.to_string_lossy().starts_with("/dev/dri/"));
                if is_drm {
                    open.push(fd);
                }
            }
            if !open.is_empty() {
                self.fds.insert(pid, open);
            }
        }
    }

    fn clients(&mut self) -> Vec<(u32, DrmClient)> {
        if self.calls % RESCAN_EVERY == 0 {
            self.rescan();
        }
        self.calls = self.calls.wrapping_add(1);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (pid, fds) in &self.fds {
            for fd in fds {
                let Some(text) = self.fs.read_proc_opt(&format!("{pid}/fdinfo/{fd}")) else { continue };
                if let Some(c) = parse_fdinfo(&text) {
                    if seen.insert((*pid, c.client_id.clone(), c.pdev.clone())) {
                        out.push((*pid, c));
                    }
                }
            }
        }
        out
    }
}

/// Utilization of one graphics device, summed over the visible clients.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuUsage {
    pub engines: HashMap<GpuEngine, f32>,
    pub dedicated: u64,
    pub shared: u64,
}

/// Busiest engine of a process.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessGpu {
    pub pdev: String,
    pub engine: GpuEngine,
    pub percent: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrmTick {
    pub per_gpu: HashMap<String, GpuUsage>,
    pub per_process: HashMap<u32, ProcessGpu>,
}

pub struct DrmTracker {
    scanner: Scanner,
    prev: HashMap<(u32, String, String), u64>,
    interval: Interval,
}

impl DrmTracker {
    pub fn new(fs: Fs) -> Self {
        DrmTracker { scanner: Scanner { fs, fds: HashMap::new(), calls: 0 }, prev: HashMap::new(), interval: Interval::default() }
    }

    /// Usage since the previous call. The first call only sets the baseline.
    pub fn tick(&mut self, now: Instant) -> DrmTick {
        let wall_ns = self.interval.advance(now).map_or(0.0, |secs| secs * 1e9);
        let mut seen = HashMap::new();
        let mut by_process: HashMap<(u32, String, GpuEngine), u64> = HashMap::new();
        let mut by_gpu: HashMap<(String, GpuEngine), u64> = HashMap::new();
        let mut instances: HashMap<(String, GpuEngine), HashSet<String>> = HashMap::new();
        let mut tick = DrmTick::default();
        for (pid, client) in self.scanner.clients() {
            let usage = tick.per_gpu.entry(client.pdev.clone()).or_default();
            usage.dedicated += client.dedicated;
            usage.shared += client.shared;
            for (name, ns) in &client.engines {
                let Some(class) = normalize_engine(name) else { continue };
                let key = (pid, client.client_id.clone(), name.clone());
                let delta = match self.prev.get(&key) {
                    Some(before) if wall_ns > 0.0 => ns.saturating_sub(*before),
                    _ => 0,
                };
                seen.insert(key, *ns);
                *by_process.entry((pid, client.pdev.clone(), class)).or_default() += delta;
                *by_gpu.entry((client.pdev.clone(), class)).or_default() += delta;
                instances.entry((client.pdev.clone(), class)).or_default().insert(name.clone());
            }
        }
        if wall_ns > 0.0 {
            for ((pdev, class), ns) in by_gpu {
                let n = instances.get(&(pdev.clone(), class)).map_or(1, |s| s.len().max(1));
                let pct = (ns as f64 / (wall_ns * n as f64) * 100.0).clamp(0.0, 100.0) as f32;
                tick.per_gpu.entry(pdev).or_default().engines.insert(class, pct);
            }
            for ((pid, pdev, class), ns) in by_process {
                let percent = (ns as f64 / wall_ns * 100.0).clamp(0.0, 100.0) as f32;
                // Equal shares (e.g. an idle client) resolve the same way every tick so the label is stable.
                let better = tick.per_process.get(&pid).is_none_or(|p| percent > p.percent || (percent == p.percent && (class as u8) < (p.engine as u8)));
                if better {
                    tick.per_process.insert(pid, ProcessGpu { pdev, engine: class, percent });
                }
            }
        }
        self.prev = seen;
        tick
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const AMD: &str = "pos:\t0\nflags:\t02\ndrm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-pdev:\t0000:03:00.0\n\
        drm-memory-vram:\t2048 KiB\ndrm-memory-gtt:\t1024 KiB\ndrm-engine-gfx:\t{GFX} ns\ndrm-engine-dec:\t0 ns\n\
        drm-engine-capacity-gfx:\t1\n";

    fn amd(gfx: u64) -> String {
        AMD.replace("{GFX}", &gfx.to_string())
    }

    #[test]
    fn parses_clients() {
        let c = parse_fdinfo(&amd(500)).unwrap();
        assert_eq!((c.pdev.as_str(), c.client_id.as_str()), ("0000:03:00.0", "7"));
        assert_eq!(c.engines, vec![("gfx".to_string(), 500), ("dec".to_string(), 0)]);
        assert_eq!((c.dedicated, c.shared), (2048 * 1024, 1024 * 1024));
        assert_eq!(parse_fdinfo("pos:\t0\nflags:\t02\n"), None);
    }

    #[test]
    fn engine_names_map_to_classes() {
        let cases = [
            ("render", GpuEngine::ThreeD),
            ("gfx", GpuEngine::ThreeD),
            ("rcs0", GpuEngine::ThreeD),
            ("copy", GpuEngine::Copy),
            ("dma", GpuEngine::Copy),
            ("bcs0", GpuEngine::Copy),
            ("video", GpuEngine::VideoDecode),
            ("dec_1", GpuEngine::VideoDecode),
            ("vcs1", GpuEngine::VideoDecode),
            ("enc_0", GpuEngine::VideoEncode),
            ("video-enhance", GpuEngine::VideoEnhance),
            ("vecs0", GpuEngine::VideoEnhance),
            ("compute", GpuEngine::Compute),
            ("ccs0", GpuEngine::Compute),
        ];
        for (name, class) in cases {
            assert_eq!(normalize_engine(name), Some(class), "{name}");
        }
        assert_eq!(normalize_engine("mystery"), None);
    }

    fn machine(gfx: u64) -> (tempfile::TempDir, Fs) {
        let dir = tempfile::tempdir().unwrap();
        let fd_dir = dir.path().join("proc/42/fd");
        std::fs::create_dir_all(&fd_dir).unwrap();
        std::os::unix::fs::symlink("/dev/dri/renderD128", fd_dir.join("9")).unwrap();
        std::os::unix::fs::symlink("/dev/null", fd_dir.join("3")).unwrap();
        let info = dir.path().join("proc/42/fdinfo");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::write(info.join("9"), amd(gfx)).unwrap();
        let fs = Fs::fixture(dir.path());
        (dir, fs)
    }

    #[test]
    fn usage_is_the_busy_time_share() {
        let (dir, fs) = machine(1_000);
        let mut t = DrmTracker::new(fs);
        let t0 = Instant::now();
        let first = t.tick(t0);
        assert!(first.per_process.is_empty());
        assert_eq!(first.per_gpu["0000:03:00.0"].dedicated, 2048 * 1024);

        std::fs::write(dir.path().join("proc/42/fdinfo/9"), amd(1_000 + 500_000_000)).unwrap();
        let second = t.tick(t0 + Duration::from_secs(2));
        let p = &second.per_process[&42];
        assert_eq!(p.engine, GpuEngine::ThreeD);
        assert!((p.percent - 25.0).abs() < 1e-3, "{p:?}");
        let g = &second.per_gpu["0000:03:00.0"];
        assert!((g.engines[&GpuEngine::ThreeD] - 25.0).abs() < 1e-3);
        assert_eq!(g.engines[&GpuEngine::VideoDecode], 0.0);
    }

    #[test]
    fn machines_without_graphics_clients_are_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("proc/1/fd")).unwrap();
        let mut t = DrmTracker::new(Fs::fixture(dir.path()));
        assert_eq!(t.tick(Instant::now()), DrmTick::default());
    }
}
