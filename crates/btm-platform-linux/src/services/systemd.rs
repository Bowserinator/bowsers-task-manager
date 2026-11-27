//! Services managed by systemd.
use btm_core::error::{ActionError, Hint};
use btm_core::providers::{Availability, ColumnDesc, ServiceAction, ServiceBackendId, ServiceCaps, ServiceEvent, ServiceInfo, ServiceScope, ServiceState, StartupType};
use btm_core::traits::crossbeam_free::Sender;
use btm_core::traits::{PrivilegeBroker, ServiceProvider};
use std::collections::{HashMap, HashSet};
use super::{CmdOutput, RunFn};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitRow {
    pub name: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

/// Rows of `systemctl list-units --plain --no-legend`.
pub fn parse_list_units(text: &str) -> Vec<UnitRow> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start_matches(['●', '*', '○', '×']).trim();
            let mut it = line.split_ascii_whitespace();
            let (name, _load, active, sub) = (it.next()?, it.next()?, it.next()?, it.next()?);
            Some(UnitRow {
                name: name.to_string(),
                active: active.to_string(),
                sub: sub.to_string(),
                description: it.collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

/// Unit file states by unit name from `systemctl list-unit-files --plain --no-legend`.
pub fn parse_unit_files(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let mut it = line.split_ascii_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string()))
        })
        .collect()
}

/// Main process id and slice by unit name from `systemctl show` output.
pub fn parse_show(text: &str) -> HashMap<String, (Option<u32>, String)> {
    let mut out = HashMap::new();
    for block in text.split("\n\n") {
        let (mut id, mut pid, mut slice) = (None, None, String::new());
        for line in block.lines() {
            match line.split_once('=') {
                Some(("Id", v)) => id = Some(v.to_string()),
                Some(("MainPID", v)) => pid = v.parse::<u32>().ok().filter(|p| *p > 0),
                Some(("Slice", v)) => slice = v.to_string(),
                _ => {}
            }
        }
        if let Some(id) = id {
            out.insert(id, (pid, slice));
        }
    }
    out
}

fn state_of(active: &str) -> ServiceState {
    match active {
        "active" | "reloading" => ServiceState::Running,
        "activating" => ServiceState::Activating,
        "failed" => ServiceState::Failed,
        _ => ServiceState::Stopped,
    }
}

fn startup_type(file_state: Option<&str>) -> StartupType {
    match file_state {
        Some("enabled" | "enabled-runtime" | "alias") => StartupType::Automatic,
        Some("disabled") => StartupType::Disabled,
        Some("masked" | "masked-runtime") => StartupType::Masked,
        _ => StartupType::Manual,
    }
}

/// Combines the three listings into service rows.
pub fn merge_units(
    units: Vec<UnitRow>,
    files: &HashMap<String, String>,
    details: &HashMap<String, (Option<u32>, String)>,
    scope: ServiceScope,
) -> Vec<ServiceInfo> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for u in units {
        seen.insert(u.name.clone());
        let (pid, slice) = details.get(&u.name).cloned().unwrap_or((None, String::new()));
        out.push(ServiceInfo {
            description: if u.description.is_empty() { u.name.clone() } else { u.description },
            state: state_of(&u.active),
            startup_type: startup_type(files.get(&u.name).map(String::as_str)),
            startup_label: None,
            pid,
            group: slice,
            name: u.name,
            scope,
        });
    }
    for (name, state) in files {
        if name.ends_with("@.service") || seen.contains(name) {
            continue;
        }
        out.push(ServiceInfo {
            description: name.clone(),
            state: ServiceState::Stopped,
            startup_type: startup_type(Some(state)),
            startup_label: None,
            pid: None,
            group: String::new(),
            name: name.clone(),
            scope,
        });
    }
    out
}

fn verb(a: ServiceAction) -> Option<&'static str> {
    match a {
        ServiceAction::Start => Some("start"),
        ServiceAction::Stop => Some("stop"),
        ServiceAction::Restart => Some("restart"),
        ServiceAction::Reload => Some("reload"),
        ServiceAction::Enable => Some("enable"),
        ServiceAction::Disable => Some("disable"),
        ServiceAction::Mask => Some("mask"),
        ServiceAction::Unmask => Some("unmask"),
        ServiceAction::ViewLogs => None,
    }
}

fn failure(program: &str, args: &str, stderr: &str) -> ActionError {
    let text = stderr.trim();
    let mut e = ActionError::new(program, None, None, format!("{program} {args}: {}", if text.is_empty() { "the command failed" } else { text }));
    if text.contains("Access denied") || text.contains("authentication") || text.contains("Authentication") || text.contains("Permission denied") {
        e.hint = Some(Hint::RetryAsAdmin);
    }
    e
}

