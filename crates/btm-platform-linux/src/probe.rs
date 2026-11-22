//! Turns what a collector found on disk into a `Probe` result with a reason the UI can show.
use crate::error::CollectError;
use btm_core::model::Device;
use btm_core::traits::Probe;

/// `Available` when at least one device was found, otherwise `Unsupported` with `reason`.
pub fn from_devices(devices: Vec<Device>, reason: &str) -> Probe {
    if devices.is_empty() {
        Probe::Unsupported(reason.to_string())
    } else {
        Probe::Available(devices)
    }
}

/// A source that cannot provide any device, with the reason the UI should show.
pub fn unsupported(reason: &str) -> Probe {
    Probe::Unsupported(reason.to_string())
}

/// A source that provides exactly one device.
pub fn single(device: Device) -> Probe {
    Probe::Available(vec![device])
}

/// Maps a failed read of a source named `feature` to the probe result the UI should show.
pub fn from_error(feature: &str, err: &CollectError) -> Probe {
    if err.is_permission_denied() {
        Probe::NeedsPrivilege(feature.to_string())
    } else if err.is_not_found() {
        Probe::Unsupported(format!("{feature} is not provided by this system"))
    } else {
        Probe::Unsupported(format!("{feature} could not be read: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::path::Path;

    #[test]
    fn errors_map_to_reasons() {
        let denied = CollectError::io(Path::new("/x"), ErrorKind::PermissionDenied.into());
        let p = from_error("RAPL energy", &denied);
        assert!(matches!(p, Probe::NeedsPrivilege(f) if f == "RAPL energy"));
        let missing = CollectError::io(Path::new("/x"), ErrorKind::NotFound.into());
        let p = from_error("NPU", &missing);
        assert!(matches!(p, Probe::Unsupported(r) if r.contains("NPU")));
        let other = CollectError::parse("stat", "short");
        let p = from_error("CPU", &other);
        assert!(matches!(p, Probe::Unsupported(r) if r.contains("short")));
    }

    #[test]
    fn helpers_build_probes() {
        assert!(matches!(unsupported("why"), Probe::Unsupported(r) if r == "why"));
    }

    #[test]
    fn no_devices_is_unsupported() {
        let p = from_devices(Vec::new(), "No GPU found");
        assert!(matches!(p, Probe::Unsupported(r) if r == "No GPU found"));
    }
}
