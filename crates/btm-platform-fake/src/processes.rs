//! 500-process synthetic tree: kernel threads, daemons, a 20-child browser, an editor, terminals.
use crate::machine::TOTAL_MEM;
use crate::rng::{hash01, signal01, Rng};
use btm_core::demand::{Demand, DetailSection};
use btm_core::process::*;
use btm_core::traits::*;
use std::collections::HashMap;
use std::time::Instant;

pub const SELF_UID: u32 = 1000;

struct Spec {
    row: ProcessRow,
    /// Relative CPU appetite, 0..1.
    weight: f32,
    gpu: bool,
}

pub struct FakeProcessSource {
    seed: u64,
    specs: Vec<Spec>,
    trend: Vec<f32>,
    last_t: f32,
}

fn spec(pid: u32, ppid: u32, name: &str, cmd: &str, user: &str, group: ProcessGroup, weight: f32) -> Spec {
    let mut r = ProcessRow::basic(pid, ppid, name);
    r.cmdline = cmd.to_string();
    r.exe = Some(format!("/usr/bin/{}", name.split_whitespace().next().unwrap_or(name)));
    r.user = user.to_string();
    r.uid = if user == "root" { 0 } else if user == "user" { SELF_UID } else { 100 };
    r.group = group;
    r.state = 'S';
    r.threads = 1 + (pid % 9);
    r.key = ProcKey::new(pid, 1_000 + pid as u64 * 37);
    Spec { row: r, weight, gpu: false }
}

/// Parent table `(pid, ppid)` for the controller's tree signalling.
pub fn parent_table(seed: u64) -> Vec<(Pid, Pid)> {
    build_specs(seed).iter().map(|s| (s.row.key.pid, s.row.ppid)).collect()
}

/// Process id of the first process with each name.
pub fn pids_by_name(seed: u64) -> HashMap<String, Pid> {
    let mut pids = HashMap::new();
    for s in build_specs(seed) {
        pids.entry(s.row.name).or_insert(s.row.key.pid);
    }
    pids
}

fn next_pid(rng: &mut Rng, pid: &mut u32) -> u32 {
    *pid += 1 + (rng.next_u64() % 5) as u32;
    *pid
}

