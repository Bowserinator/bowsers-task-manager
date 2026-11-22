//! Signals, priorities and CPU affinity for processes on the running machine.
use crate::fs::Fs;
use crate::helper::HelperClient;
use crate::procfs::PidStat;
use btm_core::error::{errno, ActionError, Allowed, PrivilegeState};
use btm_core::process::{Pid, ProcKey, ProcessRow};
use btm_core::traits::{CpuSet, IoClass, ProcessController, Signal};
use btm_ipc::{Op, Target};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_SHIFT: u32 = 13;
const MAX_IO_LEVEL: u8 = 7;

pub struct LinuxController {
    fs: Fs,
    euid: u32,
    read_only: bool,
    helper: Option<Arc<HelperClient>>,
}

impl LinuxController {
    pub fn new(fs: Fs) -> Self {
        let euid = btm_ipc::unix::effective_uid();
        LinuxController { fs, euid, read_only: false, helper: None }
    }

    /// Refuses every action; for recorded machines whose process ids mean nothing here.
    pub fn read_only(fs: Fs) -> Self {
        LinuxController { read_only: true, ..LinuxController::new(fs) }
    }

    pub fn system() -> Self {
        LinuxController::new(Fs::system())
    }

    /// Retries refused actions through the administrator helper while it is connected.
    pub fn with_helper(mut self, helper: Option<Arc<HelperClient>>) -> Self {
        self.helper = helper;
        self
    }

    /// Hands an action the kernel refused to the helper when the session is elevated.
    fn or_helper(&self, local: Result<(), ActionError>, op: impl FnOnce() -> Op) -> Result<(), ActionError> {
        match local {
            Err(e) if !self.read_only && matches!(e.errno, Some(errno::EPERM | errno::EACCES)) => match &self.helper {
                Some(h) if h.state().is_elevated() => h.op(op()),
                _ => Err(e),
            },
            other => other,
        }
    }

    fn stat(&self, pid: Pid) -> Option<PidStat> {
        let text = self.fs.read_proc(&format!("{pid}/stat")).ok()?;
        PidStat::parse(&text).ok()
    }

    /// Refuses to act on a process that exited and whose id was handed to another one.
    fn check_same_process(&self, syscall: &str, key: ProcKey) -> Result<(), ActionError> {
        if self.read_only {
            return Err(os_error(syscall, key.pid, errno::EPERM));
        }
        match self.stat(key.pid) {
            Some(s) if s.starttime == key.starttime => Ok(()),
            _ => Err(os_error(syscall, key.pid, errno::ESRCH)),
        }
    }

    fn thread_ids(&self, pid: Pid) -> Vec<Pid> {
        let tids: Vec<Pid> = self
            .fs
            .list_proc(&format!("{pid}/task"))
            .unwrap_or_default()
            .iter()
            .filter_map(|n| n.parse().ok())
            .collect();
        if tids.is_empty() {
            vec![pid]
        } else {
            tids
        }
    }

    /// Runs `op` on every thread of the process. Threads that exit meanwhile are ignored.
    fn for_each_thread(
        &self,
        syscall: &str,
        key: ProcKey,
        op: impl Fn(Pid) -> Result<(), i32>,
    ) -> Result<(), ActionError> {
        self.check_same_process(syscall, key)?;
        for tid in self.thread_ids(key.pid) {
            match op(tid) {
                Ok(()) => {}
                Err(errno::ESRCH) if tid != key.pid => {}
                Err(e) => return Err(os_error(syscall, key.pid, e)),
            }
        }
        Ok(())
    }

    /// Process ids with their start times, grouped by parent.
    fn children_by_parent(&self) -> HashMap<Pid, Vec<ProcKey>> {
        let mut map: HashMap<Pid, Vec<ProcKey>> = HashMap::new();
        for pid in self.fs.list_pids().unwrap_or_default() {
            if let Some(s) = self.stat(pid) {
                map.entry(s.ppid).or_default().push(ProcKey::new(pid, s.starttime));
            }
        }
        map
    }

