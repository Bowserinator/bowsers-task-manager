//! Execution of validated operations and reads, always guarded by `(pid, starttime)`.
use btm_ipc::{ErrorCode, Op, ProcFile, Query, Response, ServiceBackendId, ServiceVerb, Target};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_SHIFT: u32 = 13;
const MAX_FILE: u64 = 1024 * 1024;
const MAX_FDS: usize = 4096;
const ROOT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn failed(code: ErrorCode, errno: Option<i32>, message: impl Into<String>) -> Response {
    Response::Failed { code, errno, message: message.into() }
}

fn os_failed(what: &str, errno: i32) -> Response {
    let code = if errno == libc::ESRCH { ErrorCode::NoSuchProcess } else { ErrorCode::Os };
    failed(code, Some(errno), format!("{what}: {}", std::io::Error::from_raw_os_error(errno)))
}

pub struct Executor {
    proc_root: PathBuf,
    self_pid: u32,
}

impl Default for Executor {
    fn default() -> Self {
        Executor::new("/proc")
    }
}

impl Executor {
    pub fn new(proc_root: impl Into<PathBuf>) -> Self {
        Executor { proc_root: proc_root.into(), self_pid: std::process::id() }
    }

    fn stat_fields(&self, pid: u32) -> Option<(u32, u64)> {
        let text = std::fs::read_to_string(self.proc_root.join(format!("{pid}/stat"))).ok()?;
        let rest = &text[text.rfind(')')? + 1..];
        let mut tokens = rest.split_ascii_whitespace();
        let ppid = tokens.nth(1)?.parse().ok()?;
        let start = tokens.nth(17)?.parse().ok()?;
        Some((ppid, start))
    }

    pub fn start_time(&self, pid: u32) -> Option<u64> {
        self.stat_fields(pid).map(|f| f.1)
    }

    fn check(&self, t: &Target) -> Result<(), Response> {
        if t.pid == self.self_pid {
            return Err(failed(ErrorCode::OutOfRange, None, "the helper cannot act on itself"));
        }
        match self.start_time(t.pid) {
            Some(s) if s == t.starttime => Ok(()),
            Some(_) => Err(failed(ErrorCode::PidReused, None, "the process id now belongs to another process")),
            None => Err(failed(ErrorCode::NoSuchProcess, Some(libc::ESRCH), "no such process")),
        }
    }

    fn send_signal(&self, t: &Target, sig: i32) -> Result<(), i32> {
        // SAFETY: both syscalls take plain integers and a null `siginfo`; the descriptor is closed below.
        unsafe {
            let flags: libc::c_uint = 0;
            let fd = libc::syscall(libc::SYS_pidfd_open, t.pid as libc::c_int, flags);
            if fd < 0 {
                return Err(last_errno());
            }
            let fd = fd as libc::c_int;
            let result = if self.start_time(t.pid) == Some(t.starttime) {
                let r = libc::syscall(libc::SYS_pidfd_send_signal, fd, sig, std::ptr::null::<libc::siginfo_t>(), flags);
                if r == 0 {
                    Ok(())
                } else {
                    Err(last_errno())
                }
            } else {
                Err(libc::ESRCH)
            };
            libc::close(fd);
            result
        }
    }

    fn threads(&self, pid: u32) -> Vec<u32> {
        let tids: Vec<u32> = std::fs::read_dir(self.proc_root.join(format!("{pid}/task")))
            .map(|d| d.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect())
            .unwrap_or_default();
        if tids.is_empty() {
            vec![pid]
        } else {
            tids
        }
    }

    fn for_each_thread(&self, what: &str, t: &Target, op: impl Fn(u32) -> Result<(), i32>) -> Response {
        if let Err(r) = self.check(t) {
            return r;
        }
        for tid in self.threads(t.pid) {
            match op(tid) {
                Ok(()) => {}
                Err(libc::ESRCH) if tid != t.pid => {}
                Err(e) => return os_failed(what, e),
            }
        }
        Response::Done
    }