fn build_specs(seed: u64) -> Vec<Spec> {
    let mut rng = Rng::new(seed ^ 0xBEEF);
    let mut v: Vec<Spec> = Vec::new();
    let bg = ProcessGroup::Background;
    let app = ProcessGroup::App;

    v.push(spec(1, 0, "systemd", "/sbin/init", "root", bg, 0.02));
    let mut kt = spec(2, 0, "kthreadd", "", "root", bg, 0.0);
    kt.row.is_kernel_thread = true;
    v.push(kt);
    for i in 0..60u32 {
        let name = match i % 4 {
            0 => format!("kworker/{}:{}", i / 4, i % 3),
            1 => format!("ksoftirqd/{}", i / 4),
            2 => format!("rcu_gp{}", i),
            _ => format!("migration/{}", i / 4),
        };
        let mut s = spec(3 + i, 2, &name, "", "root", bg, 0.01);
        s.row.is_kernel_thread = true;
        v.push(s);
    }
    let mut pid = 100u32;
    let daemons = [
        "systemd-journald", "systemd-udevd", "dbus-daemon", "NetworkManager", "polkitd", "wpa_supplicant",
        "avahi-daemon", "cupsd", "bluetoothd", "upowerd", "udisksd", "colord", "gdm", "rtkit-daemon",
        "systemd-logind", "systemd-resolved", "systemd-timesyncd", "cron", "rsyslogd", "sshd", "chronyd",
        "accounts-daemon", "thermald", "irqbalance", "switcheroo-control", "fwupd", "packagekitd", "snapd",
        "dockerd", "containerd", "libvirtd", "smartd", "tlp", "gsd-power", "gsd-media-keys", "gsd-color",
    ];
    for d in daemons {
        let p = next_pid(&mut rng, &mut pid);
        v.push(spec(p, 1, d, &format!("/usr/lib/{d}/{d} --daemon"), "root", bg, 0.04));
    }
    // user session
    let sess = next_pid(&mut rng, &mut pid);
    v.push(spec(sess, 1, "systemd --user", "/lib/systemd/systemd --user", "user", bg, 0.01));
    let shell_pid = next_pid(&mut rng, &mut pid);
    let mut shell = spec(shell_pid, sess, "gnome-shell", "/usr/bin/gnome-shell", "user", app, 0.25);
    shell.gpu = true;
    v.push(shell);
    for d in ["pipewire", "pipewire-pulse", "wireplumber", "dbus-daemon", "gvfsd", "ibus-daemon", "xdg-desktop-portal", "at-spi2-registryd", "tracker-miner-fs"] {
        let p = next_pid(&mut rng, &mut pid);
        v.push(spec(p, sess, d, &format!("/usr/bin/{d}"), "user", bg, 0.03));
    }
    // browser: main + gpu + utility + 20 content processes
    let ff = next_pid(&mut rng, &mut pid);
    let mut main = spec(ff, sess, "firefox", "/usr/lib/firefox/firefox", "user", app, 0.35);
    main.gpu = true;
    v.push(main);
    for (n, extra) in [("Socket Process", 0.02), ("Privileged Cont", 0.03), ("RDD Process", 0.05), ("Utility Process", 0.02), ("Isolated Web Co", 0.2)] {
        let p = next_pid(&mut rng, &mut pid);
        v.push(spec(p, ff, n, &format!("/usr/lib/firefox/firefox -contentproc {n}"), "user", app, extra));
    }
    for i in 0..20 {
        let p = next_pid(&mut rng, &mut pid);
        let mut s = spec(p, ff, "Web Content", &format!("/usr/lib/firefox/firefox -contentproc -childID {i} tab"), "user", app, 0.1 + 0.2 * rng.next_f32());
        s.gpu = i % 5 == 0;
        v.push(s);
    }
    // editor with helpers
    let code = next_pid(&mut rng, &mut pid);
    v.push(spec(code, sess, "code", "/usr/share/code/code --no-sandbox", "user", app, 0.2));
    for n in ["code (zygote)", "code (gpu-process)", "code (renderer)", "code (utility)", "code-server", "rust-analyzer", "node (ext host)", "node (pty host)"] {
        let p = next_pid(&mut rng, &mut pid);
        v.push(spec(p, code, n, &format!("/usr/share/code/{n}"), "user", app, 0.08));
    }
    // terminals + shells + children
    for t in 0..3 {
        let term = next_pid(&mut rng, &mut pid);
        v.push(spec(term, sess, "gnome-terminal-", "/usr/libexec/gnome-terminal-server", "user", app, 0.03));
        let sh = next_pid(&mut rng, &mut pid);
        v.push(spec(sh, term, "bash", "bash --login", "user", app, 0.0));
        if t == 0 {
            let c = next_pid(&mut rng, &mut pid);
            v.push(spec(c, sh, "cargo", "cargo build --release", "user", app, 0.4));
            let r = next_pid(&mut rng, &mut pid);
            v.push(spec(r, c, "rustc", "rustc --crate-name btm_core", "user", app, 0.6));
        }
    }
    for n in ["spotify", "slack", "thunderbird", "nautilus", "libreoffice", "vlc", "steam"] {
        let p = next_pid(&mut rng, &mut pid);
        let mut s = spec(p, sess, n, &format!("/usr/bin/{n}"), "user", app, 0.07);
        s.gpu = n == "vlc" || n == "steam";
        v.push(s);
    }
    // filler workers up to 500
    let mut i = 0;
    while v.len() < 500 {
        let p = next_pid(&mut rng, &mut pid);
        let parent = if i % 3 == 0 { sess } else { 1 };
        v.push(spec(p, parent, &format!("worker-{i}"), &format!("/usr/lib/worker/worker {i}"), if parent == 1 { "root" } else { "user" }, bg, 0.01));
        i += 1;
    }
    v
}

