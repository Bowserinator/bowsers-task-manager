//! Errors raised while collecting data from the machine.
use btm_core::traits::SourceError;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    /// A file or directory could not be read.
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    /// A file was read but its contents were not in the expected format.
    #[error("cannot parse {what}: {detail}")]
    Parse { what: String, detail: String },
}

impl CollectError {
    pub fn io(path: &Path, source: io::Error) -> Self {
        CollectError::Io { path: path.to_path_buf(), source }
    }

    pub fn parse(what: impl Into<String>, detail: impl Into<String>) -> Self {
        CollectError::Parse { what: what.into(), detail: detail.into() }
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, CollectError::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
    }

    pub fn is_permission_denied(&self) -> bool {
        matches!(
            self,
            CollectError::Io { source, .. } if source.kind() == io::ErrorKind::PermissionDenied
        )
    }
}

/// Falling back to a default for reads that are allowed to fail.
pub trait OrDefaultLogged<T> {
    /// The value, or the default if the read failed. Failures other than a missing file are
    /// logged at debug level so a silently empty result can be diagnosed.
    fn or_default_logged(self) -> T;
}

impl<T: Default> OrDefaultLogged<T> for CollectResult<T> {
    fn or_default_logged(self) -> T {
        match self {
            Ok(v) => v,
            Err(e) => {
                if !e.is_not_found() {
                    tracing::debug!("{e}");
                }
                T::default()
            }
        }
    }
}

impl From<CollectError> for SourceError {
    fn from(e: CollectError) -> Self {
        SourceError(e.to_string())
    }
}

pub type CollectResult<T> = Result<T, CollectError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_io_errors() {
        let missing = CollectError::io(Path::new("/x"), io::ErrorKind::NotFound.into());
        assert!(missing.is_not_found() && !missing.is_permission_denied());
        let denied = CollectError::io(Path::new("/x"), io::ErrorKind::PermissionDenied.into());
        assert!(denied.is_permission_denied() && !denied.is_not_found());
        assert!(!CollectError::parse("stat", "short").is_not_found());
    }
}
