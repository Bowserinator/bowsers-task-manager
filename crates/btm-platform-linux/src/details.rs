//! The sections of the process details dialog.
use crate::core_usage::CoreUsageTracker;
use crate::error::CollectError;
use crate::fs::Fs;
use crate::helper::PrivilegedReader;
use crate::lazy::{read_cgroup, read_cwd, read_exe};
use crate::parse::{find_value, key_values, parse_u64, StatLine};
use crate::procfs::parse_status_ids;
use crate::users::UserDb;
use btm_core::demand::DetailSection;
use btm_core::process::{state_name, ProcKey};
use btm_core::traits::DetailBody;
use crate::locale;
use btm_core::units::{format_bytes, format_runtime_seconds};
use btm_ipc::ProcFile;
use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};

const UNKNOWN: &str = "\u{2014}";
const MAX_ROWS: usize = 2000;
const NAMESPACES: [&str; 8] = ["cgroup", "ipc", "mnt", "net", "pid", "time", "user", "uts"];
const CAPABILITIES: [&str; 41] = [
    "CAP_CHOWN", "CAP_DAC_OVERRIDE", "CAP_DAC_READ_SEARCH", "CAP_FOWNER", "CAP_FSETID", "CAP_KILL", "CAP_SETGID",
    "CAP_SETUID", "CAP_SETPCAP", "CAP_LINUX_IMMUTABLE", "CAP_NET_BIND_SERVICE", "CAP_NET_BROADCAST", "CAP_NET_ADMIN",
    "CAP_NET_RAW", "CAP_IPC_LOCK", "CAP_IPC_OWNER", "CAP_SYS_MODULE", "CAP_SYS_RAWIO", "CAP_SYS_CHROOT", "CAP_SYS_PTRACE",
    "CAP_SYS_PACCT", "CAP_SYS_ADMIN", "CAP_SYS_BOOT", "CAP_SYS_NICE", "CAP_SYS_RESOURCE", "CAP_SYS_TIME",
    "CAP_SYS_TTY_CONFIG", "CAP_MKNOD", "CAP_LEASE", "CAP_AUDIT_WRITE", "CAP_AUDIT_CONTROL", "CAP_SETFCAP", "CAP_MAC_OVERRIDE",
    "CAP_MAC_ADMIN", "CAP_SYSLOG", "CAP_WAKE_ALARM", "CAP_BLOCK_SUSPEND", "CAP_AUDIT_READ", "CAP_PERFMON", "CAP_BPF",
    "CAP_CHECKPOINT_RESTORE",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketInfo {
    pub protocol: &'static str,
    pub local: String,
    pub remote: String,
    pub state: String,
}

fn hex_ip(h: &str) -> Option<String> {
    match h.len() {
        8 => Some(Ipv4Addr::from(u32::from_str_radix(h, 16).ok()?.to_ne_bytes()).to_string()),
        32 => {
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                let word = u32::from_str_radix(&h[i * 8..i * 8 + 8], 16).ok()?;
                bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_ne_bytes());
            }
            Some(Ipv6Addr::from(bytes).to_string())
        }
        _ => None,
    }
}

fn hex_endpoint(s: &str) -> Option<String> {
    let (ip, port) = s.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let ip = hex_ip(ip)?;
    Some(if ip.contains(':') { format!("[{ip}]:{port}") } else { format!("{ip}:{port}") })
}

fn tcp_state(code: &str) -> &'static str {
    match code {
        "01" => "ESTABLISHED",
        "02" => "SYN_SENT",
        "03" => "SYN_RECV",
        "04" => "FIN_WAIT1",
        "05" => "FIN_WAIT2",
        "06" => "TIME_WAIT",
        "07" => "CLOSE",
        "08" => "CLOSE_WAIT",
        "09" => "LAST_ACK",
        "0A" => "LISTEN",
        "0B" => "CLOSING",
        _ => "UNKNOWN",
    }
}

/// Sockets by inode from one of the `/proc/net` tables.
pub fn parse_net_sockets(text: &str, protocol: &'static str) -> HashMap<u64, SocketInfo> {
    let mut out = HashMap::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_ascii_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        let (Some(local), Some(remote), Some(inode)) = (hex_endpoint(f[1]), hex_endpoint(f[2]), parse_u64(f[9])) else { continue };
        let state = if protocol.starts_with("TCP") { tcp_state(f[3]).to_string() } else { String::new() };
        out.insert(inode, SocketInfo { protocol, local, remote, state });
    }
    out
}

