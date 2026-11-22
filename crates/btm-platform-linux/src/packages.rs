//! Installed packages, counted for every package manager that is present on the machine.
use std::path::{Path, PathBuf};
use std::process::Command;

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|h| !h.as_os_str().is_empty())
}

/// Sub-directories of `path`.
fn dirs(path: &Path) -> usize {
    std::fs::read_dir(path).map(|d| d.filter_map(Result::ok).filter(|e| e.path().is_dir()).count()).unwrap_or(0)
}

/// Sub-directories of every sub-directory of `path`.
fn nested_dirs(path: &Path) -> usize {
    std::fs::read_dir(path).map(|d| d.filter_map(Result::ok).map(|e| dirs(&e.path())).sum()).unwrap_or(0)
}

fn entries(path: &Path) -> usize {
    std::fs::read_dir(path).map(|d| d.filter_map(Result::ok).count()).unwrap_or(0)
}

/// Lines of `text` that start with `prefix`.
fn lines_with(text: &str, prefix: &str) -> usize {
    text.lines().filter(|l| l.starts_with(prefix)).count()
}

/// Lines a command prints; zero when it is not installed or fails.
fn command_lines(program: &str, args: &[&str]) -> usize {
    Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout.iter().filter(|b| **b == b'\n').count())
        .unwrap_or(0)
}

fn dpkg() -> usize {
    read("/var/lib/dpkg/status").map(|s| s.lines().filter(|l| *l == "Status: install ok installed").count()).unwrap_or(0)
}

fn rpm() -> usize {
    if Path::new("/var/lib/rpm").exists() || Path::new("/usr/lib/sysimage/rpm").exists() {
        command_lines("rpm", &["-qa"])
    } else {
        0
    }
}

fn xbps() -> usize {
    if Path::new("/var/db/xbps").exists() {
        command_lines("xbps-query", &["-l"])
    } else {
        0
    }
}

/// Packages of a Nix profile, closures included, as `nix-store` lists them.
fn nix(profile: &Path) -> usize {
    if profile.exists() {
        command_lines("nix-store", &["-q", "--requisites", &profile.to_string_lossy()])
    } else {
        0
    }
}

fn brew() -> usize {
    let mut roots: Vec<PathBuf> = ["/home/linuxbrew/.linuxbrew", "/opt/homebrew", "/usr/local"].iter().map(PathBuf::from).collect();
    roots.extend(home().map(|h| h.join(".linuxbrew")));
    roots.iter().map(|r| dirs(&r.join("Cellar")) + dirs(&r.join("Caskroom"))).sum()
}

fn snap() -> usize {
    std::fs::read_dir("/snap")
        .map(|d| d.filter_map(Result::ok).filter(|e| e.path().is_dir() && e.file_name() != "bin").count())
        .unwrap_or(0)
}

fn guix() -> usize {
    if Path::new("/var/guix").exists() {
        command_lines("guix", &["package", "--list-installed"])
    } else {
        0
    }
}

/// Packages by manager, in display order, leaving out the managers that have none.
pub fn counts() -> Vec<(&'static str, usize)> {
    let user = |rel: &str| home().map(|h| h.join(rel));
    let user_dirs = |rel: &str| user(rel).map(|p| dirs(&p)).unwrap_or(0);
    let all = [
        ("dpkg", dpkg()),
        ("rpm", rpm()),
        ("pacman", dirs(Path::new("/var/lib/pacman/local"))),
        ("apk", read("/lib/apk/db/installed").map(|s| lines_with(&s, "P:")).unwrap_or(0)),
        ("xbps", xbps()),
        ("portage", nested_dirs(Path::new("/var/db/pkg"))),
        ("eopkg", dirs(Path::new("/var/lib/eopkg/package"))),
        ("pkgtool", entries(Path::new("/var/log/packages"))),
        ("kiss", dirs(Path::new("/var/db/kiss/installed"))),
        ("opkg", ["/usr/lib/opkg/status", "/var/lib/opkg/status"].iter().find_map(|p| read(p)).map(|s| lines_with(&s, "Package:")).unwrap_or(0)),
        ("nix-system", nix(Path::new("/run/current-system/sw"))),
        ("nix-default", nix(Path::new("/nix/var/nix/profiles/default"))),
        ("nix-user", user(".nix-profile").map(|p| nix(&p)).unwrap_or(0)),
        ("guix", guix()),
        ("brew", brew()),
        ("snap", snap()),
        ("flatpak-system", dirs(Path::new("/var/lib/flatpak/app"))),
        ("flatpak-user", user_dirs(".local/share/flatpak/app")),
    ];
    all.into_iter().filter(|(_, n)| *n > 0).collect()
}

/// `3054 (rpm), 31 (flatpak-system)`, or `None` when no package manager is found.
pub fn summary() -> Option<String> {
    let shown: Vec<String> = counts().into_iter().map(|(name, n)| format!("{n} ({name})")).collect();
    (!shown.is_empty()).then(|| shown.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_matching_lines() {
        let db = "P:busybox\nV:1.36\nP:musl\nV:1.2\n";
        assert_eq!(lines_with(db, "P:"), 2);
    }

    #[test]
    fn counts_nested_directories() {
        let root = tempfile::tempdir().unwrap();
        for p in ["cat-a/one", "cat-a/two", "cat-b/three"] {
            std::fs::create_dir_all(root.path().join(p)).unwrap();
        }
        assert_eq!(nested_dirs(root.path()), 3);
        assert_eq!(dirs(root.path()), 2);
    }
}
