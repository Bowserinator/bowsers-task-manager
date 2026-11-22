//! Programs that start with the user's session: XDG autostart entries and user units.
use crate::parse::basename;
use crate::services::{run_command, RunFn};
use btm_core::error::ActionError;
use btm_core::providers::{StartupEntry, StartupSource};
use btm_core::traits::StartupProvider;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const GROUP: &str = "[Desktop Entry]";

/// The value of `key` in the main group of a desktop file.
fn value_of<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut in_group = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_group = line == GROUP;
        } else if in_group {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim());
                }
            }
        }
    }
    None
}

fn is_true(v: Option<&str>) -> bool {
    v.is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

fn lists_desktop(v: &str, desktops: &[String]) -> bool {
    v.split(';').filter(|s| !s.is_empty()).any(|d| desktops.iter().any(|x| x == d))
}

fn on_path(program: &str) -> bool {
    if program.starts_with('/') {
        return Path::new(program).exists();
    }
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).exists()))
}

/// Name, command and state of an autostart entry. `None` when the entry is not meant to run in
/// this desktop or is not an application.
pub fn parse_autostart(text: &str, desktops: &[String]) -> Option<(String, String, bool)> {
    if value_of(text, "Type") != Some("Application") {
        return None;
    }
    if let Some(only) = value_of(text, "OnlyShowIn") {
        if !lists_desktop(only, desktops) {
            return None;
        }
    }
    if value_of(text, "NotShowIn").is_some_and(|v| lists_desktop(v, desktops)) {
        return None;
    }
    if value_of(text, "TryExec").is_some_and(|t| !t.is_empty() && !on_path(t)) {
        return None;
    }
    let name = value_of(text, "Name")?.to_string();
    let command = value_of(text, "Exec").unwrap_or("").to_string();
    let disabled = is_true(value_of(text, "Hidden")) || value_of(text, "X-GNOME-Autostart-enabled").is_some_and(|v| v.eq_ignore_ascii_case("false"));
    Some((name, command, !disabled))
}

/// `text` with `key` set to `value` in the main group.
pub fn set_key(text: &str, key: &str, value: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let (mut in_group, mut done, mut seen_group) = (false, false, false);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if in_group && !done {
                out.push(format!("{key}={value}"));
                done = true;
            }
            in_group = t == GROUP;
            seen_group |= in_group;
        } else if in_group && !done && t.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            out.push(format!("{key}={value}"));
            done = true;
            continue;
        }
        out.push(line.to_string());
    }
    if !done {
        if !seen_group {
            out.insert(0, GROUP.to_string());
        }
        out.push(format!("{key}={value}"));
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

fn io_error(what: &str, path: &Path, e: &std::io::Error) -> ActionError {
    ActionError::new("write", e.raw_os_error(), None, format!("{what} {}: {e}", path.display()))
}

pub struct XdgStartup {
    user_dir: PathBuf,
    system_dirs: Vec<PathBuf>,
    desktops: Vec<String>,
    run: RunFn,
    systemd: bool,
}

impl XdgStartup {
    pub fn new(user_dir: PathBuf, system_dirs: Vec<PathBuf>, desktops: Vec<String>, run: RunFn) -> Self {
        XdgStartup { user_dir, system_dirs, desktops, run, systemd: true }
    }

    /// The autostart locations of the running session.
    pub fn system() -> Self {
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("/nonexistent"));
        let dirs = std::env::var("XDG_CONFIG_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/etc/xdg".to_string());
        let system_dirs = dirs.split(':').map(|d| PathBuf::from(d).join("autostart")).collect();
        let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|d| !d.is_empty()).map(str::to_string).collect();
        XdgStartup::new(config_home.join("autostart"), system_dirs, desktops, Arc::new(run_command))
    }

    pub fn with_systemd(mut self, enabled: bool) -> Self {
        self.systemd = enabled;
        self
    }

    fn scan(&self, dir: &Path, source: StartupSource, seen: &mut HashSet<String>, out: &mut Vec<StartupEntry>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "desktop")).collect();
        files.sort();
        for path in files {
            let file = basename(&path.to_string_lossy()).to_string();
            if !seen.insert(file) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            if let Some((name, command, enabled)) = parse_autostart(&text, &self.desktops) {
                out.push(StartupEntry { name, source, enabled, command, path: path.to_string_lossy().into_owned() });
            }
        }
    }

    fn user_units(&self) -> Vec<StartupEntry> {
        let args: Vec<String> = ["--user", "--no-pager", "list-unit-files", "--type=service", "--plain", "--no-legend"].iter().map(|s| s.to_string()).collect();
        let Ok(out) = (self.run)("systemctl", &args) else { return Vec::new() };
        if !out.ok {
            return Vec::new();
        }
        crate::services::parse_unit_files(&out.stdout)
            .into_iter()
            .filter(|(n, _)| !n.ends_with("@.service"))
            .filter_map(|(n, state)| {
                let enabled = state.starts_with("enabled");
                (enabled || state == "disabled").then(|| StartupEntry { name: n.clone(), source: StartupSource::SystemdUser, enabled, command: String::new(), path: n })
            })
            .collect()
    }
}