impl FakeProcessSource {
    pub fn new(seed: u64) -> Self {
        let specs = build_specs(seed);
        let n = specs.len();
        FakeProcessSource { seed, specs, trend: vec![0.0; n], last_t: f32::NEG_INFINITY }
    }
    pub fn len(&self) -> usize {
        self.specs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }
}

impl ProcessSource for FakeProcessSource {
    fn tick(&mut self, _now: Instant, t: f32, _demand: &Demand) -> ProcessSnapshot {
        let dt = if self.last_t.is_finite() { (t - self.last_t).max(0.0) } else { 1.0 };
        self.last_t = t;
        let alpha = (dt / 120.0).clamp(0.0, 1.0); // ~2 minute trailing average
        let mut rows = Vec::with_capacity(self.specs.len());
        let mut total_cpu = 0.0f32;
        let mut total_mem = 0u64;
        let mut total_gpu = 0.0f32;
        let mut total_disk = 0.0f64;
        let mut total_net = 0.0f64;
        let mut total_threads = 0u32;
        for (i, s) in self.specs.iter().enumerate() {
            let pid = s.row.key.pid as u64;
            let sig = signal01(self.seed, pid, t, 15.0 + (pid % 40) as f32);
            let mut r = s.row.clone();
            r.cpu_pct = (s.weight * 12.0 * sig.powf(2.5)).min(100.0);
            r.cpu_time_secs = (t * (r.cpu_pct / 100.0 + 0.001) * 24.0) as u64 + pid % 500;
            r.runtime_secs = t as u64 + 30 + (pid * 7919) % 400_000;
            let mem_base = 4.0e6 + hash01(self.seed, pid) as f64 * if s.weight > 0.1 { 600.0e6 } else { 40.0e6 };
            r.mem_bytes = if r.is_kernel_thread { 0 } else { (mem_base * (0.9 + 0.2 * sig as f64)) as u64 };
            let own = r.uid == SELF_UID;
            r.disk_bps = own.then(|| (20.0e6 * sig.powf(4.0) as f64) * s.weight as f64);
            r.net_bps = (own && s.row.name.contains("Web")).then(|| 3.0e6 * sig.powf(3.0) as f64);
            r.gpu_pct = s.gpu.then(|| 40.0 * sig.powf(2.0));
            r.gpu_engine = s.gpu.then(|| "GPU 0 \u{2013} 3D".to_string());
            let frac = (r.cpu_pct / 100.0).min(1.0) * 0.8 + r.gpu_pct.unwrap_or(0.0) / 100.0 * 0.2;
            r.power_fraction = Some(frac);
            self.trend[i] += (frac - self.trend[i]) * alpha.max(0.02);
            r.power_trend_fraction = Some(self.trend[i]);
            r.state = if r.cpu_pct > 1.0 { 'R' } else { 'S' };
            total_cpu += r.cpu_pct;
            total_mem += r.mem_bytes;
            total_gpu += r.gpu_pct.unwrap_or(0.0);
            total_disk += r.disk_bps.unwrap_or(0.0);
            total_net += r.net_bps.unwrap_or(0.0);
            total_threads += r.threads;
            rows.push(r);
        }
        ProcessSnapshot {
            t,
            rows,
            total_threads,
            total_cpu_pct: total_cpu.min(100.0),
            total_mem_pct: (total_mem as f64 / TOTAL_MEM as f64 * 100.0) as f32,
            total_mem_bytes: total_mem,
            machine_mem_bytes: TOTAL_MEM,
            total_disk_pct: Some((total_disk / 3.0e9 * 100.0).min(100.0) as f32),
            total_net_pct: Some((total_net / 1.25e8 * 100.0).min(100.0) as f32),
            total_gpu_pct: Some(total_gpu.min(100.0)),
        }
    }

