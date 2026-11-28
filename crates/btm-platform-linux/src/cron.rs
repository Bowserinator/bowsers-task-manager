//! Crontabs of the machine: the user's own, system-wide ones, and every user's with administrator rights.
use crate::helper::HelperClient;
use crate::users::UserDb;
use btm_core::cron::{parse_system_crontab, parse_user_crontab, CronEntry, CronFile};
use btm_core::traits::{CronProvider, Result, SourceError};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

const BACKUP_SUFFIXES: [&str; 8] = [".dpkg-old", ".dpkg-dist", ".dpkg-new", ".rpmsave", ".rpmnew", ".rpmorig", ".bak", ".orig"];

pub(crate) struct LinuxCron {
    pub(crate) helper: Option<Arc<HelperClient>>,
    pub(crate) euid: u32,
}

impl CronProvider for LinuxCron {
    fn read(&self, elevated: bool) -> Result<Vec<CronEntry>> {
        let files = if self.euid == 0 {
            btm_ipc::cron::read_spool()
        } else if let Some(helper) = self.helper.as_ref().filter(|_| elevated) {
            helper.crontabs().map_err(SourceError)?
        } else {
            own_crontab(self.euid).into_iter().collect()
        };
        let mut entries: Vec<CronEntry> = files.iter().flat_map(|f| parse_user_crontab(&f.user, &f.text)).collect();
        entries.extend(system_entries(Path::new("/etc/crontab"), Path::new("/etc/cron.d")));
        Ok(entries)
    }
}

/// The calling user's crontab, which only `crontab` itself may read without administrator rights.
fn own_crontab(uid: u32) -> Option<CronFile> {
    let out = Command::new("crontab").arg("-l").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let user = UserDb::load(Path::new("/etc/passwd")).display(uid, false);
    Some(CronFile { user, text: String::from_utf8_lossy(&out.stdout).into_owned() })
}

fn is_backup(name: &str) -> bool {
    name.starts_with('.') || name.ends_with('~') || BACKUP_SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// Entries of the system-wide crontab file and the files of its drop-in directory.
fn system_entries(main: &Path, dir: &Path) -> Vec<CronEntry> {
    let mut entries = btm_ipc::cron::read_text(main).map(|t| parse_system_crontab(&t)).unwrap_or_default();
    let Ok(listing) = std::fs::read_dir(dir) else { return entries };
    let mut paths: Vec<_> = listing
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && !is_backup(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    paths.sort();
    for path in paths {
        entries.extend(btm_ipc::cron::read_text(&path).map(|t| parse_system_crontab(&t)).unwrap_or_default());
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_system_files_and_skips_backups() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("crontab");
        let d = dir.path().join("cron.d");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(&main, "17 * * * * root run-parts /etc/cron.hourly\n").unwrap();
        std::fs::write(d.join("job"), "@reboot alice /opt/start\nnot a cron line\n").unwrap();
        std::fs::write(d.join("job.dpkg-old"), "@reboot bob /old\n").unwrap();
        std::fs::write(d.join(".hidden"), "@reboot bob /hidden\n").unwrap();
        let users: Vec<_> = system_entries(&main, &d).into_iter().map(|e| e.user).collect();
        assert_eq!(users, ["root", "alice"]);
        assert!(system_entries(&dir.path().join("none"), &dir.path().join("none")).is_empty());
    }
}
