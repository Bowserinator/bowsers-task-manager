//! Details about one device that are too slow or too large to collect every tick.
use crate::error::PrivilegeState;
use crate::model::{Device, InfoField};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Overall condition of a device, shown as a coloured badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Good,
    Caution,
    Failing,
    Unknown,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Good => "Good",
            Verdict::Caution => "Caution",
            Verdict::Failing => "Bad",
            Verdict::Unknown => "Unknown",
        }
    }
}

/// A titled table of rows, such as the attribute list of a drive.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtraTable {
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Slow-to-read details of a device, merged into its page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceExtras {
    pub fields: Vec<InfoField>,
    pub tables: Vec<ExtraTable>,
    pub verdict: Option<Verdict>,
    /// Why details are missing or incomplete, for example a drive that needs administrator rights.
    pub notice: Option<String>,
}

impl DeviceExtras {
    pub fn notice(text: impl Into<String>) -> Self {
        DeviceExtras { notice: Some(text.into()), ..Default::default() }
    }
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.tables.is_empty() && self.verdict.is_none() && self.notice.is_none()
    }
}

/// Reads [`DeviceExtras`] off the collector thread, only for the device the user is looking at.
pub trait DeviceExtrasProvider: Send {
    fn handles(&self, device: &Device) -> bool;
    /// How long a result stays fresh while the device remains selected.
    fn ttl(&self, device: &Device) -> Duration;
    fn read(&mut self, device: &Device, privilege: PrivilegeState) -> DeviceExtras;
}
