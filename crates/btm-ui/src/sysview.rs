//! Sysinfo tab view-model: a summary of the machine next to the logo of its operating system.
use btm_core::model::{Device, DeviceKind};
use btm_core::providers::SystemInfo;
use btm_core::snapshot::Snapshot;
use btm_core::units::format_bytes_iec;
use crate::procview::pct0;
use hyfetch::distros::Distro;

/// A run of logo text drawn in one color; `color` is `None` for the theme's text color.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogoSegment {
    pub text: String,
    pub row: usize,
    pub col: usize,
    pub color: Option<(u8, u8, u8)>,
}

/// RGB of a 256-color terminal index. The terminal's default foreground shades (black, white and
/// bright white) have no fixed color and map to `None` so they follow the theme.
fn palette_color(index: u8) -> Option<(u8, u8, u8)> {
    const BASE: [(u8, u8, u8); 16] = [
        (0, 0, 0), (205, 49, 49), (13, 188, 121), (229, 229, 16),
        (36, 114, 200), (188, 63, 188), (17, 168, 205), (229, 229, 229),
        (102, 102, 102), (241, 76, 76), (35, 209, 139), (245, 245, 67),
        (59, 142, 234), (214, 112, 214), (41, 184, 219), (255, 255, 255),
    ];
    match index {
        0 | 7 | 15 => None,
        1..=14 => Some(BASE[index as usize]),
        16..=231 => {
            let n = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            Some((level(n / 36), level(n / 6 % 6), level(n % 6)))
        }
        232..=255 => {
            let v = 8 + 10 * (index - 232);
            Some((v, v, v))
        }
    }
}

/// Splits colored art into single-color segments. `colors[n - 1]` is the color of marker `${cN}`.
fn color_segments(art: &str, colors: &[Option<(u8, u8, u8)>]) -> Vec<LogoSegment> {
    let mut out = Vec::new();
    let mut color = None;
    for (row, line) in art.lines().enumerate() {
        let mut col = 0;
        let mut rest = line;
        loop {
            let marker = rest.find("${").and_then(|at| rest[at..].find('}').map(|len| (at, at + len)));
            let (text, next) = match marker {
                Some((at, close)) => (&rest[..at], Some((&rest[at + 2..close], &rest[close + 1..]))),
                None => (rest, None),
            };
            let shown = text.trim_end();
            if !shown.trim().is_empty() {
                out.push(LogoSegment { text: shown.to_string(), row, col, color });
            }
            col += text.chars().count();
            let Some((name, after)) = next else { break };
            if let Some(slot) = name.strip_prefix('c').and_then(|n| n.parse::<usize>().ok()) {
                color = slot.checked_sub(1).and_then(|i| colors.get(i).copied().flatten());
            }
            rest = after;
        }
    }
    out
}

/// Colored logo of the first of `names` that has one, otherwise a penguin.
pub fn logo(names: &[String]) -> Vec<LogoSegment> {
    let distro = names.iter().find_map(Distro::detect).unwrap_or(Distro::Linux);
    let colors: Vec<_> = distro.color().split_whitespace().map(|c| c.parse().ok().and_then(palette_color)).collect();
    let mut segments = color_segments(distro.ascii_art(), &colors);
    let first = segments.iter().map(|s| s.row).min().unwrap_or(0);
    for s in &mut segments {
        s.row -= first;
    }
    segments
}

/// Size of a logo in text cells as `(columns, rows)`.
pub fn logo_size(segments: &[LogoSegment]) -> (usize, usize) {
    let cols = segments.iter().map(|s| s.col + s.text.chars().count()).max().unwrap_or(0);
    let rows = segments.iter().map(|s| s.row + 1).max().unwrap_or(0);
    (cols, rows)
}

fn uptime_words(secs: u64) -> String {
    let unit = |n: u64, name: &str| format!("{n} {name}{}", if n == 1 { "" } else { "s" });
    let parts: Vec<String> = [(secs / 86_400, "day"), (secs / 3600 % 24, "hour"), (secs / 60 % 60, "min")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, name)| unit(n, name))
        .collect();
    if parts.is_empty() {
        unit(secs, "sec")
    } else {
        parts.join(", ")
    }
}

