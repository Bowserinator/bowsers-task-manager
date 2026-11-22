//! Deterministic synthetic machine, fake providers and the JSONL recorder/replayer.
pub mod controller;
mod containers;
pub mod diskscan;
pub mod extras;
pub mod machine;
pub mod processes;
pub mod providers;
pub mod replay;
pub mod rng;
pub mod source;

use btm_core::error::PrivilegeState;
use btm_core::model::Device;
use btm_core::process::Pid;
use btm_core::traits::*;
use controller::FakeController;
use providers::*;
use source::FakeSource;

pub struct FakePlatform {
    seed: u64,
    privilege: PrivilegeState,
    with_services: bool,
    containers: Option<std::sync::Arc<containers::FakeContainers>>,
    cpus: usize,
}

impl FakePlatform {
    pub fn new(seed: u64) -> Self {
        FakePlatform { seed, privilege: PrivilegeState::Standard, with_services: true, containers: Some(std::sync::Arc::new(containers::FakeContainers::new(seed))), cpus: machine::LOGICAL_CPUS }
    }
    /// Simulate a container without systemd (Services tab hidden).
    pub fn without_services(mut self) -> Self {
        self.with_services = false;
        self
    }
    /// Number of logical processors the fake CPU exposes.
    pub fn with_cpus(mut self, cpus: usize) -> Self {
        self.cpus = cpus.max(1);
        self
    }
    pub fn seed(&self) -> u64 {
        self.seed
    }
    /// Every device of the machine in sidebar order.
    pub fn devices(&self) -> Vec<Device> {
        self.machine().all_devices()
    }
    fn machine(&self) -> machine::Machine {
        machine::build_with(self.cpus)
    }
    fn src(&self, devs: Vec<Device>) -> FakeSource {
        FakeSource::new(self.seed, devs)
    }
}

impl Platform for FakePlatform {
    fn container_provider(&self) -> Option<std::sync::Arc<dyn ContainerProvider>> {
        self.containers.clone().map(|p| p as std::sync::Arc<dyn ContainerProvider>)
    }
    fn name(&self) -> &'static str {
        "fake"
    }
    fn capabilities(&self) -> PlatformCaps {
        PlatformCaps { services: self.with_services, startup: true, privileged_helper: false, always_on_top: true, tray: false }
    }
    fn cpu(&self) -> Option<Box<dyn CpuSource>> {
        Some(Box::new(self.src(self.machine().cpu)))
    }
    fn memory(&self) -> Option<Box<dyn MemorySource>> {
        Some(Box::new(self.src(self.machine().memory)))
    }
    fn gpus(&self) -> Vec<Box<dyn GpuSource>> {
        vec![Box::new(self.src(self.machine().gpus))]
    }
    fn npus(&self) -> Vec<Box<dyn NpuSource>> {
        vec![Box::new(self.src(self.machine().npus))]
    }
    fn disks(&self) -> Option<Box<dyn DiskSource>> {
        Some(Box::new(self.src(self.machine().disks)))
    }
    fn networks(&self) -> Option<Box<dyn NetworkSource>> {
        Some(Box::new(self.src(self.machine().networks)))
    }
    fn energy(&self) -> Option<Box<dyn EnergySource>> {
        Some(Box::new(self.src(self.machine().energy).estimated(true)))
    }
    fn thermals(&self) -> Option<Box<dyn ThermalSource>> {
        Some(Box::new(self.src(self.machine().thermals)))
    }
    fn processes(&self) -> Box<dyn ProcessSource> {
        Box::new(processes::FakeProcessSource::new(self.seed))
    }
    fn process_controller(&self) -> Box<dyn ProcessController> {
        let table: Vec<(Pid, Pid)> = processes::parent_table(self.seed);
        let c = FakeController::new(&table);
        // Dev switch for exercising the error dialogs: BTM_FAKE_FAIL=eperm|esrch|einval|partial
        if let Ok(v) = std::env::var("BTM_FAKE_FAIL") {
            c.set_fail_mode(controller::FailMode::parse(&v));
        }
        Box::new(c)
    }
    fn service_provider(&self) -> Option<Box<dyn ServiceProvider>> {
        self.with_services.then(|| Box::new(FakeServices::new(self.seed)) as Box<dyn ServiceProvider>)
    }
    fn startup_provider(&self) -> Option<Box<dyn StartupProvider>> {
        Some(Box::new(FakeStartup::new()))
    }
    fn port_provider(&self) -> Option<Box<dyn PortProvider>> {
        Some(Box::new(FakePorts::new(self.seed)))
    }
    fn system_info_provider(&self) -> Option<Box<dyn SystemInfoProvider>> {
        Some(Box::new(FakeSystemInfo))
    }
    fn disk_scanner(&self) -> Option<Box<dyn DiskScanProvider>> { Some(Box::new(diskscan::FakeDiskScanner::new(self.seed))) }
    fn folder_picker(&self) -> Option<Box<dyn FolderPicker>> { Some(Box::new(diskscan::FakeFolderPicker)) }
    fn app_classifier(&self) -> Box<dyn AppClassifier> {
        Box::new(FakeClassifier)
    }
    fn extras_providers(&self) -> Vec<Box<dyn btm_core::extras::DeviceExtrasProvider>> {
        vec![Box::new(extras::FakeExtras)]
    }
    fn privilege(&self) -> Box<dyn PrivilegeBroker> {
        Box::new(FakePrivilege::new(self.privilege))
    }
    fn task_launcher(&self) -> Option<Box<dyn TaskLauncher>> {
        Some(Box::new(FakeLauncher))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_exposes_every_category() {
        let p = FakePlatform::new(1);
        assert!(p.cpu().is_some() && p.memory().is_some() && p.disks().is_some());
        assert!(p.networks().is_some() && p.energy().is_some() && p.thermals().is_some());
        assert_eq!(p.gpus().len(), 1);
        assert!(p.service_provider().is_some());
        assert!(p.without_services().service_provider().is_none());
    }
}
