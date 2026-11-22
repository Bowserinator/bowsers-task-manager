//! Local journal access, with the helper used only for administrator reads.
use crate::helper::HelperClient;
use btm_core::journal::{JournalBatch, JournalFilter};
use btm_core::traits::{JournalProvider, Result, SourceError};
use std::sync::Arc;

pub(crate) struct LinuxJournal {
    pub(crate) helper: Option<Arc<HelperClient>>,
}

impl JournalProvider for LinuxJournal {
    fn read(&self, filter: JournalFilter, elevated: bool) -> Result<JournalBatch> {
        if let Some(helper) = self.helper.as_ref().filter(|_| elevated) {
            return helper.journal(filter).map_err(SourceError);
        }
        btm_ipc::journal::read(filter).map_err(|e| SourceError(e.to_string()))
    }
}
