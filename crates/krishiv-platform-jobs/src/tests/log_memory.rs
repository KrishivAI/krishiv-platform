// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A log store in memory that fails, loses answers and is written by others.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::time::sleep;

use crate::task_log::{Chunk, LogFuture, LogKey, LogStore, LogStoreError, Wrote};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Unread {
    Fails,
    Hangs,
}

#[derive(Debug, Default)]
pub(crate) struct Stored {
    pub(crate) chunks: BTreeMap<u64, Vec<u8>>,
    /// Stored before the test: a size without bytes.
    pub(crate) before: u64,
    /// The next calls that fail and do nothing.
    pub(crate) refuses: u32,
    /// The next writes that store and whose answer is lost.
    pub(crate) silent: u32,
    /// Written by another copy just before the next write.
    pub(crate) ahead: Vec<u8>,
    pub(crate) hangs: bool,
    /// How long a read takes.
    pub(crate) slow: Duration,
    /// The chunk at this start is not read: the store fails, or does not answer.
    pub(crate) unread: Option<(u64, Unread)>,
    pub(crate) lists: u32,
}

#[derive(Debug, Default)]
pub(crate) struct Memory(Mutex<Stored>);

impl Memory {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Stored> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn call(&self) -> Result<MutexGuard<'_, Stored>, LogStoreError> {
        let mut stored = self.lock();
        if stored.refuses > 0 {
            stored.refuses -= 1;
            return Err(LogStoreError("refused".to_owned()));
        }
        Ok(stored)
    }

    pub(crate) fn starts(&self) -> Vec<u64> {
        self.lock().chunks.keys().copied().collect()
    }

    /// The `message` of every stored line.
    pub(crate) fn messages(&self) -> Result<Vec<String>, serde_json::Error> {
        self.lock()
            .chunks
            .values()
            .flatten()
            .copied()
            .collect::<Vec<u8>>()
            .split_inclusive(|b| *b == b'\n')
            .map(|line| {
                serde_json::from_slice::<Value>(line)
                    .map(|v| v["message"].as_str().unwrap_or_default().to_owned())
            })
            .collect()
    }
}

impl LogStore for Memory {
    fn write_output<'a>(&'a self, _: &'a LogKey, _: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async { Ok(Wrote::Exists) })
    }

    fn read_output<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }

    fn chunks<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        Box::pin(async move {
            let mut stored = self.call()?;
            stored.lists += 1;
            let before = (stored.before > 0).then_some(Chunk {
                start: 0,
                size: stored.before,
            });
            let written = stored.chunks.iter().map(|(start, body)| Chunk {
                start: *start,
                size: body.len() as u64,
            });
            Ok(before.into_iter().chain(written).collect())
        })
    }

    fn read<'a>(&'a self, _: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let slow = self.lock().slow;
            sleep(slow).await;
            let unread = self.lock().unread;
            match unread.filter(|(at, _)| *at == start) {
                Some((_, Unread::Fails)) => return Err(LogStoreError("not read".to_owned())),
                Some((_, Unread::Hangs)) => std::future::pending::<()>().await,
                None => {}
            }
            Ok(self.call()?.chunks.get(&start).cloned().unwrap_or_default())
        })
    }

    fn write<'a>(&'a self, _: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            if self.lock().hangs {
                std::future::pending::<()>().await;
            }
            let mut stored = self.call()?;
            let ahead = std::mem::take(&mut stored.ahead);
            if !ahead.is_empty() {
                stored.chunks.insert(start, ahead);
            }
            if stored.chunks.contains_key(&start) {
                return Ok(Wrote::Exists);
            }
            stored.chunks.insert(start, body);
            if stored.silent > 0 {
                stored.silent -= 1;
                return Err(LogStoreError("no answer".to_owned()));
            }
            Ok(Wrote::Written)
        })
    }
}
