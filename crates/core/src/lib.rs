//! Everything Foldback does to a disk or a repository, with no UI in it.

pub mod actions;
pub mod archive;
pub mod compare;
pub mod git;
pub mod journal;
pub mod listing;
pub mod ops;
pub mod paths;
pub mod reclaim;
pub mod rename;
pub mod search;
pub mod size;
pub mod vault;

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{0} already exists")]
    Exists(PathBuf),
    #[error("{0} no longer exists")]
    Missing(PathBuf),
    #[error("{0} was changed after the operation, so undoing it would discard work")]
    Changed(PathBuf),
    #[error("cannot put {0} inside itself")]
    IntoItself(PathBuf),
    #[error("cancelled, everything was put back")]
    Cancelled,
    #[error("{0}")]
    Refused(String),
    #[error("git: {0}")]
    Git(#[from] git2::Error),
    #[error("journal: {0}")]
    Journal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) trait IoCtx<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T>;
}

impl<T> IoCtx<T> for std::io::Result<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T> {
        self.map_err(|source| Error::Io { path: path.into(), source })
    }
}
