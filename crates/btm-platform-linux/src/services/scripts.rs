use super::{CmdOutput, RunFn};
use btm_core::error::{ActionError, Hint};
use btm_core::providers::{Availability, ColumnDesc, ServiceAction as A, ServiceBackendId as Id, ServiceCaps, ServiceEvent, ServiceInfo, ServiceScope as Scope, ServiceState as State, StartupType as Boot};
use btm_core::traits::{crossbeam_free::Sender, PrivilegeBroker, ServiceProvider};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub(super) struct Scripts {
    pub id: Id,
    pub run: RunFn,
    pub euid: u32,
    pub runit: Option<PathBuf>,
    pub user_runit: Option<PathBuf>,
    pub boot_tool: Option<&'static str>,
    pub openrc_update: bool,
    pub sysv_service: bool,
}

fn names(dir: &Path, filter: impl Fn(&Path) -> bool) -> impl Iterator<Item = String> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(move |entry| {
        let n = entry.file_name().into_string().ok()?;
        (btm_ipc::valid_service_name(btm_ipc::ServiceBackendId::SysV, &n) && filter(&entry.path())).then_some(n)
    })
}

fn row(name: String, scope: Scope, state: State, startup_type: Boot, group: String) -> ServiceInfo {
    ServiceInfo { name, scope, state, startup_type, group, pid: None, description: String::new(), startup_label: None }
}

fn openrc_states(text: &str) -> BTreeMap<&str, State> {
    text.lines().filter_map(|s| {
        let (name, status) = s.trim().split_once('[')?;
        let status = status.split_once(']')?.0.trim();
        let name = name.trim();
        (!name.is_empty()).then_some((name, match status.split_ascii_whitespace().next()? {
            "started" => State::Running,
            "stopped" => State::Stopped,
            "crashed" | "failed" => State::Failed,
            "starting" | "stopping" => State::Activating,
            _ => State::Unknown,
        }))
    }).collect()
}

fn openrc_levels(text: &str) -> BTreeMap<&str, Vec<&str>> {
    text.lines().filter_map(|s| {
        let (name, levels) = s.split_once('|')?;
        Some((name.trim(), levels.split_ascii_whitespace().collect()))
    }).collect()
}

fn runit_status(text: &str) -> (State, Option<u32>) {
    let text = text.lines().next().unwrap_or("");
    if text.starts_with("run: ") {
        (State::Running, text.split_once("(pid ").and_then(|(_, p)| p.split_once(')')).and_then(|(p, _)| p.parse().ok()))
    } else if text.starts_with("down: ") {
        (State::Stopped, None)
    } else if text.starts_with("finish: ") {
        (State::Activating, None)
    } else { (State::Unknown, None) }
}

fn sysv_status(status: Option<i32>) -> State {
    match status { Some(0) => State::Running, Some(3) => State::Stopped, Some(1 | 2) => State::Failed, _ => State::Unknown }
}

impl Scripts {
    fn call(&self, program: &str, args: &[&str]) -> Result<CmdOutput, ActionError> {
        (self.run)(program, &args.iter().map(|v| (*v).to_string()).collect::<Vec<_>>())
            .map_err(|e| ActionError::new(program, e.raw_os_error(), None, format!("Could not start {program}: {e}")))
    }

    fn checked(&self, program: &str, args: &[&str]) -> Result<String, ActionError> {
        let o = self.call(program, args)?;
        if o.ok { Ok(o.stdout) } else {
            let text = if o.stderr.trim().is_empty() { o.stdout.trim() } else { o.stderr.trim() };
            Err(ActionError::new(program, None, None, format!("{program} {} failed: {text}", args.join(" "))))
        }
    }

    fn runit_dir(&self, scope: Scope) -> Option<&Path> {
        match scope { Scope::System => self.runit.as_deref(), Scope::User => self.user_runit.as_deref() }
    }

