//! Client of the root helper: starts it through `pkexec`, keeps the session and relays requests.
use crate::fs::Fs;
use crate::procfs::PidStat;
use btm_core::error::{errno, ActionError, PrivilegeState};
use btm_core::process::ProcKey;
use btm_ipc::{read_frame, write_frame, ErrorCode, Hello, Op, ProcFile, Query, Request, Response, Target, PROTOCOL_VERSION};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const INSTALLED_HELPER: &str = "/usr/libexec/btm/btm-helper";
const AUTH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// pkexec exit codes: the user dismissed the dialog or is not authorized, and no agent / error.
const PKEXEC_NOT_AUTHORIZED: i32 = 126;
const PKEXEC_ERROR: i32 = 127;

/// Root-only data, for collectors that fall back to it when a direct read is refused.
pub trait PrivilegedReader: Send + Sync {
    fn elevated(&self) -> bool;
    /// One `/proc/<pid>/` file of each process. Processes that cannot be read are left out.
    fn proc_files(&self, keys: &[ProcKey], file: ProcFile) -> Vec<(ProcKey, String)>;
    fn proc_fds(&self, key: ProcKey) -> Option<Vec<(u32, String)>>;
    /// The `fdinfo` text of each open descriptor of a process, as `(fd, text)`.
    fn proc_fdinfo(&self, key: ProcKey) -> Option<Vec<(u32, String)>>;
    /// Processes holding each socket, by socket inode, including those the account cannot inspect.
    fn socket_owners(&self) -> Option<Vec<(u64, Vec<u32>)>>;
    /// A powercap energy counter in microjoules, path relative to `/sys`.
    fn energy_counter(&self, rel: &str) -> Option<u64>;
    fn dmi_table(&self) -> Option<Vec<u8>>;
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn target(key: ProcKey) -> Target {
    Target { pid: key.pid, starttime: key.starttime }
}

fn op_syscall(op: &Op) -> &'static str {
    match op {
        Op::Signal { .. } | Op::SignalTree { .. } => "kill",
        Op::SetNice { .. } => "setpriority",
        Op::SetIoPrio { .. } => "ioprio_set",
        Op::SetAffinity { .. } => "sched_setaffinity",
        Op::ServiceOp { .. } => "service",
    }
}

fn op_pid(op: &Op) -> Option<u32> {
    match op {
        Op::Signal { target, .. }
        | Op::SetNice { target, .. }
        | Op::SetIoPrio { target, .. }
        | Op::SetAffinity { target, .. } => Some(target.pid),
        Op::SignalTree { root, .. } => Some(root.pid),
        Op::ServiceOp { .. } => None,
    }
}

fn peer_is_root(stream: &UnixStream) -> bool {
    btm_ipc::unix::peer_of(stream).is_ok_and(|peer| peer.uid == 0)
}

fn locate_helper() -> Option<PathBuf> {
    let installed = PathBuf::from(INSTALLED_HELPER);
    if installed.is_file() {
        return Some(installed);
    }
    let sibling = std::env::current_exe().ok()?.with_file_name("btm-helper");
    sibling.is_file().then_some(sibling)
}

fn own_start_time() -> Option<u64> {
    let text = Fs::system().read_proc("self/stat").ok()?;
    PidStat::parse(&text).ok().map(|s| s.starttime)
}

fn pkexec_failure(code: Option<i32>) -> String {
    match code {
        Some(PKEXEC_NOT_AUTHORIZED) => "Authentication was cancelled or refused.".to_string(),
        Some(PKEXEC_ERROR) => "No authentication agent is running, so no password prompt could be shown.".to_string(),
        Some(n) => format!("The privileged helper exited with status {n}."),
        None => "The privileged helper was stopped.".to_string(),
    }
}

pub struct HelperClient {
    state: Mutex<PrivilegeState>,
    conn: Mutex<Option<UnixStream>>,
    notice: Mutex<Option<String>>,
}

impl HelperClient {
    pub fn new() -> Arc<Self> {
        Arc::new(HelperClient { state: Mutex::new(PrivilegeState::Standard), conn: Mutex::new(None), notice: Mutex::new(None) })
    }

    /// A client already connected over `stream`.
    pub fn connected(stream: UnixStream) -> Arc<Self> {
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        Arc::new(HelperClient {
            state: Mutex::new(PrivilegeState::Elevated),
            conn: Mutex::new(Some(stream)),
            notice: Mutex::new(None),
        })
    }

    pub fn state(&self) -> PrivilegeState {
        *lock(&self.state)
    }

    fn set_state(&self, s: PrivilegeState) {
        *lock(&self.state) = s;
    }

    pub fn take_notice(&self) -> Option<String> {
        lock(&self.notice).take()
    }

