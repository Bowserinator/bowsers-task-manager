//! Number formatting in the Windows Task Manager style.

const BYTE_UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];

fn scale(bytes: u64) -> (f64, usize) {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < BYTE_UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    (value, unit)
}

/// `0 B`, `512 B`, `1.5 KB`, `256.3 MB`, `1.2 GB` (binary 1024 steps, Windows labels).
pub fn format_bytes(bytes: u64) -> String {
    let (value, unit) = scale(bytes);
    if unit == 0 {
        format!("{} {}", bytes, BYTE_UNITS[0])
    } else {
        format!("{:.1} {}", value, BYTE_UNITS[unit])
    }
}

/// Allocated bytes with two decimal places above a kilobyte.
pub fn format_bytes_precise(bytes: u64) -> String {
    let (value, unit) = scale(bytes);
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.2} {}", BYTE_UNITS[unit]) }
}

/// `0 B`, `512 B`, `40.94 GiB` (binary 1024 steps, IEC labels).
pub fn format_bytes_iec(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let (value, unit) = scale(bytes);
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Disk-style rate: `0 MB/s`, `1.2 MB/s`, `340.0 KB/s`.
pub fn format_rate_bytes(bytes_per_sec: f64) -> String {
    if !(bytes_per_sec >= 1.0) {
        return "0 MB/s".to_string();
    }
    let mut value = bytes_per_sec;
    let mut unit = 0;
    while value >= 1024.0 && unit < BYTE_UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{:.1} {}/s", value, BYTE_UNITS[unit])
}

/// Network-style rate from bytes/s: `0 Mbps`, `1.2 Mbps`, `1.0 Gbps` (decimal bits, as NICs are sold).
pub fn format_rate_bits(bytes_per_sec: f64) -> String {
    let bits = bytes_per_sec * 8.0;
    if !(bits >= 50_000.0) {
        return "0 Mbps".to_string();
    }
    let mbps = bits / 1_000_000.0;
    if mbps >= 1000.0 {
        format!("{:.1} Gbps", mbps / 1000.0)
    } else {
        format!("{:.1} Mbps", mbps)
    }
}

/// `0%`, `1.2%`, `12.5%`, `100%`. Values below 0.05 print as `0%`.
pub fn format_percent(p: f32) -> String {
    if !(p >= 0.05) {
        "0%".to_string()
    } else if p >= 100.0 {
        format!("{:.0}%", p)
    } else {
        format!("{:.1}%", p)
    }
}

/// Cumulative CPU time `h:mm:ss` (hours unbounded).
pub fn format_cpu_time(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

/// Wall-clock duration like `1d 1h16m`; zero units are left out and minutes are zero padded
/// once hours are shown.
pub fn format_runtime(secs: u64) -> String {
    runtime_parts(secs, false)
}

/// Like `format_runtime`, but with seconds: `1d 1h16m05s`.
pub fn format_runtime_seconds(secs: u64) -> String {
    runtime_parts(secs, true)
}

fn runtime_parts(secs: u64, with_seconds: bool) -> String {
    let (d, h, m, s) = (secs / 86_400, (secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    let mut rest = String::new();
    if h > 0 {
        rest.push_str(&format!("{h}h"));
    }
    if m > 0 {
        rest.push_str(&if secs >= 3600 { format!("{m:02}m") } else { format!("{m}m") });
    }
    if with_seconds && s > 0 {
        rest.push_str(&if secs >= 60 { format!("{s:02}s") } else { format!("{s}s") });
    }
    match (d > 0, rest.is_empty()) {
        (true, true) => format!("{d}d"),
        (true, false) => format!("{d}d {rest}"),
        (false, true) => (if with_seconds { "0s" } else { "0m" }).to_string(),
        (false, false) => rest,
    }
}

/// Uptime `d:hh:mm:ss`.
pub fn format_uptime(secs: u64) -> String {
    format!("{}:{:02}:{:02}:{:02}", secs / 86_400, (secs / 3600) % 24, (secs / 60) % 60, secs % 60)
}

pub fn format_watts(w: f32) -> String {
    if w < 10.0 {
        format!("{:.1} W", w)
    } else {
        format!("{:.0} W", w)
    }
}

pub fn format_celsius(c: f32) -> String {
    format!("{:.0} \u{00B0}C", c)
}

/// `800 MHz`, `3.20 GHz`.
pub fn format_mhz(mhz: f32) -> String {
    if mhz >= 1000.0 {
        format!("{:.2} GHz", mhz / 1000.0)
    } else {
        format!("{:.0} MHz", mhz)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(256 * 1024 * 1024 + 300 * 1024), "256.3 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn precise_bytes() {
        assert_eq!(format_bytes_precise(0), "0 B");
        assert_eq!(format_bytes_precise(1536), "1.50 KB");
        assert_eq!(format_bytes_precise(1024 * 1024), "1.00 MB");
    }

    #[test]
    fn rates() {
        assert_eq!(format_rate_bytes(0.0), "0 MB/s");
        assert_eq!(format_rate_bytes(f64::NAN), "0 MB/s");
        assert_eq!(format_rate_bytes(1.5 * 1024.0 * 1024.0), "1.5 MB/s");
        assert_eq!(format_rate_bits(0.0), "0 Mbps");
        assert_eq!(format_rate_bits(125_000.0), "1.0 Mbps");
        assert_eq!(format_rate_bits(125_000_000.0), "1.0 Gbps");
    }

    #[test]
    fn percent() {
        assert_eq!(format_percent(0.0), "0%");
        assert_eq!(format_percent(0.04), "0%");
        assert_eq!(format_percent(1.234), "1.2%");
        assert_eq!(format_percent(100.0), "100%");
    }

    #[test]
    fn times() {
        assert_eq!(format_cpu_time(0), "0:00:00");
        assert_eq!(format_cpu_time(3725), "1:02:05");
        assert_eq!(format_cpu_time(360_000), "100:00:00");
        assert_eq!(format_uptime(90_061), "1:01:01:01");
    }

    #[test]
    fn misc() {
        assert_eq!(format_watts(4.56), "4.6 W");
        assert_eq!(format_watts(45.6), "46 W");
        assert_eq!(format_celsius(61.4), "61 \u{00B0}C");
        assert_eq!(format_mhz(800.0), "800 MHz");
        assert_eq!(format_mhz(3200.0), "3.20 GHz");
    }
}
