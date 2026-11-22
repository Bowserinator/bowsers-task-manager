//! Facts about the machine: operating system, hardware, desktop, storage and network.
use crate::error::OrDefaultLogged;
use crate::edid;
use crate::fs::Fs;
use crate::memory::MemInfo;
use crate::network::is_virtual;
use crate::packages;
use btm_core::model::InfoField;
use btm_core::providers::SystemInfo;
use btm_core::traits::SystemInfoProvider;
use btm_core::units::format_bytes_iec;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Fields that cannot change while the application runs, read once: those before the live
/// storage figures and those after them.
type Settled = (Vec<InfoField>, Vec<InfoField>);

pub struct LinuxSysInfo {
    fs: Fs,
    settled: OnceLock<Settled>,
}

impl LinuxSysInfo {
    pub fn new(fs: Fs) -> Self {
        LinuxSysInfo { fs, settled: OnceLock::new() }
    }
}

fn release_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().trim_matches('"').to_string())
}

pub(crate) fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut current = "";
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name;
        } else if current == section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key {
                    return Some(v.trim().to_string()).filter(|v| !v.is_empty());
                }
            }
        }
    }
    None
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub(crate) fn config_file(rel: &str) -> String {
    let dir = env("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config")));
    dir.and_then(|d| std::fs::read_to_string(d.join(rel)).ok()).unwrap_or_default()
}

fn push(list: &mut Vec<InfoField>, label: &str, value: Option<String>) {
    if let Some(v) = value {
        list.push(InfoField::new(label, v));
    }
}

