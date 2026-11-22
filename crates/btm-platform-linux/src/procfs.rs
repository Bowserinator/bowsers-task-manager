//! Parsers for the `/proc` files the process source reads, and the system constants they need.
use crate::error::{CollectError, CollectResult};
use crate::parse::{find_value, parse_size_bytes, parse_u64, StatLine};

/// Process flag set on kernel threads.
const PF_KTHREAD: u64 = 0x0020_0000;
/// Number of `stat` fields after the process name that are needed.
const STAT_FIELDS: usize = 20;

/// Constants of the running kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SysConf {
    /// Clock ticks per second in `stat` times.
    pub clk_tck: u64,
    pub page_size: u64,
}

impl SysConf {
    pub fn system() -> Self {
        // SAFETY: `sysconf` only reads process-wide constants.
        let (clk, page) =
            unsafe { (libc::sysconf(libc::_SC_CLK_TCK), libc::sysconf(libc::_SC_PAGESIZE)) };
        SysConf {
            clk_tck: if clk > 0 { clk as u64 } else { 100 },
            page_size: if page > 0 { page as u64 } else { 4096 },
        }
    }
}

/// The fields of `/proc/<pid>/stat` the process table uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PidStat {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    /// Raw controlling terminal device number; 0 when there is none.
    pub tty_nr: u32,
    pub flags: u64,
    pub utime: u64,
    pub stime: u64,
    pub nice: i32,
    pub threads: u32,
    pub starttime: u64,
}

impl PidStat {
    pub fn parse(line: &str) -> CollectResult<Self> {
        let bad = |detail: &str| CollectError::parse("process stat", detail);
        let s = StatLine::parse(line).ok_or_else(|| bad("malformed line"))?;
        let mut f = [""; STAT_FIELDS];
        let mut n = 0;
        for tok in s.fields().take(STAT_FIELDS) {
            f[n] = tok;
            n += 1;
        }
        if n < STAT_FIELDS {
            return Err(bad("too few fields"));
        }
        let num = |i: usize| parse_u64(f[i]).ok_or_else(|| bad("bad number"));
        Ok(PidStat {
            pid: s.pid,
            comm: s.comm.to_string(),
            state: f[0].chars().next().ok_or_else(|| bad("missing state"))?,
            ppid: u32::try_from(num(1)?).map_err(|_| bad("bad ppid"))?,
            tty_nr: parse_u64(f[4]).and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
            flags: num(6)?,
            utime: num(11)?,
            stime: num(12)?,
            nice: f[16].parse().map_err(|_| bad("bad nice"))?,
            threads: u32::try_from(num(17)?).unwrap_or(u32::MAX),
            starttime: num(19)?,
        })
    }

    /// Cumulative cpu time in clock ticks.
    pub fn cpu_ticks(&self) -> u64 {
        self.utime.saturating_add(self.stime)
    }

    pub fn is_kernel_thread(&self) -> bool {
        self.flags & PF_KTHREAD != 0 || self.pid == 2 || self.ppid == 2
    }
}

/// Resident and shared sizes from `/proc/<pid>/statm`, in pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Statm {
    pub resident: u64,
    pub shared: u64,
}

impl Statm {
    pub fn parse(text: &str) -> CollectResult<Self> {
        let mut it = text.split_ascii_whitespace();
        let mut field = |name: &str| {
            it.next()
                .and_then(parse_u64)
                .ok_or_else(|| CollectError::parse("process statm", format!("bad {name}")))
        };
        field("size")?;
        Ok(Statm { resident: field("resident")?, shared: field("shared")? })
    }

    pub fn rss_bytes(&self, page_size: u64) -> u64 {
        self.resident.saturating_mul(page_size)
    }

    /// Resident memory that is not shared with other processes.
    pub fn private_bytes(&self, page_size: u64) -> u64 {
        self.resident.saturating_sub(self.shared).saturating_mul(page_size)
    }
}

