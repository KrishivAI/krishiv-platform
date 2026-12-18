// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Why a notebook is not read, not saved, or opens read-only.

use crate::{FORMAT_VERSION, MAX_SAVED_BYTES};

/// Why a notebook that can be read cannot be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReadOnly {
    /// The file is larger than [`MAX_SAVED_BYTES`].
    TooLarge {
        /// The file's size.
        bytes: usize,
    },
    /// `metadata.krishiv.format_version` is newer than [`FORMAT_VERSION`].
    NewerFormat {
        /// The file's version.
        version: u64,
    },
}

impl std::fmt::Display for ReadOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { bytes } => {
                write!(
                    f,
                    "the notebook has {bytes} bytes; at most {MAX_SAVED_BYTES} can be saved"
                )
            }
            Self::NewerFormat { version } => write!(
                f,
                "the notebook was written by a newer version of Krishiv (format {version}; this one knows {FORMAT_VERSION})"
            ),
        }
    }
}

/// A notebook that cannot be read or saved. The text names places in the file, never what is written there.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FormatError {
    /// The bytes are not a notebook of nbformat 4.4 or later, or a part of it has the wrong shape.
    #[error("{0}")]
    Invalid(String),
    /// The notebook to save is larger than [`MAX_SAVED_BYTES`].
    #[error("the notebook would have {bytes} bytes; at most {MAX_SAVED_BYTES} can be saved")]
    TooLarge {
        /// The size it would have.
        bytes: usize,
    },
    /// The notebook opens read-only.
    #[error("{0}")]
    ReadOnly(ReadOnly),
    /// The cells have no ids of their own yet: [`crate::Document::give_new_ids`] comes first.
    #[error("the notebook's cells have no valid, unique ids")]
    NoCellIds,
}

impl FormatError {
    /// The error class the caller answers with.
    #[must_use]
    pub const fn class(&self) -> &'static str {
        match self {
            Self::TooLarge { .. } | Self::ReadOnly(ReadOnly::TooLarge { .. }) => {
                "KRISHIV_NOTEBOOK_TOO_LARGE"
            }
            Self::Invalid(_) | Self::ReadOnly(ReadOnly::NewerFormat { .. }) | Self::NoCellIds => {
                "KRISHIV_NOTEBOOK_INVALID"
            }
        }
    }
}

/// An [`FormatError::Invalid`] with this text.
pub(crate) fn invalid(text: impl Into<String>) -> FormatError {
    FormatError::Invalid(text.into())
}
