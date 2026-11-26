//! Ports in use, read from the kernel's socket tables.
use crate::fs::Fs;
use crate::helper::PrivilegedReader;
use crate::procnet::socket_owners;
use btm_core::providers::{PortEntry, PortProtocol};
use btm_core::traits::PortProvider;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

const TABLES: [(&str, PortProtocol, bool); 4] = [
    ("net/tcp", PortProtocol::Tcp, false),
    ("net/tcp6", PortProtocol::Tcp, true),
    ("net/udp", PortProtocol::Udp, false),
    ("net/udp6", PortProtocol::Udp, true),
];

/// Socket state of a TCP socket that is waiting for connections.
const TCP_LISTEN: &str = "0A";

pub struct LinuxPorts {
    fs: Fs,
    privileged: Option<Arc<dyn PrivilegedReader>>,
}

impl LinuxPorts {
    pub fn new(fs: Fs) -> Self {
        LinuxPorts { fs, privileged: None }
    }

    /// Also lists the ports of processes this account cannot inspect, once an administrator session exists.
    pub fn with_privileged(mut self, reader: Option<Arc<dyn PrivilegedReader>>) -> Self {
        self.privileged = reader;
        self
    }
}

fn parse_address(hex: &str, v6: bool) -> Option<String> {
    let word = |s: &str| u32::from_str_radix(s, 16).ok().map(u32::to_ne_bytes);
    if v6 {
        let mut bytes = [0u8; 16];
        for (i, chunk) in bytes.chunks_mut(4).enumerate() {
            chunk.copy_from_slice(&word(hex.get(i * 8..i * 8 + 8)?)?);
        }
        Some(Ipv6Addr::from(bytes).to_string())
    } else {
        Some(Ipv4Addr::from(word(hex)?).to_string())
    }
}

/// `(address, port, inode)` of every socket in one table that holds a port open.
pub fn parse_table(text: &str, protocol: PortProtocol, v6: bool) -> Vec<(String, u16, u64)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_ascii_whitespace().collect();
            let (local, state, inode) = (fields.get(1)?, fields.get(3)?, fields.get(9)?);
            if protocol == PortProtocol::Tcp && *state != TCP_LISTEN {
                return None;
            }
            let (address, port) = local.split_once(':')?;
            Some((parse_address(address, v6)?, u16::from_str_radix(port, 16).ok()?, inode.parse().ok()?))
        })
        .collect()
}

impl PortProvider for LinuxPorts {
    fn list(&self) -> Vec<PortEntry> {
        let mut owners = socket_owners(&self.fs);
        let extra = self.privileged.as_ref().filter(|r| r.elevated()).and_then(|r| r.socket_owners());
        for (inode, pids) in extra.into_iter().flatten() {
            let known = owners.entry(inode).or_default();
            for pid in pids {
                if !known.contains(&pid) {
                    known.push(pid);
                }
            }
        }
        let mut out = Vec::new();
        for (table, protocol, v6) in TABLES {
            let Ok(text) = self.fs.read_proc(table) else { continue };
            for (address, port, inode) in parse_table(&text, protocol, v6) {
                for pid in owners.get(&inode).into_iter().flatten() {
                    out.push(PortEntry { protocol, address: address.clone(), port, pid: *pid });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_listening_tcp_and_all_udp_sockets() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
            0: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0\n\
            1: 0100007F:C350 0100007F:0050 01 00000000:00000000 00:00000000 00000000  1000        0 556 1 0\n";
        let found = parse_table(tcp, PortProtocol::Tcp, false);
        assert_eq!(found, [("0.0.0.0".to_string(), 8000, 555)]);
        let udp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
            0: 00000000000000000000000000000000:0035 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000  0        0 777 2 0\n";
        assert_eq!(parse_table(udp, PortProtocol::Udp, true), [("::".to_string(), 53, 777)]);
    }
}