impl StartupProvider for XdgStartup {
    fn list(&self) -> Result<Vec<StartupEntry>, ActionError> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        self.scan(&self.user_dir, StartupSource::XdgUser, &mut seen, &mut out);
        for dir in &self.system_dirs {
            self.scan(dir, StartupSource::XdgSystem, &mut seen, &mut out);
        }
        if self.systemd { out.extend(self.user_units()); }
        out.sort_by_key(|a| a.name.to_lowercase());
        Ok(out)
    }

    fn set_enabled(&self, e: &StartupEntry, enabled: bool) -> Result<(), ActionError> {
        if e.source == StartupSource::SystemdUser {
            if !self.systemd { return Err(ActionError::new("startup", None, None, "Systemd user units are not available")); }
            let verb = if enabled { "enable" } else { "disable" };
            let args: Vec<String> = ["--user", "--no-pager", verb, e.path.as_str()].iter().map(|s| s.to_string()).collect();
            return match (self.run)("systemctl", &args) {
                Ok(o) if o.ok => Ok(()),
                Ok(o) => Err(ActionError::new("systemctl", None, None, o.stderr.trim().to_string())),
                Err(err) => Err(ActionError::new("systemctl", err.raw_os_error(), None, format!("systemctl could not be started: {err}"))),
            };
        }
        let source = Path::new(&e.path);
        let text = std::fs::read_to_string(source).map_err(|err| io_error("cannot read", source, &err))?;
        let mut text = set_key(&text, "Hidden", if enabled { "false" } else { "true" });
        if enabled && value_of(&text, "X-GNOME-Autostart-enabled").is_some() {
            text = set_key(&text, "X-GNOME-Autostart-enabled", "true");
        }
        let target = self.user_dir.join(basename(&e.path));
        std::fs::create_dir_all(&self.user_dir).map_err(|err| io_error("cannot create", &self.user_dir, &err))?;
        std::fs::write(&target, text).map_err(|err| io_error("cannot write", &target, &err))
    }

    fn open_location(&self, e: &StartupEntry) -> Result<(), ActionError> {
        let dir = Path::new(&e.path).parent().map(Path::to_path_buf).unwrap_or_default();
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|err| ActionError::new("xdg-open", err.raw_os_error(), None, format!("xdg-open could not be started: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::CmdOutput;

    fn desktops() -> Vec<String> {
        vec!["GNOME".to_string()]
    }

    fn entry(extra: &str) -> String {
        format!("[Desktop Entry]\nType=Application\nName=Thing\nExec=/bin/true --x\n{extra}")
    }

    #[test]
    fn autostart_rules() {
        let get = |extra: &str| parse_autostart(&entry(extra), &desktops());
        assert_eq!(get(""), Some(("Thing".into(), "/bin/true --x".into(), true)));
        assert_eq!(get("Hidden=true\n").map(|e| e.2), Some(false));
        assert_eq!(get("X-GNOME-Autostart-enabled=false\n").map(|e| e.2), Some(false));
        assert_eq!(get("OnlyShowIn=KDE;\n"), None);
        assert!(get("OnlyShowIn=KDE;GNOME;\n").is_some());
        assert_eq!(get("NotShowIn=GNOME;\n"), None);
        assert_eq!(get("TryExec=/definitely/not/here\n"), None);
        assert_eq!(parse_autostart("[Desktop Entry]\nType=Link\nName=x\n", &desktops()), None);
    }

    #[test]
    fn setting_keys() {
        let text = "[Desktop Entry]\nName=A\nHidden=false\n[Desktop Action x]\nName=B\n";
        let t = set_key(text, "Hidden", "true");
        assert!(t.contains("Hidden=true") && !t.contains("Hidden=false"));
        let t = set_key("[Desktop Entry]\nName=A\n[Desktop Action x]\nExec=y\n", "Hidden", "true");
        assert_eq!(t, "[Desktop Entry]\nName=A\nHidden=true\n[Desktop Action x]\nExec=y\n");
        assert_eq!(set_key("Name=A\n", "Hidden", "true"), "[Desktop Entry]\nName=A\nHidden=true\n");
        assert_eq!(value_of(&t, "Hidden"), Some("true"));
    }

    fn provider(root: &Path, units: &'static str) -> XdgStartup {
        let run: RunFn = Arc::new(move |_, args| {
            let ok = args.iter().any(|a| a == "list-unit-files");
            Ok(CmdOutput { code: None, ok, stdout: if ok { units.to_string() } else { String::new() }, stderr: String::new() })
        });
        XdgStartup::new(root.join("home/autostart"), vec![root.join("etc/autostart")], desktops(), run)
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn listing_prefers_user_files_and_adds_units() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "etc/autostart/a.desktop", &entry(""));
        write(dir.path(), "etc/autostart/b.desktop", "[Desktop Entry]\nType=Application\nName=Bee\nExec=bee\n");
        write(dir.path(), "home/autostart/a.desktop", &entry("Hidden=true\n"));
        let p = provider(dir.path(), "sync.service enabled enabled\ntmpl@.service enabled enabled\n");
        let list = p.list().unwrap();
        let summary: Vec<(String, StartupSource, bool)> = list.iter().map(|e| (e.name.clone(), e.source, e.enabled)).collect();
        assert_eq!(
            summary,
            vec![
                ("Bee".to_string(), StartupSource::XdgSystem, true),
                ("sync.service".to_string(), StartupSource::SystemdUser, true),
                ("Thing".to_string(), StartupSource::XdgUser, false),
            ]
        );
    }

    #[test]
    fn startup_without_systemd_lists_only_autostart() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "home/autostart/a.desktop", &entry(""));
        let p = XdgStartup::new(dir.path().join("home/autostart"), vec![], desktops(), Arc::new(|_, _| {
            panic!("Non-systemd Startup must not run systemctl")
        })).with_systemd(false);
        let rows = p.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, StartupSource::XdgUser);
    }

    #[test]
    fn toggling_system_entries_writes_a_user_override() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "etc/autostart/b.desktop", "[Desktop Entry]\nType=Application\nName=Bee\nExec=bee\n");
        let p = provider(dir.path(), "");
        let e = p.list().unwrap().remove(0);
        p.set_enabled(&e, false).unwrap();
        let after = p.list().unwrap();
        assert_eq!((after[0].source, after[0].enabled), (StartupSource::XdgUser, false));
        p.set_enabled(&after[0], true).unwrap();
        assert!(p.list().unwrap()[0].enabled);
        assert!(std::fs::read_to_string(dir.path().join("etc/autostart/b.desktop")).unwrap().contains("Exec=bee"));
    }

    #[test]
    fn failing_writes_become_action_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = provider(dir.path(), "");
        let e = StartupEntry { name: "x".into(), source: StartupSource::XdgUser, enabled: true, command: String::new(), path: "/nonexistent/x.desktop".into() };
        let err = p.set_enabled(&e, false).unwrap_err();
        assert_eq!(err.syscall, "write");
        assert_eq!(err.errno, Some(2));
    }
}
