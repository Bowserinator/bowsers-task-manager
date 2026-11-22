//! Installed desktop applications, found through their `.desktop` entries.
use crate::parse::basename;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Programs that launch many unrelated things, so they say nothing about which app is running.
const GENERIC_PROGRAMS: &[&str] =
    &["sh", "bash", "dash", "zsh", "env", "java", "node", "perl", "ruby", "flatpak", "snap"];

const MAX_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntry {
    /// File name without `.desktop`; subdirectories are joined with `-`.
    pub id: String,
    pub name: String,
    /// Lowercase name of the program the entry launches.
    pub program: Option<String>,
    pub wm_class: Option<String>,
    pub icon: Option<String>,
    pub path: Option<PathBuf>,
}

/// Parses one entry. Entries that are not visible applications give `None`.
pub fn parse_entry(id: &str, text: &str) -> Option<DesktopEntry> {
    let (no_display, entry) = parse_application(id, text)?;
    (!no_display).then_some(entry)
}

fn parse_application(id: &str, text: &str) -> Option<(bool, DesktopEntry)> {
    let mut in_group = false;
    let (mut kind, mut name, mut exec, mut wm_class, mut icon) = (None, None, None, None, None);
    let (mut hidden, mut no_display) = (false, false);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
            continue;
        }
        let Some((k, v)) = line.split_once('=').filter(|_| in_group) else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "Type" => kind = Some(v),
            "Name" => name = Some(v),
            "Exec" => exec = Some(v),
            "StartupWMClass" => wm_class = Some(v),
            "Icon" => icon = Some(v),
            "Hidden" => hidden |= v.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display |= v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if kind != Some("Application") || hidden {
        return None;
    }
    let owned = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_string);
    Some((no_display, DesktopEntry {
        id: id.to_string(),
        name: owned(name).unwrap_or_else(|| id.to_string()),
        program: exec.and_then(exec_program),
        wm_class: owned(wm_class),
        icon: owned(icon),
        path: None,
    }))
}

/// The lowercase program name from an `Exec` line, skipping `env` and variable assignments.
fn exec_program(exec: &str) -> Option<String> {
    let mut tokens = split_exec(exec).into_iter();
    let mut first = tokens.next()?;
    if basename(&first) == "env" {
        first = tokens.find(|t| !t.contains('=') && !t.starts_with('-'))?;
    }
    while first.contains('=') && !first.starts_with('/') {
        first = tokens.next()?;
    }
    let program = basename(&first).to_ascii_lowercase();
    (!program.is_empty() && !program.starts_with('%')).then_some(program)
}

