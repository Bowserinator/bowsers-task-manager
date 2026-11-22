//! Access to the `proc`, `sys` and `dev` trees, so collectors can run against recorded machines.
use crate::error::{CollectError, CollectResult};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Fs {
    proc: PathBuf,
    sys: PathBuf,
    dev: PathBuf,
    reads: Arc<AtomicU64>,
}

impl Fs {
    /// The live machine.
    pub fn system() -> Self {
        Fs::new("/proc", "/sys", "/dev")
    }

    pub fn new(proc: impl Into<PathBuf>, sys: impl Into<PathBuf>, dev: impl Into<PathBuf>) -> Self {
        Fs { proc: proc.into(), sys: sys.into(), dev: dev.into(), reads: Arc::new(AtomicU64::new(0)) }
    }

    /// A recorded machine laid out as `<root>/proc`, `<root>/sys` and `<root>/dev`.
    pub fn fixture(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        Fs::new(root.join("proc"), root.join("sys"), root.join("dev"))
    }

    pub fn proc_path(&self, rel: &str) -> PathBuf {
        join(&self.proc, rel)
    }

    pub fn sys_path(&self, rel: &str) -> PathBuf {
        join(&self.sys, rel)
    }

    pub fn dev_path(&self, rel: &str) -> PathBuf {
        join(&self.dev, rel)
    }

    /// Number of file reads and link lookups made through this value and its clones.
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn count(&self) {
        self.reads.fetch_add(1, Ordering::Relaxed);
    }

    pub fn read_proc(&self, rel: &str) -> CollectResult<String> {
        self.count();
        read_string(&self.proc_path(rel))
    }

    pub fn read_sys(&self, rel: &str) -> CollectResult<String> {
        self.count();
        read_string(&self.sys_path(rel))
    }

    pub fn read_proc_bytes(&self, rel: &str) -> CollectResult<Vec<u8>> {
        self.count();
        let path = self.proc_path(rel);
        std::fs::read(&path).map_err(|e| CollectError::io(&path, e))
    }

    /// Target of a symbolic link under `proc`, such as `<pid>/exe`.
    pub fn read_proc_link(&self, rel: &str) -> CollectResult<PathBuf> {
        self.count();
        let path = self.proc_path(rel);
        std::fs::read_link(&path).map_err(|e| CollectError::io(&path, e))
    }

    /// A single-value `sys` file with the trailing newline removed.
    pub fn read_sys_trimmed(&self, rel: &str) -> CollectResult<String> {
        self.read_sys(rel).map(|s| s.trim().to_string())
    }

    /// Like `read_sys_trimmed`, but a missing file is `None`. Other failures are logged.
    pub fn read_sys_opt(&self, rel: &str) -> Option<String> {
        optional(self.read_sys_trimmed(rel))
    }

    /// Like `read_proc`, but a missing file is `None`. Other failures are logged.
    pub fn read_proc_opt(&self, rel: &str) -> Option<String> {
        optional(self.read_proc(rel))
    }

    /// A `sys` file holding one unsigned number. `None` when missing or not a number.
    pub fn sys_u64(&self, rel: &str) -> Option<u64> {
        self.read_sys_opt(rel).and_then(|s| crate::parse::parse_u64(&s))
    }

    /// A `sys` file holding one signed number. `None` when missing or not a number.
    pub fn sys_i64(&self, rel: &str) -> Option<i64> {
        self.read_sys_opt(rel).and_then(|s| s.parse().ok())
    }

    /// Target of a symbolic link under `sys`, as written in the link.
    pub fn read_sys_link(&self, rel: &str) -> Option<PathBuf> {
        self.count();
        std::fs::read_link(self.sys_path(rel)).ok()
    }

    /// Fully resolved location of a path under `sys`.
    pub fn canonical_sys(&self, rel: &str) -> Option<PathBuf> {
        self.count();
        std::fs::canonicalize(self.sys_path(rel)).ok()
    }

    /// Process ids with a directory under `proc`, ascending.
    pub fn list_pids(&self) -> CollectResult<Vec<u32>> {
        let mut pids: Vec<u32> = list_names(&self.proc)?
            .iter()
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            .filter_map(|n| n.parse().ok())
            .collect();
        pids.sort_unstable();
        Ok(pids)
    }

    /// Entry names of a directory under `proc`, sorted. A missing directory gives an empty list.
    pub fn list_proc(&self, rel: &str) -> CollectResult<Vec<String>> {
        list_or_empty(&self.proc_path(rel))
    }

    /// Entry names of a directory under `sys`, sorted. A missing directory gives an empty list.
    pub fn list_sys(&self, rel: &str) -> CollectResult<Vec<String>> {
        list_or_empty(&self.sys_path(rel))
    }

