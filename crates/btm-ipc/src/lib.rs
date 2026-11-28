//! GUI <-> helper protocol: typed requests, length-prefixed frames and argument validation.
//!
//! the helper executes a closed allow-list of typed operations; there is
//! no generic "run this" request.
use btm_core::cron::CronFile;
use btm_core::journal::{JournalBatch, JournalFilter};

pub mod cron;
#[cfg(feature = "systemd-journal")]
pub mod journal;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

#[cfg(target_os = "linux")]
pub mod unix;

pub const PROTOCOL_VERSION: u32 = 5;

pub fn runtime_dir(uid: u32) -> std::path::PathBuf {
    runtime_dir_from(uid, std::env::var_os("XDG_RUNTIME_DIR"))
}

fn runtime_dir_from(uid: u32, xdg: Option<std::ffi::OsString>) -> std::path::PathBuf {
    xdg.map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| default_runtime_dir(uid))
}

pub fn default_runtime_dir(uid: u32) -> std::path::PathBuf {
    format!("/run/user/{uid}").into()
}

pub fn helper_socket_name(gui_pid: u32) -> String {
    format!("helper-{gui_pid}.sock")
}

#[cfg(test)]
#[test]
fn runtime_dir_requires_an_absolute_override() {
    use std::path::Path;
    assert_eq!(runtime_dir_from(42, Some("/tmp/session".into())), Path::new("/tmp/session"));
    assert_eq!(runtime_dir_from(42, Some("relative".into())), Path::new("/run/user/42"));
}
/// Largest frame either side accepts.
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_TARGETS: usize = 4096;
pub const MAX_UNIT_LEN: usize = 256;

/// Guard against PID reuse: every action carries both values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub pid: u32,
    pub starttime: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub version: u32,
    pub uid: u32,
    pub gui_pid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceBackendId { Systemd, OpenRc, Runit, SysV }

pub const RUNIT_ACTIVE_DIRS: [&str; 2] = ["/var/service", "/etc/service"];
pub const RUNIT_DEFINITION_DIRS: [&str; 2] = ["/etc/sv", "/etc/runit/sv"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceVerb {
    Start,
    Stop,
    Restart,
    Reload,
    Enable,
    Disable,
    Mask,
    Unmask,
}

impl ServiceVerb {
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceVerb::Start => "start",
            ServiceVerb::Stop => "stop",
            ServiceVerb::Restart => "restart",
            ServiceVerb::Reload => "reload",
            ServiceVerb::Enable => "enable",
            ServiceVerb::Disable => "disable",
            ServiceVerb::Mask => "mask",
            ServiceVerb::Unmask => "unmask",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    Signal { target: Target, sig: i32 },
    SignalTree { root: Target, sig: i32 },
    SetNice { target: Target, nice: i32 },
    SetIoPrio { target: Target, class: u8, level: u8 },
    SetAffinity { target: Target, cpus: Vec<u32> },
    ServiceOp { backend: ServiceBackendId, unit: String, verb: ServiceVerb },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcFile {
    Io,
    Environ,
    SmapsRollup,
}

impl ProcFile {
    pub fn file_name(self) -> &'static str {
        match self {
            ProcFile::Io => "io",
            ProcFile::Environ => "environ",
            ProcFile::SmapsRollup => "smaps_rollup",
        }
    }
}

/// Root-only data the helper reads on the GUI's behalf.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Query {
    /// One file of each process, as text. Processes that exited or were replaced are left out.
    ProcFiles { targets: Vec<Target>, file: ProcFile },
    /// Open descriptors of one process as `(fd, link target)`.
    ProcFds { target: Target },
    /// A processor energy counter, relative to `/sys`, such as `class/powercap/intel-rapl:0/energy_uj`.
    EnergyCounter { path: String },
    /// The raw SMBIOS structure table.
    Dmi,
    Journal(JournalFilter),
    /// The crontab of every user.
    Crontabs,
    /// Processes holding each socket, by socket inode.
    SocketOwners,
    /// The `fdinfo` text of every open descriptor of one process, as `(fd, text)`.
    ProcFdInfo { target: Target },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    BadRequest,
    PidReused,
    NoSuchProcess,
    OutOfRange,
    Os,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    Hello(Hello),
    Do(Op),
    Read(Query),
    Ping,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Welcome { version: u32 },
    Done,
    /// One result per process of a tree signal: `None` is success, otherwise the errno.
    Tree(Vec<(u32, Option<i32>)>),
    Failed { code: ErrorCode, errno: Option<i32>, message: String },
    Pong,
    Files(Vec<(Target, String)>),
    Fds(Vec<(u32, String)>),
    Number(u64),
    Dmi(Vec<u8>),
    Journal(JournalBatch),
    Crontabs(Vec<CronFile>),
    Owners(Vec<(u64, Vec<u32>)>),
}

