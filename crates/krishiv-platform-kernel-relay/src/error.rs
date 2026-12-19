// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Why an output is not stored, a stored one not read, or a notebook not opened or saved.

use krishiv_notebook_format::FormatError;

use crate::{MAX_BODY_BYTES, MAX_CELL_BYTES, MAX_OPENED_BYTES, STORED_FORMAT};

/// A notebook that is not opened or not saved. The text never quotes the notebook.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum NotebookError {
    /// Larger than [`MAX_OPENED_BYTES`]: it is not even parsed.
    #[error("the notebook has {bytes} bytes; at most {MAX_OPENED_BYTES} can be opened")]
    TooLarge {
        /// Its size.
        bytes: usize,
    },
    /// Not a notebook, or one that cannot be saved.
    #[error(transparent)]
    Format(#[from] FormatError),
}

/// An output that is refused. The text names the rule, never what the cell holds.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OutputError {
    /// The body is larger than [`MAX_BODY_BYTES`].
    #[error("the body has more than {MAX_BODY_BYTES} bytes")]
    BodyTooLarge,
    /// The outputs alone are larger than [`MAX_CELL_BYTES`]. The page then stores `too_large` without outputs.
    #[error("the outputs have more than {MAX_CELL_BYTES} bytes")]
    OutputsTooLarge,
    /// Not JSON, or a field that is missing, unknown or of another type.
    #[error("the output does not have the expected fields (line {line}, column {column})")]
    Shape {
        /// The line of the body, from 1.
        line: usize,
        /// The column in that line.
        column: usize,
    },
    /// The fields are there, but a rule between them is broken.
    #[error("{0}")]
    Rule(&'static str),
    /// A stored object of a newer release.
    #[error("the stored outputs have format {format}; this release reads up to {STORED_FORMAT}")]
    NewerFormat {
        /// The object's format.
        format: u64,
    },
}

impl OutputError {
    /// The error of a JSON text. `serde_json`'s own text can quote a value of the cell, so only the place is kept.
    pub(crate) fn shape(e: &serde_json::Error) -> Self {
        Self::Shape {
            line: e.line(),
            column: e.column(),
        }
    }
}