    fn details(&mut self, pid: Pid, sections: &[DetailSection]) -> Vec<DetailsSnapshot> {
        let Some(s) = self.specs.iter().find(|s| s.row.key.pid == pid) else { return vec![] };
        sections
            .iter()
            .map(|sec| DetailsSnapshot {
                key: s.row.key,
                section: *sec,
                body: match sec {
                    DetailSection::General => DetailBody::Fields(vec![
                        ("Name".into(), s.row.name.clone()),
                        ("PID".into(), pid.to_string()),
                        ("PPID".into(), s.row.ppid.to_string()),
                        ("User".into(), s.row.user.clone()),
                        ("Command line".into(), s.row.cmdline.clone()),
                    ]),
                    DetailSection::Environment if s.row.uid != SELF_UID => {
                        DetailBody::NeedsPrivilege("Environment of another user's process".into())
                    }
                    _ => DetailBody::Unavailable("Fake platform".into()),
                },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::tree::{build_visible, ExpandState, TreeOptions, VisibleKind};

    #[test]
    fn has_five_hundred_unique_processes() {
        let s = FakeProcessSource::new(1);
        assert_eq!(s.len(), 500);
        let snap = FakeProcessSource::new(1).tick(Instant::now(), 1.0, &Demand::default());
        let pids: std::collections::HashSet<_> = snap.rows.iter().map(|r| r.key.pid).collect();
        assert_eq!(pids.len(), 500);
    }

    #[test]
    fn every_parent_exists_or_is_zero() {
        let snap = FakeProcessSource::new(1).tick(Instant::now(), 1.0, &Demand::default());
        let pids: std::collections::HashSet<_> = snap.rows.iter().map(|r| r.key.pid).collect();
        for r in &snap.rows {
            assert!(r.ppid == 0 || pids.contains(&r.ppid), "{} -> {}", r.key.pid, r.ppid);
        }
    }

    #[test]
    fn browser_has_about_twenty_children_and_groups_exist() {
        let snap = FakeProcessSource::new(1).tick(Instant::now(), 1.0, &Demand::default());
        let ff = snap.rows.iter().find(|r| r.name == "firefox").unwrap();
        let kids = snap.rows.iter().filter(|r| r.ppid == ff.key.pid).count();
        assert!(kids >= 20);
        assert!(snap.rows.iter().any(|r| r.is_kernel_thread));
        assert!(snap.rows.iter().any(|r| r.uid == 0) && snap.rows.iter().any(|r| r.uid == SELF_UID));
        assert!(snap.rows.iter().any(|r| r.gpu_engine.is_some()));
    }

    #[test]
    fn deterministic_per_seed_and_time() {
        let a = FakeProcessSource::new(4).tick(Instant::now(), 3.0, &Demand::default());
        let b = FakeProcessSource::new(4).tick(Instant::now(), 3.0, &Demand::default());
        assert_eq!(a.rows, b.rows);
    }

    #[test]
    fn tree_builds_over_fake_data() {
        let snap = FakeProcessSource::new(1).tick(Instant::now(), 1.0, &Demand::default());
        let v = build_visible(&snap.rows, &TreeOptions::default(), &ExpandState::default());
        let headers = v.iter().filter(|r| matches!(r.kind, VisibleKind::GroupHeader { .. })).count();
        assert_eq!(headers, 2);
        assert!(v.len() > 10);
    }

    #[test]
    fn totals_are_sane() {
        let snap = FakeProcessSource::new(1).tick(Instant::now(), 10.0, &Demand::default());
        assert!(snap.total_cpu_pct >= 0.0 && snap.total_cpu_pct <= 100.0);
        assert!(snap.total_mem_pct > 0.0 && snap.total_mem_pct < 100.0);
    }
}
