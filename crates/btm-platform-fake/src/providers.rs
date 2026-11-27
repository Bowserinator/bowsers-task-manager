//! Fake service / startup providers, privilege broker and app classifier.
use crate::rng::Rng;
use btm_core::error::{ActionError, PrivilegeState};
use btm_core::process::{ProcessGroup, ProcessRow};
use btm_core::providers::*;
use btm_core::traits::*;
use std::sync::Mutex;

pub struct FakeServices {
    reduced: bool,
    units: Mutex<Vec<ServiceInfo>>,
}

impl FakeServices {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed ^ 0x5E71);
        let names = [
            "NetworkManager", "bluetooth", "cups", "dbus", "docker", "gdm", "sshd", "cron", "avahi-daemon",
            "polkit", "rsyslog", "systemd-journald", "systemd-logind", "systemd-resolved", "udisks2", "upower",
            "wpa_supplicant", "libvirtd", "containerd", "fwupd", "chrony", "snapd", "thermald", "smartd",
        ];
        let mut v = Vec::new();
        for i in 0..150usize {
            let base = names[i % names.len()];
            let name = if i < names.len() { format!("{base}.service") } else { format!("{base}-{i}.service") };
            let state = match rng.below(10) {
                0 => ServiceState::Failed,
                1 => ServiceState::Activating,
                2..=4 => ServiceState::Stopped,
                _ => ServiceState::Running,
            };
            v.push(ServiceInfo {
                description: format!("{base} service"),
                pid: (state == ServiceState::Running).then(|| 200 + i as u32),
                scope: if i % 5 == 0 { ServiceScope::User } else { ServiceScope::System },
                startup_type: [StartupType::Automatic, StartupType::Manual, StartupType::Disabled][rng.below(3)],
                startup_label: None,
                group: if i % 2 == 0 { "system.slice".into() } else { "user.slice".into() },
                name,
                state,
            });
        }
        FakeServices { reduced: false, units: Mutex::new(v) }
    }
    pub fn reduced(mut self) -> Self { self.reduced = true; self }
}

impl ServiceProvider for FakeServices {
    fn id(&self) -> &'static str {
        "fake-systemd"
    }
    fn probe(&self) -> Availability {
        Availability::Available
    }
    fn caps(&self) -> ServiceCaps {
        if self.reduced {
            ServiceCaps { scopes: vec![ServiceScope::System], actions: vec![ServiceAction::Start, ServiceAction::Stop, ServiceAction::Restart], logs: false, group_title: "Runlevel", backend_name: "fake OpenRC" }
        } else {
            ServiceCaps { scopes: vec![ServiceScope::System, ServiceScope::User], actions: ServiceAction::ALL.to_vec(), logs: true, group_title: "Slice", backend_name: "fake systemd" }
        }
    }
    fn columns(&self) -> Vec<ColumnDesc> {
        vec![]
    }
    fn list(&self, scope: ServiceScope) -> Result<Vec<ServiceInfo>, ActionError> {
        Ok(self.units.lock().unwrap().iter().filter(|u| u.scope == scope).cloned().collect())
    }
    fn watch(&self, _tx: btm_core::traits::crossbeam_free::Sender<ServiceEvent>) {}
    fn actions(&self, _s: &ServiceInfo) -> Vec<ServiceAction> { self.caps().actions }
    fn perform(&self, s: &ServiceInfo, a: ServiceAction, _auth: &dyn PrivilegeBroker) -> Result<(), ActionError> {
        let mut units = self.units.lock().unwrap();
        let Some(u) = units.iter_mut().find(|u| u.name == s.name && u.scope == s.scope) else {
            return Err(ActionError::new("StartUnit", None, None, format!("unit {} not found", s.name)));
        };
        match a {
            ServiceAction::Start | ServiceAction::Restart => u.state = ServiceState::Running,
            ServiceAction::Stop => u.state = ServiceState::Stopped,
            ServiceAction::Enable => u.startup_type = StartupType::Automatic,
            ServiceAction::Disable => u.startup_type = StartupType::Disabled,
            ServiceAction::Mask => u.startup_type = StartupType::Masked,
            ServiceAction::Unmask => u.startup_type = StartupType::Manual,
            ServiceAction::Reload | ServiceAction::ViewLogs => {}
        }
        Ok(())
    }
    fn config_path(&self, s: &ServiceInfo) -> Option<String> {
        Some(if self.reduced { format!("/etc/init.d/{}", s.name) } else { format!("/etc/systemd/system/{}", s.name) })
    }
    fn logs(&self, s: &ServiceInfo, lines: usize) -> Result<String, ActionError> {
        let unit = s.name.trim_end_matches(".service");
        let text = (0..lines.min(60))
            .map(|i| format!("Nov 17 09:{:02}:{:02} host {unit}[{}]: heartbeat {i} ok", i / 6, (i * 10) % 60, 1000 + i))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(text)
    }
}