/// Bytes moved to and from storage, from `/proc/<pid>/io`.
pub fn parse_io_bytes(text: &str) -> CollectResult<u64> {
    let get = |key: &str| {
        find_value(text, key)
            .and_then(parse_u64)
            .ok_or_else(|| CollectError::parse("process io", format!("missing {key}")))
    };
    Ok(get("read_bytes")?.saturating_add(get("write_bytes")?))
}

/// The real user id from `/proc/<pid>/status`.
pub fn parse_status_uid(text: &str) -> Option<u32> {
    find_value(text, "Uid")?.split_ascii_whitespace().next()?.parse().ok()
}

/// The real group id from `/proc/<pid>/status`.
pub fn parse_status_gid(text: &str) -> Option<u32> {
    find_value(text, "Gid")?.split_ascii_whitespace().next()?.parse().ok()
}

/// The ids of one `Uid:` or `Gid:` line of `/proc/<pid>/status`, in the order real, effective, saved, filesystem.
pub fn parse_status_ids(text: &str, key: &str) -> Option<[u32; 4]> {
    let mut it = find_value(text, key)?.split_ascii_whitespace().map(|v| v.parse().ok());
    Some([it.next()??, it.next()??, it.next()??, it.next()??])
}

/// The boot time in seconds since the Unix epoch from `/proc/stat`.
pub fn parse_boot_time(text: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

/// A terminal device number as its name under `/dev`, such as `pts/3`; empty when there is no terminal.
pub fn tty_name(tty_nr: u32) -> String {
    if tty_nr == 0 {
        return String::new();
    }
    let major = (tty_nr >> 8) & 0xfff;
    let minor = (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00);
    match major {
        4 if minor < 64 => format!("tty{minor}"),
        4 => format!("ttyS{}", minor - 64),
        5 => match minor {
            0 => "tty".to_string(),
            1 => "console".to_string(),
            _ => "ptmx".to_string(),
        },
        136..=143 => format!("pts/{}", (major - 136) * 256 + minor),
        166 => format!("ttyACM{minor}"),
        188 => format!("ttyUSB{minor}"),
        _ => format!("{major}:{minor}"),
    }
}

/// Proportional set size in bytes from `/proc/<pid>/smaps_rollup`.
pub fn parse_pss_bytes(text: &str) -> Option<u64> {
    parse_size_bytes(find_value(text, "Pss")?)
}

/// Total memory in bytes from `/proc/meminfo`.
pub fn parse_mem_total(text: &str) -> Option<u64> {
    parse_size_bytes(find_value(text, "MemTotal")?)
}

/// The control group path of a process, preferring the unified hierarchy.
pub fn parse_cgroup(text: &str) -> Option<String> {
    let mut first = None;
    for line in text.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(id), Some(_), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if id == "0" {
            return Some(path.to_string());
        }
        first.get_or_insert_with(|| path.to_string());
    }
    first
}

/// Aggregate cpu time from the first lines of `/proc/stat`, in clock ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTotals {
    /// All logical cpus, idle included.
    pub total: u64,
    pub idle: u64,
    /// Number of logical cpus listed.
    pub cpus: usize,
}

