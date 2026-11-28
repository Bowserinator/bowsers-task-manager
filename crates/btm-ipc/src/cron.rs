//! Reading crontab files, including those only the administrator may see.
use btm_core::cron::CronFile;
use std::io::Read;
use std::path::Path;

const SPOOL_DIRS: [&str; 2] = ["/var/spool/cron/crontabs", "/var/spool/cron"];
const MAX_FILE: u64 = 256 * 1024;
const MAX_FILES: usize = 512;
/// Keeps an answer well inside [`crate::MAX_FRAME`].
const MAX_TOTAL: usize = 4 * 1024 * 1024;

/// The text of a file, cut at a size limit. Unreadable files give `None`.
pub fn read_text(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_FILE).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The crontab of every user, named after the user. Needs the rights to read the spool.
pub fn read_spool() -> Vec<CronFile> {
    let mut files: Vec<CronFile> = Vec::new();
    let mut total = 0;
    for dir in SPOOL_DIRS {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let Ok(user) = entry.file_name().into_string() else { continue };
            let plain = entry.file_type().is_ok_and(|t| t.is_file());
            if !plain || user.starts_with('.') || files.iter().any(|f| f.user == user) {
                continue;
            }
            if files.len() >= MAX_FILES || total >= MAX_TOTAL {
                break;
            }
            if let Some(text) = read_text(&entry.path()) {
                total += text.len();
                files.push(CronFile { user, text });
            }
        }
    }
    files.sort_by(|a, b| a.user.cmp(&b.user));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_text_up_to_the_limit() {
        let dir = std::env::temp_dir().join(format!("btm-cron-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big");
        std::fs::write(&path, vec![b'a'; MAX_FILE as usize + 10]).unwrap();
        assert_eq!(read_text(&path).unwrap().len(), MAX_FILE as usize);
        assert_eq!(read_text(&dir.join("missing")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