    /// Starts the authentication in the background. Does nothing while one is running, when
    /// already elevated, or where no helper can be offered.
    pub fn begin_authentication(self: &Arc<Self>) {
        {
            let mut state = lock(&self.state);
            if !matches!(*state, PrivilegeState::Standard | PrivilegeState::Lost) {
                return;
            }
            *state = PrivilegeState::Authenticating;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("btm-auth".into()).spawn(move || me.session());
        if spawned.is_err() {
            self.fail("The authentication could not be started.");
        }
    }

    fn fail(&self, message: &str) {
        *lock(&self.notice) = Some(message.to_string());
        self.set_state(PrivilegeState::Standard);
    }

    /// Runs for as long as the helper lives; this thread also owns the child so the helper's
    /// parent-death signal stays tied to it.
    fn session(self: Arc<Self>) {
        let Some(helper) = locate_helper() else {
            return self.fail("The privileged helper is not installed.");
        };
        let Some(start) = own_start_time() else {
            return self.fail("The application cannot identify itself to the helper.");
        };
        let pid = std::process::id();
        let uid = btm_ipc::unix::effective_uid();
        use std::os::unix::fs::DirBuilderExt;
        let runtime = btm_ipc::runtime_dir(uid);
        let dir = runtime.join("btm");
        if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return self.fail(&format!("Cannot prepare the runtime directory {}: {e}", dir.display()));
            }
        }
        let path = dir.join(btm_ipc::helper_socket_name(pid));
        let spawned = std::process::Command::new("pkexec")
            .arg(&helper)
            .args(["--gui-pid", &pid.to_string(), "--gui-start", &start.to_string()])
            .arg("--runtime-dir")
            .arg(&runtime)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return self.fail("pkexec is not installed."),
            Err(e) => return self.fail(&format!("pkexec could not be started: {e}")),
        };
        let deadline = Instant::now() + AUTH_TIMEOUT;
        let stream = loop {
            if let Ok(s) = UnixStream::connect(&path) {
                match handshake(s, uid, pid) {
                    Ok(s) => break s,
                    Err(why) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return self.fail(&why);
                    }
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => return self.fail(&pkexec_failure(status.code())),
                Ok(None) => {}
                Err(_) => return self.fail("The privileged helper could not be supervised."),
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return self.fail("Authentication timed out.");
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        *lock(&self.conn) = Some(stream);
        self.set_state(PrivilegeState::Elevated);
        let _ = child.wait();
        *lock(&self.conn) = None;
        self.set_state(PrivilegeState::Lost);
    }

    fn call(&self, req: &Request) -> Result<Response, ActionError> {
        let mut conn = lock(&self.conn);
        let Some(stream) = conn.as_mut() else {
            return Err(ActionError::new("helper", None, None, "The administrator session is not active."));
        };
        let result = write_frame(stream, req).and_then(|_| read_frame::<_, Response>(stream));
        match result {
            Ok(r) => Ok(r),
            Err(e) => {
                *conn = None;
                drop(conn);
                self.set_state(PrivilegeState::Lost);
                Err(ActionError::new("helper", None, None, format!("The administrator session was lost: {e}")))
            }
        }
    }

    /// Runs an operation as root.
    pub fn op(&self, op: Op) -> Result<(), ActionError> {
        let (syscall, pid) = (op_syscall(&op), op_pid(&op));
        match self.call(&Request::Do(op))? {
            Response::Done => Ok(()),
            Response::Tree(results) => match results.into_iter().find_map(|(_, e)| e) {
                None => Ok(()),
                Some(e) => Err(ActionError::new(syscall, Some(e), pid, "part of the process tree could not be signalled")),
            },
            Response::Failed { code, errno: e, message } => {
                let e = match (code, e) {
                    (ErrorCode::PidReused | ErrorCode::NoSuchProcess, _) => Some(errno::ESRCH),
                    (ErrorCode::OutOfRange, _) => Some(errno::EINVAL),
                    (_, e) => e,
                };
                Err(ActionError::new(syscall, e, pid, message))
            }
            _ => Err(ActionError::new(syscall, None, pid, "The helper gave an unexpected answer.")),
        }
    }

    #[cfg(feature = "systemd-journal")]
    pub fn journal(&self, filter: btm_core::journal::JournalFilter) -> Result<btm_core::journal::JournalBatch, String> {
        if self.state() != PrivilegeState::Elevated {
            return Err("The administrator session is not active.".into());
        }
        match self.call(&Request::Read(Query::Journal(filter))).map_err(|e| e.summary)? {
            Response::Journal(batch) => Ok(batch),
            Response::Failed { message, .. } => Err(message),
            _ => Err("The administrator helper did not return journal entries.".into()),
        }
    }

    pub fn crontabs(&self) -> Result<Vec<btm_core::cron::CronFile>, String> {
        if self.state() != PrivilegeState::Elevated {
            return Err("The administrator session is not active.".into());
        }
        match self.call(&Request::Read(Query::Crontabs)).map_err(|e| e.summary)? {
            Response::Crontabs(files) => Ok(files),
            Response::Failed { message, .. } => Err(message),
            _ => Err("The administrator helper did not return crontabs.".into()),
        }
    }

    fn read(&self, q: Query) -> Option<Response> {
        if self.state() != PrivilegeState::Elevated {
            return None;
        }
        match self.call(&Request::Read(q)) {
            Ok(Response::Failed { .. }) | Err(_) => None,
            Ok(r) => Some(r),
        }
    }
}

