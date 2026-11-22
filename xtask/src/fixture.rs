//! `cargo xtask record-fixture`: snapshots the parts of `/proc` and `/sys` that collectors read
//! into `tests/fixtures/<machine>/`, with hostnames, user names and MAC addresses scrubbed.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: cargo xtask record-fixture <machine> [--root DIR] [--out DIR] \
                     [--max-procs N] [--force]";

const DEFAULT_MAX_PROCS: usize = 300;
const MAX_FILE_BYTES: u64 = 1 << 20;
const HOST_PLACEHOLDER: &str = "fixture-host";
const USER_PLACEHOLDER: &str = "user";
const MAC_PLACEHOLDER: &str = "00:00:00:00:00:00\n";

/// Files under `/proc`. `*` matches within one path segment.
const PROC_FILES: &[&str] = &[
    "stat",
    "meminfo",
    "uptime",
    "loadavg",
    "cpuinfo",
    "diskstats",
    "swaps",
    "vmstat",
    "version",
    "mounts",
    "net/dev",
    "pressure/*",
    "sys/kernel/hostname",
];

/// Files under `/sys`.
const SYS_FILES: &[&str] = &[
    "devices/system/cpu/possible",
    "devices/system/cpu/present",
    "devices/system/cpu/online",
    "devices/system/cpu/offline",
    "devices/system/cpu/cpu*/online",
    "devices/system/cpu/cpu*/cpu_capacity",
    "devices/system/cpu/cpu*/topology/*",
    "devices/system/cpu/cpu*/cpufreq/*",
    "devices/system/cpu/cpu*/cache/index*/*",
    "devices/cpu_core/cpus",
    "devices/cpu_atom/cpus",
    "block/*/size",
    "block/*/removable",
    "block/*/stat",
    "block/*/queue/rotational",
    "block/*/queue/logical_block_size",
    "block/*/queue/physical_block_size",
    "block/*/device/model",
    "block/*/device/vendor",
    "class/net/*/address",
    "class/net/*/operstate",
    "class/net/*/speed",
    "class/net/*/duplex",
    "class/net/*/type",
    "class/net/*/mtu",
    "class/net/*/carrier",
    "class/drm/card*/gt_*_freq_mhz",
    "class/drm/card*/device/uevent",
    "class/drm/card*/device/vendor",
    "class/drm/card*/device/device",
    "class/drm/card*/device/revision",
    "class/drm/card*/device/gpu_busy_percent",
    "class/drm/card*/device/mem_info_*",
    "class/drm/card*/device/hwmon/hwmon*/*",
    "class/accel/accel*/device/uevent",
    "class/accel/accel*/device/vendor",
    "class/accel/accel*/device/device",
    "class/hwmon/hwmon*/name",
    "class/hwmon/hwmon*/temp*",
    "class/hwmon/hwmon*/fan*",
    "class/hwmon/hwmon*/power*",
    "class/hwmon/hwmon*/energy*",
    "class/hwmon/hwmon*/in*",
    "class/hwmon/hwmon*/curr*",
    "class/thermal/thermal_zone*/type",
    "class/thermal/thermal_zone*/temp",
    "class/thermal/cooling_device*/type",
    "class/thermal/cooling_device*/cur_state",
    "class/thermal/cooling_device*/max_state",
    "class/powercap/*/name",
    "class/powercap/*/energy_uj",
    "class/powercap/*/max_energy_range_uj",
    "class/powercap/*/*/name",
    "class/powercap/*/*/energy_uj",
    "class/powercap/*/*/max_energy_range_uj",
    "class/power_supply/*/type",
    "class/power_supply/*/status",
    "class/power_supply/*/present",
    "class/power_supply/*/technology",
    "class/power_supply/*/capacity",
    "class/power_supply/*/voltage_now",
    "class/power_supply/*/current_now",
    "class/power_supply/*/power_now",
    "class/power_supply/*/energy_*",
    "class/power_supply/*/charge_*",
];

/// Entries recorded by name only: directories stay empty and other files are created empty.
const SYS_NAMES: &[&str] = &["devices/virtual/net/*", "class/net/*/wireless"];
const DEV_NAMES: &[&str] = &["dri/*", "accel/*"];

