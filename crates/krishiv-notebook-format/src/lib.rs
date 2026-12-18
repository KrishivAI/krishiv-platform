// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebook file, as `.ipynb`.
//!
//! [`Document::read`] takes nbformat 4.4 or later. [`Document::to_saved`] writes nbformat 4.5 with no output, no
//! execution count and no widget state, so that any reader of the volume sees code only. What a file held of these when
//! it was read is kept apart ([`Cell::stored_outputs`], [`Document::stored_widgets`]): a caller serves it only when the
//! person asked for it.
//!
//! The crate reaches no store and no network, and no error of it quotes the file's text.

mod cell;
mod document;
mod error;
mod krishiv;
mod outputs;

pub use cell::{Cell, CellId, CellKey, CellKind, Language, source_hash};
pub use document::{CellRun, Document, MAX_SAVED_BYTES};
pub use error::{FormatError, ReadOnly};
pub use krishiv::{FORMAT_VERSION, KrishivMetadata, Parameter, ParameterType, ParameterValue};
