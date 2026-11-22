//! Audit trail of every action the helper performs.
use std::os::unix::net::UnixDatagram;
use std::sync::Mutex;

pub trait Audit: Send + Sync {
    fn record(&self, uid: u32, message: &str);
}

/// Writes to the systemd journal, or to standard error where there is no journal.
pub struct Journal;

const JOURNAL_SOCKET: &str = "/run/systemd/journal/socket";

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

impl Audit for Journal {
    fn record(&self, uid: u32, message: &str) {
        let message = clean(message);
        let payload = format!(
            "MESSAGE=btm-helper: {message}\nPRIORITY=6\nSYSLOG_IDENTIFIER=btm-helper\nBTM_REQUEST_UID={uid}\n"
        );
        let sent = UnixDatagram::unbound()
            .and_then(|s| s.send_to(payload.as_bytes(), JOURNAL_SOCKET))
            .is_ok();
        if !sent {
            eprintln!("btm-helper: uid {uid}: {message}");
        }
    }
}

/// Keeps records in memory.
#[derive(Default)]
pub struct MemoryAudit(pub Mutex<Vec<(u32, String)>>);

impl Audit for MemoryAudit {
    fn record(&self, uid: u32, message: &str) {
        if let Ok(mut v) = self.0.lock() {
            v.push((uid, clean(message)));
        }
    }
}