    fn runit_definitions(&self, name: &str) -> impl Iterator<Item = PathBuf> + '_ {
        let name = name.to_owned();
        btm_ipc::RUNIT_DEFINITION_DIRS.into_iter().map(move |d| Path::new(d).join(&name)).filter(|p| p.join("run").is_file())
    }

    fn sysv_call(&self, name: &str, verb: &str) -> Result<CmdOutput, ActionError> {
        if self.sysv_service { self.call("service", &[name, verb]) }
        else { self.call(&format!("/etc/init.d/{name}"), &[verb]) }
    }

    fn openrc(&self, scope: Scope) -> Result<Vec<ServiceInfo>, ActionError> {
        let list = self.checked("rc-service", &["-l"])?;
        let status = self.checked("rc-status", &["-a"]).unwrap_or_default();
        let states = openrc_states(&status);
        let boot = self.checked("rc-update", &["show"]).ok();
        let levels = openrc_levels(boot.as_deref().unwrap_or(""));
        Ok(list.lines().map(str::trim).filter(|n| btm_ipc::valid_service_name(btm_ipc::ServiceBackendId::OpenRc, n)).map(|name| {
            let l = levels.get(name).map(Vec::as_slice).unwrap_or_default();
            let state = states.get(name).copied().unwrap_or(State::Unknown);
            let startup = if boot.is_none() { Boot::Unknown } else if l.contains(&"default") { Boot::Automatic } else { Boot::Manual };
            row(name.into(), scope, state, startup, l.join(", "))
        }).collect())
    }

    fn runit(&self, scope: Scope) -> Vec<ServiceInfo> {
        let Some(dir) = self.runit_dir(scope) else { return Vec::new() };
        let enabled: BTreeSet<_> = names(dir, |p| p.join("run").is_file()).collect();
        let mut all = enabled.clone();
        if scope == Scope::System {
            for d in btm_ipc::RUNIT_DEFINITION_DIRS { all.extend(names(Path::new(d), |p| p.join("run").is_file())); }
        }
        all.into_iter().map(|n| {
            let path = dir.join(&n);
            let active = enabled.contains(&n);
            let (state, pid) = if active {
                let status = path.to_str().and_then(|p| self.call("sv", &["status", p]).ok());
                status.as_ref().map_or((State::Unknown, None), |o| runit_status(&o.stdout))
            } else { (State::Stopped, None) };
            let mut info = row(n, scope, state, if active && !path.join("down").exists() { Boot::Automatic } else { Boot::Disabled }, String::new());
            info.pid = pid;
            info
        }).collect()
    }

    fn sysv(&self, scope: Scope) -> Vec<ServiceInfo> {
        let mut enabled: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut known = false;
        for level in 2..=5 {
            for d in [format!("/etc/rc{level}.d"), format!("/etc/rc.d/rc{level}.d")] {
                let Ok(entries) = std::fs::read_dir(d) else { continue };
                known = true;
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(s) = name.to_str() else { continue };
                    let b = s.as_bytes();
                    if b.len() > 3 && b[0] == b'S' && b[1..3].iter().all(u8::is_ascii_digit) && entry.path().is_file() {
                        let levels = enabled.entry(s[3..].into()).or_default();
                        let l = level.to_string();
                        if !levels.contains(&l) { levels.push(l); }
                    }
                }
            }
        }
        names(Path::new("/etc/init.d"), |p| {
            use std::os::unix::fs::PermissionsExt;
            p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        }).map(|n| {
            let state = sysv_status(self.sysv_call(&n, "status").ok().and_then(|o| o.code));
            let levels = enabled.remove(&n).unwrap_or_default();
            let boot = if !known { Boot::Unknown } else if levels.is_empty() { Boot::Disabled } else { Boot::Automatic };
            row(n, scope, state, boot, levels.join(", "))
        }).collect()
    }
}