    fn children(&self) -> HashMap<u32, Vec<Target>> {
        let mut map: HashMap<u32, Vec<Target>> = HashMap::new();
        let Ok(dir) = std::fs::read_dir(&self.proc_root) else { return map };
        for entry in dir.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if let Some((ppid, starttime)) = self.stat_fields(pid) {
                map.entry(ppid).or_default().push(Target { pid, starttime });
            }
        }
        map
    }

    fn signal_tree(&self, root: &Target, sig: i32) -> Response {
        if let Err(r) = self.check(root) {
            return r;
        }
        let children = self.children();
        let mut order = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![(*root, false)];
        while let Some((t, done)) = stack.pop() {
            if done {
                order.push(t);
                continue;
            }
            if !seen.insert(t.pid) {
                continue;
            }
            stack.push((t, true));
            for c in children.get(&t.pid).into_iter().flatten() {
                if c.pid != self.self_pid {
                    stack.push((*c, false));
                }
            }
        }
        Response::Tree(order.into_iter().map(|t| (t.pid, self.send_signal(&t, sig).err())).collect())
    }

    /// Runs an already validated operation.
    pub fn execute(&self, op: &Op) -> Response {
        match op {
            Op::Signal { target, sig } => match self.check(target) {
                Err(r) => r,
                Ok(()) => match self.send_signal(target, *sig) {
                    Ok(()) => Response::Done,
                    Err(e) => os_failed("kill", e),
                },
            },
            Op::SignalTree { root, sig } => self.signal_tree(root, *sig),
            Op::SetNice { target, nice } => self.for_each_thread("setpriority", target, |tid| {
                // SAFETY: `setpriority` takes plain integers.
                let r = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, *nice) };
                if r == 0 {
                    Ok(())
                } else {
                    Err(last_errno())
                }
            }),
            Op::SetIoPrio { target, class, level } => {
                let (class, level) = match class {
                    0 | 2 => (2, *level),
                    1 => (1, *level),
                    _ => (3, 0),
                };
                let value = (class << IOPRIO_CLASS_SHIFT) | libc::c_int::from(level);
                self.for_each_thread("ioprio_set", target, |tid| {
                    // SAFETY: `ioprio_set` takes plain integers.
                    let r = unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, tid as libc::c_int, value) };
                    if r == 0 {
                        Ok(())
                    } else {
                        Err(last_errno())
                    }
                })
            }
            Op::SetAffinity { target, cpus } => {
                let bits = libc::c_ulong::BITS as usize;
                let highest = cpus.iter().copied().max().unwrap_or(0) as usize;
                let mut mask: Vec<libc::c_ulong> = vec![0; highest / bits + 1];
                for &cpu in cpus {
                    mask[cpu as usize / bits] |= 1 << (cpu as usize % bits);
                }
                let bytes = mask.len() * std::mem::size_of::<libc::c_ulong>();
                self.for_each_thread("sched_setaffinity", target, |tid| {
                    // SAFETY: `mask` is a live buffer of `bytes` bytes for the duration of the call.
                    let r = unsafe { libc::syscall(libc::SYS_sched_setaffinity, tid as libc::pid_t, bytes, mask.as_ptr()) };
                    if r == 0 {
                        Ok(())
                    } else {
                        Err(last_errno())
                    }
                })
            }
            Op::ServiceOp { backend, unit, verb } => service_op(*backend, *verb, unit),
        }
    }

    fn read_limited(&self, rel: &str) -> std::io::Result<String> {
        let mut bytes = Vec::new();
        std::fs::File::open(self.proc_root.join(rel))?.take(MAX_FILE).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Serves an already validated read.
    pub fn read(&self, query: &Query) -> Response {
        match query {
            Query::ProcFiles { targets, file } => Response::Files(self.proc_files(targets, *file)),
            Query::ProcFds { target } => {
                if let Err(r) = self.check(target) {
                    return r;
                }
                let dir = match std::fs::read_dir(self.proc_root.join(format!("{}/fd", target.pid))) {
                    Ok(d) => d,
                    Err(e) => return os_failed("open fd directory", e.raw_os_error().unwrap_or(libc::EIO)),
                };
                let mut fds: Vec<(u32, String)> = dir
                    .flatten()
                    .filter_map(|e| {
                        let fd: u32 = e.file_name().to_str()?.parse().ok()?;
                        let link = std::fs::read_link(e.path()).ok()?;
                        Some((fd, link.to_string_lossy().into_owned()))
                    })
                    .collect();
                fds.sort();
                fds.truncate(MAX_FDS);
                if self.start_time(target.pid) != Some(target.starttime) {
                    return failed(ErrorCode::PidReused, None, "the process exited while it was read");
                }
                Response::Fds(fds)
            }
            Query::ProcFdInfo { target } => {
                if let Err(r) = self.check(target) {
                    return r;
                }
                let dir = match std::fs::read_dir(self.proc_root.join(format!("{}/fdinfo", target.pid))) {
                    Ok(d) => d,
                    Err(e) => return os_failed("open fdinfo directory", e.raw_os_error().unwrap_or(libc::EIO)),
                };
                let mut infos: Vec<(u32, String)> = dir
                    .flatten()
                    .filter_map(|e| {
                        let fd: u32 = e.file_name().to_str()?.parse().ok()?;
                        Some((fd, std::fs::read_to_string(e.path()).ok()?))
                    })
                    .collect();
                infos.sort();
                infos.truncate(MAX_FDS);
                if self.start_time(target.pid) != Some(target.starttime) {
                    return failed(ErrorCode::PidReused, None, "the process exited while it was read");
                }
                Response::Fds(infos)
            }
            Query::SocketOwners => Response::Owners(self.socket_owners()),
            Query::EnergyCounter { path } => {
                let text = std::fs::read_to_string(format!("/sys/{path}"));
                match text.ok().and_then(|t| t.trim().parse::<u64>().ok()) {
                    Some(n) => Response::Number(n),
                    None => failed(ErrorCode::Unsupported, None, "the counter cannot be read"),
                }
            }
            Query::Journal(filter) => {
                #[cfg(feature = "systemd-journal")]
                {
                    if btm_ipc::journal::systemd_booted() {
                        return match btm_ipc::journal::read(*filter) {
                            Ok(batch) => Response::Journal(batch),
                            Err(e) => os_failed("Read system journal", e.raw_os_error().unwrap_or(libc::EIO)),
                        };
                    }
                }
                let _ = filter;
                failed(ErrorCode::Unsupported, None, "The system journal is not available.")
            }
            Query::Crontabs => Response::Crontabs(btm_ipc::cron::read_spool()),
            Query::Dmi => {
                let mut bytes = Vec::new();
                let read = std::fs::File::open("/sys/firmware/dmi/tables/DMI")
                    .and_then(|f| f.take(MAX_FILE).read_to_end(&mut bytes));
                match read {
                    Ok(_) => Response::Dmi(bytes),
                    Err(e) => failed(ErrorCode::Unsupported, e.raw_os_error(), "the SMBIOS table cannot be read"),
                }
            }
        }
    }

    fn socket_owners(&self) -> Vec<(u64, Vec<u32>)> {
        let mut owners: HashMap<u64, Vec<u32>> = HashMap::new();
        let Ok(dir) = std::fs::read_dir(&self.proc_root) else { return Vec::new() };
        for entry in dir.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else { continue };
            for fd in fds.flatten() {
                let Ok(link) = std::fs::read_link(fd.path()) else { continue };
                let link = link.to_string_lossy();
                let inode = link.strip_prefix("socket:[").and_then(|t| t.strip_suffix(']')).and_then(|t| t.parse::<u64>().ok());
                if let Some(inode) = inode {
                    let pids = owners.entry(inode).or_default();
                    if !pids.contains(&pid) {
                        pids.push(pid);
                    }
                }
            }
        }
        owners.into_iter().collect()
    }

    fn proc_files(&self, targets: &[Target], file: ProcFile) -> Vec<(Target, String)> {
        let mut out = Vec::new();
        for t in targets {
            if self.check(t).is_err() {
                continue;
            }
            let Ok(text) = self.read_limited(&format!("{}/{}", t.pid, file.file_name())) else { continue };
            // A reused pid between the check and the read would leak another process's data.
            if self.start_time(t.pid) == Some(t.starttime) {
                out.push((*t, text));
            }
        }
        out
    }
}

