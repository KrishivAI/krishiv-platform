// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebook relay: what the notebook page reads and writes beside the control plane.
//!
//! Code and results of a notebook never pass `platformd`. The relay, a role of `krishiv-dataplane`, moves them between
//! the page and the workspace's storage; it has no store of its own and asks `platformd` for every right.
//!
//! [`service`] is the relay's HTTP side on any [`NotebookFiles`]; [`TicketKeys`] checks the [`Ticket`] every request
//! carries. The program around it listens, loads the keys and reaches the storage; kernels come later.
//!
//! The forms: [`NotebookView`], the answer to a read; [`SqlOutput`], the only output a page may
//! write; and [`StoredOutputs`], the object kept per person and cell. [`write_sql_output`], [`read_outputs`] and
//! [`clear_output`] are the rules of those objects on any [`OutputStore`]. No error of it quotes a cell's code, a value or a
//! name of a column, since errors reach logs.

mod budget;
mod cells;
mod condition;
mod error;
mod files;
mod outputs;
mod refusal;
mod service;
mod sql_output;
mod stored;
mod ticket;
mod view;

pub use cells::{CellOutput, CellOutputs};
pub use condition::{ConditionError, WriteCondition};
pub use error::{NotebookError, OutputError};
pub use files::{FilesError, FilesFuture, NotebookFiles, OpenedFile, VersionName};
pub use outputs::{
    OutputStore, OutputsError, StoreError, StoreFuture, StoredEntry, StoredObject,
    UnreadableOutput, clear_output, clear_outputs, read_outputs, write_sql_output,
};
pub use service::{ServiceConfig, service};
pub use sql_output::{
    DataBundle, Field, Output, OutputMetadata, RunState, Schema, SqlOutput, TABLE_MIME, Table,
    TableMetadata,
};
pub use stored::{KernelOrder, STORED_FORMAT, StoredOutputs, fits_notebook};
pub use ticket::{
    KeyList, ListedKey, Presented, Right, Subject, TICKET_AUDIENCE, Ticket, TicketError, TicketKeys,
};
pub use view::{EmbeddedOutputs, FilePlace, NotebookView, ReadVersion, Writer, saved_bytes};

/// The rows a stored result table keeps.
pub const MAX_TABLE_ROWS: usize = 1_000;

/// The bytes one cell's stored outputs may have.
pub const MAX_CELL_BYTES: usize = 2 * 1024 * 1024;

/// The bytes one person's stored outputs of one notebook may have.
pub const MAX_NOTEBOOK_BYTES: u64 = 50 * 1024 * 1024;

/// The bytes a notebook file may have to be opened at all, and the body of a save. A file above
/// [`krishiv_notebook_format::MAX_SAVED_BYTES`] opens read-only: most of it is outputs that another tool left in it. The
/// relay looks at the size before it loads the file.
pub const MAX_OPENED_BYTES: usize = 64 * 1024 * 1024;

/// The bytes the body of an output write may have: the outputs and 64 KiB for the rest. The server stops reading there.
pub const MAX_BODY_BYTES: usize = MAX_CELL_BYTES + 64 * 1024;