fn gpu_text(d: &Device) -> String {
    match d.info.iter().find(|f| f.label == "Type") {
        Some(kind) => format!("{} [{}]", d.subtitle, kind.value),
        None => d.subtitle.clone(),
    }
}

fn processors(snap: &Snapshot) -> Vec<String> {
    let info = |d: &Device, label: &str| d.info.iter().find(|f| f.label == label).map(|f| f.value.clone());
    snap.devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Cpu)
        .map(|d| {
            let mut text = d.subtitle.clone();
            if let Some(n) = info(d, "Logical processors") {
                text.push_str(&format!(" ({n})"));
            }
            if let Some(speed) = info(d, "Maximum speed").or_else(|| info(d, "Base speed")) {
                text.push_str(&format!(" @ {speed}"));
            }
            text
        })
        .collect()
}

/// `(label, value)` lines of the summary: the machine's own facts with the live ones (uptime and
/// processors) placed among them.
pub fn lines(info: &SystemInfo, snap: &Snapshot) -> Vec<(String, String)> {
    let line = |label: &str, value: String| (label.to_string(), value);
    let mut uptime = Some(line("Uptime", uptime_words(snap.machine_uptime)));
    let mut hardware = Some(
        processors(snap)
            .into_iter()
            .map(|c| line("CPU", c))
            .chain(snap.devices.iter().filter(|d| d.kind == DeviceKind::Gpu).map(|d| line("GPU", gpu_text(d))))
            .collect::<Vec<_>>(),
    );
    let mut out = Vec::new();
    for f in &info.fields {
        if f.label == "Memory" {
            out.extend(hardware.take().into_iter().flatten());
        }
        out.push(line(&f.label, if f.label == "Memory" { memory_text(snap).unwrap_or_else(|| f.value.clone()) } else { f.value.clone() }));
        if f.label == "Kernel" {
            out.extend(uptime.take());
        }
    }
    out.extend(uptime);
    out.extend(hardware.into_iter().flatten());
    out.retain(|(_, v)| !v.is_empty());
    out
}

/// Memory in use as the Processes tab counts it: `used / total (percent)`; `None` when the
/// processes' memory is not being collected.
fn memory_text(snap: &Snapshot) -> Option<String> {
    let p = &snap.processes;
    (p.machine_mem_bytes > 0).then(|| format!("{} / {} ({})", format_bytes_iec(p.total_mem_bytes), format_bytes_iec(p.machine_mem_bytes), pct0(p.total_mem_pct)))
}

/// `user@host`, or nothing when neither is known.
pub fn title(info: &SystemInfo) -> String {
    match (info.user.is_empty(), info.host.is_empty()) {
        (true, true) => String::new(),
        (false, false) => format!("{}@{}", info.user, info.host),
        _ => format!("{}{}", info.user, info.host),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_reads_like_neofetch() {
        assert_eq!(uptime_words(42), "42 secs");
        assert_eq!(uptime_words(3600 + 12 * 60), "1 hour, 12 mins");
        assert_eq!(uptime_words(86_400 * 2), "2 days");
    }

    #[test]
    fn art_is_split_by_color() {
        let red = Some((1, 2, 3));
        let blue = Some((4, 5, 6));
        let segs = color_segments("${c1}ab${c2}cd\n  ${c1}e", &[red, blue]);
        let seg = |text: &str, row, col, color| LogoSegment { text: text.into(), row, col, color };
        assert_eq!(segs, [seg("ab", 0, 0, red), seg("cd", 0, 2, blue), seg("e", 1, 2, red)]);
    }

    #[test]
    fn default_foreground_shades_follow_the_theme() {
        assert_eq!(palette_color(7), None);
        assert!(palette_color(4).is_some());
        assert_eq!(palette_color(232), Some((8, 8, 8)));
    }

    #[test]
    fn unknown_systems_get_a_logo_anyway() {
        assert!(!logo(&[]).is_empty());
        assert!(logo_size(&logo(&[])).0 > 0);
    }
}