fn root_command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env_clear().env("PATH", ROOT_PATH).env("LC_ALL", "C").current_dir("/").stdin(Stdio::null());
    command
}

fn trusted(path: &std::path::Path) -> bool {
    use std::{os::unix::fs::MetadataExt, path::Path};

    fn check(path: &Path, links: u8) -> bool {
        let parent = path.parent();
        if parent.is_some_and(|p| !check(p, links)) { return false; }
        let Ok(m) = path.symlink_metadata() else { return false };
        if m.uid() != 0 { return false; }
        if !m.is_symlink() { return m.mode() & 0o022 == 0; }
        links > 0 && path.read_link().is_ok_and(|target| {
            check(&parent.unwrap_or(Path::new("/")).join(target), links - 1)
        })
    }

    path.is_absolute() && check(path, 40)
}

fn root_tool(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(ROOT_PATH).map(|d| d.join(name)).find(|p| trusted(p) && p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

fn service_op(backend: ServiceBackendId, verb: ServiceVerb, unit: &str) -> Response {
    use ServiceBackendId as B;
    use ServiceVerb as V;
    use std::path::Path;
    let refuse = || failed(ErrorCode::OutOfRange, None, "Unknown service or unsupported service action");
    if !btm_ipc::valid_service_name(backend, unit) { return refuse(); }
    let mut command = match backend {
        B::Systemd => {
            let Some(bin) = root_tool("systemctl") else { return refuse() };
            let bin = bin.to_string_lossy();
            let known = root_command(&bin).args(["show", "--property=LoadState", "--value", "--", unit]).output()
                .is_ok_and(|o| o.status.success() && matches!(String::from_utf8_lossy(&o.stdout).trim(), "loaded" | "masked" | "error" | "bad-setting"));
            if !known { return refuse(); }
            let mut c = root_command(&bin);
            c.args(["--no-ask-password", verb.as_str(), "--", unit]);
            c
        }
        B::OpenRc | B::SysV => {
            let script = Path::new("/etc/init.d").join(unit);
            if !script.is_file() || !trusted(&script) { return refuse(); }
            let (tool, args) = match (backend, verb) {
                (B::OpenRc, V::Start | V::Stop | V::Restart) => (root_tool("rc-service"), vec![unit, verb.as_str()]),
                (B::OpenRc, V::Enable | V::Disable) => (root_tool("rc-update"), vec![if verb == V::Enable { "add" } else { "del" }, unit, "default"]),
                (B::SysV, V::Start | V::Stop | V::Restart) => {
                    if let Some(service) = root_tool("service") { (Some(service), vec![unit, verb.as_str()]) }
                    else { (Some(script), vec![verb.as_str()]) }
                }
                (B::SysV, V::Enable | V::Disable) => {
                    if let Some(tool) = root_tool("update-rc.d") { (Some(tool), vec![unit, verb.as_str()]) }
                    else { (root_tool("chkconfig"), vec![unit, if verb == V::Enable { "on" } else { "off" }]) }
                }
                _ => return refuse(),
            };
            let Some(tool) = tool else { return refuse() };
            let mut c = root_command(&tool.to_string_lossy());
            c.args(args);
            c
        }
        B::Runit => {
            let Some(dir) = btm_ipc::RUNIT_ACTIVE_DIRS.into_iter().map(Path::new).find(|d| d.is_dir()) else { return refuse() };
            if !trusted(dir) { return refuse(); }
            let path = dir.join(unit);
            if verb == V::Enable || verb == V::Disable {
                let result = if verb == V::Enable {
                    let Some(src) = btm_ipc::RUNIT_DEFINITION_DIRS.into_iter().map(|d| Path::new(d).join(unit)).find(|p| p.join("run").is_file() && trusted(&p.join("run"))) else { return refuse() };
                    std::os::unix::fs::symlink(src, path)
                } else {
                    if !path.is_symlink() || !path.join("run").is_file() || !trusted(&path.join("run")) { return refuse(); }
                    std::fs::remove_file(path)
                };
                return match result { Ok(()) => Response::Done, Err(e) => failed(ErrorCode::Os, e.raw_os_error(), e.to_string()) };
            }
            let action = match verb { V::Start => "up", V::Stop => "down", V::Restart => "restart", V::Reload => "hup", _ => return refuse() };
            use std::os::unix::fs::FileTypeExt;
            let control = path.join("supervise/control");
            if !path.join("run").is_file() || !trusted(&path.join("run"))
                || !trusted(&control) || !control.symlink_metadata().is_ok_and(|m| m.file_type().is_fifo()) {
                return refuse();
            }
            let Some(bin) = root_tool("sv") else { return refuse() };
            let mut c = root_command(&bin.to_string_lossy());
            c.arg(action).arg(path);
            c
        }
    };
    match command.output() {
        Ok(o) if o.status.success() => Response::Done,
        Ok(o) => {
            let text = if o.stderr.is_empty() { &o.stdout } else { &o.stderr };
            failed(ErrorCode::Os, None, String::from_utf8_lossy(text).trim().to_string())
        }
        Err(e) => failed(ErrorCode::Os, e.raw_os_error(), format!("Could not start service command: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own_target(ex: &Executor, pid: u32) -> Target {
        Target { pid, starttime: ex.start_time(pid).unwrap() }
    }

    #[test]
    fn reused_pids_and_missing_processes_are_refused() {
        let ex = Executor::default();
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let real = own_target(&ex, child.id());
        let wrong = Target { pid: real.pid, starttime: real.starttime + 1 };
        assert!(matches!(ex.execute(&Op::Signal { target: wrong, sig: 9 }), Response::Failed { code: ErrorCode::PidReused, .. }));
        assert!(matches!(ex.read(&Query::ProcFds { target: wrong }), Response::Failed { code: ErrorCode::PidReused, .. }));
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(ex.execute(&Op::Signal { target: real, sig: 9 }), Response::Done);
        child.wait().unwrap();
        assert!(matches!(ex.execute(&Op::Signal { target: real, sig: 9 }), Response::Failed { code: ErrorCode::NoSuchProcess, .. }));
    }

    #[test]
    fn refuses_invalid_or_missing_services() {
        use ServiceBackendId::*;
        for backend in [Systemd, OpenRc, Runit, SysV] {
            let missing = format!("btm-no-such-unit-{}.service", std::process::id());
            for unit in ["../x", "-rf", "a/b", &missing] {
                assert!(matches!(service_op(backend, ServiceVerb::Start, unit), Response::Failed { code: ErrorCode::OutOfRange, .. }));
            }
        }
    }

    #[test]
    fn the_helper_never_acts_on_itself() {
        let ex = Executor::default();
        let me = own_target(&ex, std::process::id());
        assert!(matches!(ex.execute(&Op::Signal { target: me, sig: 15 }), Response::Failed { code: ErrorCode::OutOfRange, .. }));
    }

    #[test]
    fn proc_files_skip_stale_targets() {
        let ex = Executor::default();
        let me = own_target(&ex, std::process::id());
        let stale = Target { pid: me.pid, starttime: me.starttime + 1 };
        let ex2 = Executor { proc_root: PathBuf::from("/proc"), self_pid: 0 };
        let Response::Files(files) = ex2.read(&Query::ProcFiles { targets: vec![me, stale], file: ProcFile::Environ }) else { panic!() };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, me);
    }
}
