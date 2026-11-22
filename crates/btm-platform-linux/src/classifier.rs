//! Decides whether a process is an app the user started or a background process.
use crate::desktop::DesktopIndex;
use crate::fs::Fs;
use crate::parse::basename;
use crate::lazy::read_cgroup;
use btm_core::process::{ProcKey, ProcessGroup, ProcessRow};
use btm_core::traits::{AppClassifier, ClassifyCtx};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Suffix of units that desktop sessions start on their own at login.
const AUTOSTART_SUFFIX: &str = "@autostart.service";

pub struct LinuxAppClassifier {
    fs: Fs,
    index: DesktopIndex,
    cache: Mutex<HashMap<ProcKey, ProcessGroup>>,
}

impl LinuxAppClassifier {
    pub fn new(fs: Fs, index: DesktopIndex) -> Self {
        LinuxAppClassifier { fs, index, cache: Mutex::new(HashMap::new()) }
    }

    /// Uses the real machine and its installed desktop entries.
    pub fn system() -> Self {
        let dirs = crate::desktop::system_application_dirs();
        LinuxAppClassifier::new(Fs::system(), DesktopIndex::scan(&dirs))
    }

    fn decide(&self, p: &ProcessRow) -> ProcessGroup {
        if p.is_kernel_thread {
            return ProcessGroup::Background;
        }
        let in_app_unit = read_cgroup(&self.fs, p.key.pid).is_some_and(|c| is_app_cgroup(&c));
        if in_app_unit || self.matches_desktop_entry(p) {
            ProcessGroup::App
        } else {
            ProcessGroup::Background
        }
    }

    fn matches_desktop_entry(&self, p: &ProcessRow) -> bool {
        let exe = p.exe.as_deref().map(|e| basename(e.trim_end_matches(" (deleted)")));
        let argv0 = p.cmdline.split_whitespace().next().map(basename);
        [exe, argv0, Some(p.name.as_str())]
            .into_iter()
            .flatten()
            .any(|n| !n.is_empty() && self.index.lookup(n).is_some())
    }
}

/// Is this control group inside a unit that a launcher created for an application?
pub fn is_app_cgroup(path: &str) -> bool {
    path.split('/').any(|seg| {
        let scope = seg.starts_with("app-") && seg.ends_with(".scope");
        let service = (seg.starts_with("app-") || seg.starts_with("app@"))
            && seg.ends_with(".service")
            && !seg.ends_with(AUTOSTART_SUFFIX);
        scope || service
    })
}

impl AppClassifier for LinuxAppClassifier {
    fn classify(&self, p: &ProcessRow, ctx: &ClassifyCtx<'_>) -> ProcessGroup {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = cache.get(&p.key) {
            return *g;
        }
        if cache.len() > ctx.all.len().saturating_mul(2).max(64) {
            let live: HashSet<ProcKey> = ctx.all.iter().map(|r| r.key).collect();
            cache.retain(|k, _| live.contains(k));
        }
        let group = self.decide(p);
        cache.insert(p.key, group);
        group
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::parse_entry;

    #[test]
    fn app_cgroups() {
        let slice = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        assert!(is_app_cgroup(&format!("{slice}/app-gnome-firefox-2345.scope")));
        assert!(is_app_cgroup(&format!("{slice}/app-org.kde.dolphin@1a2b.service")));
        assert!(is_app_cgroup("/user.slice/app@work.service"));
        assert!(!is_app_cgroup(&format!("{slice}/app-gnome-keyring@autostart.service")));
        assert!(!is_app_cgroup("/system.slice/cron.service"));
        assert!(!is_app_cgroup("/user.slice/user-1000.slice/session-2.scope"));
        assert!(!is_app_cgroup("/"));
    }

    fn classifier() -> (tempfile::TempDir, LinuxAppClassifier) {
        let dir = tempfile::tempdir().unwrap();
        let fs = Fs::fixture(dir.path());
        let cg = |pid: u32, text: &str| {
            let d = dir.path().join(format!("proc/{pid}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("cgroup"), text).unwrap();
        };
        cg(10, "0::/user.slice/user@1000.service/app.slice/app-gnome-foo-1.scope\n");
        cg(11, "0::/system.slice/foo.service\n");
        cg(12, "0::/system.slice/bar.service\n");
        let entry = "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor %F\n";
        let index = DesktopIndex::from_entries(vec![parse_entry("editor", entry).unwrap()]);
        (dir, LinuxAppClassifier::new(fs, index))
    }

    fn row(pid: u32, name: &str) -> ProcessRow {
        ProcessRow::basic(pid, 1, name)
    }

    #[test]
    fn classifies_by_cgroup_then_desktop_entry() {
        let (_d, c) = classifier();
        let rows = vec![row(10, "foo"), row(11, "foo"), row(12, "editor"), row(13, "bar")];
        let ctx = ClassifyCtx { all: &rows };
        let groups: Vec<_> = rows.iter().map(|r| c.classify(r, &ctx)).collect();
        use ProcessGroup::{App, Background};
        assert_eq!(groups, [App, Background, App, Background]);
    }

    #[test]
    fn matches_exe_and_argv0() {
        let (_d, c) = classifier();
        let mut r = row(14, "worker");
        r.exe = Some("/usr/bin/editor (deleted)".into());
        let ctx = ClassifyCtx { all: &[] };
        assert_eq!(c.classify(&r, &ctx), ProcessGroup::App);
        let mut r2 = row(15, "worker");
        r2.cmdline = "/opt/bin/editor --flag".into();
        assert_eq!(c.classify(&r2, &ctx), ProcessGroup::App);
    }

    #[test]
    fn kernel_threads_are_background() {
        let (_d, c) = classifier();
        let mut k = row(10, "editor");
        k.is_kernel_thread = true;
        assert_eq!(c.classify(&k, &ClassifyCtx { all: &[] }), ProcessGroup::Background);
    }

    #[test]
    fn results_are_remembered() {
        let (d, c) = classifier();
        let ctx = ClassifyCtx { all: &[] };
        let r = row(10, "foo");
        assert_eq!(c.classify(&r, &ctx), ProcessGroup::App);
        std::fs::remove_dir_all(d.path().join("proc")).unwrap();
        assert_eq!(c.classify(&r, &ctx), ProcessGroup::App);
    }
}