/// Per-process files under `/proc/<pid>`.
const PROCESS_FILES: &[&str] = &["stat", "statm", "status", "comm", "cgroup", "smaps_rollup"];

/// Paths (relative to `/sys`) that are never recorded.
const SYS_EXCLUDE: &[&str] = &["block/loop*", "block/ram*"];

struct Options {
    machine: String,
    root: PathBuf,
    out: PathBuf,
    max_procs: usize,
    force: bool,
}

pub fn run(args: &[String]) -> bool {
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return false;
        }
    };
    match record(&opts) {
        Ok(summary) => {
            println!("{summary}");
            true
        }
        Err(e) => {
            eprintln!("record-fixture: {e}");
            false
        }
    }
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut machine = None;
    let mut root = PathBuf::from("/");
    let mut out = PathBuf::from("tests/fixtures");
    let mut max_procs = DEFAULT_MAX_PROCS;
    let mut force = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--root" => root = PathBuf::from(value("--root")?),
            "--out" => out = PathBuf::from(value("--out")?),
            "--max-procs" => {
                max_procs = value("--max-procs")?.parse().map_err(|_| "bad --max-procs")?
            }
            "--force" => force = true,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s if machine.is_none() => machine = Some(s.to_string()),
            s => return Err(format!("unexpected argument {s}")),
        }
    }
    let machine = machine.ok_or("missing machine name")?;
    let valid = !machine.starts_with('.')
        && machine.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !valid {
        return Err(format!("invalid machine name {machine:?}"));
    }
    Ok(Options { machine, root, out, max_procs, force })
}

