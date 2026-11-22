//! Per-process values that are read on demand rather than on every refresh.
use crate::fs::Fs;
use crate::procfs::parse_cgroup;
use btm_core::process::Pid;

const MAX_CMDLINE_CHARS: usize = 4096;

/// The command line with arguments separated by spaces. Empty for kernel threads and zombies.
pub fn read_cmdline(fs: &Fs, pid: Pid) -> String {
    let Ok(bytes) = fs.read_proc_bytes(&format!("{pid}/cmdline")) else { return String::new() };
    let text = String::from_utf8_lossy(&bytes);
    let joined = text.split('\0').filter(|a| !a.is_empty()).collect::<Vec<_>>().join(" ");
    if joined.chars().count() > MAX_CMDLINE_CHARS {
        joined.chars().take(MAX_CMDLINE_CHARS).collect()
    } else {
        joined
    }
}

/// Path of the running executable. `None` when it cannot be read.
pub fn read_exe(fs: &Fs, pid: Pid) -> Option<String> {
    link_string(fs, pid, "exe")
}

/// The current working directory. `None` when it cannot be read.
pub fn read_cwd(fs: &Fs, pid: Pid) -> Option<String> {
    link_string(fs, pid, "cwd")
}

/// The control group path, such as `/user.slice/user-1000.slice/session-2.scope`.
pub fn read_cgroup(fs: &Fs, pid: Pid) -> Option<String> {
    parse_cgroup(&fs.read_proc_opt(&format!("{pid}/cgroup"))?)
}

fn link_string(fs: &Fs, pid: Pid, name: &str) -> Option<String> {
    let target = fs.read_proc_link(&format!("{pid}/{name}")).ok()?;
    Some(target.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_lazy_fields() {
        let dir = tempfile::tempdir().unwrap();
        let fs = Fs::fixture(dir.path());
        let p = dir.path().join("proc/7");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("cmdline"), b"/bin/sh\0-c\0echo hi\0").unwrap();
        std::fs::write(p.join("cgroup"), "0::/system.slice/x.service\n").unwrap();
        std::os::unix::fs::symlink("/usr/bin/dash", p.join("exe")).unwrap();
        assert_eq!(read_cmdline(&fs, 7), "/bin/sh -c echo hi");
        assert_eq!(read_exe(&fs, 7).as_deref(), Some("/usr/bin/dash"));
        assert_eq!(read_cgroup(&fs, 7).as_deref(), Some("/system.slice/x.service"));
        assert_eq!(read_cwd(&fs, 7), None);
        assert_eq!(read_cmdline(&fs, 8), "");
        assert_eq!(read_cgroup(&fs, 8), None);
    }

    #[test]
    fn long_command_lines_are_cut() {
        let dir = tempfile::tempdir().unwrap();
        let fs = Fs::fixture(dir.path());
        let p = dir.path().join("proc/7");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("cmdline"), "x".repeat(10_000)).unwrap();
        assert_eq!(read_cmdline(&fs, 7).chars().count(), MAX_CMDLINE_CHARS);
    }
}