pub struct SystemdServices {
    run: RunFn,
    booted: bool,
    has_systemctl: bool,
}

impl SystemdServices {
    pub fn new(run: RunFn, booted: bool, has_systemctl: bool) -> Self {
        SystemdServices { run, booted, has_systemctl }
    }

    fn scope_args(scope: ServiceScope) -> Vec<String> {
        let mut v = vec!["--no-pager".to_string()];
        if scope == ServiceScope::User {
            v.push("--user".to_string());
        }
        v
    }

    fn systemctl(&self, scope: ServiceScope, rest: &[&str]) -> Result<CmdOutput, ActionError> {
        let mut args = Self::scope_args(scope);
        args.extend(rest.iter().map(|s| s.to_string()));
        match (self.run)("systemctl", &args) {
            Ok(o) if o.ok => Ok(o),
            Ok(o) => Err(failure("systemctl", &rest.join(" "), &o.stderr)),
            Err(e) => Err(ActionError::new("systemctl", e.raw_os_error(), None, format!("systemctl could not be started: {e}"))),
        }
    }
}

impl ServiceProvider for SystemdServices {
    fn id(&self) -> &'static str {
        "systemd"
    }

    fn probe(&self) -> Availability {
        if !self.booted {
            Availability::Unavailable("the system was not started by systemd".to_string())
        } else if !self.has_systemctl {
            Availability::Unavailable("systemctl was not found".to_string())
        } else {
            Availability::Available
        }
    }

    fn caps(&self) -> ServiceCaps {
        ServiceCaps { scopes: vec![ServiceScope::System, ServiceScope::User], actions: ServiceAction::ALL.to_vec(), logs: true, group_title: "Slice", backend_name: "systemd" }
    }

    fn columns(&self) -> Vec<ColumnDesc> {
        Vec::new()
    }

    fn list(&self, scope: ServiceScope) -> Result<Vec<ServiceInfo>, ActionError> {
        let units = self.systemctl(scope, &["list-units", "--type=service", "--all", "--plain", "--no-legend"])?;
        let files = self
            .systemctl(scope, &["list-unit-files", "--type=service", "--plain", "--no-legend"])
            .map(|o| parse_unit_files(&o.stdout))
            .unwrap_or_default();
        let details = self
            .systemctl(scope, &["show", "*.service", "-p", "Id", "-p", "MainPID", "-p", "Slice"])
            .map(|o| parse_show(&o.stdout))
            .unwrap_or_default();
        Ok(merge_units(parse_list_units(&units.stdout), &files, &details, scope))
    }

    fn watch(&self, _tx: Sender<ServiceEvent>) {}

    fn actions(&self, _s: &ServiceInfo) -> Vec<ServiceAction> { ServiceAction::ALL.to_vec()
    }

    fn perform(&self, s: &ServiceInfo, a: ServiceAction, auth: &dyn PrivilegeBroker) -> Result<(), ActionError> {
        let Some(v) = verb(a) else { return Ok(()) };
        match self.systemctl(s.scope, &[v, s.name.as_str()]).map(|_| ()) {
            // Without an authentication agent systemctl cannot prompt; the helper can act instead.
            Err(e) if s.scope == ServiceScope::System && e.hint == Some(Hint::RetryAsAdmin) && auth.state().is_elevated() => {
                auth.service_op(ServiceBackendId::Systemd, &s.name, a)
            }
            other => other,
        }
    }

    fn config_path(&self, s: &ServiceInfo) -> Option<String> {
        let out = self.systemctl(s.scope, &["show", s.name.as_str(), "-p", "FragmentPath"]).ok()?;
        out.stdout.lines().find_map(|l| l.strip_prefix("FragmentPath=")).map(str::trim).filter(|p| !p.is_empty()).map(str::to_string)
    }

    fn logs(&self, s: &ServiceInfo, lines: usize) -> Result<String, ActionError> {
        let mut args = vec!["--no-pager".to_string(), "-u".to_string(), s.name.clone(), "-n".to_string(), lines.to_string()];
        if s.scope == ServiceScope::User {
            args.push("--user".to_string());
        }
        match (self.run)("journalctl", &args) {
            Ok(o) if o.ok => Ok(o.stdout),
            Ok(o) => Err(failure("journalctl", &s.name, &o.stderr)),
            Err(e) => Err(ActionError::new("journalctl", e.raw_os_error(), None, format!("journalctl could not be started: {e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use super::*;
    use btm_core::error::PrivilegeState;
    use std::sync::Mutex;

    const UNITS: &str = "cron.service loaded active running Regular Background Program Processing Daemon\n\
        ● broken.service loaded failed failed Broken thing\n\
        idle.service loaded inactive dead Idle\n";
    const FILES: &str = "cron.service enabled enabled\nbroken.service disabled enabled\nidle.service static -\n\
        off.service masked enabled\nuser@.service static -\n";
    const SHOW: &str = "Id=cron.service\nMainPID=812\nSlice=system.slice\n\nId=idle.service\nMainPID=0\nSlice=system.slice\n";

    struct Priv;
    impl PrivilegeBroker for Priv {
        fn state(&self) -> PrivilegeState {
            PrivilegeState::Standard
        }
        fn authenticate(&self) -> Result<(), ActionError> {
            Ok(())
        }
    }

    fn scripted(calls: Arc<Mutex<Vec<Vec<String>>>>, fail_stderr: Option<&'static str>) -> RunFn {
        Arc::new(move |program, args| {
            let mut all = vec![program.to_string()];
            all.extend(args.iter().cloned());
            calls.lock().unwrap().push(all);
            if let Some(err) = fail_stderr {
                return Ok(CmdOutput { code: None, ok: false, stdout: String::new(), stderr: err.to_string() });
            }
            let stdout = if args.iter().any(|a| a == "list-units") {
                UNITS
            } else if args.iter().any(|a| a == "list-unit-files") {
                FILES
            } else if args.iter().any(|a| a == "show") {
                SHOW
            } else {
                "journal line\n"
            };
            Ok(CmdOutput { code: None, ok: true, stdout: stdout.to_string(), stderr: String::new() })
        })
    }

    #[test]
    fn parsers() {
        let rows = parse_list_units(UNITS);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].description, "Regular Background Program Processing Daemon");
        assert_eq!(rows[1].name, "broken.service");
        assert_eq!(parse_unit_files(FILES)["off.service"], "masked");
        let show = parse_show(SHOW);
        assert_eq!(show["cron.service"], (Some(812), "system.slice".to_string()));
        assert_eq!(show["idle.service"].0, None);
    }

    #[test]
    fn listing_merges_loaded_units_and_unit_files() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let p = SystemdServices::new(scripted(calls.clone(), None), true, true);
        let mut list = p.list(ServiceScope::System).unwrap();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["broken.service", "cron.service", "idle.service", "off.service"]);
        let by = |n: &str| list.iter().find(|s| s.name == n).unwrap();
        assert_eq!((by("cron.service").state, by("cron.service").pid), (ServiceState::Running, Some(812)));
        assert_eq!(by("cron.service").startup_type, StartupType::Automatic);
        assert_eq!(by("broken.service").state, ServiceState::Failed);
        assert_eq!(by("idle.service").startup_type, StartupType::Manual);
        assert_eq!(by("off.service").startup_type, StartupType::Masked);
        assert_eq!(by("off.service").state, ServiceState::Stopped);
        assert!(calls.lock().unwrap().iter().all(|c| !c.contains(&"--user".to_string())));
        p.list(ServiceScope::User).unwrap();
        assert!(calls.lock().unwrap().last().unwrap().contains(&"--user".to_string()));
    }

    #[test]
    fn actions_run_systemctl_and_report_failures() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let p = SystemdServices::new(scripted(calls.clone(), None), true, true);
        let svc = ServiceInfo {
            name: "cron.service".into(),
            scope: ServiceScope::System,
            pid: None,
            description: String::new(),
            state: ServiceState::Stopped,
            startup_type: StartupType::Manual,
            startup_label: None,
            group: String::new(),
        };
        p.perform(&svc, ServiceAction::Restart, &Priv).unwrap();
        assert_eq!(calls.lock().unwrap().last().unwrap(), &["systemctl", "--no-pager", "restart", "cron.service"]);
        assert_eq!(p.logs(&svc, 5).unwrap(), "journal line\n");

        let denied = SystemdServices::new(scripted(Arc::default(), Some("Failed to restart: Access denied\n")), true, true);
        let e = denied.perform(&svc, ServiceAction::Restart, &Priv).unwrap_err();
        assert_eq!(e.hint, Some(Hint::RetryAsAdmin));
        assert!(e.summary.contains("Access denied"));
    }

    #[test]
    fn availability_explains_itself() {
        let run: RunFn = Arc::new(|_, _| Ok(CmdOutput::default()));
        assert_eq!(SystemdServices::new(run.clone(), true, true).probe(), Availability::Available);
        assert!(matches!(SystemdServices::new(run.clone(), false, true).probe(), Availability::Unavailable(r) if r.contains("systemd")));
        assert!(matches!(SystemdServices::new(run, true, false).probe(), Availability::Unavailable(r) if r.contains("systemctl")));
    }
}
