//! Parsers for the text formats used by `/proc` and `/sys`.
use crate::error::{CollectError, CollectResult};

/// Upper bound on cpu ids accepted from a cpu list, to reject corrupt ranges.
const MAX_CPU_ID: u32 = 16_383;

/// Parses an unsigned decimal number made only of ASCII digits.
pub fn parse_u64(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 20 {
        return None;
    }
    let mut n: u64 = 0;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
    }
    Some(n)
}

/// The last component of a slash-separated path.
pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The leading fields of a `/proc/<pid>/stat` line, with the process name intact even when it
/// contains spaces or parentheses.
#[derive(Debug, PartialEq, Eq)]
pub struct StatLine<'a> {
    pub pid: u32,
    pub comm: &'a str,
    /// Everything after the name, starting at the state field.
    pub rest: &'a str,
}

impl<'a> StatLine<'a> {
    pub fn parse(line: &'a str) -> Option<Self> {
        let open = line.find('(')?;
        let close = line.rfind(')')?;
        if close < open {
            return None;
        }
        let pid = parse_u64(line[..open].trim())?;
        Some(StatLine {
            pid: u32::try_from(pid).ok()?,
            comm: &line[open + 1..close],
            rest: line[close + 1..].trim_start(),
        })
    }

    /// Whitespace-separated fields of `rest`.
    pub fn fields(&self) -> std::str::SplitAsciiWhitespace<'a> {
        self.rest.split_ascii_whitespace()
    }
}

/// Splits `Key<sep> value` lines at the first separator, trimming both sides. Lines without the
/// separator are skipped.
pub fn key_values(text: &str, sep: char) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(move |line| {
        let (k, v) = line.split_once(sep)?;
        Some((k.trim(), v.trim()))
    })
}

/// The value of one key from `Key: value` text.
pub fn find_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    key_values(text, ':').find(|(k, _)| *k == key).map(|(_, v)| v)
}

/// A size such as `1234 kB` as bytes. A bare number is taken as bytes.
pub fn parse_size_bytes(value: &str) -> Option<u64> {
    let mut parts = value.split_ascii_whitespace();
    let n = parse_u64(parts.next()?)?;
    let mult: u64 = match parts.next() {
        None | Some("B") => 1,
        Some("kB") | Some("KB") | Some("KiB") => 1024,
        Some("mB") | Some("MB") | Some("MiB") => 1024 * 1024,
        Some("gB") | Some("GB") | Some("GiB") => 1024 * 1024 * 1024,
        Some(_) => return None,
    };
    n.checked_mul(mult)
}

/// A kernel cpu list such as `0-3,8-11` as sorted, de-duplicated cpu ids. An empty list is valid.
pub fn parse_cpu_list(s: &str) -> CollectResult<Vec<u32>> {
    let bad = |detail: &str| CollectError::parse("cpu list", format!("{detail}: {s:?}"));
    let mut out = Vec::new();
    for part in s.trim().split(',').filter(|p| !p.trim().is_empty()) {
        let part = part.trim();
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (a, b),
            None => (part, part),
        };
        let lo = parse_u64(lo).ok_or_else(|| bad("bad number"))?;
        let hi = parse_u64(hi).ok_or_else(|| bad("bad number"))?;
        if lo > hi {
            return Err(bad("reversed range"));
        }
        if hi > u64::from(MAX_CPU_ID) {
            return Err(bad("cpu id too large"));
        }
        out.extend((lo as u32)..=(hi as u32));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Cpu ids as a compact list, the inverse of `parse_cpu_list`.
pub fn format_cpu_list(cpus: &[u32]) -> String {
    let mut ids = cpus.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < ids.len() {
        let start = ids[i];
        let mut end = start;
        while i + 1 < ids.len() && ids[i + 1] == end + 1 {
            i += 1;
            end = ids[i];
        }
        parts.push(if start == end { start.to_string() } else { format!("{start}-{end}") });
        i += 1;
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(parse_u64("0"), Some(0));
        assert_eq!(parse_u64("18446744073709551615"), Some(u64::MAX));
        assert_eq!(parse_u64("18446744073709551616"), None);
        assert_eq!(parse_u64(""), None);
        assert_eq!(parse_u64("-1"), None);
        assert_eq!(parse_u64("12a"), None);
    }

    #[test]
    fn basenames() {
        assert_eq!(basename("/usr/bin/firefox"), "firefox");
        assert_eq!(basename("firefox"), "firefox");
        assert_eq!(basename("/usr/bin/"), "");
    }

    #[test]
    fn stat_line_with_awkward_name() {
        let l = "4242 (my (weird) app) S 1 4242 4242 0 -1 4194560";
        let s = StatLine::parse(l).unwrap();
        assert_eq!((s.pid, s.comm), (4242, "my (weird) app"));
        assert_eq!(s.fields().next(), Some("S"));
        assert_eq!(s.fields().count(), 7);
        assert!(StatLine::parse("garbage").is_none());
        assert!(StatLine::parse("x (a) S").is_none());
        assert!(StatLine::parse(") (").is_none());
    }

    #[test]
    fn key_value_files() {
        let text = "MemTotal: 16384 kB\nMemFree:  100 kB\nno separator\nHugePages_Total: 0\n";
        assert_eq!(key_values(text, ':').count(), 3);
        assert_eq!(find_value(text, "MemFree"), Some("100 kB"));
        assert_eq!(find_value(text, "Nope"), None);
        let tabbed = "Name\tbash\nUid\t1000\t1000";
        assert_eq!(key_values(tabbed, '\t').nth(1), Some(("Uid", "1000\t1000")));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size_bytes("16384 kB"), Some(16384 * 1024));
        assert_eq!(parse_size_bytes("7"), Some(7));
        assert_eq!(parse_size_bytes("2 MB"), Some(2 * 1024 * 1024));
        assert_eq!(parse_size_bytes("5 parsecs"), None);
        assert_eq!(parse_size_bytes(""), None);
    }

    #[test]
    fn cpu_lists() {
        assert_eq!(parse_cpu_list("0-3,8-11\n").unwrap(), vec![0, 1, 2, 3, 8, 9, 10, 11]);
        assert_eq!(parse_cpu_list("5").unwrap(), vec![5]);
        assert_eq!(parse_cpu_list("3,1,2,2").unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_cpu_list("").unwrap(), Vec::<u32>::new());
        assert_eq!(parse_cpu_list(" 0-1 , 4 ").unwrap(), vec![0, 1, 4]);
        for bad in ["3-1", "a", "0-", "-2", "0-4294967295", "1,,x"] {
            assert!(parse_cpu_list(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cpu_list_round_trip() {
        assert_eq!(format_cpu_list(&[0, 1, 2, 3, 8, 9, 10, 11]), "0-3,8-11");
        assert_eq!(format_cpu_list(&[4, 0, 2, 2]), "0,2,4");
        assert_eq!(format_cpu_list(&[]), "");
        let cpus = parse_cpu_list("0-5,7,16-23").unwrap();
        assert_eq!(parse_cpu_list(&format_cpu_list(&cpus)).unwrap(), cpus);
    }
}
