//! One authenticated session: peer check, handshake and the request loop.
use crate::audit::Audit;
use crate::exec::Executor;
use btm_ipc::{read_frame, write_frame, ErrorCode, FrameError, Request, Response, PROTOCOL_VERSION};
pub use btm_ipc::unix::{peer_of, Peer};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

const POLL_MS: libc::c_int = 1000;
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);

/// Who the session belongs to.
#[derive(Clone, Debug)]
pub struct Session {
    pub uid: u32,
    pub gui_pid: u32,
    pub gui_start: u64,
    pub idle: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Closed,
    Idle,
    GuiGone,
    Rejected,
    Error,
}

/// Only the GUI process that launched the helper, running as the invoking user, may connect.
pub fn peer_allowed(peer: &Peer, session: &Session) -> bool {
    peer.uid == session.uid && peer.pid == session.gui_pid
}

fn readable(stream: &UnixStream) -> std::io::Result<bool> {
    let mut fds = libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: `fds` is a single valid pollfd.
    let r = unsafe { libc::poll(&mut fds, 1, POLL_MS) };
    match r {
        0 => Ok(false),
        n if n > 0 => Ok(true),
        _ => {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(e)
            }
        }
    }
}

fn describe(req: &Request) -> Option<String> {
    match req {
        Request::Do(op) => Some(format!("{op:?}")),
        _ => None,
    }
}

fn dispatch(req: Request, exec: &Executor, audit: &dyn Audit, uid: u32) -> Response {
    match req {
        Request::Ping => Response::Pong,
        Request::Hello(_) => bad("the handshake was already done"),
        Request::Do(op) => {
            if let Err(code) = op.validate() {
                audit.record(uid, &format!("refused {op:?}: arguments out of range"));
                return Response::Failed { code, errno: None, message: "argument out of range".into() };
            }
            let response = exec.execute(&op);
            let outcome = if matches!(response, Response::Failed { .. }) { "failed" } else { "ok" };
            audit.record(uid, &format!("{} -> {outcome}", describe(&Request::Do(op)).unwrap_or_default()));
            response
        }
        Request::Read(q) => match q.validate() {
            Ok(()) => exec.read(&q),
            Err(code) => Response::Failed { code, errno: None, message: "argument out of range".into() },
        },
    }
}

fn bad(message: &str) -> Response {
    Response::Failed { code: ErrorCode::BadRequest, errno: None, message: message.into() }
}

