//! The Linux platform: assembles the sources that exist on this machine.
use crate::classifier::LinuxAppClassifier;
use crate::controller::LinuxController;
use crate::cpu::LinuxCpuSource;
use crate::disk::LinuxDiskSource;
use crate::energy::LinuxEnergySource;
use crate::fs::Fs;
use crate::gpu::LinuxGpuSource;
use crate::helper::{HelperClient, PrivilegedReader};
use crate::icons::LinuxAppIcons;
use crate::launcher::LinuxLauncher;
use crate::memory::LinuxMemorySource;
use crate::net_extras::NetworkExtras;
use crate::network::LinuxNetworkSource;
use crate::npu::LinuxNpuSource;
use crate::ports::LinuxPorts;
use crate::services::{self, Selection};
use crate::smart::SmartExtras;
use crate::startup::XdgStartup;
use crate::sysinfo::LinuxSysInfo;
use crate::thermal::LinuxThermalSource;
use crate::procfs::SysConf;
use crate::process::LinuxProcessSource;
use crate::users::UserDb;
use btm_core::error::{ActionError, PrivilegeState};
use btm_core::providers::{ServiceAction, ServiceBackendId};
use btm_core::process::{ProcessGroup, ProcessRow};
use btm_core::traits::*;
use std::path::Path;
use std::sync::Arc;

/// Lets every consumer share one classifier.
struct SharedClassifier(Arc<dyn AppClassifier>);

impl AppClassifier for SharedClassifier {
    fn classify(&self, p: &ProcessRow, ctx: &ClassifyCtx<'_>) -> ProcessGroup {
        self.0.classify(p, ctx)
    }
}

struct LinuxPrivilege {
    euid: u32,
    client: Option<Arc<HelperClient>>,
}

fn service_verb(a: ServiceAction) -> Option<btm_ipc::ServiceVerb> {
    use btm_ipc::ServiceVerb as V;
    Some(match a {
        ServiceAction::Start => V::Start,
        ServiceAction::Stop => V::Stop,
        ServiceAction::Restart => V::Restart,
        ServiceAction::Reload => V::Reload,
        ServiceAction::Enable => V::Enable,
        ServiceAction::Disable => V::Disable,
        ServiceAction::Mask => V::Mask,
        ServiceAction::Unmask => V::Unmask,
        ServiceAction::ViewLogs => return None,
    })
}

impl LinuxPrivilege {
    fn helper(&self) -> Result<&Arc<HelperClient>, ActionError> {
        match (&self.client, self.euid) {
            (Some(c), e) if e != 0 => Ok(c),
            _ => Err(ActionError::new("helper", None, None, "no administrator helper is available")),
        }
    }
}

impl PrivilegeBroker for LinuxPrivilege {
    fn state(&self) -> PrivilegeState {
        match (&self.client, self.euid) {
            (_, 0) => PrivilegeState::Elevated,
            (Some(c), _) => c.state(),
            (None, _) => PrivilegeState::Standard,
        }
    }

    fn authenticate(&self) -> Result<(), ActionError> {
        match (&self.client, self.euid) {
            (_, 0) => Ok(()),
            (Some(c), _) => {
                c.begin_authentication();
                Ok(())
            }
            (None, _) => Err(ActionError::new("pkexec", None, None, "Administrator access is not available here.")),
        }
    }

    fn take_notice(&self) -> Option<String> {
        self.client.as_ref().and_then(|c| c.take_notice())
    }

    fn service_op(&self, backend: ServiceBackendId, unit: &str, action: ServiceAction) -> Result<(), ActionError> {
        let verb = service_verb(action).ok_or_else(|| ActionError::new("systemctl", None, None, "not an administrator action"))?;
        let backend = match backend {
            ServiceBackendId::Systemd => btm_ipc::ServiceBackendId::Systemd,
            ServiceBackendId::OpenRc => btm_ipc::ServiceBackendId::OpenRc,
            ServiceBackendId::Runit => btm_ipc::ServiceBackendId::Runit,
            ServiceBackendId::SysV => btm_ipc::ServiceBackendId::SysV,
        };
        self.helper()?.op(btm_ipc::Op::ServiceOp { backend, unit: unit.to_string(), verb })
    }
}

