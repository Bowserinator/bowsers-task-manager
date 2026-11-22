//! Picture files of installed applications, found through their desktop entries.
use crate::desktop::{system_application_dirs, DesktopEntry, DesktopIndex};
use crate::parse::basename;
use crate::sysinfo::{config_file, ini_value};
use btm_core::process::ProcessRow;
use btm_core::providers::StartupEntry;
use btm_core::traits::{AppIcons, ProcessIcon};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Theme sizes in the order they are tried: scalable art first, then sizes that stay sharp when
/// shrunk to a row.
const SIZES: &[&str] = &["scalable", "64x64", "48x48", "128x128", "256x256", "32x32", "24x24", "22x22", "16x16"];
const EXTENSIONS: &[&str] = &["svg", "png"];

/// Icon used for programs that have none of their own.
const GENERIC_ICON: &str = "application-x-executable";

/// Existing theme folders holding `category` icons, in the order they should be searched.
fn category_dirs(themes: &[PathBuf], category: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for theme in themes {
        for size in SIZES {
            let number = size.split('x').next().unwrap_or(size);
            out.extend([theme.join(size).join(category), theme.join(category).join(number)].into_iter().filter(|p| p.is_dir()));
        }
    }
    out
}

fn icon_desktop(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
        .into_iter()
        .find_map(|key| env(key).filter(|value| !value.trim().is_empty()))
        .or_else(|| env("KDE_FULL_SESSION").filter(|value| value == "true").map(|_| "KDE".into()))
        .or_else(|| env("DESKTOP_SESSION"))
}

fn active_icon_theme() -> Option<String> {
    let desktop = icon_desktop(|key| std::env::var(key).ok());
    let kde_config = || ini_value(&config_file("kdeglobals"), "Icons", "Theme");
    let Some(desktop) = desktop else { return kde_config() };
    let query = |command: &str, args: &[&str]| {
        let output = Command::new(command).args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let value = std::str::from_utf8(&output.stdout).ok()?.trim();
        let value = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).unwrap_or(value);
        (!value.is_empty()).then(|| value.to_string())
    };
    desktop.split(':').find_map(|name| match name.trim().to_ascii_lowercase().as_str() {
        "kde" | "plasma" | "plasmawayland" | "plasmax11" => {
            let args = ["--file", "kdeglobals", "--group", "Icons", "--key", "Theme", "--default", "breeze"];
            Some(query("kreadconfig6", &args)
                .or_else(|| query("kreadconfig5", &args))
                .or_else(kde_config)
                .unwrap_or_else(|| "breeze".into()))
        }
        "gnome" => query("gsettings", &["get", "org.gnome.desktop.interface", "icon-theme"]),
        "x-cinnamon" | "cinnamon" => query("gsettings", &["get", "org.cinnamon.desktop.interface", "icon-theme"]),
        "mate" => query("gsettings", &["get", "org.mate.interface", "icon-theme"]),
        "xfce" => query("xfconf-query", &["-c", "xsettings", "-p", "/Net/IconThemeName"]),
        _ => None,
    })
}

fn theme_paths(data_dirs: &[PathBuf], theme: Option<&str>) -> Vec<PathBuf> {
    let mut stack: Vec<_> = theme.map(str::to_owned).into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    let mut paths = Vec::new();
    while let Some(name) = stack.pop() {
        if !Path::new(&name).file_name().is_some_and(|part| part == name.as_str()) || !seen.insert(name.clone()) {
            continue;
        }
        // Hicolor already has its own install-root-aware fallback.
        if name == "hicolor" && theme != Some("hicolor") {
            continue;
        }
        let dirs = data_dirs.iter().map(|dir| dir.join("icons").join(&name));
        for dir in dirs.clone() {
            if let Ok(index) = std::fs::read_to_string(dir.join("index.theme")) {
                if let Some(parents) = ini_value(&index, "Icon Theme", "Inherits") {
                    stack.extend(parents.rsplit(',').map(|name| name.trim().to_owned()));
                }
                break;
            }
        }
        paths.extend(dirs);
    }
    paths
}

/// The folders that icons are looked up in.
pub struct IconDirs {
    apps: Vec<PathBuf>,
    other: Vec<PathBuf>,
    packaged: Vec<(PathBuf, Vec<PathBuf>)>,
    fallback_other: Vec<PathBuf>,
    prioritize_icon_theme_dirs: bool,
}

