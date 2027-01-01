// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the relay answers for a notebook, and what it makes of one the page saves.

use krishiv_notebook_format::{Document, FormatError};
use serde::Serialize;
use serde_json::Value;

use crate::{MAX_OPENED_BYTES, NotebookError};

/// Where a file is and who wrote it, as `platformd` says it with the file's handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePlace {
    /// The file's id.
    pub file_id: String,
    /// The volume's full name.
    pub volume: String,
    /// The volume's id: what the catalog's file routes take.
    pub volume_id: String,
    /// The path in the volume.
    pub path: String,
    /// Who wrote the version, when the catalog knows.
    pub written_by: Option<Writer>,
    /// When it was written (RFC 3339).
    pub written_at: Option<String>,
}

/// The person who wrote a version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Writer {
    /// The person's id.
    pub id: String,
    /// The name to show.
    pub name: String,
}

/// Which version of the file was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadVersion {
    /// The current one, with the token the next save names.
    Head {
        /// The catalog's version token.
        token: String,
    },
    /// An earlier one. It has no token in the answer, so that no save can be based on it.
    Earlier,
}

/// Whether the outputs saved in the file itself are in the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedOutputs {
    /// They are left out, and [`NotebookView::stored_outputs`] says that there are some.
    LeftOut,
    /// The person asked to see them.
    Shown,
}

/// The answer to a read.
#[derive(Clone, PartialEq, Serialize)]
pub struct NotebookView {
    /// The file's id.
    pub file_id: String,
    /// The volume's full name.
    pub volume: String,
    /// The volume's id.
    pub volume_id: String,
    /// The path in the volume.
    pub path: String,
    /// The token of the current version; absent for an earlier one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_token: Option<String>,
    /// The file's size in bytes.
    pub size: usize,
    /// The file came with outputs or widget state of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stored_outputs: bool,
    /// The page cannot save this: an earlier version, a file that is too large, or one of a newer format.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// Why it is read-only: the relay cannot save any notebook yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub saving_unavailable: bool,
    /// Who wrote the version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_by: Option<Writer>,
    /// When.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_at: Option<String>,
    /// The notebook, as nbformat JSON.
    pub notebook: Value,
}

impl std::fmt::Debug for NotebookView {
    /// The notebook is left out: code never reaches a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotebookView")
            .field("file_id", &self.file_id)
            .field("size", &self.size)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

impl NotebookView {
    /// Marks the notebook read-only because no save of it would be kept.
    pub const fn without_saving(&mut self) {
        self.read_only = true;
        self.saving_unavailable = true;
    }