pub struct LinuxPlatform {
    fs: Fs,
    classifier: Arc<dyn AppClassifier>,
    euid: u32,
    live: bool,
    helper: Option<Arc<HelperClient>>,
    containers: Option<Arc<dyn ContainerProvider>>,
    services: Option<Selection>,
}

impl LinuxPlatform {
    /// The running machine.
    pub fn system() -> Self {
        Self::system_with_service_backend(None)
    }

    pub(crate) fn system_with_service_backend(requested: Option<&str>) -> Self {
        Self::new(Fs::system(), Arc::new(LinuxAppClassifier::system()), true, requested)
    }

    /// A recorded machine; actions are refused.
    pub fn recorded(fs: Fs) -> Self {
        let classifier = LinuxAppClassifier::new(fs.clone(), crate::desktop::DesktopIndex::default());
        LinuxPlatform::new(fs, Arc::new(classifier), false, None)
    }

    fn new(fs: Fs, classifier: Arc<dyn AppClassifier>, live: bool, requested: Option<&str>) -> Self {
        let euid = btm_ipc::unix::effective_uid();
        LinuxPlatform { fs, classifier, euid, live, helper: live.then(HelperClient::new), containers: None, services: live.then(|| services::select(requested)) }
    }

    pub fn with_containers(mut self, provider: Option<Arc<dyn ContainerProvider>>) -> Self {
        self.containers = provider;
        self
    }

    fn reader(&self) -> Option<Arc<dyn PrivilegedReader>> {
        self.helper.clone().map(|h| h as Arc<dyn PrivilegedReader>)
    }
}

