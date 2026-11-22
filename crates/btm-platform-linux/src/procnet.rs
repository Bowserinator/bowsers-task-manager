//! Per-process network throughput from the byte counters the kernel keeps for each TCP socket.
use crate::delta::Interval;
use crate::fs::Fs;
use std::collections::HashMap;
use std::time::Instant;

/// How many calls pass before the sockets held by each process are searched for again.
const RESCAN_EVERY: u32 = 5;

/// Bytes sent and received so far, by socket inode, from the output of `ss -tien`.
pub fn parse_socket_counters(text: &str) -> HashMap<u64, (u64, u64)> {
    let mut out = HashMap::new();
    let mut inode = None;
    for line in text.lines() {
        if line.starts_with(char::is_whitespace) {
            let Some(ino) = inode else { continue };
            let field = |name: &str| line.split_ascii_whitespace().find_map(|t| t.strip_prefix(name)?.parse::<u64>().ok());
            if let (Some(sent), Some(received)) = (field("bytes_acked:"), field("bytes_received:")) {
                out.insert(ino, (sent, received));
            }
        } else {
            inode = line.split_ascii_whitespace().find_map(|t| t.strip_prefix("ino:")?.parse::<u64>().ok());
        }
    }
    out
}

/// Processes holding each socket, by socket inode. Processes that cannot be inspected are left out.
pub fn socket_owners(fs: &Fs) -> HashMap<u64, Vec<u32>> {
    let mut owners: HashMap<u64, Vec<u32>> = HashMap::new();
    for pid in fs.list_pids().unwrap_or_default() {
        for fd in fs.list_proc(&format!("{pid}/fd")).unwrap_or_default() {
            let Ok(target) = fs.read_proc_link(&format!("{pid}/fd/{fd}")) else { continue };
            let target = target.to_string_lossy();
            let inode = target.strip_prefix("socket:[").and_then(|t| t.strip_suffix(']')).and_then(|t| t.parse::<u64>().ok());
            if let Some(inode) = inode {
                let pids = owners.entry(inode).or_default();
                if !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
    }
    owners
}

/// Runs `ss` for the counters of every TCP socket.
fn run_ss() -> Option<String> {
    let out = std::process::Command::new("ss").args(["-t", "-i", "-e", "-n", "-H"]).env("LC_ALL", "C").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub struct NetTracker {
    fs: Fs,
    prev: HashMap<u64, (u64, u64)>,
    interval: Interval,
    owners: HashMap<u64, Vec<u32>>,
    calls: u32,
}

impl NetTracker {
    pub fn new(fs: Fs) -> Self {
        NetTracker { fs, prev: HashMap::new(), interval: Interval::default(), owners: HashMap::new(), calls: 0 }
    }

    /// Bytes per second (both directions) by process since the previous call. The first call only
    /// sets the baseline. Processes whose sockets cannot be seen are left out.
    pub fn tick(&mut self, now: Instant) -> HashMap<u32, f64> {
        if self.calls % RESCAN_EVERY == 0 {
            self.owners = socket_owners(&self.fs);
        }
        self.calls = self.calls.wrapping_add(1);
        let counters = run_ss().map(|t| parse_socket_counters(&t)).unwrap_or_default();
        let mut rates = HashMap::new();
        if let Some(secs) = self.interval.advance(now) {
            for (inode, (sent, received)) in &counters {
                let Some((before_sent, before_received)) = self.prev.get(inode) else { continue };
                let bytes = sent.saturating_sub(*before_sent) + received.saturating_sub(*before_received);
                for pid in self.owners.get(inode).into_iter().flatten() {
                    *rates.entry(*pid).or_insert(0.0) += bytes as f64 / secs;
                }
            }
        }
        self.prev = counters;
        rates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_counters_per_socket() {
        let text = "ESTAB 0 0 10.0.0.2:44322 1.2.3.4:443 uid:1000 ino:555 sk:1 cgroup:/ <->\n\t cubic wscale:7,7 bytes_sent:10 bytes_acked:11 bytes_received:22 segs_out:3\nLISTEN 0 4096 0.0.0.0:22 0.0.0.0:* ino:7 sk:2\n\t cubic\n";
        let c = parse_socket_counters(text);
        assert_eq!(c.len(), 1);
        assert_eq!(c[&555], (11, 22));
    }
}
