//! User names and full account names by user id.
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
struct UserEntry {
    name: String,
    full_name: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct UserDb {
    users: HashMap<u32, UserEntry>,
}

impl UserDb {
    /// Parses `passwd`-style text. Malformed lines are skipped and the first entry for an id wins.
    pub fn parse(text: &str) -> Self {
        let mut users = HashMap::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() < 5 || f[0].is_empty() || f[0].starts_with('#') {
                continue;
            }
            let Ok(uid) = f[2].parse::<u32>() else { continue };
            let full_name = f[4].split(',').next().map(str::trim).filter(|s| !s.is_empty());
            users.entry(uid).or_insert_with(|| UserEntry {
                name: f[0].to_string(),
                full_name: full_name.map(str::to_string),
            });
        }
        UserDb { users }
    }

    /// Reads a `passwd` file. An unreadable file gives an empty database.
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => UserDb::parse(&text),
            Err(e) => {
                tracing::warn!("cannot read {}: {e}", path.display());
                UserDb::default()
            }
        }
    }

    /// The account name, or the full name when asked for and known. Unknown ids show as numbers.
    pub fn display(&self, uid: u32, full_name: bool) -> String {
        match self.users.get(&uid) {
            Some(u) if full_name => u.full_name.clone().unwrap_or_else(|| u.name.clone()),
            Some(u) => u.name.clone(),
            None => uid.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        alice:x:1000:1000:Alice Doe,Room 1,,:/home/alice:/bin/zsh\n\
        daemon:x:1:1::/usr/sbin:/usr/sbin/nologin\n\
        # comment\nbroken line\nalias:x:1000:1000:Other:/home/x:/bin/sh\n";

    #[test]
    fn names() {
        let db = UserDb::parse(PASSWD);
        assert_eq!(db.display(0, false), "root");
        assert_eq!(db.display(1000, false), "alice");
        assert_eq!(db.display(1000, true), "Alice Doe");
        assert_eq!(db.display(1, true), "daemon");
        assert_eq!(db.display(4242, true), "4242");
    }

    #[test]
    fn missing_file_is_empty() {
        let db = UserDb::load(Path::new("/nonexistent/passwd"));
        assert_eq!(db.display(0, false), "0");
    }
}