/// Splits on whitespace, keeping quoted text together.
fn split_exec(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_generic(program: &str) -> bool {
    GENERIC_PROGRAMS.contains(&program) || program.starts_with("python")
}

#[derive(Clone, Debug, Default)]
pub struct DesktopIndex {
    entries: Vec<DesktopEntry>,
    keys: HashMap<String, usize>,
}

impl DesktopIndex {
    pub fn from_entries(entries: Vec<DesktopEntry>) -> Self {
        let mut keys = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            let id = e.id.to_ascii_lowercase();
            let mut names = vec![id.clone()];
            if let Some(last) = id.rsplit('.').next().filter(|l| l.len() >= 3 && *l != id) {
                names.push(last.to_string());
            }
            names.extend(e.wm_class.iter().map(|w| w.to_ascii_lowercase()));
            names.extend(e.program.iter().filter(|p| !is_generic(p)).cloned());
            for n in names {
                keys.entry(n).or_insert(i);
            }
        }
        DesktopIndex { entries, keys }
    }

    /// Reads every entry under the given application directories. Earlier directories win.
    pub fn scan(dirs: &[PathBuf]) -> Self {
        Self::scan_applications(dirs, false)
    }

    pub(crate) fn scan_for_icons(dirs: &[PathBuf]) -> Self {
        Self::scan_applications(dirs, true)
    }

    fn scan_applications(dirs: &[PathBuf], include_no_display: bool) -> Self {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for dir in dirs {
            scan_dir(dir, "", 0, &mut seen, &mut entries);
        }
        // A NoDisplay helper must not claim the executable of a visible application.
        entries.sort_by_key(|(no_display, _)| *no_display);
        DesktopIndex::from_entries(
            entries.into_iter()
                .filter_map(|(no_display, entry)| (include_no_display || !no_display).then_some(entry))
                .collect(),
        )
    }

    /// The entry matching a program, class or entry name, ignoring case.
    pub fn lookup(&self, name: &str) -> Option<&DesktopEntry> {
        self.keys.get(&name.to_ascii_lowercase()).map(|&i| &self.entries[i])
    }

    /// An entry with `word` as one dash-, dot- or underscore-separated part of its name, such as
    /// `chrome` for `google-chrome`.
    pub fn lookup_part(&self, word: &str) -> Option<&DesktopEntry> {
        let word = word.to_ascii_lowercase();
        if word.len() < 4 {
            return None;
        }
        self.keys
            .iter()
            .filter(|(k, _)| k.split(['-', '.', '_']).any(|part| part == word))
            .min_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0)))
            .map(|(_, &i)| &self.entries[i])
    }

    /// The entry that launches the program named in an `Exec`-style command.
    pub fn lookup_command(&self, command: &str) -> Option<&DesktopEntry> {
        exec_program(command).and_then(|p| self.lookup(&p))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn scan_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    seen: &mut HashSet<String>,
    out: &mut Vec<(bool, DesktopEntry)>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Some(file) = path.file_name().and_then(|f| f.to_str()).map(str::to_string) else {
            continue;
        };
        if path.is_dir() {
            if depth < MAX_DEPTH {
                scan_dir(&path, &format!("{prefix}{file}-"), depth + 1, seen, out);
            }
        } else if let Some(stem) = file.strip_suffix(".desktop") {
            let id = format!("{prefix}{stem}");
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some((no_display, mut e)) = std::fs::read_to_string(&path).ok().and_then(|t| parse_application(&id, &t)) {
                e.path = Some(path);
                out.push((no_display, e));
            }
        }
    }
}

/// Application directories in search order, with the `HOME` fallback last.
pub fn application_dirs(
    data_home: Option<&str>,
    data_dirs: Option<&str>,
    home: Option<&str>,
) -> Vec<PathBuf> {
    let non_empty = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_string);
    let mut roots = Vec::new();
    let data_home = non_empty(data_home);
    roots.extend(data_home.as_deref().map(PathBuf::from));
    let dirs = non_empty(data_dirs).unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    if data_home.is_none() {
        roots.extend(non_empty(home).map(|h| Path::new(&h).join(".local/share")));
    }
    roots.into_iter().map(|r| r.join("applications")).collect()
}