/// `Qt` and `GTK` values of one setting, as `value [Qt], value [GTK]`.
fn per_toolkit(qt: Option<String>, gtk: Option<String>) -> Option<String> {
    let parts: Vec<String> = [(qt, "Qt"), (gtk, "GTK")].into_iter().filter_map(|(v, tag)| Some(format!("{} [{tag}]", v?))).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn tool_version(cmd: &str) -> Option<String> {
    let out = Command::new(cmd).arg("--version").output().ok()?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().last().map(str::to_string)
}

fn desktop() -> Option<String> {
    let current = env("XDG_CURRENT_DESKTOP")?;
    let name = current.rsplit(':').next()?;
    let (pretty, tool) = match name {
        "KDE" => ("KDE Plasma", Some("plasmashell")),
        "GNOME" => ("GNOME", Some("gnome-shell")),
        other => (other, None),
    };
    Some(match tool.and_then(tool_version) {
        Some(v) => format!("{pretty} {v}"),
        None => pretty.to_string(),
    })
}

fn display_protocol() -> Option<String> {
    Some(match env("XDG_SESSION_TYPE")?.as_str() {
        "wayland" => "Wayland".into(),
        "x11" => "X11".into(),
        _ => return None,
    })
}

/// `used / total (percent)`.
fn usage(used: u64, total: u64) -> String {
    format!("{} / {} ({}%)", format_bytes_iec(used), format_bytes_iec(total), used * 100 / total.max(1))
}

/// `1920x1080 in 22", 60 Hz [External]`.
fn display_text(mode: &str, connector: &str, timing: Option<edid::Edid>) -> String {
    let mut text = mode.to_string();
    // The refresh rate and size belong to the monitor's own first mode, so they only apply when it is the one in use.
    let native = timing.filter(|t| format!("{}x{}", t.width, t.height) == mode);
    if let Some(inches) = native.and_then(|t| t.diagonal_inches()) {
        text.push_str(&format!(" in {inches:.0}\""));
    }
    if let Some(t) = native {
        text.push_str(&format!(", {:.0} Hz", t.refresh_hz));
    }
    let built_in = ["eDP", "LVDS", "DSI"].iter().any(|p| connector.starts_with(p));
    text.push_str(if built_in { " [Built-in]" } else { " [External]" });
    text
}

impl LinuxSysInfo {
    /// Address of the first network adapter, in the order the Performance tab lists them, that has
    /// one. Software interfaces are never used.
    fn local_ip(&self) -> Option<InfoField> {
        let mut adapters: Vec<_> = netdev::get_interfaces().into_iter().filter(|i| !i.is_loopback() && !i.ipv4.is_empty() && !is_virtual(&self.fs, &i.name)).collect();
        adapters.sort_by(|a, b| a.name.cmp(&b.name));
        let iface = adapters.first()?;
        Some(InfoField::new(&format!("Local IP ({})", iface.name), iface.ipv4[0].to_string()))
    }

    fn displays(&self) -> Vec<InfoField> {
        let mut out = Vec::new();
        for entry in self.fs.list_sys("class/drm").or_default_logged() {
            if self.fs.read_sys_opt(&format!("class/drm/{entry}/status")).as_deref() != Some("connected") {
                continue;
            }
            let modes = self.fs.read_sys_opt(&format!("class/drm/{entry}/modes"));
            let Some(mode) = modes.as_deref().and_then(|m| m.lines().next()) else { continue };
            let connector = entry.split_once('-').map_or(entry.as_str(), |(_, c)| c);
            let timing = std::fs::read(self.fs.sys_path(&format!("class/drm/{entry}/edid"))).ok().and_then(|b| edid::parse(&b));
            out.push(InfoField::new(&format!("Display ({connector})"), display_text(mode, connector, timing)));
        }
        out
    }

    fn settled(&self) -> Settled {
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let os = release_value(&release, "PRETTY_NAME").or_else(|| release_value(&release, "NAME"));
        let dmi = |f: &str| self.fs.read_sys_opt(&format!("devices/virtual/dmi/id/{f}"));
        let host = match (dmi("product_name"), dmi("product_version")) {
            (Some(name), Some(version)) => Some(format!("{name} ({version})")),
            (name, _) => name,
        };
        let kernel = self.fs.read_proc("sys/kernel/osrelease").ok().map(|k| format!("Linux {}", k.trim()));
        let (kdeglobals, kwinrc, kcminputrc, gtk) = (config_file("kdeglobals"), config_file("kwinrc"), config_file("kcminputrc"), config_file("gtk-3.0/settings.ini"));
        let gtk_value = |key: &str| ini_value(&gtk, "Settings", key);
        let qt_font = ini_value(&kdeglobals, "General", "font").and_then(|f| {
            let mut parts = f.split(',');
            Some(format!("{} ({}pt)", parts.next()?, parts.next()?))
        });
        let qt_cursor = ini_value(&kcminputrc, "Mouse", "cursorTheme").map(|t| match ini_value(&kcminputrc, "Mouse", "cursorSize") {
            Some(size) => format!("{t} ({size}px)"),
            None => t,
        });

        let mut before = Vec::new();
        push(&mut before, "OS", os.map(|o| format!("{o} {}", std::env::consts::ARCH)));
        push(&mut before, "Host", host);
        push(&mut before, "Kernel", kernel);
        push(&mut before, "Packages", packages::summary());
        before.extend(self.displays());
        push(&mut before, "DE", desktop());
        push(&mut before, "Display protocol", display_protocol());
        push(&mut before, "KWin Theme", ini_value(&kwinrc, "org.kde.kdecoration2", "theme"));
        push(&mut before, "Theme", per_toolkit(ini_value(&kdeglobals, "General", "ColorScheme"), gtk_value("gtk-theme-name")));
        push(&mut before, "Icons", per_toolkit(ini_value(&kdeglobals, "Icons", "Theme"), gtk_value("gtk-icon-theme-name")));
        push(&mut before, "Font", per_toolkit(qt_font, gtk_value("gtk-font-name")));
        push(&mut before, "Cursor", per_toolkit(qt_cursor, gtk_value("gtk-cursor-theme-name")));

        let mut after = Vec::new();
        after.extend(self.local_ip());
        push(&mut after, "Locale", env("LC_ALL").or_else(|| env("LANG")));
        (before, after)
    }

    /// Memory, swap and the root disk, which change while the application runs.
    fn storage(&self) -> Vec<InfoField> {
        let mut out = Vec::new();
        if let Ok(m) = self.fs.read_proc("meminfo").and_then(|t| MemInfo::parse(&t)) {
            out.push(InfoField::new("Memory", usage(m.in_use(), m.total)));
            if m.swap_total > 0 {
                out.push(InfoField::new("Swap", usage(m.swap_total.saturating_sub(m.swap_free), m.swap_total)));
            }
        }
        out.extend(self.root_disk());
        out
    }

    fn root_disk(&self) -> Option<InfoField> {
        let path = std::ffi::CString::new("/").ok()?;
        // SAFETY: an all-zero `statvfs` is a valid value for the call to overwrite.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` is a valid C string and `stat` is writable for the duration of the call.
        if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        let unit = stat.f_frsize as u64;
        let total = stat.f_blocks as u64 * unit;
        let used = total.saturating_sub(stat.f_bfree as u64 * unit);
        let mounts = self.fs.read_proc("mounts").or_default_logged();
        let kind = mounts.lines().rev().filter_map(|l| {
            let mut f = l.split_whitespace().skip(1);
            (f.next()? == "/").then(|| f.next().map(str::to_string)).flatten()
        }).next();
        let value = match kind {
            Some(kind) => format!("{} - {kind}", usage(used, total)),
            None => usage(used, total),
        };
        Some(InfoField::new("Disk (/)", value))
    }
}

impl SystemInfoProvider for LinuxSysInfo {
    fn read(&self) -> SystemInfo {
        let (before, after) = self.settled.get_or_init(|| self.settled());
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        SystemInfo {
            user: env("USER").or_else(|| env("LOGNAME")).unwrap_or_default(),
            host: self.fs.read_proc("sys/kernel/hostname").map(|h| h.trim().to_string()).unwrap_or_default(),
            names: [release_value(&release, "PRETTY_NAME"), release_value(&release, "NAME"), release_value(&release, "ID")]
                .into_iter()
                .flatten()
                .chain(release_value(&release, "ID_LIKE").iter().flat_map(|l| l.split_whitespace().map(str::to_string)).collect::<Vec<_>>())
                .collect(),
            fields: before.iter().cloned().chain(self.storage()).chain(after.iter().cloned()).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_quoted_release_values() {
        let text = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04 LTS\"\nID=ubuntu\n";
        assert_eq!(release_value(text, "PRETTY_NAME").as_deref(), Some("Ubuntu 24.04 LTS"));
        assert_eq!(release_value(text, "ID").as_deref(), Some("ubuntu"));
        assert_eq!(release_value(text, "ID_LIKE"), None);
    }

    #[test]
    fn display_text_gives_size_and_rate_of_the_native_mode() {
        let timing = edid::Edid { width: 1920, height: 1080, refresh_hz: 59.94, size_mm: Some((477, 268)) };
        assert_eq!(display_text("1920x1080", "DP-1", Some(timing)), "1920x1080 in 22\", 60 Hz [External]");
        assert_eq!(display_text("2560x1440", "eDP-1", Some(timing)), "2560x1440 [Built-in]");
    }

    #[test]
    fn reads_values_of_one_ini_section() {
        let text = "[General]\nfont=Sans,10\n[Icons]\nTheme = Papirus\n";
        assert_eq!(ini_value(text, "Icons", "Theme").as_deref(), Some("Papirus"));
        assert_eq!(ini_value(text, "Icons", "font"), None);
    }
}
