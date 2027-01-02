// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A log store in memory.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, Wrote};
use krishiv_sandbox_protocol::FileName;

/// Every log's chunks by their starts.
#[derive(Debug, Default)]
pub(crate) struct MemoryLogs(
    Mutex<HashMap<LogKey, BTreeMap<u64, Vec<u8>>>>,
    Mutex<HashMap<LogKey, Vec<u8>>>,
    Mutex<HashMap<(LogKey, String), Vec<u8>>>,
);

impl MemoryLogs {
    fn lock(&self) -> MutexGuard<'_, HashMap<LogKey, BTreeMap<u64, Vec<u8>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps `body` as the file `name` of the attempt's sandbox.
    pub(crate) fn keep_result(&self, key: &LogKey, name: &str, body: Vec<u8>) {
        let mut results = self.2.lock().unwrap_or_else(PoisonError::into_inner);
        results.insert((key.clone(), name.to_owned()), body);
    }

    /// The whole log.
    pub(crate) fn text(&self, key: &LogKey) -> String {
        let bytes = self.lock().get(key).map_or_else(Vec::new, |chunks| {
            chunks.values().flatten().copied().collect()
        });
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl LogStore for MemoryLogs {
    fn chunks<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        Box::pin(async move {
            Ok(self.lock().get(key).map_or_else(Vec::new, |chunks| {
                chunks
                    .iter()
                    .map(|(start, body)| Chunk {
                        start: *start,
                        size: body.len() as u64,
                    })
                    .collect()
            }))
        })
    }

    fn read<'a>(&'a self, key: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let logs = self.lock();
            Ok(logs
                .get(key)
                .and_then(|chunks| chunks.get(&start))
                .cloned()
                .unwrap_or_default())
        })
    }

    fn write<'a>(&'a self, key: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            let mut logs = self.lock();
            let chunks = logs.entry(key.clone()).or_default();
            if chunks.contains_key(&start) {
                return Ok(Wrote::Exists);
            }
            chunks.insert(start, body);
            Ok(Wrote::Written)
        })
    }

    fn write_output<'a>(&'a self, key: &'a LogKey, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            let mut outputs = self.1.lock().unwrap_or_else(PoisonError::into_inner);
            if outputs.contains_key(key) {
                return Ok(Wrote::Exists);
            }
            outputs.insert(key.clone(), body);
            Ok(Wrote::Written)
        })
    }

    fn read_output<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let outputs = self.1.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(outputs.get(key).cloned())
        })
    }

    fn read_result<'a>(
        &'a self,
        key: &'a LogKey,
        name: &'a FileName,
        most: u64,
    ) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let results = self.2.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(results
                .get(&(key.clone(), name.as_str().to_owned()))
                .filter(|body| body.len() as u64 <= most)
                .cloned())
        })
    }
}
