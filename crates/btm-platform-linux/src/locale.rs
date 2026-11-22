//! Number formatting that follows the machine's locale.
use std::sync::OnceLock;

/// The digit group separator for a locale name such as `de_DE.UTF-8`; empty when the locale has none.
fn separator_for(locale: &str) -> &'static str {
    let name = locale.split(['.', '@']).next().unwrap_or("");
    let (lang, region) = name.split_once('_').unwrap_or((name, ""));
    match (lang, region) {
        ("" | "C" | "POSIX", _) => "",
        ("de", "CH" | "LI") => "\u{2019}",
        ("es", "MX" | "US" | "GT" | "PR" | "DO" | "HN" | "NI" | "PA" | "SV") => ",",
        ("fr", _) => "\u{202F}",
        ("ru" | "uk" | "bg" | "pl" | "cs" | "sk" | "sv" | "fi" | "nb" | "nn" | "no" | "hu" | "lt" | "lv" | "et", _) => "\u{00A0}",
        ("de" | "es" | "it" | "nl" | "pt" | "id" | "tr" | "da" | "el" | "ro" | "hr" | "sl" | "sr" | "vi" | "is", _) => ".",
        _ => ",",
    }
}

/// The locale in effect, using the usual precedence of the environment variables.
fn current_locale() -> String {
    ["LC_ALL", "LC_NUMERIC", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_default()
}

fn separator() -> &'static str {
    static SEPARATOR: OnceLock<&'static str> = OnceLock::new();
    SEPARATOR.get_or_init(|| separator_for(&current_locale()))
}

fn group(digits: &str, sep: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * sep.len());
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push_str(sep);
        }
        out.push(c);
    }
    out
}

/// A whole number with the locale's digit grouping.
pub fn count(n: u64) -> String {
    group(&n.to_string(), separator())
}

/// `text` with digit grouping when it is a whole number; anything else is returned unchanged.
pub fn count_text(text: &str) -> String {
    text.trim().parse::<u64>().map(count).unwrap_or_else(|_| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_follow_the_locale() {
        assert_eq!(separator_for("en_US.UTF-8"), ",");
        assert_eq!(separator_for("de_DE.UTF-8"), ".");
        assert_eq!(separator_for("de_CH"), "\u{2019}");
        assert_eq!(separator_for("fr_FR@euro"), "\u{202F}");
        assert_eq!(separator_for("C"), "");
        assert_eq!(separator_for(""), "");
    }

    #[test]
    fn groups_in_threes() {
        assert_eq!(group("0", ","), "0");
        assert_eq!(group("999", ","), "999");
        assert_eq!(group("1000", ","), "1,000");
        assert_eq!(group("1234567", "."), "1.234.567");
        assert_eq!(group("1234567", ""), "1234567");
    }
}
