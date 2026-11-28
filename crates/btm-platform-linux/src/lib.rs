//! Linux collectors, controllers and providers.
//!
//! Collectors read through [`Fs`] so they can be tested against recorded machines.
use btm_core::traits::Platform;

pub mod classifier;
pub mod controller;
pub mod core_usage;
mod cron;
pub mod cpu;
pub mod delta;
pub mod desktop;
pub mod details;
pub mod disk;
pub mod diskscan;
pub mod folder_picker;
pub mod drm;
pub mod edid;
pub mod energy;
pub mod error;
pub mod fs;
pub mod gpu;
pub mod helper;
pub mod icons;
#[cfg(feature = "systemd-journal")]
mod journal;
pub mod launcher;
pub mod lazy;
pub mod locale;
pub mod memory;
pub mod net_extras;
pub mod network;
pub mod npu;
pub mod nvml;
pub mod packages;
pub mod parse;
pub mod platform;
pub mod ports;
pub mod probe;
pub mod process;
pub mod procnet;
pub mod procfs;
pub mod services;
pub mod smart;
pub mod smbios;
pub mod startup;
pub mod sysinfo;
pub mod system_confirm;
pub mod thermal;
pub mod users;

pub use classifier::LinuxAppClassifier;
pub use controller::LinuxController;
pub use error::{CollectError, CollectResult};
pub use fs::Fs;
pub use platform::LinuxPlatform;
pub use process::{LinuxProcessSource, ProcessOptions};

/// The running machine.
pub fn detect() -> Result<Box<dyn Platform>, String> {
    detect_with_containers(None)
}

pub fn detect_with_containers(provider: Option<std::sync::Arc<dyn btm_core::traits::ContainerProvider>>) -> Result<Box<dyn Platform>, String> {
    detect_with_services(provider, None)
}

pub fn detect_with_services(provider: Option<std::sync::Arc<dyn btm_core::traits::ContainerProvider>>, requested: Option<&str>) -> Result<Box<dyn Platform>, String> {
    if !std::path::Path::new("/proc/self/stat").exists() {
        return Err("/proc is not mounted".to_string());
    }
    Ok(Box::new(LinuxPlatform::system_with_service_backend(requested).with_containers(provider)))
}

/// A machine recorded under `root`, laid out as described by [`Fs::fixture`].
pub fn detect_recorded(root: &std::path::Path) -> Result<Box<dyn Platform>, String> {
    let fs = Fs::fixture(root);
    if !fs.proc_exists("stat") {
        return Err(format!("{} holds no recorded machine", root.display()));
    }
    Ok(Box::new(LinuxPlatform::recorded(fs)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn detects_the_running_machine() {
        assert_eq!(super::detect().unwrap().name(), "linux");
    }

    #[test]
    fn rejects_a_directory_without_a_recording() {
        let dir = tempfile::tempdir().unwrap();
        assert!(super::detect_recorded(dir.path()).is_err());
    }
}
