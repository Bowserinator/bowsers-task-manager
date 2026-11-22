//! Small helpers shared by the view-models.
use btm_core::settings::SearchEngine;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use std::ffi::CStr;
use std::sync::OnceLock;

/// Match a lowercase search query without allocating for ASCII text.
pub(crate) fn contains_folded(text: &str, query: &str) -> bool {
    if query.is_empty() {
        true
    } else if query.is_ascii() && text.is_ascii() {
        text.as_bytes().windows(query.len()).any(|word| word.eq_ignore_ascii_case(query.as_bytes()))
    } else {
        text.to_lowercase().contains(query)
    }
}

pub(crate) fn process_name(row: &btm_core::process::ProcessRow) -> String {
    if row.name.is_empty() { format!("[{}]", row.key.pid) } else { row.name.clone() }
}

#[cfg(test)]
#[test]
fn folded_search_matches_ascii_and_unicode() {
    assert!(contains_folded("Some COMMAND", "command"));
    assert!(contains_folded("Äpfel", "äpfel"));
    assert!(contains_folded("İstanbul", "i"));
    assert!(contains_folded("", ""));
    assert!(!contains_folded("Daemon", "root"));
}

/// Number of distinct colours used by letter icons.
pub const ICON_TINTS: u32 = 6;

/// Upper-case first letter of `name`, or "?" when it is empty.
pub fn icon_letter(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into())
}

/// How the locale writes the time of day.
struct ClockStyle {
    twelve_hour: bool,
    am: String,
    pm: String,
}

fn clock_style() -> &'static ClockStyle {
    static STYLE: OnceLock<ClockStyle> = OnceLock::new();
    STYLE.get_or_init(|| {
        let text = |item: libc::nl_item| {
            // SAFETY: `nl_langinfo` returns a valid NUL-terminated string that is copied before any other call.
            unsafe { CStr::from_ptr(libc::nl_langinfo(item)) }.to_string_lossy().into_owned()
        };
        // SAFETY: the empty name selects the locale from the environment; only the time category is changed.
        unsafe { libc::setlocale(libc::LC_TIME, c"".as_ptr()) };
        let format = text(libc::T_FMT);
        let twelve_hour = ["%r", "%I", "%l", "%p", "%P"].iter().any(|s| format.contains(s));
        let or = |s: String, fallback: &str| if s.is_empty() { fallback.to_string() } else { s };
        ClockStyle { twelve_hour, am: or(text(libc::AM_STR), "AM"), pm: or(text(libc::PM_STR), "PM") }
    })
}

/// A Unix time in the local time zone as `YYYYMMDD HH:MM:SS`, on a 12-hour clock with AM or PM when the locale uses one.
pub fn format_local_datetime(epoch_secs: u64) -> String {
    let t = epoch_secs as libc::time_t;
    // SAFETY: `tm` is plain data that `localtime_r` fills in, and both pointers are valid for the call.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        tm
    };
    let date = format!("{:04}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday);
    let style = clock_style();
    if style.twelve_hour {
        let hour = if tm.tm_hour % 12 == 0 { 12 } else { tm.tm_hour % 12 };
        let suffix = if tm.tm_hour < 12 { &style.am } else { &style.pm };
        format!("{date} {hour:02}:{:02}:{:02} {suffix}", tm.tm_min, tm.tm_sec)
    } else {
        format!("{date} {:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

/// Stable colour index for a name.
pub fn name_tint(name: &str) -> i32 {
    (name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b))) % ICON_TINTS) as i32
}

/// Results page of `engine` for `query`.
pub fn search_url(engine: SearchEngine, query: &str) -> String {
    format!("{}{}", engine.query_prefix(), utf8_percent_encode(query, NON_ALPHANUMERIC))
}