    fn send_signal(&self, key: ProcKey, sig: i32) -> Result<(), i32> {
        if self.read_only {
            return Err(errno::EPERM);
        }
        // SAFETY: both calls take plain integers (and a null `siginfo`); the descriptor returned by
        // `pidfd_open` is closed before returning.
        unsafe {
            let no_flags: libc::c_uint = 0;
            let fd = libc::syscall(libc::SYS_pidfd_open, key.pid as libc::c_int, no_flags);
            if fd < 0 {
                let e = last_errno();
                return if e == libc::ENOSYS { self.kill_checked(key, sig) } else { Err(e) };
            }
            let fd = fd as libc::c_int;
            // The descriptor pins the process, so a matching start time now means it is the right one.
            let result = if self.stat(key.pid).is_some_and(|s| s.starttime == key.starttime) {
                let r = libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    fd,
                    sig,
                    std::ptr::null::<libc::siginfo_t>(),
                    no_flags,
                );
                if r == 0 {
                    Ok(())
                } else {
                    Err(last_errno())
                }
            } else {
                Err(errno::ESRCH)
            };
            libc::close(fd);
            result
        }
    }

    /// For kernels without process descriptors.
    fn kill_checked(&self, key: ProcKey, sig: i32) -> Result<(), i32> {
        if !self.stat(key.pid).is_some_and(|s| s.starttime == key.starttime) {
            return Err(errno::ESRCH);
        }
        // SAFETY: `kill` takes plain integers.
        if unsafe { libc::kill(key.pid as libc::pid_t, sig) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn os_error(syscall: &str, pid: Pid, code: i32) -> ActionError {
    ActionError::new(syscall, Some(code), Some(pid), format!("{} (PID {pid})", errno::text(code)))
}

/// `root` and everything below it, children before their parents.
fn leaves_first(root: ProcKey, children: &HashMap<Pid, Vec<ProcKey>>) -> Vec<ProcKey> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = vec![(root, false)];
    while let Some((key, done)) = stack.pop() {
        if done {
            out.push(key);
            continue;
        }
        if !seen.insert(key.pid) {
            continue;
        }
        stack.push((key, true));
        for child in children.get(&key.pid).into_iter().flatten() {
            stack.push((*child, false));
        }
    }
    out
}

impl ProcessController for LinuxController {
    fn signal(&self, key: ProcKey, sig: Signal) -> Result<(), ActionError> {
        let local = self.send_signal(key, sig.number()).map_err(|e| os_error("kill", key.pid, e));
        self.or_helper(local, || Op::Signal { target: Target { pid: key.pid, starttime: key.starttime }, sig: sig.number() })
    }

    fn signal_tree(&self, root: ProcKey, sig: Signal) -> Vec<(Pid, Result<(), ActionError>)> {
        let children = self.children_by_parent();
        leaves_first(root, &children)
            .into_iter()
            .map(|key| (key.pid, self.signal(key, sig)))
            .collect()
    }

    fn set_nice(&self, key: ProcKey, nice: i32) -> Result<(), ActionError> {
        if !(-20..=19).contains(&nice) {
            return Err(os_error("setpriority", key.pid, errno::EINVAL));
        }
        let local = self.for_each_thread("setpriority", key, |tid| {
            // SAFETY: `setpriority` takes plain integers.
            let r = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, nice) };
            if r == 0 {
                Ok(())
            } else {
                Err(last_errno())
            }
        });
        self.or_helper(local, || Op::SetNice { target: Target { pid: key.pid, starttime: key.starttime }, nice })
    }

    fn set_ioprio(&self, key: ProcKey, class: IoClass, level: u8) -> Result<(), ActionError> {
        if level > MAX_IO_LEVEL {
            return Err(os_error("ioprio_set", key.pid, errno::EINVAL));
        }
        let (class, level) = match class {
            IoClass::RealTime => (1, level),
            IoClass::BestEffort => (2, level),
            IoClass::Idle => (3, 0),
        };
        let value = (class << IOPRIO_CLASS_SHIFT) | libc::c_int::from(level);
        let local = self.for_each_thread("ioprio_set", key, |tid| {
            // SAFETY: `ioprio_set` takes plain integers.
            let r = unsafe {
                libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, tid as libc::c_int, value)
            };
            if r == 0 {
                Ok(())
            } else {
                Err(last_errno())
            }
        });
        self.or_helper(local, || Op::SetIoPrio {
            target: Target { pid: key.pid, starttime: key.starttime },
            class: class as u8,
            level,
        })
    }

    fn set_affinity(&self, key: ProcKey, cpus: &CpuSet) -> Result<(), ActionError> {
        let Some(&highest) = cpus.0.iter().max() else {
            return Err(os_error("sched_setaffinity", key.pid, errno::EINVAL));
        };
        if highest as usize >= libc::CPU_SETSIZE as usize {
            return Err(os_error("sched_setaffinity", key.pid, errno::EINVAL));
        }
        let bits = libc::c_ulong::BITS as usize;
        let mut mask: Vec<libc::c_ulong> = vec![0; highest as usize / bits + 1];
        for &cpu in &cpus.0 {
            mask[cpu as usize / bits] |= 1 << (cpu as usize % bits);
        }
        let bytes = mask.len() * std::mem::size_of::<libc::c_ulong>();
        let local = self.for_each_thread("sched_setaffinity", key, |tid| {
            // SAFETY: `mask` is a live buffer of `bytes` bytes for the duration of the call.
            let r = unsafe {
                libc::syscall(libc::SYS_sched_setaffinity, tid as libc::pid_t, bytes, mask.as_ptr())
            };
            if r == 0 {
                Ok(())
            } else {
                Err(last_errno())
            }
        });
        self.or_helper(local, || Op::SetAffinity {
            target: Target { pid: key.pid, starttime: key.starttime },
            cpus: cpus.0.clone(),
        })
    }

    fn can_act_on(&self, row: &ProcessRow, privilege: PrivilegeState) -> Allowed {
        if self.read_only {
            Allowed::No("Recorded data cannot be controlled".into())
        } else if row.is_kernel_thread {
            Allowed::No("Kernel threads cannot be controlled".into())
        } else if row.uid == self.euid || self.euid == 0 || privilege.is_elevated() {
            Allowed::Yes
        } else {
            Allowed::No("Requires administrator rights".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    fn spawn(program: &str, args: &[&str]) -> (Child, ProcKey) {
        let child = Command::new(program).args(args).spawn().unwrap();
        let pid = child.id();
        let start = LinuxController::system().stat(pid).unwrap().starttime;
        (child, ProcKey::new(pid, start))
    }

    fn allowed_cpus(pid: Pid) -> Vec<u32> {
        let status = Fs::system().read_proc(&format!("{pid}/status")).unwrap();
        let list = crate::parse::find_value(&status, "Cpus_allowed_list").unwrap();
        crate::parse::parse_cpu_list(list).unwrap()
    }

    #[test]
    fn signals_reach_the_process_and_exits_are_reported() {
        let c = LinuxController::system();
        let (mut child, key) = spawn("sleep", &["30"]);
        c.signal(key, Signal::Term).unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(15));
        let err = c.signal(key, Signal::Term).unwrap_err();
        assert_eq!(err.errno, Some(errno::ESRCH));
    }

    #[test]
    fn reused_pid_is_refused() {
        let c = LinuxController::system();
        let (mut child, key) = spawn("sleep", &["30"]);
        let wrong = ProcKey::new(key.pid, key.starttime + 1);
        assert_eq!(c.signal(wrong, Signal::Kill).unwrap_err().errno, Some(errno::ESRCH));
        assert_eq!(c.set_nice(wrong, 5).unwrap_err().errno, Some(errno::ESRCH));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn tree_signal_covers_descendants_leaves_first() {
        let c = LinuxController::system();
        let (mut child, key) = spawn("sh", &["-c", "sleep 30 & wait"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !c.children_by_parent().contains_key(&key.pid) {
            assert!(Instant::now() < deadline, "the shell never started its child");
            std::thread::sleep(Duration::from_millis(10));
        }
        let results = c.signal_tree(key, Signal::Kill);
        assert_eq!(results.len(), 2);
        assert_eq!(results.last().unwrap().0, key.pid);
        assert!(results.iter().all(|(_, r)| r.is_ok()));
        child.wait().unwrap();
    }

    #[test]
    fn priority_and_affinity_changes_apply_and_bad_arguments_fail() {
        let c = LinuxController::system();
        let (mut child, key) = spawn("sleep", &["30"]);
        c.set_nice(key, 19).unwrap();
        assert_eq!(c.stat(key.pid).unwrap().nice, 19);
        assert_eq!(c.set_nice(key, 20).unwrap_err().errno, Some(errno::EINVAL));
        c.set_ioprio(key, IoClass::BestEffort, 4).unwrap();
        assert_eq!(c.set_ioprio(key, IoClass::BestEffort, 9).unwrap_err().errno, Some(errno::EINVAL));

        let cpu = allowed_cpus(key.pid)[0];
        c.set_affinity(key, &CpuSet(vec![cpu])).unwrap();
        assert_eq!(allowed_cpus(key.pid), vec![cpu]);
        assert!(c.set_affinity(key, &CpuSet(vec![])).is_err());
        assert!(c.set_affinity(key, &CpuSet(vec![100_000])).is_err());
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn read_only_controller_refuses_everything() {
        let c = LinuxController::read_only(Fs::system());
        let key = ProcKey::new(std::process::id(), 0);
        assert_eq!(c.signal(key, Signal::Term).unwrap_err().errno, Some(errno::EPERM));
        assert_eq!(c.set_nice(key, 1).unwrap_err().errno, Some(errno::EPERM));
        assert!(!c.can_act_on(&ProcessRow::basic(1, 0, "x"), PrivilegeState::Elevated).is_yes());
    }

    #[test]
    fn permissions_follow_ownership_and_privilege() {
        let c = LinuxController { fs: Fs::system(), euid: 1000, read_only: false, helper: None };
        let mut own = ProcessRow::basic(10, 1, "own");
        own.uid = 1000;
        let mut other = ProcessRow::basic(11, 1, "other");
        other.uid = 0;
        let mut kernel = other.clone();
        kernel.is_kernel_thread = true;
        assert!(c.can_act_on(&own, PrivilegeState::Standard).is_yes());
        assert!(!c.can_act_on(&other, PrivilegeState::Standard).is_yes());
        assert!(c.can_act_on(&other, PrivilegeState::Elevated).is_yes());
        assert!(!c.can_act_on(&kernel, PrivilegeState::Elevated).is_yes());
    }
}