impl Platform for LinuxPlatform {
    fn container_provider(&self) -> Option<Arc<dyn ContainerProvider>> { self.containers.clone() }
    fn name(&self) -> &'static str {
        "linux"
    }

    fn capabilities(&self) -> PlatformCaps {
        PlatformCaps { services: self.live, startup: self.live, ..PlatformCaps::default() }
    }

    fn cpu(&self) -> Option<Box<dyn CpuSource>> {
        Some(Box::new(LinuxCpuSource::new(self.fs.clone())))
    }
    fn memory(&self) -> Option<Box<dyn MemorySource>> {
        Some(Box::new(LinuxMemorySource::new(self.fs.clone()).with_privileged(self.reader())))
    }
    fn gpus(&self) -> Vec<Box<dyn GpuSource>> {
        let source = LinuxGpuSource::new(self.fs.clone());
        vec![Box::new(if self.live { source.with_nvml() } else { source })]
    }
    fn npus(&self) -> Vec<Box<dyn NpuSource>> {
        vec![Box::new(LinuxNpuSource::new(self.fs.clone()))]
    }
    fn disks(&self) -> Option<Box<dyn DiskSource>> {
        Some(Box::new(LinuxDiskSource::new(self.fs.clone())))
    }
    fn extras_providers(&self) -> Vec<Box<dyn btm_core::extras::DeviceExtrasProvider>> {
        if !self.live {
            return Vec::new();
        }
        vec![Box::new(NetworkExtras::new(self.fs.clone())), Box::new(SmartExtras::new())]
    }
    fn networks(&self) -> Option<Box<dyn NetworkSource>> {
        Some(Box::new(LinuxNetworkSource::new(self.fs.clone())))
    }
    fn energy(&self) -> Option<Box<dyn EnergySource>> {
        Some(Box::new(LinuxEnergySource::new(self.fs.clone()).with_privileged(self.reader())))
    }
    fn thermals(&self) -> Option<Box<dyn ThermalSource>> {
        Some(Box::new(LinuxThermalSource::new(self.fs.clone())))
    }

    fn processes(&self) -> Box<dyn ProcessSource> {
        let source = LinuxProcessSource::new(
            self.fs.clone(),
            SysConf::system(),
            UserDb::load(Path::new("/etc/passwd")),
        );
        Box::new(source.with_classifier(self.classifier.clone()).with_privileged(self.reader()))
    }

    fn process_controller(&self) -> Box<dyn ProcessController> {
        if self.live {
            Box::new(LinuxController::new(self.fs.clone()).with_helper(self.helper.clone()))
        } else {
            Box::new(LinuxController::read_only(self.fs.clone()))
        }
    }

    fn service_provider(&self) -> Option<Box<dyn ServiceProvider>> {
        self.services.as_ref().and_then(Selection::provider)
    }

    fn service_unavailable(&self) -> Option<String> {
        self.services.as_ref().and_then(|s| s.reason.clone())
    }

    #[cfg(feature = "systemd-journal")]
    fn journal_provider(&self) -> Option<Arc<dyn JournalProvider>> {
        (self.live && btm_ipc::journal::systemd_booted()).then(|| {
            Arc::new(crate::journal::LinuxJournal {
                helper: self.helper.clone().filter(|_| self.euid != 0),
            }) as Arc<dyn JournalProvider>
        })
    }

    fn cron_provider(&self) -> Option<Arc<dyn CronProvider>> {
        self.live.then(|| Arc::new(crate::cron::LinuxCron { helper: self.helper.clone(), euid: self.euid }) as Arc<dyn CronProvider>)
    }

    fn startup_provider(&self) -> Option<Box<dyn StartupProvider>> {
        self.live.then(|| Box::new(XdgStartup::system().with_systemd(self.services.as_ref().is_some_and(Selection::is_systemd))) as Box<dyn StartupProvider>)
    }

    fn disk_scanner(&self) -> Option<Box<dyn DiskScanProvider>> {
        self.live.then(|| Box::new(crate::diskscan::LinuxDiskScanner::default()) as Box<dyn DiskScanProvider>)
    }
    fn folder_picker(&self) -> Option<Box<dyn FolderPicker>> {
        self.live.then(|| Box::new(crate::folder_picker::LinuxFolderPicker) as Box<dyn FolderPicker>)
    }
    fn system_confirm(&self) -> Option<Box<dyn SystemConfirm>> {
        self.live.then(|| Box::new(crate::system_confirm::LinuxSystemConfirm) as Box<dyn SystemConfirm>)
    }
    fn port_provider(&self) -> Option<Box<dyn PortProvider>> {
        Some(Box::new(LinuxPorts::new(self.fs.clone()).with_privileged(self.reader())))
    }

    fn system_info_provider(&self) -> Option<Box<dyn SystemInfoProvider>> {
        self.live.then(|| Box::new(LinuxSysInfo::new(self.fs.clone())) as Box<dyn SystemInfoProvider>)
    }

    fn task_launcher(&self) -> Option<Box<dyn TaskLauncher>> {
        self.live.then(|| Box::new(LinuxLauncher) as Box<dyn TaskLauncher>)
    }

    fn app_classifier(&self) -> Box<dyn AppClassifier> {
        Box::new(SharedClassifier(self.classifier.clone()))
    }

    fn app_icons(&self) -> Option<Box<dyn AppIcons>> {
        self.live.then(|| Box::new(LinuxAppIcons::system()) as Box<dyn AppIcons>)
    }

    fn privilege(&self) -> Box<dyn PrivilegeBroker> {
        Box::new(LinuxPrivilege { euid: self.euid, client: self.helper.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::demand::Demand;
    use std::time::Instant;

    #[test]
    fn live_platform_lists_this_process() {
        let platform = LinuxPlatform::system();
        assert_eq!(platform.name(), "linux");
        assert_eq!(platform.service_provider().is_some(), platform.service_unavailable().is_none());
        assert!(platform.task_launcher().is_some());
        let recorded = LinuxPlatform::recorded(Fs::fixture(Path::new("/nonexistent")));
        assert!(recorded.service_provider().is_none());
        assert!(recorded.task_launcher().is_none());
        let mut procs = platform.processes();
        let snap = procs.tick(Instant::now(), 0.0, &Demand::default());
        let me = std::process::id();
        assert!(snap.rows.iter().any(|r| r.key.pid == me));
    }
}