impl IconDirs {
    pub fn scan(data_dirs: &[PathBuf]) -> Self {
        Self::scan_theme(data_dirs, active_icon_theme().as_deref())
    }

    fn scan_theme(data_dirs: &[PathBuf], theme: Option<&str>) -> Self {
        let themes = theme_paths(data_dirs, theme);
        let fallback: Vec<_> = data_dirs.iter().map(|dir| dir.join("icons/hicolor")).collect();
        let packaged = data_dirs.iter().zip(&fallback)
            .map(|(root, hicolor)| {
                let pixmaps = root.join("pixmaps");
                let mut dirs = Vec::new();
                if pixmaps.is_dir() {
                    dirs.push(pixmaps);
                }
                dirs.extend(category_dirs(std::slice::from_ref(hicolor), "apps"));
                (root.join("applications"), dirs)
            })
            .collect();
        IconDirs {
            apps: category_dirs(&themes, "apps"),
            other: category_dirs(&themes, "mimetypes"),
            packaged,
            fallback_other: category_dirs(&fallback, "mimetypes"),
            prioritize_icon_theme_dirs: false,
        }
    }

    /// The picture for an `Icon` value: a full path, or a name searched for in the application
    /// icons and, with `generic`, the file-type icons too.
    pub fn find(&self, name: &str, generic: bool) -> Option<PathBuf> {
        self.find_with_origin(name, generic, None)
    }

    fn find_with_origin(&self, name: &str, generic: bool, desktop_file: Option<&Path>) -> Option<PathBuf> {
        let path = Path::new(name);
        if path.is_absolute() {
            return path.is_file().then(|| path.to_path_buf());
        }
        if !path.file_name().is_some_and(|part| part == name) {
            return None;
        }
        let name = name.strip_suffix(".png").or_else(|| name.strip_suffix(".svg")).unwrap_or(name);
        let origin = desktop_file.and_then(|path| self.packaged.iter().position(|(apps, _)| path.starts_with(apps)));
        let local = origin.into_iter().flat_map(|i| &self.packaged[i].1);
        let shared = self.packaged.iter().enumerate().filter(|(i, _)| Some(*i) != origin).flat_map(|(_, (_, dirs))| dirs);
        self.apps.iter().filter(|_| self.prioritize_icon_theme_dirs)
            .chain(local)
            .chain(shared)
            .chain(self.apps.iter().filter(|_| !self.prioritize_icon_theme_dirs))
            .chain(self.other.iter().chain(&self.fallback_other).filter(|_| generic))
            .flat_map(|dir| EXTENSIONS.iter().map(move |ext| dir.join(format!("{name}.{ext}"))))
            .find(|p| p.is_file())
    }
}

/// `name` without a trailing version, such as `python` for `python3.12`.
fn unversioned(name: &str) -> Option<&str> {
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    (base != name && !base.is_empty()).then_some(base)
}

pub struct LinuxAppIcons {
    index: DesktopIndex,
    dirs: IconDirs,
    cache: Mutex<HashMap<String, Option<ProcessIcon>>>,
}

impl LinuxAppIcons {
    pub fn new(index: DesktopIndex, data_dirs: Vec<PathBuf>) -> Self {
        LinuxAppIcons { index, dirs: IconDirs::scan(&data_dirs), cache: Mutex::new(HashMap::new()) }
    }

    /// Uses the real machine and its installed desktop entries.
    pub fn system() -> Self {
        let dirs = system_application_dirs();
        let data_dirs = dirs.iter().filter_map(|d| d.parent().map(Path::to_path_buf)).collect();
        LinuxAppIcons::new(DesktopIndex::scan_for_icons(&dirs), data_dirs)
    }

    fn cached(&self, key: String, find: impl FnOnce() -> Option<ProcessIcon>) -> Option<ProcessIcon> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.entry(key).or_insert_with(find).clone()
    }

    fn icon_of(&self, entry: &DesktopEntry) -> Option<ProcessIcon> {
        let path = self.dirs.find_with_origin(entry.icon.as_deref()?, false, entry.path.as_deref())?;
        let source = entry.path.as_ref().map_or_else(
            || format!("Desktop entry: {}", entry.id),
            |entry_path| format!("Desktop entry: {}", entry_path.display()),
        );
        Some(ProcessIcon { path, source })
    }

    fn generic_icon(&self) -> Option<ProcessIcon> {
        self.dirs.find(GENERIC_ICON, true).map(|path| ProcessIcon {
            path,
            source: "Generic executable icon".into(),
        })
    }
}

