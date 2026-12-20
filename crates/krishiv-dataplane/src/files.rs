// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The storage of the relay while there is none.

use krishiv_notebook_format::CellId;
use krishiv_platform_kernel_relay::{
    FilesError, FilesFuture, KernelOrder, NotebookFiles, OpenedFile, OutputStore, Ticket,
    VersionName,
};

/// Answers every call with [`FilesError::Unavailable`]: `platformd` does not hand out access to a notebook's storage
/// yet, and this program never reaches storage with a right of its own.
#[derive(Clone, Copy, Debug, Default)]
pub struct NotConnected;

impl NotebookFiles for NotConnected {
    fn open<'a>(
        &'a self,
        _ticket: &'a Ticket,
        _version: &'a VersionName,
        _limit: usize,
    ) -> FilesFuture<'a, OpenedFile> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn save<'a>(
        &'a self,
        _ticket: &'a Ticket,
        _base: &'a str,
        _bytes: Vec<u8>,
    ) -> FilesFuture<'a, String> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn outputs<'a>(&'a self, _ticket: &'a Ticket) -> FilesFuture<'a, Box<dyn OutputStore>> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn ended(&self, _ticket: &Ticket, _cell: &CellId, _order: &KernelOrder) -> bool {
        true
    }
}
