//! Service and startup data types shared by providers and UI.
use crate::model::InfoField;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceScope {
    System,
    User,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceState {
    Running,
    Stopped,
    Failed,
    Activating,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupType { Automatic, Manual, Disabled, Masked, #[default] Unknown }

impl StartupType {
    pub fn label(self) -> &'static str {
        match self { Self::Automatic => "Automatic", Self::Manual => "Manual", Self::Disabled => "Disabled", Self::Masked => "Masked", Self::Unknown => "–" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceBackendId { Systemd, OpenRc, Runit, SysV }

pub struct ServiceCaps {
    pub scopes: Vec<ServiceScope>,
    pub actions: Vec<ServiceAction>,
    pub logs: bool,
    pub group_title: &'static str,
    pub backend_name: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub name: String,
    pub scope: ServiceScope,
    pub pid: Option<u32>,
    pub description: String,
    pub state: ServiceState,
    pub startup_type: StartupType,
    pub startup_label: Option<String>,
    pub group: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Reload,
    Enable,
    Disable,
    Mask,
    Unmask,
    ViewLogs,
}

impl ServiceAction {
    pub const ALL: [Self; 9] = [Self::Start, Self::Stop, Self::Restart, Self::Reload, Self::Enable, Self::Disable, Self::Mask, Self::Unmask, Self::ViewLogs];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceEvent {
    Changed(String),
    Removed(String),
    Reload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    Available,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDesc {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupSource {
    XdgUser,
    XdgSystem,
    SystemdUser,
}

impl StartupSource {
    pub fn label(self) -> &'static str {
        match self {
            StartupSource::XdgUser => "~/.config/autostart",
            StartupSource::XdgSystem => "/etc/xdg/autostart",
            StartupSource::SystemdUser => "systemd user unit",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartupEntry {
    pub name: String,
    pub source: StartupSource,
    pub enabled: bool,
    pub command: String,
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PortProtocol {
    Tcp,
    Udp,
}

/// A local address and port that a process has open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortEntry {
    pub protocol: PortProtocol,
    pub address: String,
    pub port: u16,
    pub pid: u32,
}

impl PortEntry {
    /// `address:port`, with IPv6 addresses in brackets.
    pub fn label(&self) -> String {
        if self.address.contains(':') {
            format!("[{}]:{}", self.address, self.port)
        } else {
            format!("{}:{}", self.address, self.port)
        }
    }
}

/// Facts about the machine that do not change while the application runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    pub user: String,
    pub host: String,
    /// Names of the operating system, most specific first, for finding its logo.
    pub names: Vec<String>,
    pub fields: Vec<InfoField>,
}
