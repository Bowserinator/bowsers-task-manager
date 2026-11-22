//! Service manager selection and command execution.
mod detect;
mod systemd;
mod scripts;
pub use detect::{Selection, select};
pub use systemd::{SystemdServices, parse_unit_files};
use std::process::{Command, Stdio};
use std::sync::Arc;
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CmdOutput {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub type RunFn = Arc<dyn Fn(&str, &[String]) -> std::io::Result<CmdOutput> + Send + Sync>;

/// Runs a program with a neutral locale and waits for it.
pub fn run_command(program: &str, args: &[String]) -> std::io::Result<CmdOutput> {
    let out = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .env("SYSTEMD_COLORS", "0")
        .stdin(Stdio::null())
        .output()?;
    Ok(CmdOutput {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}