impl CpuTotals {
    pub fn parse(text: &str) -> CollectResult<Self> {
        let mut cpus = 0;
        let mut sums = None;
        for line in text.lines() {
            let mut it = line.split_ascii_whitespace();
            let Some(label) = it.next() else { continue };
            if label == "cpu" {
                let v: Vec<u64> = it.map_while(parse_u64).collect();
                if v.len() < 4 {
                    return Err(CollectError::parse("cpu totals", "too few fields"));
                }
                let total = v.iter().take(8).fold(0u64, |a, b| a.saturating_add(*b));
                let idle = v[3].saturating_add(v.get(4).copied().unwrap_or(0));
                sums = Some((total, idle));
            } else if label
                .strip_prefix("cpu")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                cpus += 1;
            }
        }
        let (total, idle) = sums.ok_or_else(|| CollectError::parse("cpu totals", "no cpu line"))?;
        Ok(CpuTotals { total, idle, cpus })
    }

    pub fn busy(&self) -> u64 {
        self.total.saturating_sub(self.idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "4242 (my (app)) S 1 4242 4242 0 -1 4194304 10 0 0 0 150 50 0 0 20 -5 7 0 \
                        98765 1000 200 18446744073709551615";

    #[test]
    fn stat() {
        let s = PidStat::parse(STAT).unwrap();
        assert_eq!((s.pid, s.comm.as_str(), s.state, s.ppid), (4242, "my (app)", 'S', 1));
        assert_eq!((s.utime, s.stime, s.cpu_ticks()), (150, 50, 200));
        assert_eq!((s.nice, s.threads, s.starttime), (-5, 7, 98765));
        assert!(!s.is_kernel_thread());
        assert!(PidStat::parse("4242 (x) S 1 2 3").is_err());
        assert!(PidStat::parse("nonsense").is_err());
    }

    #[test]
    fn kernel_threads() {
        let kt = "9 (kworker/0:1) I 2 0 0 0 -1 69238880 0 0 0 0 0 5 0 0 20 0 1 0 12 0 0 0";
        assert!(PidStat::parse(kt).unwrap().is_kernel_thread());
        let child = "10 (x) S 2 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12 0 0 0";
        assert!(PidStat::parse(child).unwrap().is_kernel_thread());
    }

    #[test]
    fn statm() {
        let m = Statm::parse("5000 1200 300 10 0 900 0\n").unwrap();
        assert_eq!(m.rss_bytes(4096), 1200 * 4096);
        assert_eq!(m.private_bytes(4096), 900 * 4096);
        assert!(Statm::parse("1 x 3").is_err());
        assert!(Statm::parse("").is_err());
    }

    #[test]
    fn small_files() {
        let io = "rchar: 5\nwchar: 6\nread_bytes: 4096\nwrite_bytes: 8192\n";
        assert_eq!(parse_io_bytes(io).unwrap(), 12288);
        assert!(parse_io_bytes("rchar: 1\n").is_err());
        assert_eq!(parse_status_uid("Name:\tbash\nUid:\t1000\t1000\t1000\t1000\n"), Some(1000));
        assert_eq!(parse_status_uid("Name:\tbash\n"), None);
        assert_eq!(parse_pss_bytes("Rss: 10 kB\nPss: 7 kB\n"), Some(7 * 1024));
        assert_eq!(parse_mem_total("MemTotal: 2048 kB\nMemFree: 1 kB\n"), Some(2048 * 1024));
    }

    #[test]
    fn cgroups() {
        let v2 = "0::/user.slice/app-firefox.scope\n";
        assert_eq!(parse_cgroup(v2).as_deref(), Some("/user.slice/app-firefox.scope"));
        let hybrid = "12:cpu:/a\n0::/b\n";
        assert_eq!(parse_cgroup(hybrid).as_deref(), Some("/b"));
        assert_eq!(parse_cgroup("3:cpu:/only\n").as_deref(), Some("/only"));
        assert_eq!(parse_cgroup(""), None);
    }

    #[test]
    fn cpu_totals() {
        let text = "cpu  100 10 50 800 40 1 2 3 4 5\ncpu0 50 5 25 400 20 0 1 1 0 0\n\
                    cpu1 50 5 25 400 20 1 1 2 0 0\nintr 1 2 3\n";
        let c = CpuTotals::parse(text).unwrap();
        assert_eq!(c.total, 100 + 10 + 50 + 800 + 40 + 1 + 2 + 3);
        assert_eq!(c.idle, 840);
        assert_eq!(c.cpus, 2);
        assert_eq!(c.busy(), c.total - 840);
        assert!(CpuTotals::parse("cpu0 1 2 3 4\n").is_err());
        assert!(CpuTotals::parse("cpu 1 2\n").is_err());
    }
}