fn load_sockets(fs: &Fs) -> HashMap<u64, SocketInfo> {
    let mut all = HashMap::new();
    for (file, protocol) in [("net/tcp", "TCP"), ("net/tcp6", "TCP6"), ("net/udp", "UDP"), ("net/udp6", "UDP6")] {
        if let Some(text) = fs.read_proc_opt(file) {
            all.extend(parse_net_sockets(&text, protocol));
        }
    }
    all
}

/// Names of the capabilities set in a hexadecimal mask.
pub fn decode_capabilities(mask: &str) -> Vec<&'static str> {
    let Ok(bits) = u64::from_str_radix(mask.trim(), 16) else { return Vec::new() };
    CAPABILITIES.iter().enumerate().filter(|(i, _)| bits & (1u64 << i) != 0).map(|(_, n)| *n).collect()
}

fn policy_name(n: u64) -> &'static str {
    match n {
        0 => "SCHED_OTHER",
        1 => "SCHED_FIFO",
        2 => "SCHED_RR",
        3 => "SCHED_BATCH",
        5 => "SCHED_IDLE",
        6 => "SCHED_DEADLINE",
        _ => "unknown",
    }
}

/// A size in kilobytes as reported by the kernel (`2048 kB`), shown in the most readable unit.
fn kernel_size(text: &str) -> String {
    match text.strip_suffix(" kB").and_then(|n| n.trim().parse::<u64>().ok()) {
        Some(kb) => format_bytes(kb * 1024),
        None => text.to_string(),
    }
}

/// A byte count as a size; anything else (such as `max`) is returned unchanged.
fn byte_size(text: &str) -> String {
    text.trim().parse::<u64>().map(format_bytes).unwrap_or_else(|_| text.trim().to_string())
}

pub(crate) fn denied(what: &str, e: &CollectError) -> DetailBody {
    if e.is_permission_denied() {
        DetailBody::NeedsPrivilege(format!("{what} of this process cannot be read by your account."))
    } else if e.is_not_found() {
        DetailBody::Unavailable("The process no longer exists.".to_string())
    } else {
        DetailBody::Unavailable(e.to_string())
    }
}

fn fields(v: Vec<(&str, String)>) -> DetailBody {
    DetailBody::Fields(v.into_iter().map(|(k, val)| (k.to_string(), val)).collect())
}

fn table(columns: &[&str], rows: Vec<Vec<String>>) -> DetailBody {
    DetailBody::Table { columns: columns.iter().map(|c| c.to_string()).collect(), rows }
}

fn or_unknown(v: Option<String>) -> String {
    v.filter(|s| !s.is_empty()).unwrap_or_else(|| UNKNOWN.to_string())
}

pub struct DetailCtx<'a> {
    pub fs: &'a Fs,
    pub users: &'a UserDb,
    pub clk_tck: u64,
    /// Reads what the account is refused, once an administrator session exists.
    pub privileged: Option<&'a dyn PrivilegedReader>,
    pub starttime: u64,
    pub cores: &'a CoreUsageTracker,
}