    /// The answer for a file's bytes.
    ///
    /// # Errors
    /// [`NotebookError::TooLarge`], or [`FormatError::Invalid`] when the bytes are not a notebook.
    pub fn new(
        place: FilePlace,
        version: ReadVersion,
        bytes: &[u8],
        embedded: EmbeddedOutputs,
    ) -> Result<Self, NotebookError> {
        let document = read(bytes)?;
        let notebook = match embedded {
            EmbeddedOutputs::Shown => serde_json::from_slice(bytes),
            EmbeddedOutputs::LeftOut => serde_json::from_slice(&document.to_download(|_| None)?),
        }
        .map_err(|e| {
            let (line, column) = (e.line(), e.column());
            FormatError::Invalid(format!("not JSON at line {line}, column {column}"))
        })?;
        let version_token = match version {
            ReadVersion::Head { token } => Some(token),
            ReadVersion::Earlier => None,
        };
        Ok(Self {
            file_id: place.file_id,
            volume: place.volume,
            volume_id: place.volume_id,
            path: place.path,
            read_only: version_token.is_none() || document.read_only().is_some(),
            version_token,
            saving_unavailable: false,
            size: bytes.len(),
            stored_outputs: document.has_stored_outputs(),
            written_by: place.written_by,
            written_at: place.written_at,
            notebook,
        })
    }
}

/// The bytes to write for a notebook the page sent: checked, and without outputs whatever the page left in it.
///
/// # Errors
/// [`NotebookError::TooLarge`], and what [`Document::read`] and [`Document::to_saved`] refuse.
pub fn saved_bytes(body: &[u8]) -> Result<Vec<u8>, NotebookError> {
    Ok(read(body)?.to_saved()?)
}

/// [`Document::read`] takes any size, and a parsed document needs several times its bytes.
fn read(bytes: &[u8]) -> Result<Document, NotebookError> {
    if bytes.len() > MAX_OPENED_BYTES {
        return Err(NotebookError::TooLarge { bytes: bytes.len() });
    }
    Ok(Document::read(bytes)?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const MARKER: &str = "zebra-marker";

    fn place() -> FilePlace {
        FilePlace {
            file_id: "f1".into(),
            volume: "main.default.files".into(),
            volume_id: "vol_1".into(),
            path: "a/b.ipynb".into(),
            written_by: Some(Writer {
                id: "u1".into(),
                name: "Asha".into(),
            }),
            written_at: None,
        }
    }

    fn file(format_version: u64) -> Vec<u8> {
        json!({
            "nbformat": 4, "nbformat_minor": 5,
            "metadata": {"krishiv": {"format_version": format_version}},
            "cells": [{
                "id": "c1", "cell_type": "code", "metadata": {}, "source": "1", "execution_count": 3,
                "outputs": [{"output_type": "stream", "name": "stdout", "text": MARKER}]
            }]
        })
        .to_string()
        .into_bytes()
    }

    fn head() -> ReadVersion {
        ReadVersion::Head { token: "t7".into() }
    }

    #[test]
    fn the_files_own_outputs_are_named_and_left_out() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = file(1);
        let view = NotebookView::new(place(), head(), &bytes, EmbeddedOutputs::LeftOut)?;
        let answer = serde_json::to_value(&view)?;
        assert!(!answer.to_string().contains(MARKER));
        assert_eq!(answer["stored_outputs"], json!(true));
        assert_eq!(answer["version_token"], json!("t7"));
        assert_eq!(answer["size"], json!(bytes.len()));
        assert_eq!(answer["written_by"], json!({"id": "u1", "name": "Asha"}));
        assert_eq!(answer["notebook"]["cells"][0]["outputs"], json!([]));
        assert!(answer.get("written_at").is_none() && answer.get("read_only").is_none());
        Ok(())
    }

    #[test]
    fn they_are_shown_when_asked_for() -> Result<(), Box<dyn std::error::Error>> {
        let view = NotebookView::new(place(), head(), &file(1), EmbeddedOutputs::Shown)?;
        assert_eq!(
            view.notebook["cells"][0]["outputs"][0]["text"],
            json!(MARKER)
        );
        assert!(!format!("{view:?}").contains(MARKER));
        Ok(())
    }

    #[test]
    fn an_earlier_version_and_a_newer_format_are_read_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let left_out = EmbeddedOutputs::LeftOut;
        let earlier = NotebookView::new(place(), ReadVersion::Earlier, &file(1), left_out)?;
        assert!(earlier.read_only && earlier.version_token.is_none());
        let newer = NotebookView::new(place(), head(), &file(u64::MAX), left_out)?;
        assert!(newer.read_only && newer.version_token.is_some());
        Ok(())
    }

    #[test]
    fn a_save_never_keeps_outputs() -> Result<(), Box<dyn std::error::Error>> {
        let saved = saved_bytes(&file(1))?;
        assert!(!String::from_utf8(saved)?.contains(MARKER));
        Ok(())
    }

    #[test]
    fn a_notebook_over_the_limit_is_not_parsed() {
        // Spaces are no JSON, so at the limit it is the parser that refuses.
        let mut bytes = vec![b' '; MAX_OPENED_BYTES];
        assert!(matches!(
            saved_bytes(&bytes),
            Err(NotebookError::Format(FormatError::Invalid(_)))
        ));
        bytes.push(b' ');
        let refused = Err(NotebookError::TooLarge { bytes: bytes.len() });
        assert_eq!(saved_bytes(&bytes), refused);
        let left_out = EmbeddedOutputs::LeftOut;
        assert_eq!(
            NotebookView::new(place(), head(), &bytes, left_out).err(),
            refused.err()
        );
    }

    #[test]
    fn a_body_that_is_no_notebook_is_refused_without_quoting_it() {
        let refused = saved_bytes(format!("{{\"{MARKER}\": 1}}").as_bytes()).err();
        assert!(refused.is_some_and(|e| !format!("{e} {e:?}").contains(MARKER)));
    }
}