impl AppIcons for LinuxAppIcons {
    fn set_prioritize_icon_theme_dirs(&mut self, on: bool) {
        if self.dirs.prioritize_icon_theme_dirs != on {
            self.dirs.prioritize_icon_theme_dirs = on;
            self.cache.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    fn for_process(&self, p: &ProcessRow) -> Option<PathBuf> {
        self.process_icon(p).map(|icon| icon.path)
    }

    fn process_icon(&self, p: &ProcessRow) -> Option<ProcessIcon> {
        let exe = p.exe.as_deref().map(|e| basename(e.trim_end_matches(" (deleted)")));
        let argv0 = p.cmdline.split_whitespace().next().map(basename);
        let names: Vec<&str> = [exe, argv0, Some(p.name.as_str())].into_iter().flatten().filter(|n| !n.is_empty()).collect();
        self.cached(format!("process:{}\0{}", names.join("\0"), p.is_kernel_thread), || {
            let entry = names.iter().find_map(|n| self.index.lookup(n)).or_else(|| names.iter().find_map(|n| self.index.lookup_part(n)));
            entry
                .and_then(|e| self.icon_of(e))
                .or_else(|| {
                    names.iter().flat_map(|n| [Some(*n), unversioned(n)]).flatten().find_map(|n| {
                        self.dirs.find(n, false).map(|path| ProcessIcon {
                            path,
                            source: format!("Process name match: {n}"),
                        })
                    })
                })
                .or_else(|| if p.is_kernel_thread { None } else { self.generic_icon() })
        })
    }

    fn for_startup(&self, e: &StartupEntry) -> Option<PathBuf> {
        let stem = Path::new(&e.path).file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        self.cached(format!("startup:{stem}\0{}\0{}", e.command, e.name), || {
            let entry = self.index.lookup(stem).or_else(|| self.index.lookup_command(&e.command)).or_else(|| self.index.lookup(&e.name));
            entry.and_then(|d| self.icon_of(d)).or_else(|| self.generic_icon())
        })
        .map(|icon| icon.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_desktop_without_xdg_current_desktop() {
        for (key, value, expected) in [
            ("XDG_SESSION_DESKTOP", "KDE", "KDE"),
            ("KDE_FULL_SESSION", "true", "KDE"),
            ("DESKTOP_SESSION", "plasma", "plasma"),
        ] {
            assert_eq!(icon_desktop(|k| (k == key).then(|| value.into())).as_deref(), Some(expected));
        }
        assert_eq!(icon_desktop(|_| None), None);
    }

    #[test]
    fn searches_packaged_icons_and_only_the_active_theme() {
        let root = tempfile::tempdir().unwrap();
        for (theme, icon) in [("active", "editor"), ("inactive", "viewer"), ("hicolor", "editor"), ("hicolor", "browser")] {
            let dir = root.path().join("icons").join(theme).join("scalable/apps");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{icon}.svg")), []).unwrap();
        }
        let roots = [root.path().to_path_buf()];
        let mut dirs = IconDirs::scan_theme(&roots, Some("active"));
        assert_eq!(dirs.find("editor", false), Some(root.path().join("icons/hicolor/scalable/apps/editor.svg")));
        dirs.prioritize_icon_theme_dirs = true;
        assert_eq!(dirs.find("editor", false), Some(root.path().join("icons/active/scalable/apps/editor.svg")));
        assert!(dirs.find("viewer", false).is_none());
        let browser = root.path().join("icons/hicolor/scalable/apps/browser.svg");
        assert_eq!(dirs.find("browser", false), Some(browser.clone()));
        let dirs = IconDirs::scan_theme(&roots, None);
        assert_eq!(dirs.find("browser", false), Some(browser));
        assert!(dirs.find("viewer", false).is_none());
    }

    #[test]
    fn finds_konsole_icon_in_an_inherited_theme() {
        let root = tempfile::tempdir().unwrap();
        let custom = root.path().join("icons/custom");
        let icon = root.path().join("icons/breeze/apps/64/utilities-terminal.svg");
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("index.theme"), "[Icon Theme]\nInherits=breeze\n").unwrap();
        std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
        std::fs::write(&icon, []).unwrap();
        let dirs = IconDirs::scan_theme(&[root.path().into()], Some("custom"));
        assert_eq!(dirs.find("utilities-terminal", false), Some(icon));
    }

    #[test]
    fn desktop_icon_lookup_prefers_the_matched_apps_install_root() {
        let root = tempfile::tempdir().unwrap();
        let roots = [root.path().join("system/share"), root.path().join("flatpak/exports/share")];
        let system_icon = roots[0].join("pixmaps/editor.png");
        let flatpak_icon = roots[1].join("icons/hicolor/48x48/apps/editor.png");
        let theme_icon = roots[0].join("icons/active/scalable/apps/editor.svg");
        for icon in [&system_icon, &flatpak_icon, &theme_icon] {
            std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
            std::fs::write(icon, []).unwrap();
        }
        let apps = [roots[0].join("applications"), roots[1].join("applications")];
        for (dir, name, no_display) in [(&apps[0], "native-editor", false), (&apps[1], "sandboxed-editor", true)] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(format!("{name}.desktop")), format!("[Desktop Entry]\nType=Application\nExec={name}\nIcon=editor\nNoDisplay={no_display}\n")).unwrap();
        }
        assert!(DesktopIndex::scan(&apps).lookup("sandboxed-editor").is_none());
        let mut icons = LinuxAppIcons {
            index: DesktopIndex::scan_for_icons(&apps),
            dirs: IconDirs::scan_theme(&roots, Some("active")),
            cache: Mutex::default(),
        };
        let native = ProcessRow::basic(1, 0, "native-editor");
        let sandboxed = ProcessRow::basic(2, 0, "sandboxed-editor");
        assert_eq!(icons.for_process(&native), Some(system_icon));
        assert_eq!(icons.for_process(&sandboxed), Some(flatpak_icon.clone()));
        icons.set_prioritize_icon_theme_dirs(true);
        assert_eq!(icons.for_process(&sandboxed), Some(theme_icon));
        assert_eq!(icons.dirs.find(flatpak_icon.to_str().unwrap(), false), Some(flatpak_icon));
    }

    #[test]
    fn reports_process_icon_sources() {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("applications");
        let pixmaps = root.path().join("pixmaps");
        std::fs::create_dir(&apps).unwrap();
        std::fs::create_dir(&pixmaps).unwrap();
        let desktop = apps.join("editor.desktop");
        std::fs::write(&desktop, "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor\nIcon=editor-art\n").unwrap();
        for name in ["editor-art", "viewer", GENERIC_ICON] {
            std::fs::write(pixmaps.join(format!("{name}.png")), []).unwrap();
        }
        let theme = root.path().join("icons/hicolor/scalable/apps");
        std::fs::create_dir_all(&theme).unwrap();
        let theme_icon = theme.join("editor-art.svg");
        std::fs::write(&theme_icon, []).unwrap();
        let roots = [root.path().to_path_buf()];
        let mut icons = LinuxAppIcons {
            index: DesktopIndex::scan(&[apps]),
            dirs: IconDirs::scan_theme(&roots, Some("hicolor")),
            cache: Mutex::default(),
        };
        let editor = ProcessRow::basic(1, 0, "editor");
        let icon = icons.process_icon(&editor).unwrap();
        assert_eq!(icon.path, pixmaps.join("editor-art.png"));
        assert_eq!(icon.source, format!("Desktop entry: {}", desktop.display()));
        assert_eq!(icons.for_process(&editor), Some(icon.path));
        icons.set_prioritize_icon_theme_dirs(true);
        assert_eq!(icons.for_process(&editor), Some(theme_icon));
        icons.set_prioritize_icon_theme_dirs(false);
        assert_eq!(icons.for_process(&editor), Some(pixmaps.join("editor-art.png")));

        let viewer = ProcessRow::basic(2, 0, "viewer3");
        let icon = icons.process_icon(&viewer).unwrap();
        assert_eq!(icon.path, pixmaps.join("viewer.png"));
        assert_eq!(icon.source, "Process name match: viewer");

        let mut unknown = ProcessRow::basic(3, 0, "unknown");
        let icon = icons.process_icon(&unknown).unwrap();
        assert_eq!(icon.path, pixmaps.join("application-x-executable.png"));
        assert_eq!(icon.source, "Generic executable icon");
        unknown.is_kernel_thread = true;
        assert!(icons.process_icon(&unknown).is_none());
    }
}
