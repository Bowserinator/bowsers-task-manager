//! Opening files and addresses on behalf of the user.
use btm_core::error::ActionError;
use btm_core::traits::TaskLauncher;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub struct LinuxLauncher;

/// The person sitting at the desktop, when the application runs as root.
pub(crate) struct DesktopUser {
    pub(crate) name: String,
    uid: u32,
    home: String,
}

/// `(name, home)` of the account with this id, from a `passwd`-style text.
fn passwd_entry(text: &str, uid: u32) -> Option<(String, String)> {
    text.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        (f.len() >= 6 && f[2].parse::<u32>() == Ok(uid)).then(|| (f[0].to_string(), f[5].to_string()))
    })
}

/// Id of the user logged in at a graphical session, found through `loginctl`.
fn session_uid() -> Option<u32> {
    let loginctl = |args: &[&str]| {
        let out = Command::new("loginctl").args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let sessions = loginctl(&["list-sessions", "--no-legend"])?;
    sessions.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let (id, uid) = (fields.next()?, fields.next()?.parse::<u32>().ok()?);
        if uid == 0 {
            return None;
        }
        let shown = loginctl(&["show-session", id, "-p", "Active", "-p", "Type"])?;
        let graphical = shown.lines().any(|l| l == "Active=yes") && shown.lines().any(|l| l == "Type=x11" || l == "Type=wayland");
        graphical.then_some(uid)
    })
}

/// The desktop user, when this process runs as root on behalf of someone.
pub(crate) fn desktop_user() -> Option<DesktopUser> {
    if btm_ipc::unix::effective_uid() != 0 {
        return None;
    }
    let from_env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u32>().ok());
    let uid = from_env("SUDO_UID").or_else(|| from_env("PKEXEC_UID")).or_else(session_uid).filter(|uid| *uid != 0)?;
    let (name, home) = passwd_entry(&std::fs::read_to_string("/etc/passwd").ok()?, uid)?;
    Some(DesktopUser { name, uid, home })
}

impl DesktopUser {
    /// Variables a graphical program needs to reach this user's session.
    pub(crate) fn session_env(&self) -> Vec<(&'static str, String)> {
        use std::os::unix::fs::MetadataExt;
        let runtime = btm_ipc::runtime_dir(self.uid);
        let runtime = if runtime.metadata().is_ok_and(|m| m.is_dir() && m.uid() == self.uid) {
            runtime
        } else {
            btm_ipc::default_runtime_dir(self.uid)
        };
        let runtime = runtime.to_string_lossy().into_owned();
        let mut env = vec![
            ("HOME", self.home.clone()),
            ("USER", self.name.clone()),
            ("LOGNAME", self.name.clone()),
            ("XDG_RUNTIME_DIR", runtime.clone()),
            ("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={runtime}/bus")),
        ];
        match std::env::var("DISPLAY") {
            Ok(display) => env.push(("DISPLAY", display)),
            Err(_) if !Path::new(&format!("{runtime}/wayland-0")).exists() => env.push(("DISPLAY", ":0".to_string())),
            Err(_) => {}
        }
        match std::env::var("WAYLAND_DISPLAY") {
            Ok(display) => env.push(("WAYLAND_DISPLAY", display)),
            Err(_) if Path::new(&format!("{runtime}/wayland-0")).exists() => env.push(("WAYLAND_DISPLAY", "wayland-0".to_string())),
            Err(_) => {}
        }
        let xauthority = format!("{}/.Xauthority", self.home);
        if Path::new(&xauthority).exists() {
            env.push(("XAUTHORITY", xauthority));
        }
        env
    }
}

impl TaskLauncher for LinuxLauncher {
    fn open(&self, target: &str) -> Result<(), ActionError> {
        open_target(target.as_ref())
    }

    fn open_path(&self, path: &Path) -> Result<(), ActionError> {
        open_target(path.as_os_str())
    }
}

fn open_target(target: &std::ffi::OsStr) -> Result<(), ActionError> {
    let mut cmd = match desktop_user() {
        // Browsers refuse to start as root, so the target is opened as the user at the desktop.
        Some(user) => {
            let mut cmd = Command::new("runuser");
            cmd.args(["-u", user.name.as_str(), "--", "env"]);
            cmd.args(user.session_env().into_iter().map(|(k, v)| format!("{k}={v}")));
            cmd.arg("xdg-open");
            cmd
        }
        None => Command::new("xdg-open"),
    };
    cmd.arg(target).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: the closure only calls `setsid`, which is async-signal-safe, between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| ActionError::new("xdg-open", e.raw_os_error(), None, format!("Cannot open {target:?}: {e}")))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
