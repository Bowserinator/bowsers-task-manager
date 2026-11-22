//! Action errors and permission state. The error modal is driven entirely by `ActionError`.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hint {
    RetryAsAdmin,
    ProcessGone,
    NotYourProcess,
    NiceLimit,
    InvalidArgument,
    Other,
}

impl Hint {
    pub fn text(self) -> &'static str {
        match self {
            Hint::RetryAsAdmin => "This needs administrator rights.",
            Hint::ProcessGone => "The process no longer exists.",
            Hint::NotYourProcess => "The process belongs to another user.",
            Hint::NiceLimit => "Lowering the nice value requires CAP_SYS_NICE (administrator rights).",
            Hint::InvalidArgument => "The operation was given an invalid argument.",
            Hint::Other => "",
        }
    }
    /// Can the privileged helper plausibly do this?
    pub fn helper_can_retry(self) -> bool {
        matches!(self, Hint::RetryAsAdmin | Hint::NotYourProcess | Hint::NiceLimit)
    }
}

/// Linux errno values used by the hint mapping (core has no libc dependency).
pub mod errno {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const ESRCH: i32 = 3;
    pub const EIO: i32 = 5;
    pub const EACCES: i32 = 13;
    pub const EINVAL: i32 = 22;

    pub fn name(e: i32) -> &'static str {
        match e {
            EPERM => "EPERM",
            ENOENT => "ENOENT",
            ESRCH => "ESRCH",
            EIO => "EIO",
            EACCES => "EACCES",
            EINVAL => "EINVAL",
            _ => "E?",
        }
    }
    pub fn text(e: i32) -> &'static str {
        match e {
            EPERM => "Operation not permitted",
            ENOENT => "No such file or directory",
            ESRCH => "No such process",
            EIO => "Input/output error",
            EACCES => "Permission denied",
            EINVAL => "Invalid argument",
            _ => "Unknown error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{summary}")]
pub struct ActionError {
    pub syscall: String,
    pub errno: Option<i32>,
    pub pid: Option<u32>,
    pub summary: String,
    pub hint: Option<Hint>,
}

impl ActionError {
    pub fn new(syscall: &str, errno: Option<i32>, pid: Option<u32>, summary: impl Into<String>) -> Self {
        let hint = errno.map(|e| hint_for(syscall, e));
        ActionError { syscall: syscall.to_string(), errno, pid, summary: summary.into(), hint }
    }

    /// `kill(4242, SIGKILL): EPERM - Operation not permitted`
    pub fn detail_line(&self, args: &str) -> String {
        match self.errno {
            Some(e) => format!("{}({}): {} - {}", self.syscall, args, errno::name(e), errno::text(e)),
            None => format!("{}({}): {}", self.syscall, args, self.summary),
        }
    }

    pub fn helper_can_retry(&self) -> bool {
        self.hint.map(Hint::helper_can_retry).unwrap_or(false)
    }
}

/// errno + syscall to a plain-language hint.
pub fn hint_for(syscall: &str, e: i32) -> Hint {
    match e {
        errno::ESRCH => Hint::ProcessGone,
        errno::EPERM if syscall == "setpriority" || syscall == "nice" => Hint::NiceLimit,
        errno::EACCES if syscall == "setpriority" || syscall == "nice" => Hint::NiceLimit,
        errno::EPERM => Hint::NotYourProcess,
        errno::EACCES => Hint::RetryAsAdmin,
        errno::EINVAL => Hint::InvalidArgument,
        _ => Hint::Other,
    }
}

/// Drives greyed-out menu items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Allowed {
    Yes,
    No(String),
}

impl Allowed {
    pub fn is_yes(&self) -> bool {
        matches!(self, Allowed::Yes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivilegeState {
    /// Unprivileged, helper not started (deb/rpm).
    Standard,
    Authenticating,
    /// Helper connected or euid 0.
    Elevated,
    Lost,
}

impl PrivilegeState {
    pub fn is_elevated(self) -> bool {
        self == PrivilegeState::Elevated
    }
    pub fn label(self) -> &'static str {
        match self {
            PrivilegeState::Standard => "Standard user",
            PrivilegeState::Authenticating => "Authenticating...",
            PrivilegeState::Elevated => "Administrator",
            PrivilegeState::Lost => "Administrator session lost",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints() {
        assert_eq!(hint_for("kill", errno::ESRCH), Hint::ProcessGone);
        assert_eq!(hint_for("kill", errno::EPERM), Hint::NotYourProcess);
        assert_eq!(hint_for("setpriority", errno::EACCES), Hint::NiceLimit);
        assert_eq!(hint_for("setpriority", errno::EPERM), Hint::NiceLimit);
        assert_eq!(hint_for("open", errno::EACCES), Hint::RetryAsAdmin);
        assert_eq!(hint_for("sched_setaffinity", errno::EINVAL), Hint::InvalidArgument);
    }

    #[test]
    fn detail_line() {
        let e = ActionError::new("kill", Some(errno::EPERM), Some(4242), "no");
        assert_eq!(e.detail_line("4242, SIGKILL"), "kill(4242, SIGKILL): EPERM - Operation not permitted");
        assert!(e.helper_can_retry());
        let gone = ActionError::new("kill", Some(errno::ESRCH), Some(1), "x");
        assert!(!gone.helper_can_retry());
    }
}
