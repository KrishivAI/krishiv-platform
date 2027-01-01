// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the service needs of the workspace's storage and of `platformd`.

use std::pin::Pin;

use krishiv_notebook_format::CellId;

use crate::{FilePlace, KernelOrder, OutputStore, ReadVersion, Ticket, Writer};

/// The answer of a [`NotebookFiles`] call.
pub type FilesFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, FilesError>> + Send + 'a>>;

/// The notebooks and outputs a ticket reaches.
///
/// The service has checked the ticket, its right and the file of the path before it calls. What the ticket cannot know
/// is the implementation's to refuse: that the file is still there, and that the person may still reach it.
pub trait NotebookFiles: Send + Sync {
    /// The bytes of the ticket's notebook, at most `limit`. The size is looked at before anything is loaded.
    fn open<'a>(
        &'a self,
        ticket: &'a Ticket,
        version: &'a VersionName,
        limit: usize,
    ) -> FilesFuture<'a, OpenedFile>;

    /// Whether [`NotebookFiles::save`] can save anything. Where it cannot, every notebook is read-only.
    fn saves(&self) -> bool {
        true
    }

    /// Saves the notebook if its current version still has the token `base` and the ticket's generation is still the
    /// person's hold, both decided where the version is written. Answers the new version's token.
    fn save<'a>(
        &'a self,
        ticket: &'a Ticket,
        base: &'a str,
        bytes: Vec<u8>,
    ) -> FilesFuture<'a, String>;

    /// The stored outputs of the ticket's person for the ticket's notebook, and of nobody else.
    fn outputs<'a>(&'a self, ticket: &'a Ticket) -> FilesFuture<'a, Box<dyn OutputStore>>;

    /// Whether the run that wrote a cell's outputs is over. A run this relay does not know is over.
    fn ended(&self, ticket: &Ticket, cell: &CellId, order: &KernelOrder) -> bool;
}

/// A notebook as it lies in the storage.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenedFile {
    /// Where it is and who wrote this version.
    pub place: FilePlace,
    /// Which version it is.
    pub version: ReadVersion,
    /// Its content.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for OpenedFile {
    /// The size in place of the content: code never reaches a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedFile")
            .field("version", &self.version)
            .field("bytes", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// The version of a notebook that a read names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VersionName {
    /// The current one.
    #[default]
    Head,
    /// `s<n>`: the catalog's version number `n`.
    Numbered(u64),
    /// `x<id>`: a version the storage kept, by the storage's id.
    Stored(String),
}

impl VersionName {
    /// The longest storage id that is taken.
    const MAX_ID: usize = 128;

    /// The version of a `version` parameter, or `None` for a text that names none.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(number) = text.strip_prefix('s') {
            // `parse` alone would also take a sign.
            return number
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| number.parse().ok())
                .flatten()
                .map(Self::Numbered);
        }
        let id = text.strip_prefix('x')?;
        let fits = (1..=Self::MAX_ID).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        fits.then(|| Self::Stored(id.to_owned()))
    }
}

/// Why a notebook is not read or saved.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FilesError {
    /// There is no such file, or the person may not reach it: both answers are the same.
    #[error("the notebook was not found")]
    NotFound,
    /// The version was there once and its bytes are gone.
    #[error("the version is gone")]
    VersionGone,
    /// The notebook has a newer version than the one the save is based on.
    #[error("the notebook has a newer version")]
    Changed {
        /// Who wrote the newer version, if it is known.
        by: Option<Writer>,
        /// When, in RFC 3339, if it is known.
        at: Option<String>,
    },
    /// Somebody else, or the same person in another window, holds the notebook now.
    #[error("the notebook is being edited elsewhere")]
    BeingEdited,
    /// The save would take the schema past its storage quota.
    #[error("the storage quota is full")]
    OverQuota,
    /// Larger than the limit of the read.
    #[error("the notebook has {bytes} bytes")]
    TooLarge {
        /// Its size.
        bytes: usize,
    },
    /// The storage or `platformd` does not answer.
    #[error("the storage is not available")]
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_a_number_or_a_storage_id() {
        assert_eq!(VersionName::parse("s12"), Some(VersionName::Numbered(12)));
        let stored = VersionName::Stored("3sL4-kq_j.Z".into());
        assert_eq!(VersionName::parse("x3sL4-kq_j.Z"), Some(stored));
        let long = format!("x{}", "a".repeat(129));
        for text in [
            "", "s", "s+1", "s-1", "x", "12", "head", "x../a", "xa b", &long,
        ] {
            assert_eq!(VersionName::parse(text), None, "{text}");
        }
    }
}