/// Characters a unit name may contain.
pub fn valid_unit_name(unit: &str) -> bool {
    const SUFFIXES: [&str; 6] = [".service", ".socket", ".target", ".timer", ".mount", ".path"];
    !unit.is_empty()
        && unit.len() <= MAX_UNIT_LEN
        && !unit.starts_with('-')
        && SUFFIXES.iter().any(|s| unit.ends_with(s))
        && unit.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:@\\".contains(&b))
}

pub fn valid_service_name(backend: ServiceBackendId, unit: &str) -> bool {
    !unit.starts_with(['-', '.']) && !unit.contains("..") && match backend {
        ServiceBackendId::Systemd => valid_unit_name(unit),
        _ => !unit.is_empty() && unit.len() <= MAX_UNIT_LEN && unit.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b)),
    }
}

/// A powercap energy counter such as `class/powercap/intel-rapl:0:1/energy_uj`.
pub fn valid_energy_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("class/powercap/") else { return false };
    let Some(domain) = rest.strip_suffix("/energy_uj") else { return false };
    let Some(ids) = domain.strip_prefix("intel-rapl:") else { return false };
    let mut parts = 0;
    for part in ids.split(':') {
        parts += 1;
        if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    parts <= 3
}

fn valid_target(t: &Target) -> bool {
    t.pid > 1
}

impl Op {
    /// Argument validation done before any syscall
    pub fn validate(&self) -> Result<(), ErrorCode> {
        let ok = match self {
            Op::Signal { target, sig } | Op::SignalTree { root: target, sig } => {
                valid_target(target) && (1..=64).contains(sig)
            }
            Op::SetNice { target, nice } => valid_target(target) && (-20..=19).contains(nice),
            Op::SetIoPrio { target, class, level } => {
                valid_target(target) && *class <= 3 && *level <= 7
            }
            Op::SetAffinity { target, cpus } => {
                valid_target(target)
                    && !cpus.is_empty()
                    && cpus.len() <= 4096
                    && cpus.iter().all(|c| *c < 8192)
            }
            Op::ServiceOp { backend, unit, .. } => valid_service_name(*backend, unit),
        };
        if ok {
            Ok(())
        } else {
            Err(ErrorCode::OutOfRange)
        }
    }
}

impl Query {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        let ok = match self {
            Query::ProcFiles { targets, .. } => {
                !targets.is_empty() && targets.len() <= MAX_TARGETS && targets.iter().all(valid_target)
            }
            Query::ProcFds { target } | Query::ProcFdInfo { target } => valid_target(target),
            Query::SocketOwners => true,
            Query::EnergyCounter { path } => valid_energy_path(path),
            Query::Dmi | Query::Crontabs => true,
            Query::Journal(filter) => filter.is_valid(),
        };
        if ok {
            Ok(())
        } else {
            Err(ErrorCode::OutOfRange)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The peer closed the connection between frames.
    #[error("connection closed")]
    Closed,
    #[error("{0}")]
    Io(io::Error),
    #[error("frame of {0} bytes is too large")]
    TooLarge(usize),
    #[error("malformed frame: {0}")]
    Malformed(String),
}

/// Writes one frame: a 4-byte little-endian length, then the encoded message.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> Result<(), FrameError> {
    let body = serde_json::to_vec(msg).map_err(|e| FrameError::Malformed(e.to_string()))?;
    if body.len() > MAX_FRAME {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    w.write_all(&out).and_then(|_| w.flush()).map_err(FrameError::Io)
}

/// Reads one frame. The length is checked before any buffer is allocated.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<T, FrameError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(FrameError::Closed),
        Err(e) => return Err(FrameError::Io(e)),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(FrameError::Io)?;
    decode(&body)
}

pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    serde_json::from_slice(body).map_err(|e| FrameError::Malformed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: Target = Target { pid: 100, starttime: 2 };

    #[test]
    fn validation_bounds() {
        assert!(Op::Signal { target: T, sig: 9 }.validate().is_ok());
        assert_eq!(Op::Signal { target: T, sig: 0 }.validate(), Err(ErrorCode::OutOfRange));
        assert_eq!(Op::Signal { target: T, sig: 65 }.validate(), Err(ErrorCode::OutOfRange));
        let init = Target { pid: 1, starttime: 1 };
        assert!(Op::Signal { target: init, sig: 9 }.validate().is_err());
        assert!(Op::SetNice { target: T, nice: -20 }.validate().is_ok());
        assert!(Op::SetNice { target: T, nice: 20 }.validate().is_err());
        assert!(Op::SetAffinity { target: T, cpus: vec![] }.validate().is_err());
        assert!(Op::SetAffinity { target: T, cpus: vec![9000] }.validate().is_err());
        assert!(Op::SetIoPrio { target: T, class: 4, level: 0 }.validate().is_err());
    }

    #[test]
    fn journal_query_validates_level_and_range() {
        assert!(Query::Journal(JournalFilter::default()).validate().is_ok());
        assert!(Query::Journal(JournalFilter { priority: 7, hours: 48 }).validate().is_ok());
        assert!(Query::Journal(JournalFilter { priority: 8, hours: 1 }).validate().is_err());
        assert!(Query::Journal(JournalFilter { priority: 4, hours: 72 }).validate().is_err());
    }

    #[test]
    fn unit_names_and_energy_paths() {
        assert!(valid_unit_name("cron.service"));
        assert!(valid_unit_name("user@1000.service"));
        assert!(!valid_unit_name("--now.service"));
        assert!(!valid_unit_name("a b.service"));
        assert!(!valid_unit_name("cron"));
        assert!(valid_energy_path("class/powercap/intel-rapl:0/energy_uj"));
        assert!(valid_energy_path("class/powercap/intel-rapl:0:1/energy_uj"));
        assert!(!valid_energy_path("class/powercap/intel-rapl:0/../../x/energy_uj"));
        assert!(!valid_energy_path("class/powercap/intel-rapl:/energy_uj"));
        assert!(!valid_energy_path("../etc/shadow"));
    }

    #[test]
    fn frames_round_trip_and_reject_bad_input() {
        let req = Request::Do(Op::Signal { target: T, sig: 15 });
        let mut buf = Vec::new();
        write_frame(&mut buf, &req).unwrap();
        assert_eq!(read_frame::<_, Request>(&mut buf.as_slice()).unwrap(), req);

        assert!(matches!(read_frame::<_, Request>(&mut &[][..]), Err(FrameError::Closed)));
        let huge = (MAX_FRAME as u32 + 1).to_le_bytes();
        assert!(matches!(read_frame::<_, Request>(&mut &huge[..]), Err(FrameError::TooLarge(_))));
        let mut bad = 3u32.to_le_bytes().to_vec();
        bad.extend_from_slice(b"{x}");
        assert!(matches!(read_frame::<_, Request>(&mut bad.as_slice()), Err(FrameError::Malformed(_))));
        let mut short = 10u32.to_le_bytes().to_vec();
        short.extend_from_slice(b"{}");
        assert!(read_frame::<_, Request>(&mut short.as_slice()).is_err());
    }

    #[test]
    fn mutated_frames_never_panic() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let base = serde_json::to_vec(&Request::Do(Op::SetAffinity { target: T, cpus: vec![1, 2] })).unwrap();
        for _ in 0..5000 {
            let mut body = base.clone();
            for _ in 0..1 + next() % 4 {
                let i = (next() as usize) % body.len();
                body[i] = next() as u8;
            }
            let _ = decode::<Request>(&body);
            let cut = (next() as usize) % body.len();
            let _ = decode::<Request>(&body[..cut]);
        }
    }
}
