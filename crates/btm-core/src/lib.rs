//! `btm-core`: the OS-independent heart of Bowser's Task Manager.
//!
//! No Slint, no OS crates, no I/O beyond what callers hand in.
#![allow(clippy::neg_cmp_op_on_partial_ord)]
pub mod cron;
pub mod demand;
pub mod container_tree;
pub mod diskmap;
pub mod error;
pub mod heat;
pub mod history;
pub mod journal;
pub mod logaxis;
pub mod model;
pub mod process;
pub mod providers;
pub mod settings;
pub mod snapshot;
pub mod traits;
pub mod extras;
pub mod tree;
pub mod units;
pub mod window;

pub use demand::{Demand, DetailSection, Tab};
pub use error::{ActionError, Allowed, Hint, PrivilegeState};
pub use model::{
    CoreClass, Device, DeviceId, DeviceKind, GpuEngine, Group, InfoField, Sample, Scale,
    SeriesDesc, SeriesId, Unit,
};
pub use process::{Pid, ProcKey, ProcessGroup, ProcessRow, ProcessSnapshot};
pub use extras::{DeviceExtras, DeviceExtrasProvider, ExtraTable, Verdict};
pub use snapshot::Snapshot;
