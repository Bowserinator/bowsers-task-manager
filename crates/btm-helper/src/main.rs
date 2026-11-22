//! Root helper entry point. Started by `pkexec` from the GUI; refuses to run any other way.
use btm_helper::audit::{Audit, Journal};
use btm_helper::exec::Executor;
use btm_helper::server::{handle_connection, peer_allowed, peer_of, Exit, Session};
use btm_helper::socket;
use clap::Parser;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(15 * 60);
const WAIT_FOR_GUI: Duration = Duration::from_secs(60);

#[derive(Parser)]
#[command(version, args_override_self = true)]
struct Args {
    #[arg(long, value_name = "PID")]
    gui_pid: u32,
    #[arg(long, value_name = "TICKS")]
    gui_start: u64,
    #[arg(long, value_name = "DIR")]
    runtime_dir: std::path::PathBuf,
}

fn fail(msg: &str) -> ! {
    eprintln!("btm-helper: {msg}");
    std::process::exit(2);
}

fn main() {
    if btm_ipc::unix::effective_uid() != 0 {
        fail("must run as root; it is started by the application through pkexec");
    }
    let args = Args::parse();
    let Some(uid) = std::env::var("PKEXEC_UID").ok().and_then(|v| v.parse::<u32>().ok()) else {
        fail("PKEXEC_UID is not set; the helper is only started through pkexec");
    };
    let exec = Executor::default();
    let owner = std::fs::metadata(format!("/proc/{}", args.gui_pid)).map(|m| m.uid()).ok();
    if owner != Some(uid) || exec.start_time(args.gui_pid) != Some(args.gui_start) {
        fail("the launching process is not owned by the invoking user");
    }

    // SAFETY: plain integer arguments; the helper must not be inspectable or outlive its GUI.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0);
    }
    let (listener, socket_file) = socket::bind(uid, args.gui_pid, &args.runtime_dir)
        .unwrap_or_else(|e| fail(&format!("cannot create the socket: {e}")));
    if listener.set_nonblocking(true).is_err() {
        fail("cannot configure the socket");
    }
    let session = Session { uid, gui_pid: args.gui_pid, gui_start: args.gui_start, idle: IDLE };
    let audit = Journal;
    let deadline = Instant::now() + WAIT_FOR_GUI;
    let mut exit = Exit::Closed;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => {
                let allowed = peer_of(&stream).map(|p| peer_allowed(&p, &session)).unwrap_or(false);
                if !allowed {
                    audit.record(uid, "refused a connection from an unexpected peer");
                    continue;
                }
                if let Err(e) = stream.set_nonblocking(false) {
                    audit.record(uid, &format!("Refused a connection: {e}"));
                    continue;
                }
                exit = handle_connection(stream, &session, &exec, &audit);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if exec.start_time(args.gui_pid) != Some(args.gui_start) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
    drop(socket_file);
    std::process::exit(if matches!(exit, Exit::Error) { 1 } else { 0 });
}
