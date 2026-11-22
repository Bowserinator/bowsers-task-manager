use btm_core::traits::Platform;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformChoice {
    /// The real platform for this OS.
    Auto,
    /// `cpus` overrides the number of logical processors of the fake machine.
    Fake { seed: u64, cpus: Option<usize> },
    Replay(PathBuf),
    /// A machine recorded by `cargo xtask record-fixture`, read through the Linux collectors.
    Recorded(PathBuf),
}

#[derive(Debug, thiserror::Error)]
pub enum DetectError {
    /// The real platform cannot be used on this machine.
    #[error("{0}")]
    NotImplemented(String),
    #[error("{0}")]
    Replay(String),
}

pub fn detect(choice: &PlatformChoice) -> Result<Box<dyn Platform>, DetectError> {
    detect_with_services(choice, None)
}

pub fn service_backend(flag: Option<&str>) -> Result<Option<String>, DetectError> {
    let value = flag.map(str::to_string).or_else(|| std::env::var_os("BTM_SERVICE_BACKEND").map(|s| s.to_string_lossy().into_owned()));
    if let Some(v) = value.as_deref() {
        if !matches!(v, "systemd" | "openrc" | "runit" | "sysv" | "none") {
            return Err(DetectError::NotImplemented(format!("Unknown service backend {v:?}; use systemd, openrc, runit, sysv, or none")));
        }
    }
    Ok(value)
}

pub fn detect_with_services(choice: &PlatformChoice, backend: Option<&str>) -> Result<Box<dyn Platform>, DetectError> {
    match choice {
        PlatformChoice::Fake { seed, cpus } => {
            let p = btm_platform_fake::FakePlatform::new(*seed);
            Ok(Box::new(match cpus {
                Some(n) => p.with_cpus(*n),
                None => p,
            }))
        }
        PlatformChoice::Replay(p) => btm_platform_fake::replay::ReplayPlatform::open(p)
            .map(|r| Box::new(r) as Box<dyn Platform>)
            .map_err(DetectError::Replay),
        PlatformChoice::Recorded(root) => recorded(root),
        PlatformChoice::Auto => auto(backend),
    }
}

#[cfg(target_os = "linux")]
fn recorded(root: &std::path::Path) -> Result<Box<dyn Platform>, DetectError> {
    btm_platform_linux::detect_recorded(root).map_err(DetectError::NotImplemented)
}

#[cfg(not(target_os = "linux"))]
fn recorded(_root: &std::path::Path) -> Result<Box<dyn Platform>, DetectError> {
    Err(DetectError::NotImplemented("recorded machines need the Linux collectors".into()))
}

#[cfg(target_os = "linux")]
fn auto(backend: Option<&str>) -> Result<Box<dyn Platform>, DetectError> {
    #[cfg(feature = "containers")]
    let provider = btm_containers::Provider::new().ok().map(|p| std::sync::Arc::new(p) as std::sync::Arc<dyn btm_core::traits::ContainerProvider>);
    #[cfg(not(feature = "containers"))]
    let provider = None;
    btm_platform_linux::detect_with_services(provider, backend).map_err(DetectError::NotImplemented)
}

#[cfg(not(target_os = "linux"))]
fn auto(_backend: Option<&str>) -> Result<Box<dyn Platform>, DetectError> {
    Err(DetectError::NotImplemented("no platform implementation for this OS; use --fake".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_choice_works() {
        assert_eq!(detect(&PlatformChoice::Fake { seed: 1, cpus: None }).unwrap().name(), "fake");
        assert!(detect(&PlatformChoice::Replay("/nonexistent/x.jsonl".into())).is_err());
        assert!(detect(&PlatformChoice::Recorded("/nonexistent".into())).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn auto_is_the_linux_platform() {
        assert_eq!(detect(&PlatformChoice::Auto).unwrap().name(), "linux");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn auto_reports_clearly_elsewhere() {
        assert!(detect(&PlatformChoice::Auto).is_err());
    }
}
