//! Crontab entries: reading crontab text, explaining schedules and formatting entries for copying.
use croner::Cron;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// One scheduled command of a user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronEntry {
    pub user: String,
    /// Five time fields, or an `@` shorthand such as `@reboot`.
    pub schedule: String,
    pub command: String,
}

/// The text of one user's crontab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronFile {
    pub user: String,
    pub text: String,
}

const SHORTHANDS: [&str; 8] = ["@reboot", "@yearly", "@annually", "@monthly", "@weekly", "@daily", "@midnight", "@hourly"];

const BLANKS: [char; 2] = [' ', '\t'];

fn split_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start_matches(BLANKS);
    if s.is_empty() {
        return None;
    }
    let end = s.find(BLANKS).unwrap_or(s.len());
    Some((&s[..end], s[end..].trim_start_matches(BLANKS)))
}

/// The schedule at the start of a crontab line and the text after it. Comments, variable
/// assignments and lines without a valid schedule give `None`.
fn split_schedule(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (first, mut rest) = split_token(line)?;
    if first.starts_with('@') {
        return SHORTHANDS.contains(&first.to_ascii_lowercase().as_str()).then(|| (first.to_string(), rest));
    }
    if first.contains('=') {
        return None;
    }
    let mut fields = vec![first];
    for _ in 0..4 {
        let (field, after) = split_token(rest)?;
        fields.push(field);
        rest = after;
    }
    let schedule = fields.join(" ");
    Cron::from_str(&schedule).ok()?;
    Some((schedule, rest))
}

fn valid_user(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
}

/// Entries of a user's own crontab. Lines that are not entries are skipped.
pub fn parse_user_crontab(user: &str, text: &str) -> Vec<CronEntry> {
    text.lines()
        .filter_map(|line| {
            let (schedule, command) = split_schedule(line)?;
            (!command.is_empty()).then(|| CronEntry { user: user.to_string(), schedule, command: command.to_string() })
        })
        .collect()
}

/// Entries of a system crontab, where every entry names the user it runs as. Lines that are not
/// entries are skipped.
pub fn parse_system_crontab(text: &str) -> Vec<CronEntry> {
    text.lines()
        .filter_map(|line| {
            let (schedule, rest) = split_schedule(line)?;
            let (user, command) = split_token(rest)?;
            (valid_user(user) && !command.is_empty()).then(|| CronEntry { user: user.to_string(), schedule, command: command.to_string() })
        })
        .collect()
}

/// A plain-language reading of a five-field schedule; `None` for `@` shorthands.
pub fn describe(schedule: &str) -> Option<String> {
    if schedule.starts_with('@') {
        return None;
    }
    Cron::from_str(schedule).ok().map(|cron| cron.describe())
}

/// The entries as the lines of one crontab.
pub fn to_crontab(entries: &[CronEntry]) -> String {
    entries.iter().map(|e| format!("{} {}\n", e.schedule, e.command)).collect()
}

/// The entries as a table with the user first and aligned columns.
pub fn to_table(entries: &[CronEntry]) -> String {
    let width = |field: fn(&CronEntry) -> &str| entries.iter().map(|e| field(e).chars().count()).max().unwrap_or(0);
    let (users, schedules) = (width(|e| &e.user), width(|e| &e.schedule));
    entries.iter().map(|e| format!("{:<users$}  {:<schedules$}  {}\n", e.user, e.schedule, e.command)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(user: &str, schedule: &str, command: &str) -> CronEntry {
        CronEntry { user: user.into(), schedule: schedule.into(), command: command.into() }
    }

    #[test]
    fn reads_user_crontab_lines() {
        let text = "# m h dom mon dow command\n\nMAILTO=\"me@example.com\"\nPATH=/usr/bin:/bin\n\
            0 9 * * MON-FRI  /usr/bin/backup --fast\n@reboot\t/opt/start.sh  \n*/5 * * * * echo 'a  b' > /tmp/x\n";
        assert_eq!(
            parse_user_crontab("alice", text),
            vec![
                entry("alice", "0 9 * * MON-FRI", "/usr/bin/backup --fast"),
                entry("alice", "@reboot", "/opt/start.sh"),
                entry("alice", "*/5 * * * *", "echo 'a  b' > /tmp/x"),
            ]
        );
    }

    #[test]
    fn skips_invalid_lines() {
        let text = "this is not a cron line at all\n* * * *\n61 * * * * cmd\n* * * * *\n@sometimes cmd\n@daily\n\
            SHELL = /bin/sh\n0 0 * * * \n\x00\x01 garbage\n";
        assert!(parse_user_crontab("bob", text).is_empty());
        assert!(parse_system_crontab(text).is_empty());
    }

    #[test]
    fn reads_system_crontab_lines() {
        let text = "SHELL=/bin/sh\n17 *\t* * *\troot    cd / && run-parts /etc/cron.hourly\n@daily www-data /usr/bin/job\n\
            @daily\n0 0 * * * bad/user cmd\n0 0 * * * root\n";
        assert_eq!(
            parse_system_crontab(text),
            vec![entry("root", "17 * * * *", "cd / && run-parts /etc/cron.hourly"), entry("www-data", "@daily", "/usr/bin/job")]
        );
    }

    #[test]
    fn describes_only_five_field_schedules() {
        assert!(describe("0 9 * * MON-FRI").is_some_and(|d| !d.is_empty()));
        assert_eq!(describe("@reboot"), None);
        assert_eq!(describe("not a schedule"), None);
    }

    #[test]
    fn formats_for_copying() {
        let entries = [entry("alice", "0 9 * * *", "backup"), entry("bob", "@reboot", "start --now")];
        assert_eq!(to_crontab(&entries), "0 9 * * * backup\n@reboot start --now\n");
        assert_eq!(to_table(&entries), "alice  0 9 * * *  backup\nbob    @reboot    start --now\n");
        assert_eq!(to_table(&[]), "");
    }
}
