//! The platform pieces the UI talks to directly (actions and on-demand details); metric collection
//! stays on the collector thread.
use btm_core::traits::*;

pub struct Backend {
    pub service_unavailable: Option<String>,
    pub controller: Box<dyn ProcessController>,
    pub details: Box<dyn ProcessSource>,
    pub services: Option<Box<dyn ServiceProvider>>,
    pub journal: Option<std::sync::Arc<dyn JournalProvider>>,
    pub containers: Option<std::sync::Arc<dyn ContainerProvider>>,
    pub cron: Option<std::sync::Arc<dyn CronProvider>>,
    pub disk: Option<std::sync::Arc<dyn DiskScanProvider>>,
    pub picker: Option<std::sync::Arc<dyn FolderPicker>>,
    pub confirm: Option<std::sync::Arc<dyn SystemConfirm>>,
    pub startup: Option<Box<dyn StartupProvider>>,
    pub sysinfo: Option<Box<dyn SystemInfoProvider>>,
    pub privilege: Box<dyn PrivilegeBroker>,
    pub launcher: Option<Box<dyn TaskLauncher>>,
    pub icons: Option<Box<dyn AppIcons>>,
}

impl Backend {
    pub fn from_platform(p: &dyn Platform) -> Backend {
        Backend {
            service_unavailable: p.service_unavailable(),
            controller: p.process_controller(),
            details: p.processes(),
            services: p.service_provider(),
            journal: p.journal_provider(),
            containers: p.container_provider(),
            cron: p.cron_provider(),
            disk: p.disk_scanner().map(std::sync::Arc::from),
            picker: p.folder_picker().map(std::sync::Arc::from),
            confirm: p.system_confirm().map(std::sync::Arc::from),
            startup: p.startup_provider(),
            sysinfo: p.system_info_provider(),
            privilege: p.privilege(),
            launcher: p.task_launcher(),
            icons: p.app_icons(),
        }
    }
}