/// The application directories of the current user.
pub fn system_application_dirs() -> Vec<PathBuf> {
    let var = |k: &str| std::env::var(k).ok();
    application_dirs(
        var("XDG_DATA_HOME").as_deref(),
        var("XDG_DATA_DIRS").as_deref(),
        var("HOME").as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\n\
        Exec=/usr/lib/firefox/firefox %u\nIcon=firefox\nStartupWMClass=Navigator\n\
        [Desktop Action new-window]\nName=New Window\nExec=other\n";

    #[test]
    fn parses_entries() {
        let e = parse_entry("org.mozilla.firefox", FIREFOX).unwrap();
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.program.as_deref(), Some("firefox"));
        assert_eq!(e.wm_class.as_deref(), Some("Navigator"));
        assert_eq!(e.icon.as_deref(), Some("firefox"));
    }

    #[test]
    fn hidden_and_non_applications_are_dropped() {
        assert!(parse_entry("a", "[Desktop Entry]\nType=Application\nNoDisplay=true\n").is_none());
        assert!(parse_entry("a", "[Desktop Entry]\nType=Application\nHidden=True\n").is_none());
        assert!(parse_entry("a", "[Desktop Entry]\nType=Link\nName=x\n").is_none());
        assert!(parse_entry("a", "Type=Application\n").is_none());
    }

    #[test]
    fn exec_lines() {
        assert_eq!(exec_program("env FOO=1 BAR=2 /opt/app/run --x %U").as_deref(), Some("run"));
        assert_eq!(exec_program("FOO=1 myapp").as_deref(), Some("myapp"));
        assert_eq!(exec_program("\"/opt/My App/bin/My App\" %f").as_deref(), Some("my app"));
        assert_eq!(exec_program("").as_deref(), None);
        assert_eq!(split_exec("a 'b c' \"d e\" f"), vec!["a", "b c", "d e", "f"]);
    }

    #[test]
    fn lookup_by_program_class_and_id() {
        let idx = DesktopIndex::from_entries(vec![
            parse_entry("org.mozilla.firefox", FIREFOX).unwrap(),
            parse_entry("script", "[Desktop Entry]\nType=Application\nExec=python3 /x.py\n")
                .unwrap(),
        ]);
        assert_eq!(idx.len(), 2);
        assert!(idx.lookup("Firefox").is_some());
        assert!(idx.lookup("navigator").is_some());
        assert!(idx.lookup("org.mozilla.firefox").is_some());
        assert!(idx.lookup("python3").is_none());
        assert!(idx.lookup("script").is_some());
        assert!(idx.lookup("bash").is_none());
    }

    #[test]
    fn scans_directories_with_precedence() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let entry = |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\n");
        std::fs::write(a.path().join("one.desktop"), entry("User one")).unwrap();
        std::fs::write(b.path().join("one.desktop"), entry("System one")).unwrap();
        std::fs::create_dir_all(b.path().join("kde")).unwrap();
        std::fs::write(b.path().join("kde/two.desktop"), entry("Two")).unwrap();
        std::fs::write(b.path().join("notes.txt"), "x").unwrap();
        let idx = DesktopIndex::scan(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.lookup("one").unwrap().name, "User one");
        assert_eq!(idx.lookup("kde-two").unwrap().name, "Two");
    }

    #[test]
    fn icon_scan_keeps_visible_aliases_and_respects_hidden_overrides() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let app = "[Desktop Entry]\nType=Application\nExec=settings\nIcon=settings\n";
        std::fs::write(a.path().join("addon.desktop"), format!("{app}NoDisplay=true\n")).unwrap();
        std::fs::write(a.path().join("deleted.desktop"), "[Desktop Entry]\nHidden=true\n").unwrap();
        std::fs::write(b.path().join("settings.desktop"), app).unwrap();
        std::fs::write(b.path().join("deleted.desktop"), app).unwrap();
        let index = DesktopIndex::scan_for_icons(&[a.path().into(), b.path().into()]);
        assert_eq!(index.lookup("settings").unwrap().id, "settings");
        assert!(index.lookup("addon").is_some());
        assert!(index.lookup("deleted").is_none());
    }

    #[test]
    fn xdg_directories() {
        let d = application_dirs(Some("/h/share"), Some("/a:/b"), Some("/home/u"));
        let expected = ["/h/share/applications", "/a/applications", "/b/applications"];
        assert_eq!(d, expected.map(PathBuf::from));
        let d = application_dirs(None, None, Some("/home/u"));
        let expected = ["/usr/local/share/applications", "/usr/share/applications", "/home/u/.local/share/applications"];
        assert_eq!(d, expected.map(PathBuf::from));
        let d = application_dirs(None, Some("/a:/b"), Some("/home/u"));
        let expected = ["/a/applications", "/b/applications", "/home/u/.local/share/applications"];
        assert_eq!(d, expected.map(PathBuf::from));
        assert_eq!(application_dirs(Some(""), Some(""), None).len(), 2);
    }
}