    /// Entry names of a directory under `dev`, sorted. A missing directory gives an empty list.
    pub fn list_dev(&self, rel: &str) -> CollectResult<Vec<String>> {
        list_or_empty(&self.dev_path(rel))
    }

    pub fn sys_exists(&self, rel: &str) -> bool {
        self.sys_path(rel).exists()
    }

    pub fn proc_exists(&self, rel: &str) -> bool {
        self.proc_path(rel).exists()
    }
}

fn join(root: &Path, rel: &str) -> PathBuf {
    root.join(rel.trim_start_matches('/'))
}

fn read_string(path: &Path) -> CollectResult<String> {
    std::fs::read_to_string(path).map_err(|e| CollectError::io(path, e))
}

fn optional<T>(r: CollectResult<T>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(e) if e.is_not_found() => None,
        Err(e) => {
            tracing::debug!("{e}");
            None
        }
    }
}

fn list_names(dir: &Path) -> CollectResult<Vec<String>> {
    let entries = std::fs::read_dir(dir).map_err(|e| CollectError::io(dir, e))?;
    let mut names = Vec::new();
    for entry in entries {
        match entry {
            Ok(e) => names.push(e.file_name().to_string_lossy().into_owned()),
            // Entries can vanish mid-scan (processes exit, devices unplug).
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(CollectError::io(dir, e)),
        }
    }
    Ok(names)
}

fn list_or_empty(dir: &Path) -> CollectResult<Vec<String>> {
    match list_names(dir) {
        Ok(mut names) => {
            names.sort();
            Ok(names)
        }
        Err(e) if e.is_not_found() => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
pub(crate) struct Machine {
    pub(crate) dir: tempfile::TempDir,
}

#[cfg(test)]
impl Machine {
    pub(crate) fn new() -> Self {
        Self { dir: tempfile::tempdir().unwrap() }
    }

    pub(crate) fn write(&self, rel: &str, text: &str) {
        let path = self.dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    pub(crate) fn fs(&self) -> Fs {
        Fs::fixture(self.dir.path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempfile::TempDir, Fs) {
        let dir = tempfile::tempdir().unwrap();
        let fs = Fs::fixture(dir.path());
        for d in ["proc/1", "proc/42", "proc/self", "proc/net", "sys/block/sda", "dev"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        std::fs::write(dir.path().join("proc/uptime"), "12.5 30.0\n").unwrap();
        std::fs::write(dir.path().join("sys/block/sda/size"), "2048\n").unwrap();
        (dir, fs)
    }

    #[test]
    fn reads_and_trims() {
        let (_d, fs) = tree();
        assert_eq!(fs.read_proc("uptime").unwrap(), "12.5 30.0\n");
        assert_eq!(fs.read_proc("/uptime").unwrap(), "12.5 30.0\n");
        assert_eq!(fs.read_sys_trimmed("block/sda/size").unwrap(), "2048");
        assert_eq!(fs.read_sys_opt("block/sda/nothing"), None);
        assert!(fs.read_sys("block/sda/nothing").unwrap_err().is_not_found());
    }

    #[test]
    fn lists_pids_and_names() {
        let (_d, fs) = tree();
        assert_eq!(fs.list_pids().unwrap(), vec![1, 42]);
        assert_eq!(fs.list_sys("block").unwrap(), vec!["sda".to_string()]);
        assert!(fs.list_sys("class/net").unwrap().is_empty());
        assert!(fs.list_dev("dri").unwrap().is_empty());
        assert!(fs.sys_exists("block/sda") && !fs.sys_exists("block/sdb"));
        assert!(fs.proc_exists("uptime"));
    }

    #[test]
    fn reads_numbers_and_links() {
        let (d, fs) = tree();
        assert_eq!(fs.sys_u64("block/sda/size"), Some(2048));
        assert_eq!(fs.sys_i64("block/sda/size"), Some(2048));
        assert_eq!(fs.sys_u64("block/sda/missing"), None);
        std::os::unix::fs::symlink("sda", d.path().join("sys/block/alias")).unwrap();
        assert_eq!(fs.read_sys_link("block/alias"), Some(PathBuf::from("sda")));
        assert!(fs.canonical_sys("block/alias").unwrap().ends_with("sys/block/sda"));
        assert_eq!(fs.read_sys_link("block/sda"), None);
    }

    #[test]
    fn counts_reads_across_clones() {
        let (_d, fs) = tree();
        let copy = fs.clone();
        let _ = fs.read_proc("uptime");
        let _ = copy.read_sys("block/sda/size");
        let _ = copy.read_proc("missing");
        assert_eq!(fs.reads(), 3);
    }
}