/// Handles one connection until it closes, goes idle, or the GUI disappears.
pub fn handle_connection(mut stream: UnixStream, session: &Session, exec: &Executor, audit: &dyn Audit) -> Exit {
    match peer_of(&stream) {
        Ok(p) if peer_allowed(&p, session) => {}
        _ => {
            audit.record(session.uid, "refused a connection from an unexpected peer");
            return Exit::Rejected;
        }
    }
    if let Err(e) = stream.set_write_timeout(Some(FRAME_TIMEOUT))
        .and_then(|()| stream.set_read_timeout(Some(FRAME_TIMEOUT)))
    {
        audit.record(session.uid, &format!("Refused a connection without frame timeouts: {e}"));
        return Exit::Rejected;
    }
    match read_frame::<_, Request>(&mut stream) {
        Ok(Request::Hello(h)) if h.version == PROTOCOL_VERSION && h.uid == session.uid && h.gui_pid == session.gui_pid => {
            if write_frame(&mut stream, &Response::Welcome { version: PROTOCOL_VERSION }).is_err() {
                return Exit::Error;
            }
        }
        _ => {
            let _ = write_frame(&mut stream, &bad("the handshake was refused"));
            return Exit::Rejected;
        }
    }
    audit.record(session.uid, "session started");
    let mut last = Instant::now();
    let exit = loop {
        if exec.start_time(session.gui_pid) != Some(session.gui_start) {
            break Exit::GuiGone;
        }
        if last.elapsed() > session.idle {
            break Exit::Idle;
        }
        match readable(&stream) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(_) => break Exit::Error,
        }
        let req = match read_frame::<_, Request>(&mut stream) {
            Ok(r) => r,
            Err(FrameError::Closed) => break Exit::Closed,
            Err(e) => {
                let _ = write_frame(&mut stream, &bad(&e.to_string()));
                break Exit::Error;
            }
        };
        last = Instant::now();
        let response = dispatch(req, exec, audit, session.uid);
        if write_frame(&mut stream, &response).is_err() {
            break Exit::Error;
        }
    };
    audit.record(session.uid, &format!("session ended: {exit:?}"));
    exit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::MemoryAudit;
    use btm_ipc::{Hello, Op, Target};

    fn session() -> Session {
        let exec = Executor::default();
        let pid = std::process::id();
        let uid = btm_ipc::unix::effective_uid();
        Session { uid, gui_pid: pid, gui_start: exec.start_time(pid).unwrap(), idle: Duration::from_secs(60) }
    }

    fn hello(s: &Session) -> Request {
        Request::Hello(Hello { version: PROTOCOL_VERSION, uid: s.uid, gui_pid: s.gui_pid })
    }

    #[test]
    fn peer_credentials_are_checked() {
        let s = session();
        assert!(peer_allowed(&Peer { pid: s.gui_pid, uid: s.uid }, &s));
        assert!(!peer_allowed(&Peer { pid: s.gui_pid + 1, uid: s.uid }, &s));
        assert!(!peer_allowed(&Peer { pid: s.gui_pid, uid: s.uid + 1 }, &s));
    }

    #[test]
    fn a_connection_from_another_process_is_rejected() {
        let mut s = session();
        s.gui_pid += 1;
        let (a, _b) = UnixStream::pair().unwrap();
        let audit = MemoryAudit::default();
        assert_eq!(handle_connection(a, &s, &Executor::default(), &audit), Exit::Rejected);
    }

    #[test]
    fn handshake_requests_and_bad_frames() {
        let s = session();
        let (server, mut client) = UnixStream::pair().unwrap();
        let audit = std::sync::Arc::new(MemoryAudit::default());
        let (s2, a2) = (s.clone(), audit.clone());
        let t = std::thread::spawn(move || handle_connection(server, &s2, &Executor::default(), &*a2));

        write_frame(&mut client, &hello(&s)).unwrap();
        assert_eq!(read_frame::<_, Response>(&mut client).unwrap(), Response::Welcome { version: PROTOCOL_VERSION });
        write_frame(&mut client, &Request::Ping).unwrap();
        assert_eq!(read_frame::<_, Response>(&mut client).unwrap(), Response::Pong);
        let bad = Request::Do(Op::SetNice { target: Target { pid: 100, starttime: 1 }, nice: 99 });
        write_frame(&mut client, &bad).unwrap();
        assert!(matches!(read_frame::<_, Response>(&mut client).unwrap(), Response::Failed { code: ErrorCode::OutOfRange, .. }));
        use std::io::Write;
        client.write_all(&3u32.to_le_bytes()).unwrap();
        client.write_all(b"{x}").unwrap();
        assert!(matches!(read_frame::<_, Response>(&mut client).unwrap(), Response::Failed { code: ErrorCode::BadRequest, .. }));
        assert_eq!(t.join().unwrap(), Exit::Error);
        assert!(audit.0.lock().unwrap().iter().any(|(_, m)| m.contains("out of range")));
    }

    #[test]
    fn the_helper_exits_when_the_gui_is_gone() {
        let mut s = session();
        s.gui_start += 1;
        let (server, mut client) = UnixStream::pair().unwrap();
        write_frame(&mut client, &hello(&s)).unwrap();
        let audit = MemoryAudit::default();
        assert_eq!(handle_connection(server, &s, &Executor::default(), &audit), Exit::GuiGone);
    }

    #[test]
    fn a_wrong_handshake_is_refused() {
        let s = session();
        let (server, mut client) = UnixStream::pair().unwrap();
        write_frame(&mut client, &Request::Hello(Hello { version: 99, uid: s.uid, gui_pid: s.gui_pid })).unwrap();
        let audit = MemoryAudit::default();
        assert_eq!(handle_connection(server, &s, &Executor::default(), &audit), Exit::Rejected);
    }
}