fn handshake(mut stream: UnixStream, uid: u32, pid: u32) -> Result<UnixStream, String> {
    if !peer_is_root(&stream) {
        return Err("The socket is not served by the administrator helper.".to_string());
    }
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    write_frame(&mut stream, &Request::Hello(Hello { version: PROTOCOL_VERSION, uid, gui_pid: pid })).map_err(|e| e.to_string())?;
    match read_frame::<_, Response>(&mut stream) {
        Ok(Response::Welcome { version }) if version == PROTOCOL_VERSION => Ok(stream),
        Ok(_) => Err("The helper speaks a different protocol version.".to_string()),
        Err(e) => Err(format!("The helper did not answer: {e}")),
    }
}

impl PrivilegedReader for HelperClient {
    fn elevated(&self) -> bool {
        self.state() == PrivilegeState::Elevated
    }

    fn proc_files(&self, keys: &[ProcKey], file: ProcFile) -> Vec<(ProcKey, String)> {
        let mut out = Vec::new();
        for chunk in keys.chunks(btm_ipc::MAX_TARGETS) {
            let targets = chunk.iter().copied().map(target).collect();
            if let Some(Response::Files(files)) = self.read(Query::ProcFiles { targets, file }) {
                out.extend(files.into_iter().map(|(t, text)| (ProcKey::new(t.pid, t.starttime), text)));
            }
        }
        out
    }

    fn proc_fds(&self, key: ProcKey) -> Option<Vec<(u32, String)>> {
        match self.read(Query::ProcFds { target: target(key) })? {
            Response::Fds(f) => Some(f),
            _ => None,
        }
    }

    fn proc_fdinfo(&self, key: ProcKey) -> Option<Vec<(u32, String)>> {
        match self.read(Query::ProcFdInfo { target: target(key) })? {
            Response::Fds(f) => Some(f),
            _ => None,
        }
    }

    fn socket_owners(&self) -> Option<Vec<(u64, Vec<u32>)>> {
        match self.read(Query::SocketOwners)? {
            Response::Owners(o) => Some(o),
            _ => None,
        }
    }

    fn energy_counter(&self, rel: &str) -> Option<u64> {
        match self.read(Query::EnergyCounter { path: rel.to_string() })? {
            Response::Number(n) => Some(n),
            _ => None,
        }
    }

    fn dmi_table(&self) -> Option<Vec<u8>> {
        match self.read(Query::Dmi)? {
            Response::Dmi(b) => Some(b),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serve(answers: Vec<Response>) -> (Arc<HelperClient>, std::thread::JoinHandle<Vec<Request>>) {
        let (a, mut b) = UnixStream::pair().unwrap();
        let t = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for r in answers {
                let Ok(req) = read_frame::<_, Request>(&mut b) else { break };
                seen.push(req);
                write_frame(&mut b, &r).unwrap();
            }
            seen
        });
        (HelperClient::connected(a), t)
    }

    #[test]
    fn failures_become_action_errors() {
        let (c, t) = serve(vec![
            Response::Done,
            Response::Failed { code: ErrorCode::PidReused, errno: None, message: "reused".into() },
            Response::Failed { code: ErrorCode::Os, errno: Some(errno::EPERM), message: "no".into() },
        ]);
        let target = Target { pid: 42, starttime: 7 };
        assert!(c.op(Op::Signal { target, sig: 15 }).is_ok());
        assert_eq!(c.op(Op::Signal { target, sig: 15 }).unwrap_err().errno, Some(errno::ESRCH));
        let e = c.op(Op::SetNice { target, nice: -5 }).unwrap_err();
        assert_eq!((e.syscall.as_str(), e.errno, e.pid), ("setpriority", Some(errno::EPERM), Some(42)));
        assert_eq!(t.join().unwrap().len(), 3);
    }

    #[test]
    fn reads_return_data_and_a_dropped_connection_is_lost() {
        let key = ProcKey::new(42, 7);
        let (c, t) = serve(vec![Response::Files(vec![(Target { pid: 42, starttime: 7 }, "read_bytes: 1\n".into())])]);
        assert_eq!(c.proc_files(&[key], ProcFile::Io), vec![(key, "read_bytes: 1\n".to_string())]);
        t.join().unwrap();
        assert!(c.proc_fds(key).is_none());
        assert_eq!(c.state(), PrivilegeState::Lost);
        assert!(c.op(Op::Signal { target: Target { pid: 42, starttime: 7 }, sig: 15 }).is_err());
    }

    #[test]
    fn unauthenticated_clients_read_nothing() {
        let c = HelperClient::new();
        assert!(!c.elevated());
        assert!(c.dmi_table().is_none());
        assert!(c.proc_files(&[ProcKey::new(5, 5)], ProcFile::Io).is_empty());
    }
}