impl DetailCtx<'_> {
    fn elevated(&self) -> Option<&dyn PrivilegedReader> {
        self.privileged.filter(|r| r.elevated())
    }

    fn privileged_text(&self, pid: u32, file: ProcFile) -> Option<String> {
        let key = ProcKey::new(pid, self.starttime);
        self.elevated()?.proc_files(&[key], file).into_iter().next().map(|(_, text)| text)
    }

    /// Open descriptors as `(fd, target)`, from the process directory or else the helper.
    fn fd_targets(&self, pid: u32) -> Result<Vec<(u64, String)>, CollectError> {
        let fs = self.fs;
        match fs.list_proc(&format!("{pid}/fd")) {
            Ok(names) => {
                let mut fds: Vec<(u64, String)> = names
                    .iter()
                    .filter_map(|n| parse_u64(n))
                    .filter_map(|fd| {
                        let target = fs.read_proc_link(&format!("{pid}/fd/{fd}")).ok()?.to_string_lossy().into_owned();
                        Some((fd, target))
                    })
                    .collect();
                fds.sort();
                Ok(fds)
            }
            Err(e) if e.is_permission_denied() => {
                let key = ProcKey::new(pid, self.starttime);
                match self.elevated().and_then(|r| r.proc_fds(key)) {
                    Some(list) => Ok(list.into_iter().map(|(fd, t)| (u64::from(fd), t)).collect()),
                    None => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }
}

pub fn collect(ctx: &DetailCtx<'_>, pid: u32, section: DetailSection) -> DetailBody {
    match section {
        DetailSection::General => general(ctx, pid),
        DetailSection::Environment => environment(ctx, pid),
        DetailSection::OpenFiles => open_files(ctx, pid),
        DetailSection::Network => network(ctx, pid),
        DetailSection::Threads => threads(ctx, pid),
        DetailSection::Memory => memory(ctx, pid),
        DetailSection::Limits => limits(ctx.fs, pid),
        DetailSection::Namespaces => namespaces(ctx.fs, pid),
        DetailSection::Cgroup => cgroup(ctx.fs, pid),
        DetailSection::CpuAffinity => ctx.cores.sample(ctx.fs, ctx.clk_tck, ProcKey::new(pid, ctx.starttime)),
        DetailSection::FileLocks => file_locks(ctx, pid),
    }
}

fn general(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let fs = ctx.fs;
    let status = match fs.read_proc(&format!("{pid}/status")) {
        Ok(s) => s,
        Err(e) => return denied("The status", &e),
    };
    let stat_text = fs.read_proc_opt(&format!("{pid}/stat")).unwrap_or_default();
    let stat = StatLine::parse(&stat_text);
    let tok = |i: usize| stat.as_ref().and_then(|s| s.fields().nth(i)).map(str::to_string);
    let get = |k: &str| find_value(&status, k).map(str::to_string);
    let uid: Option<u32> = get("Uid").and_then(|u| u.split_ascii_whitespace().next().and_then(|n| n.parse().ok()));
    let id_at = |k: &str, i: usize| or_unknown(parse_status_ids(&status, k).map(|v| v[i].to_string()));
    let user = uid.map(|u| format!("{} ({u})", ctx.users.display(u, false)));
    let full = uid.map(|u| ctx.users.display(u, true));
    let running_for = tok(19).and_then(|t| t.parse::<u64>().ok()).and_then(|start| {
        let up = fs.read_proc_opt("uptime")?.split_ascii_whitespace().next()?.parse::<f64>().ok()?;
        Some(format_runtime_seconds((up as u64).saturating_sub(start / ctx.clk_tck.max(1))))
    });
    let cpu_time = tok(11).zip(tok(12)).and_then(|(u, s)| Some(u.parse::<u64>().ok()? + s.parse::<u64>().ok()?)).map(|t| format_runtime_seconds(t / ctx.clk_tck.max(1)));
    let caps = |k: &str| get(k).map(|m| decode_capabilities(&m).join(", ")).filter(|s| !s.is_empty()).unwrap_or_else(|| "none".to_string());
    let seccomp = get("Seccomp").map(|s| match s.as_str() {
        "0" => "disabled".to_string(),
        "1" => "strict".to_string(),
        "2" => "filter".to_string(),
        other => other.to_string(),
    });
    fields(vec![
        ("Name", or_unknown(get("Name"))),
        ("PID", pid.to_string()),
        ("Parent PID", or_unknown(get("PPid"))),
        ("Group ID", id_at("Gid", 0)),
        ("EUID", id_at("Uid", 1)),
        ("EGID", id_at("Gid", 1)),
        ("FSGID", id_at("Gid", 3)),
        ("FSUID", id_at("Uid", 3)),
        ("User", or_unknown(user)),
        ("Full account name", or_unknown(full)),
        ("State", or_unknown(get("State"))),
        ("Nice", or_unknown(tok(16))),
        ("Scheduler policy", tok(38).and_then(|p| p.parse().ok()).map(policy_name).unwrap_or(UNKNOWN).to_string()),
        ("Allowed processors", or_unknown(get("Cpus_allowed_list"))),
        ("Threads", or_unknown(get("Threads").map(|t| locale::count_text(&t)))),
        ("Running for", or_unknown(running_for)),
        ("CPU time", or_unknown(cpu_time)),
        ("Executable", or_unknown(read_exe(fs, pid))),
        ("Working directory", or_unknown(read_cwd(fs, pid))),
        ("Command line", or_unknown(fs.read_proc_bytes(&format!("{pid}/cmdline")).ok().map(|b| String::from_utf8_lossy(&b).split('\0').filter(|a| !a.is_empty()).collect::<Vec<_>>().join(" ")))),
        ("Terminal", or_unknown(tok(4).filter(|t| t != "0"))),
        ("Session", or_unknown(tok(3))),
        ("Control group", or_unknown(read_cgroup(fs, pid))),
        ("OOM score", or_unknown(fs.read_proc_opt(&format!("{pid}/oom_score")).map(|s| s.trim().to_string()))),
        ("OOM score adjustment", or_unknown(fs.read_proc_opt(&format!("{pid}/oom_score_adj")).map(|s| s.trim().to_string()))),
        ("Effective capabilities", caps("CapEff")),
        ("Permitted capabilities", caps("CapPrm")),
        ("Seccomp", or_unknown(seccomp)),
        ("No new privileges", or_unknown(get("NoNewPrivs").map(|v| if v == "1" { "yes".to_string() } else { "no".to_string() }))),
    ])
}

fn environment(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let bytes = match ctx.fs.read_proc_bytes(&format!("{pid}/environ")) {
        Ok(b) => b,
        Err(e) if e.is_permission_denied() => match ctx.privileged_text(pid, ProcFile::Environ) {
            Some(text) => text.into_bytes(),
            None => return denied("The environment", &e),
        },
        Err(e) => return denied("The environment", &e),
    };
    let mut rows: Vec<Vec<String>> = String::from_utf8_lossy(&bytes)
        .split('\0')
        .filter(|e| !e.is_empty())
        .map(|e| match e.split_once('=') {
            Some((k, v)) => vec![k.to_string(), v.to_string()],
            None => vec![e.to_string(), String::new()],
        })
        .collect();
    rows.sort();
    table(&["Name", "Value"], rows)
}

fn socket_inode(target: &str) -> Option<u64> {
    parse_u64(target.strip_prefix("socket:[")?.strip_suffix(']')?)
}

fn describe_fd(target: &str, sockets: &HashMap<u64, SocketInfo>) -> (&'static str, String) {
    if let Some(inode) = socket_inode(target) {
        return match sockets.get(&inode) {
            Some(s) if s.state.is_empty() => ("Socket", format!("{} {} \u{2192} {}", s.protocol, s.local, s.remote)),
            Some(s) => ("Socket", format!("{} {} \u{2192} {} ({})", s.protocol, s.local, s.remote, s.state)),
            None => ("Socket", target.to_string()),
        };
    }
    let kind = if target.starts_with("pipe:") {
        "Pipe"
    } else if target.starts_with("anon_inode:") {
        "Event"
    } else if target.starts_with("/dev/") {
        "Device"
    } else if target.starts_with('/') {
        "File"
    } else {
        "Other"
    };
    (kind, target.to_string())
}

fn open_files(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let fs = ctx.fs;
    let fds = match ctx.fd_targets(pid) {
        Ok(f) => f,
        Err(e) => return denied("The open files", &e),
    };
    if fds.is_empty() && !fs.proc_exists(&format!("{pid}/fd")) {
        return DetailBody::Unavailable("The process no longer exists.".to_string());
    }
    let sockets = load_sockets(fs);
    let rows = fds
        .into_iter()
        .take(MAX_ROWS)
        .map(|(fd, target)| {
            let (kind, text) = describe_fd(&target, &sockets);
            vec![fd.to_string(), kind.to_string(), text]
        })
        .collect();
    table(&["FD", "Type", "Target"], rows)
}

fn network(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let fds = match ctx.fd_targets(pid) {
        Ok(f) => f,
        Err(e) => return denied("The sockets", &e),
    };
    let sockets = load_sockets(ctx.fs);
    let mut rows: Vec<Vec<String>> = fds
        .iter()
        .filter_map(|(_, target)| {
            let s = sockets.get(&socket_inode(target)?)?;
            Some(vec![s.protocol.to_string(), s.local.clone(), s.remote.clone(), if s.state.is_empty() { UNKNOWN.to_string() } else { s.state.clone() }])
        })
        .collect();
    rows.sort();
    rows.dedup();
    table(&["Protocol", "Local address", "Remote address", "State"], rows)
}

fn threads(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let fs = ctx.fs;
    let names = match fs.list_proc(&format!("{pid}/task")) {
        Ok(n) => n,
        Err(e) => return denied("The threads", &e),
    };
    let mut tids: Vec<u64> = names.iter().filter_map(|n| parse_u64(n)).collect();
    tids.sort_unstable();
    let rows = tids
        .into_iter()
        .take(MAX_ROWS)
        .filter_map(|tid| {
            let text = fs.read_proc_opt(&format!("{pid}/task/{tid}/stat"))?;
            let line = StatLine::parse(&text)?;
            let f: Vec<&str> = line.fields().collect();
            let ticks = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
            Some(vec![tid.to_string(), line.comm.to_string(), state_name(f.first()?).to_string(), format_runtime_seconds(ticks / ctx.clk_tck.max(1))])
        })
        .collect();
    table(&["TID", "Name", "State", "CPU time"], rows)
}

fn memory(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let fs = ctx.fs;
    let status = match fs.read_proc(&format!("{pid}/status")) {
        Ok(s) => s,
        Err(e) => return denied("The memory figures", &e),
    };
    let mut rows: Vec<(String, String)> = key_values(&status, ':')
        .filter(|(k, _)| k.starts_with("Vm") || k.starts_with("Rss") || *k == "VmSwap")
        .map(|(k, v)| (k.to_string(), kernel_size(v)))
        .collect();
    let rollup = fs.read_proc_opt(&format!("{pid}/smaps_rollup")).or_else(|| ctx.privileged_text(pid, ProcFile::SmapsRollup));
    if let Some(rollup) = rollup {
        for key in ["Pss", "Private_Clean", "Private_Dirty", "Shared_Clean", "Shared_Dirty"] {
            if let Some(v) = find_value(&rollup, key) {
                rows.push((key.to_string(), kernel_size(v)));
            }
        }
    }
    if let Some(maps) = fs.read_proc_opt(&format!("{pid}/maps")) {
        let mut libs: Vec<&str> = maps.lines().filter_map(|l| l.split_ascii_whitespace().nth(5)).filter(|p| p.starts_with('/') && (p.contains(".so"))).collect();
        libs.sort_unstable();
        libs.dedup();
        rows.extend(libs.into_iter().take(MAX_ROWS).map(|l| ("Library".to_string(), l.to_string())));
    }
    DetailBody::Fields(rows)
}

fn limits(fs: &Fs, pid: u32) -> DetailBody {
    let text = match fs.read_proc(&format!("{pid}/limits")) {
        Ok(t) => t,
        Err(e) => return denied("The limits", &e),
    };
    let rows = text
        .lines()
        .skip(1)
        .filter_map(|l| {
            // Columns are padded with spaces; the name may contain single spaces.
            let parts: Vec<&str> = l.split("  ").map(str::trim).filter(|p| !p.is_empty()).collect();
            (parts.len() >= 3).then(|| vec![parts[0].to_string(), locale::count_text(parts[1]), locale::count_text(parts[2]), parts.get(3).unwrap_or(&"").to_string()])
        })
        .collect();
    table(&["Limit", "Soft limit", "Hard limit", "Units"], rows)
}

fn namespaces(fs: &Fs, pid: u32) -> DetailBody {
    let mut rows = Vec::new();
    let mut readable = false;
    for ns in NAMESPACES {
        let theirs = fs.read_proc_link(&format!("{pid}/ns/{ns}")).ok().map(|p| p.to_string_lossy().into_owned());
        let ours = fs.read_proc_link(&format!("self/ns/{ns}")).ok().map(|p| p.to_string_lossy().into_owned());
        readable |= theirs.is_some();
        let same = match (&theirs, &ours) {
            (Some(a), Some(b)) => if a == b { "yes" } else { "no" },
            _ => UNKNOWN,
        };
        rows.push(vec![ns.to_string(), theirs.unwrap_or_else(|| UNKNOWN.to_string()), same.to_string()]);
    }
    if !readable {
        return DetailBody::NeedsPrivilege("The namespaces of this process cannot be read by your account.".to_string());
    }
    table(&["Namespace", "Identifier", "Same as this application"], rows)
}

fn cgroup(fs: &Fs, pid: u32) -> DetailBody {
    let Some(path) = read_cgroup(fs, pid) else {
        return DetailBody::Unavailable("The control group of this process cannot be read.".to_string());
    };
    let dir = format!("fs/cgroup{path}");
    let mut rows = vec![("Path".to_string(), path.clone())];
    for (label, file) in [
        ("Controllers", "cgroup.controllers"),
        ("Memory in use", "memory.current"),
        ("Memory limit", "memory.max"),
        ("Swap in use", "memory.swap.current"),
        ("Processor limit", "cpu.max"),
        ("Processes", "pids.current"),
        ("Process limit", "pids.max"),
    ] {
        if let Ok(v) = fs.read_sys(&format!("{dir}/{file}")) {
            let shown = match file {
                "memory.current" | "memory.max" | "memory.swap.current" => byte_size(&v),
                "pids.current" | "pids.max" => locale::count_text(&v),
                _ => v.trim().to_string(),
            };
            rows.push((label.to_string(), shown));
        }
    }
    DetailBody::Fields(rows)
}

/// One entry of the kernel's lock table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockEntry {
    pub id: String,
    pub waiting: bool,
    pub kind: String,
    pub mandatory: bool,
    pub mode: String,
    pub pid: i64,
    pub start: u64,
    /// `None` when the lock runs to the end of the file.
    pub end: Option<u64>,
}

/// One line of `/proc/locks`, or the text of a `lock:` line of `fdinfo`.
pub fn parse_lock(line: &str) -> Option<LockEntry> {
    let line = line.trim().strip_prefix("lock:").unwrap_or(line).trim();
    let mut tokens = line.split_ascii_whitespace();
    let id = tokens.next()?.strip_suffix(':')?.to_string();
    let mut kind = tokens.next()?;
    let waiting = kind == "->";
    if waiting {
        kind = tokens.next()?;
    }
    let mandatory = tokens.next()? == "MANDATORY";
    let mode = tokens.next()?.to_string();
    let pid = tokens.next()?.parse().ok()?;
    tokens.next()?;
    let start = tokens.next()?.parse().ok()?;
    let end = match tokens.next()? {
        "EOF" => None,
        n => Some(n.parse().ok()?),
    };
    Some(LockEntry { id, waiting, kind: kind.to_string(), mandatory, mode, pid, start, end })
}

fn lock_range(lock: &LockEntry) -> String {
    let end = lock.end.map_or_else(|| "EOF".to_string(), |e| locale::count_text(&e.to_string()));
    format!("{} to {end}", locale::count_text(&lock.start.to_string()))
}

fn file_size(path: &str) -> String {
    if !path.starts_with('/') {
        return UNKNOWN.to_string();
    }
    std::fs::metadata(path).ok().filter(|m| m.is_file()).map_or_else(|| UNKNOWN.to_string(), |m| format_bytes(m.len()))
}

/// `fdinfo` of every open descriptor, from the process directory or else the helper.
fn fd_infos(ctx: &DetailCtx<'_>, pid: u32) -> Vec<(u64, String)> {
    let dir = format!("{pid}/fdinfo");
    match ctx.fs.list_proc(&dir) {
        Ok(names) => names
            .iter()
            .filter_map(|n| Some((parse_u64(n)?, ctx.fs.read_proc_opt(&format!("{dir}/{n}"))?)))
            .collect(),
        Err(_) => ctx
            .elevated()
            .and_then(|r| r.proc_fdinfo(ProcKey::new(pid, ctx.starttime)))
            .map(|list| list.into_iter().map(|(fd, t)| (u64::from(fd), t)).collect())
            .unwrap_or_default(),
    }
}

fn file_locks(ctx: &DetailCtx<'_>, pid: u32) -> DetailBody {
    let fds = match ctx.fd_targets(pid) {
        Ok(f) => f,
        Err(e) => return denied("The file locks", &e),
    };
    let paths: HashMap<u64, String> = fds.into_iter().collect();
    let mut found: Vec<(LockEntry, String)> = Vec::new();
    for (fd, text) in fd_infos(ctx, pid) {
        let path = paths.get(&fd).cloned().unwrap_or_else(|| UNKNOWN.to_string());
        for lock in text.lines().filter(|l| l.starts_with("lock:")).filter_map(parse_lock) {
            if !found.iter().any(|(l, _)| l.id == lock.id) {
                found.push((lock, path.clone()));
            }
        }
    }
    let table_text = ctx.fs.read_proc_opt("locks").unwrap_or_default();
    for lock in table_text.lines().filter_map(parse_lock) {
        if lock.pid == i64::from(pid) && !found.iter().any(|(l, _)| l.id == lock.id) {
            found.push((lock, UNKNOWN.to_string()));
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.start.cmp(&b.0.start)));
    let rows = found
        .into_iter()
        .take(MAX_ROWS)
        .map(|(lock, path)| {
            let kind = if lock.waiting { format!("{} (waiting)", lock.kind) } else { lock.kind.clone() };
            vec![kind, file_size(&path), lock.mode.clone(), if lock.mandatory { "yes" } else { "no" }.to_string(), lock_range(&lock), path]
        })
        .collect();
    table(&["Type", "Size", "Mode", "Mandatory", "Start / End", "Path"], rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Machine {
        dir: tempfile::TempDir,
    }

    impl Machine {
        fn new() -> Self {
            let m = Machine { dir: tempfile::tempdir().unwrap() };
            m.write("proc/7/status", "Name:\tdemo\nState:\tS (sleeping)\nPPid:\t1\nUid:\t1000\t1000\nThreads:\t2\nCpus_allowed_list:\t0-3\nCapEff:\t0000000000000020\nCapPrm:\t0000000000000000\nSeccomp:\t2\nNoNewPrivs:\t1\nVmRSS:\t2048 kB\nVmSwap:\t0 kB\n");
            m.write("proc/7/stat", "7 (demo) S 1 7 7 34816 7 4194304 0 0 0 0 150 50 0 0 20 5 2 0 1000 0 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n");
            m.write("proc/7/cmdline", "/usr/bin/demo\0--flag\0");
            m.write("proc/7/environ", "B=2\0A=1\0");
            m.write("proc/7/limits", "Limit                     Soft Limit           Hard Limit           Units     \nMax open files            1024                 524288               files     \nMax cpu time              unlimited            unlimited            seconds   \n");
            m.write("proc/7/task/7/stat", "7 (demo) S 1 7 7 0 0 0 0 0 0 0 100 0 0 0 20 0 1 0 0\n");
            m.write("proc/7/task/8/stat", "8 (worker) R 1 7 7 0 0 0 0 0 0 0 300 0 0 0 20 0 1 0 0\n");
            m.write("proc/7/cgroup", "0::/user.slice/demo.service\n");
            m.write("proc/uptime", "100.00 50.00\n");
            m.write("proc/net/tcp", "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:0050 0200007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0\n");
            m.write("sys/fs/cgroup/user.slice/demo.service/memory.max", "max\n");
            let fd = m.dir.path().join("proc/7/fd");
            std::fs::create_dir_all(&fd).unwrap();
            std::os::unix::fs::symlink("/etc/hosts", fd.join("3")).unwrap();
            std::os::unix::fs::symlink("socket:[4242]", fd.join("4")).unwrap();
            std::os::unix::fs::symlink("pipe:[9]", fd.join("5")).unwrap();
            let ns = m.dir.path().join("proc/7/ns");
            std::fs::create_dir_all(&ns).unwrap();
            std::os::unix::fs::symlink("net:[111]", ns.join("net")).unwrap();
            let own = m.dir.path().join("proc/self/ns");
            std::fs::create_dir_all(&own).unwrap();
            std::os::unix::fs::symlink("net:[111]", own.join("net")).unwrap();
            m
        }
        fn write(&self, rel: &str, text: &str) {
            let path = self.dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    fn run(m: &Machine, section: DetailSection) -> DetailBody {
        let fs = Fs::fixture(m.dir.path());
        let users = UserDb::parse("alice:x:1000:1000:Alice Doe,,,:/home/alice:/bin/sh\n");
        collect(&DetailCtx { fs: &fs, users: &users, clk_tck: 100, privileged: None, starttime: 0, cores: &CoreUsageTracker::default() }, 7, section)
    }

    fn field(body: &DetailBody, key: &str) -> String {
        let DetailBody::Fields(f) = body else { panic!("not fields") };
        f.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    #[test]
    fn socket_tables_and_capabilities() {
        let s = parse_net_sockets("hdr\n 0: 0100007F:0050 0200007F:C350 0A 0:0 0:0 0 1000 0 4242 1\n", "TCP");
        assert_eq!(s[&4242], SocketInfo { protocol: "TCP", local: "127.0.0.1:80".into(), remote: "127.0.0.2:50000".into(), state: "LISTEN".into() });
        assert_eq!(hex_ip("00000000000000000000000001000000").as_deref(), Some("::1"));
        assert_eq!(decode_capabilities("0000000000000020"), ["CAP_KILL"]);
        assert!(decode_capabilities("zz").is_empty());
    }

    #[test]
    fn general_section() {
        let m = Machine::new();
        let b = run(&m, DetailSection::General);
        assert_eq!(field(&b, "Name"), "demo");
        assert_eq!(field(&b, "User"), "alice (1000)");
        assert_eq!(field(&b, "Full account name"), "Alice Doe");
        assert_eq!(field(&b, "Command line"), "/usr/bin/demo --flag");
        assert_eq!(field(&b, "Effective capabilities"), "CAP_KILL");
        assert_eq!(field(&b, "Permitted capabilities"), "none");
        assert_eq!(field(&b, "Seccomp"), "filter");
        assert_eq!(field(&b, "Nice"), "5");
        assert_eq!(field(&b, "CPU time"), "0:00:02");
        assert_eq!(field(&b, "Running for"), "0:00:01:30");
        assert_eq!(field(&b, "Scheduler policy"), "SCHED_OTHER");
    }

    #[test]
    fn tables() {
        let m = Machine::new();
        let DetailBody::Table { rows, .. } = run(&m, DetailSection::Environment) else { panic!() };
        assert_eq!(rows, vec![vec!["A".to_string(), "1".into()], vec!["B".into(), "2".into()]]);
        let DetailBody::Table { rows, .. } = run(&m, DetailSection::OpenFiles) else { panic!() };
        assert_eq!(rows[0], ["3", "File", "/etc/hosts"]);
        assert!(rows[1][2].contains("127.0.0.1:80") && rows[1][2].contains("ESTABLISHED"));
        assert_eq!(rows[2][1], "Pipe");
        let DetailBody::Table { rows, .. } = run(&m, DetailSection::Network) else { panic!() };
        assert_eq!(rows.len(), 1);
        let DetailBody::Table { rows, .. } = run(&m, DetailSection::Threads) else { panic!() };
        assert_eq!(rows[1], ["8", "worker", "R", "0:00:03"]);
        let DetailBody::Table { rows, .. } = run(&m, DetailSection::Limits) else { panic!() };
        assert_eq!(rows[0], ["Max open files", "1024", "524288", "files"]);
        let DetailBody::Table { rows, .. } = run(&m, DetailSection::Namespaces) else { panic!() };
        assert_eq!(rows.iter().find(|r| r[0] == "net").unwrap()[2], "yes");
    }

    #[test]
    fn lock_lines() {
        let l = parse_lock("3: -> POSIX  MANDATORY  READ 42 08:01:131074 0 1024124").unwrap();
        assert_eq!((l.waiting, l.mandatory, l.pid, l.end), (true, true, 42, Some(1024124)));
        assert_eq!(lock_range(&l), "0 to 1,024,124");
        assert_eq!(parse_lock("lock:\t1: FLOCK  ADVISORY  WRITE 7 08:01:5 0 EOF").unwrap().end, None);
    }

    #[test]
    fn memory_and_cgroup_fields() {
        let m = Machine::new();
        assert_eq!(field(&run(&m, DetailSection::Memory), "VmRSS"), "2048 kB");
        let b = run(&m, DetailSection::Cgroup);
        assert_eq!(field(&b, "Path"), "/user.slice/demo.service");
        assert_eq!(field(&b, "Memory limit"), "max");
    }

    #[test]
    fn unreadable_and_vanished_processes() {
        let m = Machine::new();
        let fs = Fs::fixture(m.dir.path());
        let users = UserDb::default();
        let ctx = DetailCtx { fs: &fs, users: &users, clk_tck: 100, privileged: None, starttime: 0, cores: &CoreUsageTracker::default() };
        assert!(matches!(collect(&ctx, 99, DetailSection::General), DetailBody::Unavailable(_)));
        assert!(matches!(collect(&ctx, 99, DetailSection::Environment), DetailBody::Unavailable(_)));
        assert!(matches!(collect(&ctx, 99, DetailSection::Namespaces), DetailBody::NeedsPrivilege(_)));
    }
}