pub struct FakeStartup {
    entries: Mutex<Vec<StartupEntry>>,
}

impl FakeStartup {
    pub fn new() -> Self {
        let names = [
            "Dropbox", "Steam", "Slack", "Spotify", "Discord", "Syncthing", "GNOME Keyring", "Evolution Alarm Notify",
            "Bluetooth Applet", "Network Manager Applet", "Print Queue Applet", "Orca Screen Reader", "Tracker Miner",
            "Redshift", "Telegram", "Nextcloud", "Zoom", "Flameshot", "ibus", "Caffeine",
        ];
        let entries = names
            .iter()
            .enumerate()
            .map(|(i, n)| StartupEntry {
                name: (*n).to_string(),
                source: match i % 3 {
                    0 => StartupSource::XdgUser,
                    1 => StartupSource::XdgSystem,
                    _ => StartupSource::SystemdUser,
                },
                enabled: i % 4 != 3,
                command: format!("/usr/bin/{}", n.to_lowercase().replace(' ', "-")),
                path: format!("/etc/xdg/autostart/{}.desktop", n.to_lowercase().replace(' ', "-")),
            })
            .collect();
        FakeStartup { entries: Mutex::new(entries) }
    }
}

impl Default for FakeStartup {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupProvider for FakeStartup {
    fn list(&self) -> Result<Vec<StartupEntry>, ActionError> {
        Ok(self.entries.lock().unwrap().clone())
    }
    fn set_enabled(&self, e: &StartupEntry, enabled: bool) -> Result<(), ActionError> {
        let mut v = self.entries.lock().unwrap();
        match v.iter_mut().find(|x| x.name == e.name) {
            Some(x) => {
                x.enabled = enabled;
                Ok(())
            }
            None => Err(ActionError::new("write", None, None, "entry not found")),
        }
    }
    fn open_location(&self, _e: &StartupEntry) -> Result<(), ActionError> {
        Ok(())
    }
}

pub struct FakePorts {
    entries: Vec<PortEntry>,
}

impl FakePorts {
    pub fn new(seed: u64) -> Self {
        use btm_core::providers::PortProtocol::{Tcp, Udp};
        let ports = [
            ("sshd", Tcp, "0.0.0.0", 22),
            ("sshd", Tcp, "::", 22),
            ("cupsd", Tcp, "127.0.0.1", 631),
            ("avahi-daemon", Udp, "0.0.0.0", 5353),
            ("NetworkManager", Udp, "0.0.0.0", 68),
            ("systemd-resolved", Tcp, "127.0.0.53", 53),
            ("systemd-resolved", Udp, "127.0.0.53", 53),
            ("dockerd", Tcp, "127.0.0.1", 2375),
            ("code-server", Tcp, "0.0.0.0", 8000),
            ("rust-analyzer", Tcp, "127.0.0.1", 41231),
            ("firefox", Udp, "0.0.0.0", 40112),
        ];
        let pids = crate::processes::pids_by_name(seed);
        let entries = ports
            .into_iter()
            .filter_map(|(name, protocol, address, port)| Some(PortEntry { protocol, address: address.to_string(), port, pid: *pids.get(name)? }))
            .collect();
        FakePorts { entries }
    }
}

impl PortProvider for FakePorts {
    fn list(&self) -> Vec<PortEntry> {
        self.entries.clone()
    }
}

pub struct FakeSystemInfo;

impl SystemInfoProvider for FakeSystemInfo {
    fn read(&self) -> SystemInfo {
        let fields = [
            ("OS", "Fedora Linux 44 (Forty Four) x86_64"),
            ("Host", "Fake Machine (1.0)"),
            ("Kernel", "Linux 6.9.1-fake"),
            ("Packages", "1234 (rpm), 12 (flatpak-system)"),
            ("Display (DP-1)", "1920x1080"),
            ("DE", "KDE Plasma 6.7.5"),
            ("WM", "KWin (Wayland)"),
            ("Theme", "Breeze Dark [Qt], Adwaita-dark [GTK]"),
            ("Memory", "8.00 GiB / 32.00 GiB (25%)"),
            ("Swap", "0.50 GiB / 8.00 GiB (6%)"),
            ("Disk (/)", "120.00 GiB / 500.00 GiB (24%) - btrfs"),
            ("Local IP (eth0)", "192.168.0.10/24"),
            ("Locale", "en_US.UTF-8"),
        ];
        SystemInfo {
            user: "user".into(),
            host: "btm-fake".into(),
            names: vec!["Fedora Linux 44 (Forty Four)".into(), "fedora".into()],
            fields: fields.into_iter().map(|(label, value)| btm_core::model::InfoField::new(label, value)).collect(),
        }
    }
}

/// Accepts every target without opening anything.
pub struct FakeLauncher;

impl TaskLauncher for FakeLauncher {
    fn open(&self, _target: &str) -> Result<(), ActionError> {
        Ok(())
    }
}

pub struct FakeClassifier;

impl AppClassifier for FakeClassifier {
    fn classify(&self, p: &ProcessRow, _ctx: &ClassifyCtx<'_>) -> ProcessGroup {
        p.group
    }
}

pub struct FakePrivilege {
    state: PrivilegeState,
}

impl FakePrivilege {
    pub fn new(state: PrivilegeState) -> Self {
        FakePrivilege { state }
    }
}

impl PrivilegeBroker for FakePrivilege {
    fn state(&self) -> PrivilegeState {
        self.state
    }
    fn authenticate(&self) -> Result<(), ActionError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_scale_and_actions() {
        let s = FakeServices::new(1);
        let sys = s.list(ServiceScope::System).unwrap();
        let usr = s.list(ServiceScope::User).unwrap();
        assert_eq!(sys.len() + usr.len(), 150);
        assert!(!usr.is_empty());
        let stopped = sys.iter().find(|u| u.state == ServiceState::Stopped).unwrap().clone();
        assert!(s.actions(&stopped).contains(&ServiceAction::Start));
        s.perform(&stopped, ServiceAction::Start, &FakePrivilege::new(PrivilegeState::Standard)).unwrap();
        let again = s.list(ServiceScope::System).unwrap();
        assert_eq!(again.iter().find(|u| u.name == stopped.name).unwrap().state, ServiceState::Running);
    }

    #[test]
    fn reduced_services_report_only_supported_caps() {
        let s = FakeServices::new(1).reduced();
        let caps = s.caps();
        assert_eq!(caps.scopes, [ServiceScope::System]);
        assert_eq!(caps.group_title, "Runlevel");
        assert!(!caps.logs);
        assert!(!caps.actions.contains(&ServiceAction::Mask));
    }

    #[test]
    fn logs_are_generated_per_unit() {
        let s = FakeServices::new(1);
        let unit = s.list(ServiceScope::System).unwrap().remove(0);
        let text = s.logs(&unit, 10).unwrap();
        assert_eq!(text.lines().count(), 10);
        assert!(text.contains(unit.name.trim_end_matches(".service")));
    }

    #[test]
    fn startup_toggle() {
        let s = FakeStartup::new();
        let list = s.list().unwrap();
        assert_eq!(list.len(), 20);
        s.set_enabled(&list[0], !list[0].enabled).unwrap();
        assert_eq!(s.list().unwrap()[0].enabled, !list[0].enabled);
    }
}
