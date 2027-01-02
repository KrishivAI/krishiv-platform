// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The HTTP answer of each error. No text here holds a cell's code or a value.

use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Map, json};

use crate::{FilesError, NotebookError, OutputError, OutputsError, StoreError, TicketError};

const TOO_LARGE: &str = "KRISHIV_NOTEBOOK_TOO_LARGE";

fn conflict(class: &str, message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message).with_class(class, None)
}

fn unavailable() -> ApiError {
    let message = "The notebook's storage does not answer. Try again in a moment.";
    ApiError::new(ErrorCode::Unavailable, message).with_class("KRISHIV_NOTEBOOK_UNAVAILABLE", None)
}

/// The answer to a request whose ticket is refused. A caller does not learn which rule it broke.
pub(crate) fn ticket(error: TicketError) -> ApiError {
    if error == TicketError::NoKeys {
        return unavailable();
    }
    ApiError::new(
        ErrorCode::Unauthenticated,
        "The ticket is missing, not valid or has ended.",
    )
    .with_hint("Ask for a new ticket.")
}

pub(crate) fn files(error: FilesError) -> ApiError {
    match error {
        FilesError::NotFound => ApiError::not_found(),
        FilesError::VersionGone => conflict(
            "KRISHIV_FILE_VERSION_GONE",
            "This version's content was removed.",
        ),
        FilesError::Changed { by, at } => {
            let mut facts = Map::new();
            if let Some(by) = by {
                facts.insert("written_by".into(), json!(by));
            }
            if let Some(at) = at {
                facts.insert("written_at".into(), json!(at));
            }
            conflict(
                "KRISHIV_NOTEBOOK_CHANGED",
                "The notebook was saved by somebody else after you opened it.",
            )
            .with_facts(facts)
        }
        FilesError::BeingEdited => conflict(
            "KRISHIV_NOTEBOOK_BEING_EDITED",
            "The notebook is being edited in another window or by somebody else.",
        ),
        FilesError::OverQuota => ApiError::new(
            ErrorCode::QuotaExceeded,
            "The schema's storage quota is full, so the notebook was not saved.",
        ),
        FilesError::TooLarge { bytes } => notebook(&NotebookError::TooLarge { bytes }),
        FilesError::Unavailable => unavailable(),
    }
}

/// The answer to a notebook that is not opened or not saved.
pub(crate) fn notebook(error: &NotebookError) -> ApiError {
    let class = match error {
        NotebookError::TooLarge { .. } => TOO_LARGE,
        NotebookError::Format(e) => e.class(),
    };
    let answer = if class == TOO_LARGE {
        ApiError::payload_too_large().with_hint(sentence(&error.to_string()))
    } else {
        ApiError::unprocessable(sentence(&error.to_string()))
    };
    answer.with_class(class, None)
}

/// The answer to the body of a save that is larger than a notebook may be.
pub(crate) fn save_too_large() -> ApiError {
    ApiError::payload_too_large().with_class(TOO_LARGE, None)
}

pub(crate) fn outputs(error: OutputsError) -> ApiError {
    match error {
        OutputsError::Output(e @ (OutputError::BodyTooLarge | OutputError::OutputsTooLarge)) => {
            ApiError::payload_too_large()
                .with_class("KRISHIV_NOTEBOOK_OUTPUT_TOO_LARGE", None)
                .with_hint(sentence(&e.to_string()))
        }
        OutputsError::Output(e) => {
            ApiError::new(ErrorCode::InvalidRequest, sentence(&e.to_string()))
        }
        OutputsError::NotebookFull => ApiError::payload_too_large()
            .with_class("KRISHIV_NOTEBOOK_OUTPUTS_FULL", None)
            .with_hint("Your outputs of this notebook have reached their limit. Clear some."),
        OutputsError::CellRunning => conflict(
            "KRISHIV_NOTEBOOK_CELL_RUNNING",
            "The cell is running. Stop it, then clear its output.",
        ),
        OutputsError::Store(StoreError::Condition) => conflict(
            "KRISHIV_NOTEBOOK_OUTPUT_CHANGED",
            "The output was changed since it was read.",
        ),
        OutputsError::Store(StoreError::Unavailable) => unavailable(),
    }
}

/// An error's text as a sentence.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    let end = if text.ends_with('.') { "" } else { "." };
    format!("{}{}{end}", first.unwrap_or_default(), chars.as_str())
}
