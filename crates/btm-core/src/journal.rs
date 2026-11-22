//! Journal queries and results shared by the provider and the administrator helper.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalFilter {
    pub priority: u8,
    pub hours: u8,
}

impl JournalFilter {
    pub const HOURS: [u8; 6] = [1, 2, 4, 8, 24, 48];
    pub const LEVELS: [&'static str; 8] = [
        "Emergency", "Alert", "Critical", "Error", "Warning", "Notice", "Info", "Debug",
    ];

    pub fn is_valid(self) -> bool {
        usize::from(self.priority) < Self::LEVELS.len() && Self::HOURS.contains(&self.hours)
    }
}

impl Default for JournalFilter {
    fn default() -> Self {
        Self { priority: 4, hours: 1 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub epoch_secs: u64,
    pub priority: u8,
    pub source: String,
    pub message: String,
    pub pid: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JournalBatch {
    pub entries: Vec<JournalEntry>,
    pub truncated: bool,
}