fn record(opts: &Options) -> Result<String, String> {
    let dest = opts.out.join(&opts.machine);
    if dest.exists() {
        if !opts.force {
            return Err(format!("{} exists; pass --force to replace it", dest.display()));
        }
        fs::remove_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    }
    for tree in ["proc", "sys", "dev"] {
        let d = dest.join(tree);
        fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let mut rec = Recorder {
        src: opts.root.clone(),
        dest: dest.clone(),
        scrub: Scrub::detect(&opts.root),
        seen: BTreeSet::new(),
        recorded: 0,
        skipped: 0,
    };
    for pat in PROC_FILES {
        for rel in expand(&rec.tree("proc"), pat, &[]) {
            rec.file("proc", &rel);
        }
    }
    for pat in SYS_FILES {
        for rel in expand(&rec.tree("sys"), pat, SYS_EXCLUDE) {
            rec.file("sys", &rel);
        }
    }
    for pat in SYS_NAMES {
        for rel in expand(&rec.tree("sys"), pat, SYS_EXCLUDE) {
            rec.name("sys", &rel);
        }
    }
    for pat in DEV_NAMES {
        for rel in expand(&rec.tree("dev"), pat, &[]) {
            rec.name("dev", &rel);
        }
    }
    let procs = rec.processes(opts.max_procs);
    Ok(format!(
        "recorded {} files and {procs} processes into {} ({} unreadable entries skipped)",
        rec.recorded,
        dest.display(),
        rec.skipped
    ))
}

struct Recorder {
    src: PathBuf,
    dest: PathBuf,
    scrub: Scrub,
    seen: BTreeSet<String>,
    recorded: usize,
    skipped: usize,
}

impl Recorder {
    fn tree(&self, tree: &str) -> PathBuf {
        self.src.join(tree)
    }

    fn file(&mut self, tree: &str, rel: &str) {
        let key = format!("{tree}/{rel}");
        if !self.seen.insert(key.clone()) {
            return;
        }
        let src = self.tree(tree).join(rel);
        match fs::metadata(&src) {
            Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {}
            _ => return,
        }
        let Ok(bytes) = fs::read(&src) else {
            self.skipped += 1;
            return;
        };
        let bytes = self.scrub.apply(&key, bytes);
        self.write(&key, &bytes);
    }

    fn name(&mut self, tree: &str, rel: &str) {
        let key = format!("{tree}/{rel}");
        if !self.seen.insert(key.clone()) {
            return;
        }
        match fs::metadata(self.tree(tree).join(rel)) {
            Ok(m) if m.is_dir() => {
                let _ = fs::create_dir_all(self.dest.join(&key));
                self.recorded += 1;
            }
            Ok(_) => self.write(&key, b""),
            Err(_) => {}
        }
    }

    fn write(&mut self, key: &str, bytes: &[u8]) {
        let path = self.dest.join(key);
        let ok = path.parent().is_none_or(|p| fs::create_dir_all(p).is_ok())
            && fs::write(&path, bytes).is_ok();
        if ok {
            self.recorded += 1;
        } else {
            self.skipped += 1;
        }
    }

    /// Records a sample of processes. Command lines are replaced by the process name.
    fn processes(&mut self, max: usize) -> usize {
        let mut pids: Vec<u64> = fs::read_dir(self.tree("proc"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect();
        pids.sort_unstable();
        let picked = sample_evenly(&pids, max);
        for pid in &picked {
            for f in PROCESS_FILES {
                self.file("proc", &format!("{pid}/{f}"));
            }
            let comm = fs::read(self.tree("proc").join(format!("{pid}/comm"))).unwrap_or_default();
            let comm = self.scrub.apply("", comm);
            let mut cmdline: Vec<u8> = comm.into_iter().filter(|&b| b != b'\n').collect();
            cmdline.push(0);
            if self.seen.contains(&format!("proc/{pid}/comm")) {
                self.write(&format!("proc/{pid}/cmdline"), &cmdline);
            }
        }
        picked.len()
    }
}

struct Scrub {
    /// Longest first, so a user name never clips a longer host name that contains it.
    words: Vec<(String, &'static str)>,
}

impl Scrub {
    fn detect(root: &Path) -> Self {
        let mut words = Vec::new();
        if let Ok(h) = fs::read_to_string(root.join("proc/sys/kernel/hostname")) {
            words.push((h.trim().to_string(), HOST_PLACEHOLDER));
        }
        for var in ["USER", "LOGNAME", "SUDO_USER"] {
            if let Ok(u) = std::env::var(var) {
                words.push((u, USER_PLACEHOLDER));
            }
        }
        Scrub::new(words)
    }

    fn new(mut words: Vec<(String, &'static str)>) -> Self {
        words.retain(|(w, _)| w.len() >= 2 && w != "root");
        words.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        words.dedup_by(|a, b| a.0 == b.0);
        Scrub { words }
    }

    /// `key` is the recorded path, e.g. `sys/class/net/eth0/address`.
    fn apply(&self, key: &str, bytes: Vec<u8>) -> Vec<u8> {
        if key.starts_with("sys/class/net/") && key.ends_with("/address") {
            return MAC_PLACEHOLDER.as_bytes().to_vec();
        }
        match String::from_utf8(bytes) {
            Ok(text) => self.text(&text).into_bytes(),
            Err(e) => e.into_bytes(),
        }
    }

    fn text(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (word, with) in &self.words {
            out = replace_words(&out, word, with);
        }
        out
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Replaces `needle` only where it is not part of a longer word.
fn replace_words(text: &str, needle: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (i, _) in text.match_indices(needle) {
        let before = text[..i].chars().next_back();
        let after = text[i + needle.len()..].chars().next();
        if before.is_some_and(is_word_char) || after.is_some_and(is_word_char) {
            continue;
        }
        out.push_str(&text[last..i]);
        out.push_str(with);
        last = i + needle.len();
    }
    out.push_str(&text[last..]);
    out
}

fn sample_evenly(items: &[u64], max: usize) -> Vec<u64> {
    if max == 0 {
        return Vec::new();
    }
    let step = items.len().div_ceil(max).max(1);
    items.iter().copied().step_by(step).collect()
}

/// `*` matches any run of characters within one path segment.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len())
            .take_while(|&i| i == 0 || text[i - 1] != b'/')
            .any(|i| glob(rest, &text[i..])),
        Some((c, rest)) => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

/// Existing paths under `base` that match `pattern`, relative to `base`, skipping `exclude`.
fn expand(base: &Path, pattern: &str, exclude: &[&str]) -> Vec<String> {
    let mut current = vec![String::new()];
    for seg in pattern.split('/') {
        let mut next = Vec::new();
        for prefix in &current {
            let join = |name: &str| {
                if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") }
            };
            let names: Vec<String> = if seg.contains('*') {
                let mut v: Vec<String> = fs::read_dir(base.join(prefix))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| glob(seg.as_bytes(), n.as_bytes()))
                    .collect();
                v.sort();
                v
            } else {
                vec![seg.to_string()]
            };
            for name in names {
                let path = join(&name);
                let excluded = exclude.iter().any(|x| glob(x.as_bytes(), path.as_bytes()));
                if !excluded && base.join(&path).exists() {
                    next.push(path);
                }
            }
        }
        current = next;
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob(b"temp*_input", b"temp1_input"));
        assert!(glob(b"cpu*", b"cpu12"));
        assert!(!glob(b"cpu*", b"cpu1/x"));
        assert!(glob(b"block/loop*", b"block/loop3"));
        assert!(!glob(b"block/loop*", b"block/sda"));
        assert!(glob(b"*", b""));
    }

    #[test]
    fn words_are_replaced_whole() {
        assert_eq!(replace_words("/home/alice/x alice", "alice", "user"), "/home/user/x user");
        assert_eq!(replace_words("malice alice1", "alice", "user"), "malice alice1");
        assert_eq!(replace_words("alicealice", "alice", "user"), "alicealice");
    }

    #[test]
    fn scrubbing() {
        let s = Scrub::new(vec![
            ("alice".into(), USER_PLACEHOLDER),
            ("alice-pc".into(), HOST_PLACEHOLDER),
            ("root".into(), USER_PLACEHOLDER),
        ]);
        assert_eq!(s.text("alice-pc /home/alice root"), "fixture-host /home/user root");
        let mac = s.apply("sys/class/net/eth0/address", b"aa:bb:cc:dd:ee:ff\n".to_vec());
        assert_eq!(mac, MAC_PLACEHOLDER.as_bytes());
        assert_eq!(s.apply("proc/x", vec![0xff, 0xfe]), vec![0xff, 0xfe]);
    }

    #[test]
    fn sampling() {
        let pids: Vec<u64> = (1..=10).collect();
        assert_eq!(sample_evenly(&pids, 100), pids);
        assert_eq!(sample_evenly(&pids, 5), vec![1, 3, 5, 7, 9]);
        assert!(sample_evenly(&pids, 0).is_empty());
    }

    #[test]
    fn records_a_small_tree() {
        let tmp = std::env::temp_dir().join(format!("btm-xtask-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("root");
        let write = |p: &str, c: &str| {
            let path = root.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, c).unwrap();
        };
        write("proc/uptime", "1.0 2.0\n");
        write("proc/7/stat", "7 (a) S 1\n");
        write("proc/7/comm", "a\n");
        write("sys/block/sda/size", "10\n");
        write("sys/block/loop0/size", "1\n");
        write("sys/class/net/eth0/address", "aa:bb:cc:dd:ee:ff\n");
        fs::create_dir_all(root.join("sys/devices/virtual/net/lo")).unwrap();
        let opts = Options {
            machine: "m".into(),
            root,
            out: tmp.join("out"),
            max_procs: 10,
            force: false,
        };
        record(&opts).unwrap();
        let m = tmp.join("out/m");
        assert_eq!(fs::read_to_string(m.join("proc/uptime")).unwrap(), "1.0 2.0\n");
        assert_eq!(fs::read(m.join("proc/7/cmdline")).unwrap(), b"a\0");
        assert!(m.join("sys/block/sda/size").exists());
        assert!(!m.join("sys/block/loop0").exists());
        assert!(m.join("sys/devices/virtual/net/lo").is_dir());
        assert_eq!(
            fs::read_to_string(m.join("sys/class/net/eth0/address")).unwrap(),
            MAC_PLACEHOLDER
        );
        assert!(m.join("dev").is_dir());
        assert!(record(&opts).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn argument_parsing() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse_args(&a(&["box", "--force", "--max-procs", "5"])).unwrap();
        assert_eq!((o.machine.as_str(), o.max_procs, o.force), ("box", 5, true));
        assert!(parse_args(&a(&[])).is_err());
        assert!(parse_args(&a(&["../x"])).is_err());
        assert!(parse_args(&a(&["x", "--bogus"])).is_err());
        assert!(parse_args(&a(&["x", "--out"])).is_err());
    }
}
