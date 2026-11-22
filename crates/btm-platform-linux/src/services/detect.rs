use super::{run_command, scripts::Scripts, RunFn, SystemdServices};
use btm_core::providers::ServiceBackendId as Id;
use btm_core::traits::ServiceProvider;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct DetectEnv {
    pub pid1_comm: Option<String>,
    pub path_exists: Box<dyn Fn(&str) -> bool>,
    pub on_path: Box<dyn Fn(&str) -> bool>,
    pub euid: u32,
    pub user_runit: Option<PathBuf>,
}

impl DetectEnv {
    fn system() -> Self {
        let euid = btm_ipc::unix::effective_uid();
        let user_runit = (euid != 0).then(|| std::env::var_os("SVDIR")).flatten()
            .map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir());
        Self {
            pid1_comm: std::fs::read_link("/proc/1/exe").ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
                .filter(|name| matches!(name.as_str(), "systemd" | "openrc-init" | "runit" | "runit-init" | "init" | "sysvinit"))
                .or_else(|| std::fs::read_to_string("/proc/1/comm").ok().map(|s| s.trim().into())),
            path_exists: Box::new(|p| Path::new(p).is_dir()),
            on_path: Box::new(|name| std::env::var_os("PATH").is_some_and(|p| {
                std::env::split_paths(&p).any(|dir| dir.join(name).metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
            })),
            euid,
            user_runit,
        }
    }
}

const BACKENDS: [(&str, Id); 4] = [("systemd", Id::Systemd), ("openrc", Id::OpenRc), ("runit", Id::Runit), ("sysv", Id::SysV)];

pub struct Selection {
    backend: Option<Id>,
    runit: Option<PathBuf>,
    user_runit: Option<PathBuf>,
    boot_tool: Option<&'static str>,
    openrc_update: bool,
    sysv_service: bool,
    euid: u32,
    pub reason: Option<String>,
}

impl Selection {
    pub fn is_systemd(&self) -> bool { self.backend == Some(Id::Systemd) }

    pub fn provider(&self) -> Option<Box<dyn ServiceProvider>> {
        let run: RunFn = Arc::new(run_command);
        let id = self.backend?;
        Some(match id {
            Id::Systemd => Box::new(SystemdServices::new(run, true, true)),
            _ => Box::new(Scripts { id, run, euid: self.euid, runit: self.runit.clone(), user_runit: self.user_runit.clone(), boot_tool: self.boot_tool, openrc_update: self.openrc_update, sysv_service: self.sysv_service }),
        })
    }
}

pub fn select(requested: Option<&str>) -> Selection {
    choose(&DetectEnv::system(), requested)
}

fn choose(env: &DetectEnv, requested: Option<&str>) -> Selection {
    let dir = &env.path_exists;
    let tool = &env.on_path;
    let runit = btm_ipc::RUNIT_ACTIVE_DIRS.into_iter().find(|d| dir(d)).map(PathBuf::from);
    let user_runit = env.user_runit.as_ref().filter(|p| runit.as_ref().and_then(|r| r.canonicalize().ok()) != p.canonicalize().ok() || p.canonicalize().is_err()).cloned();
    let pid1 = env.pid1_comm.as_deref();
    let check = |id| match id {
        Id::Systemd if !dir("/run/systemd/system") => Some("systemd is not running"),
        Id::Systemd if !tool("systemctl") => Some("systemctl was not found"),
        Id::OpenRc if !dir("/run/openrc") => Some("OpenRC runtime state was not found"),
        Id::OpenRc if !tool("rc-service") || !tool("rc-status") => Some("rc-service or rc-status was not found"),
        Id::Runit if !tool("sv") => Some("sv was not found"),
        Id::Runit if !(user_runit.is_some() || runit.is_some() && (matches!(pid1, Some("runit" | "runit-init")) || requested == Some("runit"))) => Some("No runit supervisor directory was found"),
        Id::SysV if !dir("/etc/init.d") => Some("/etc/init.d was not found"),
        Id::SysV if requested != Some("sysv") && !matches!(pid1, Some("init" | "sysvinit")) => Some("PID 1 is not SysV init"),
        _ => None,
    };
    let mut active = BACKENDS.into_iter().filter(|(name, id)| requested.is_none_or(|want| want == *name) && check(*id).is_none());
    let backend = active.next().map(|(_, id)| id);
    for (name, _) in active {
        tracing::debug!(backend = name, "Also detected a lower-priority service manager");
    }
    let reason = backend.is_none().then(|| match requested {
        Some("none") => "Disabled by service backend override".into(),
        Some(name) => BACKENDS.iter().find(|(n, _)| *n == name).and_then(|(_, id)| check(*id)).map_or_else(|| format!("Unknown service manager: {name}"), |why| format!("{name}: {why}")),
        None => "No active service manager found".into(),
    });
    let system_runit = matches!(pid1, Some("runit" | "runit-init")) || requested == Some("runit");
    Selection { backend, runit: runit.filter(|_| system_runit), user_runit, euid: env.euid, reason, boot_tool: ["update-rc.d", "chkconfig"].into_iter().find(|n| tool(n)), openrc_update: tool("rc-update"), sysv_service: tool("service") }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn live_list(id: &str) {
        let selection = select(Some(id));
        let provider = selection.provider().unwrap_or_else(|| panic!("{:?}", selection.reason));
        let rows = provider.list(btm_core::providers::ServiceScope::System).unwrap();
        assert!(!rows.is_empty(), "Expected an installed system service");
    }

    #[test]
    #[ignore = "Requires a running systemd host"]
    fn live_systemd_service_list() { live_list("systemd"); }

    #[test]
    #[ignore = "Requires a running OpenRC host"]
    fn live_openrc_service_list() { live_list("openrc"); }

    #[test]
    #[ignore = "Requires a running system runit supervisor"]
    fn live_runit_service_list() { live_list("runit"); }

    #[test]
    #[ignore = "Requires a running SysV init host"]
    fn live_sysv_service_list() { live_list("sysv"); }

    #[test]
    fn detection_uses_runtime_signals_and_override() {
        let mut env = DetectEnv { pid1_comm: Some("init".into()), path_exists: Box::new(|p| ["/run/systemd/system", "/run/openrc", "/etc/init.d", "/var/service"].contains(&p)), on_path: Box::new(|_| true), euid: 1000, user_runit: None };
        assert_eq!(choose(&env, None).backend, Some(Id::Systemd));
        assert_eq!(choose(&env, Some("openrc")).backend, Some(Id::OpenRc));
        assert_eq!(choose(&env, Some("sysv")).backend, Some(Id::SysV));
        assert!(choose(&env, Some("none")).provider().is_none());
        env.path_exists = Box::new(|p| p == "/etc/init.d");
        assert_eq!(choose(&env, None).backend, Some(Id::SysV));
        env.pid1_comm = Some("other-init".into());
        env.path_exists = Box::new(|p| p == "/run/openrc");
        assert_eq!(choose(&env, None).backend, Some(Id::OpenRc));
        assert!(choose(&env, Some("systemd")).reason.unwrap().contains("not running"));
        env.pid1_comm = Some("runit".into());
        env.path_exists = Box::new(|p| p == "/var/service");
        assert_eq!(choose(&env, None).backend, Some(Id::Runit));
        env.pid1_comm = Some("bash".into());
        assert!(choose(&env, None).backend.is_none());
        env.user_runit = Some("/home/demo/services".into());
        assert_eq!(choose(&env, None).provider().unwrap().scopes(), [btm_core::providers::ServiceScope::User]);
    }
}
