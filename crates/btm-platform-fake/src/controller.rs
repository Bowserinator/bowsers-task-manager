//! Fake process controller that records actions and can inject failures.
use crate::processes::SELF_UID;
use btm_core::error::{errno, ActionError, Allowed, PrivilegeState};
use btm_core::process::{Pid, ProcKey, ProcessRow};
use btm_core::traits::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailMode {
    None,
    Eperm,
    Esrch,
    Einval,
    /// EPERM for odd PIDs only: partial failures when signalling a tree.
    EpermOdd,
}

impl FailMode {
    /// `eperm`, `esrch`, `einval`, `partial`; anything else means no failures.
    pub fn parse(s: &str) -> FailMode {
        match s {
            "eperm" => FailMode::Eperm,
            "esrch" => FailMode::Esrch,
            "einval" => FailMode::Einval,
            "partial" => FailMode::EpermOdd,
            _ => FailMode::None,
        }
    }
}

#[derive(Clone)]
pub struct FakeController {
    inner: Arc<Inner>,
}

struct Inner {
    fail: Mutex<FailMode>,
    log: Mutex<Vec<String>>,
    children: HashMap<Pid, Vec<Pid>>,
}

impl FakeController {
    pub fn new(parent_table: &[(Pid, Pid)]) -> Self {
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        for (pid, ppid) in parent_table {
            children.entry(*ppid).or_default().push(*pid);
        }
        FakeController { inner: Arc::new(Inner { fail: Mutex::new(FailMode::None), log: Mutex::new(vec![]), children }) }
    }

    pub fn set_fail_mode(&self, m: FailMode) {
        *self.inner.fail.lock().unwrap() = m;
    }
    pub fn log(&self) -> Vec<String> {
        self.inner.log.lock().unwrap().clone()
    }

    fn check(&self, syscall: &str, pid: Pid) -> Result<(), ActionError> {
        let code = match *self.inner.fail.lock().unwrap() {
            FailMode::None => return Ok(()),
            FailMode::Eperm => errno::EPERM,
            FailMode::Esrch => errno::ESRCH,
            FailMode::Einval => errno::EINVAL,
            FailMode::EpermOdd if pid % 2 == 1 => errno::EPERM,
            FailMode::EpermOdd => return Ok(()),
        };
        Err(ActionError::new(syscall, Some(code), Some(pid), format!("{syscall} failed for PID {pid}")))
    }

    fn record(&self, s: String) {
        self.inner.log.lock().unwrap().push(s);
    }

    /// Post-order (leaves first) list of `root` and all descendants; cycle-safe.
    fn descendants_leaves_first(&self, root: Pid) -> Vec<Pid> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![(root, false)];
        while let Some((p, visited)) = stack.pop() {
            if visited {
                out.push(p);
                continue;
            }
            if !seen.insert(p) {
                continue;
            }
            stack.push((p, true));
            if let Some(ch) = self.inner.children.get(&p) {
                for c in ch {
                    stack.push((*c, false));
                }
            }
        }
        out
    }
}

impl ProcessController for FakeController {
    fn signal(&self, key: ProcKey, sig: Signal) -> Result<(), ActionError> {
        self.check("kill", key.pid)?;
        self.record(format!("kill({}, {})", key.pid, sig.name()));
        Ok(())
    }
    fn signal_tree(&self, root: ProcKey, sig: Signal) -> Vec<(Pid, Result<(), ActionError>)> {
        self.descendants_leaves_first(root.pid)
            .into_iter()
            .map(|p| {
                let r = self.check("kill", p).map(|_| self.record(format!("kill({}, {})", p, sig.name())));
                (p, r)
            })
            .collect()
    }
    fn set_nice(&self, key: ProcKey, nice: i32) -> Result<(), ActionError> {
        if !(-20..=19).contains(&nice) {
            return Err(ActionError::new("setpriority", Some(errno::EINVAL), Some(key.pid), "nice out of range"));
        }
        self.check("setpriority", key.pid)?;
        self.record(format!("setpriority({}, {})", key.pid, nice));
        Ok(())
    }
    fn set_ioprio(&self, key: ProcKey, class: IoClass, level: u8) -> Result<(), ActionError> {
        self.check("ioprio_set", key.pid)?;
        self.record(format!("ioprio_set({}, {:?}, {})", key.pid, class, level));
        Ok(())
    }
    fn set_affinity(&self, key: ProcKey, cpus: &CpuSet) -> Result<(), ActionError> {
        if cpus.is_empty() {
            return Err(ActionError::new("sched_setaffinity", Some(errno::EINVAL), Some(key.pid), "empty CPU set"));
        }
        self.check("sched_setaffinity", key.pid)?;
        self.record(format!("sched_setaffinity({}, {:?})", key.pid, cpus.0));
        Ok(())
    }
    fn can_act_on(&self, row: &ProcessRow, privilege: PrivilegeState) -> Allowed {
        if row.uid == SELF_UID || privilege.is_elevated() {
            Allowed::Yes
        } else {
            Allowed::No("Requires administrator rights".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<(Pid, Pid)> {
        vec![(1, 0), (10, 1), (11, 10), (12, 10), (13, 11)]
    }

    #[test]
    fn tree_signal_is_leaves_first() {
        let c = FakeController::new(&table());
        let res = c.signal_tree(ProcKey::new(10, 0), Signal::Term);
        let order: Vec<Pid> = res.iter().map(|(p, _)| *p).collect();
        assert_eq!(*order.last().unwrap(), 10);
        let pos = |p| order.iter().position(|x| *x == p).unwrap();
        assert!(pos(13) < pos(11));
        assert_eq!(order.len(), 4);
        assert!(res.iter().all(|(_, r)| r.is_ok()));
    }

    #[test]
    fn injected_failures_map_to_hints() {
        let c = FakeController::new(&table());
        c.set_fail_mode(FailMode::Eperm);
        let e = c.signal(ProcKey::new(10, 0), Signal::Kill).unwrap_err();
        assert_eq!(e.hint, Some(btm_core::error::Hint::NotYourProcess));
        c.set_fail_mode(FailMode::Esrch);
        assert_eq!(c.signal(ProcKey::new(10, 0), Signal::Kill).unwrap_err().hint, Some(btm_core::error::Hint::ProcessGone));
        c.set_fail_mode(FailMode::None);
        assert!(c.signal(ProcKey::new(10, 0), Signal::Term).is_ok());
        assert_eq!(c.log().len(), 1);
    }

    #[test]
    fn validation() {
        let c = FakeController::new(&table());
        assert!(c.set_nice(ProcKey::new(10, 0), 25).is_err());
        assert!(c.set_affinity(ProcKey::new(10, 0), &CpuSet(vec![])).is_err());
        assert!(c.set_affinity(ProcKey::new(10, 0), &CpuSet(vec![0, 1])).is_ok());
    }

    #[test]
    fn permissions() {
        let c = FakeController::new(&table());
        let mut root = ProcessRow::basic(1, 0, "init");
        root.uid = 0;
        assert!(!c.can_act_on(&root, PrivilegeState::Standard).is_yes());
        assert!(c.can_act_on(&root, PrivilegeState::Elevated).is_yes());
        let mine = ProcessRow::basic(2, 1, "mine");
        assert!(c.can_act_on(&mine, PrivilegeState::Standard).is_yes());
    }
}