impl ServiceProvider for Scripts {
    fn id(&self) -> &'static str { match self.id { Id::OpenRc => "openrc", Id::Runit => "runit", _ => "sysv" } }
    fn probe(&self) -> Availability { Availability::Available }
    fn caps(&self) -> ServiceCaps {
        let mut actions = vec![A::Start, A::Stop, A::Restart];
        let mut scopes = vec![Scope::System];
        let (backend_name, group_title) = match self.id {
            Id::OpenRc => ("OpenRC", "Runlevel"),
            Id::Runit => {
                if self.runit.is_none() { scopes.clear(); }
                if self.user_runit.is_some() { scopes.push(Scope::User); }
                actions.push(A::Reload);
                ("runit", "Group")
            }
            _ => ("SysV init", "Runlevel"),
        };
        if match self.id { Id::OpenRc => self.openrc_update, Id::Runit => self.runit.is_some(), _ => self.boot_tool.is_some() } {
            actions.extend([A::Enable, A::Disable]);
        }
        ServiceCaps { scopes, actions, logs: false, group_title, backend_name }
    }
    fn columns(&self) -> Vec<ColumnDesc> { Vec::new() }
    fn list(&self, scope: Scope) -> Result<Vec<ServiceInfo>, ActionError> {
        if !self.scopes().contains(&scope) { return Ok(Vec::new()); }
        match self.id { Id::OpenRc => self.openrc(scope), Id::Runit => Ok(self.runit(scope)), _ => Ok(self.sysv(scope)) }
    }
    fn watch(&self, _tx: Sender<ServiceEvent>) {}
    fn actions(&self, s: &ServiceInfo) -> Vec<A> {
        let mut actions = self.caps().actions;
        if self.id == Id::Runit {
            let active = self.runit_dir(s.scope).is_some_and(|d| d.join(&s.name).join("run").is_file());
            let linked = self.runit_dir(s.scope).is_some_and(|d| d.join(&s.name).is_symlink());
            actions.retain(|a| match a {
                A::Enable => s.scope == Scope::System && !active && self.runit_definitions(&s.name).next().is_some(),
                A::Disable => s.scope == Scope::System && linked,
                _ => active,
            });
        }
        actions
    }
    fn config_path(&self, s: &ServiceInfo) -> Option<String> {
        if !btm_ipc::valid_service_name(btm_ipc::ServiceBackendId::SysV, &s.name) { return None; }
        let path = if self.id == Id::Runit {
            let active = self.runit_dir(s.scope).map(|d| d.join(&s.name)).filter(|p| p.join("run").is_file());
            active.or_else(|| self.runit_definitions(&s.name).next())?
        } else {
            Some(Path::new("/etc/init.d").join(&s.name)).filter(|p| p.is_file())?
        };
        path.to_str().map(str::to_string)
    }
    fn needs_admin(&self, s: &ServiceInfo, a: A) -> bool { s.scope == Scope::System && a != A::ViewLogs }
    fn perform(&self, s: &ServiceInfo, a: A, auth: &dyn PrivilegeBroker) -> Result<(), ActionError> {
        let name = s.name.as_str();
        if !btm_ipc::valid_service_name(btm_ipc::ServiceBackendId::SysV, name) || !self.scopes().contains(&s.scope) || !self.actions(s).contains(&a) {
            return Err(ActionError::new(self.id(), None, None, "Not a supported service action"));
        }
        if self.needs_admin(s, a) && self.euid != 0 {
            if auth.state().is_elevated() { return auth.service_op(self.id, name, a); }
            let mut e = ActionError::new(self.id(), None, None, "This service action requires administrator access");
            e.hint = Some(Hint::RetryAsAdmin);
            return Err(e);
        }
        let verb = match a { A::Start => "start", A::Stop => "stop", A::Restart => "restart", A::Reload => "reload", A::Enable => "enable", A::Disable => "disable", _ => unreachable!() };
        match (self.id, a) {
            (Id::OpenRc, A::Enable | A::Disable) => self.checked("rc-update", &[if a == A::Enable { "add" } else { "del" }, name, "default"]).map(|_| ()),
            (Id::OpenRc, _) => self.checked("rc-service", &[name, verb]).map(|_| ()),
            (Id::Runit, _) => {
                let dir = self.runit_dir(s.scope).unwrap();
                let path = dir.join(name);
                if a == A::Enable || a == A::Disable {
                    let result = if a == A::Enable {
                        let source = self.runit_definitions(name).next().ok_or_else(|| ActionError::new("sv", None, None, "Service definition not found"))?;
                        std::os::unix::fs::symlink(source, &path)
                    } else { std::fs::remove_file(&path) };
                    return result.map_err(|e| ActionError::new("sv", e.raw_os_error(), None, e.to_string()));
                }
                let path = path.to_str().ok_or_else(|| ActionError::new("sv", None, None, "Service path is not UTF-8"))?;
                let verb = match a { A::Start => "up", A::Stop => "down", A::Reload => "hup", _ => verb };
                self.checked("sv", &[verb, path]).map(|_| ())
            }
            (Id::SysV, A::Enable | A::Disable) => {
                if self.boot_tool == Some("update-rc.d") { self.checked("update-rc.d", &[name, verb]) }
                else { self.checked("chkconfig", &[name, if a == A::Enable { "on" } else { "off" }]) }.map(|_| ())
            }
            _ => {
                let o = self.sysv_call(name, verb)?;
                if o.ok { Ok(()) } else { Err(ActionError::new("service", None, None, format!("{name} {verb} failed: {}{}", o.stdout, o.stderr))) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scripts(id: Id, run: RunFn) -> Scripts {
        Scripts {
            id, run, euid: 0, runit: None, user_runit: None,
            boot_tool: Some("update-rc.d"), openrc_update: true, sysv_service: true,
        }
    }

    #[test]
    fn service_actions_use_fixed_arguments() {
        use std::sync::{Arc, Mutex};
        struct Root;
        impl PrivilegeBroker for Root {
            fn state(&self) -> btm_core::error::PrivilegeState { btm_core::error::PrivilegeState::Elevated }
            fn authenticate(&self) -> Result<(), ActionError> { Ok(()) }
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = calls.clone();
        let run: RunFn = Arc::new(move |cmd, args| {
            captured.lock().unwrap().push(format!("{cmd} {}", args.join(" ")));
            Ok(CmdOutput { ok: true, ..CmdOutput::default() })
        });
        let service = row("demo".into(), Scope::System, State::Stopped, Boot::Disabled, String::new());
        let openrc = scripts(Id::OpenRc, run.clone());
        openrc.perform(&service, A::Start, &Root).unwrap();
        openrc.perform(&service, A::Enable, &Root).unwrap();
        assert!(openrc.perform(&service, A::Mask, &Root).is_err());
        let mut sysv = scripts(Id::SysV, run.clone());
        sysv.perform(&service, A::Restart, &Root).unwrap();
        sysv.perform(&service, A::Disable, &Root).unwrap();
        sysv.boot_tool = Some("chkconfig");
        sysv.perform(&service, A::Enable, &Root).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let demo = dir.path().join("demo");
        std::fs::create_dir(&demo).unwrap();
        std::fs::write(demo.join("run"), "").unwrap();
        let mut runit = scripts(Id::Runit, run);
        runit.user_runit = Some(dir.path().to_owned());
        let user = ServiceInfo { scope: Scope::User, ..service };
        assert!(!runit.needs_admin(&user, A::Reload));
        runit.perform(&user, A::Reload, &Root).unwrap();
        assert_eq!(*calls.lock().unwrap(), [
            "rc-service demo start".into(), "rc-update add demo default".into(),
            "service demo restart".into(), "update-rc.d demo disable".into(),
            "chkconfig demo on".into(), format!("sv hup {}", demo.display()),
        ]);
    }

    #[test]
    fn parses_service_manager_status() {
        assert_eq!(openrc_states("Runlevel: default\n sshd [ started ]\n bad [ crashed ]")["bad"], State::Failed);
        assert_eq!(openrc_levels("sshd | default boot")["sshd"], ["default", "boot"]);
        assert_eq!(runit_status("run: /var/service/sshd: (pid 123) 42s; run: log: (pid 3) 1s"), (State::Running, Some(123)));
        assert_eq!(runit_status("fail: sshd: unable to change to service directory"), (State::Unknown, None));
        assert_eq!(sysv_status(Some(3)), State::Stopped);
        assert_eq!(sysv_status(Some(4)), State::Unknown);
    }
}
