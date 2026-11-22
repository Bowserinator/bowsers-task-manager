//! `detect()` and the collector scheduler.
pub mod detect;
pub mod extras;
pub mod scheduler;

pub use detect::{detect, detect_with_services, service_backend, DetectError, PlatformChoice};
pub use scheduler::{CollectorCore, CollectorHandle, SnapshotReader};
