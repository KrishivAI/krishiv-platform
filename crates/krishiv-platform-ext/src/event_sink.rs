// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where product-analytics events go.

use std::future::Future;
use std::pin::Pin;

use krishiv_platform_types::events::ProductEvent;
use uuid::Uuid;

use crate::storage::Prefix;
use crate::storage::folder::FolderBackend;

/// The folder under a managed storage root where the open sink leaves events for the loader.
pub const EVENT_STAGING_PREFIX: &str = "system/product_events/_staging/";

/// What [`EventSink::write`] returns. Boxed, so the server can hold a sink as `dyn EventSink`.
pub type EventWrite<'a> = Pin<Box<dyn Future<Output = Result<(), EventSinkError>> + Send + 'a>>;

/// Takes batches of events. The open sink stages them under managed storage for the loader.
///
/// A batch is added to what the sink holds, never in place of it. An empty batch is not an error. The same
/// `event_id` may arrive twice; whoever loads the events drops the second.
pub trait EventSink: Send + Sync {
    /// Keeps `batch`. On `Ok` every event of it is held.
    fn write<'a>(&'a self, batch: &'a [ProductEvent]) -> EventWrite<'a>;
}

/// Why a batch was not kept. The caller counts it as dropped; it never reaches a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventSinkError {
    /// The sink could not be reached or did not answer.
    #[error("event sink unavailable: {0}")]
    Unavailable(String),
    /// The sink will not take the batch.
    #[error("event sink refused the batch: {0}")]
    Refused(String),
}

/// The open sink: each batch is one newline-JSON file, one event a line, directly under [`EVENT_STAGING_PREFIX`].
/// The file's name is a `UUIDv7`, so names sort by the time of writing.
///
/// On a folder root only: an S3 root has no such write.
#[derive(Debug)]
pub struct StagingEventSink {
    store: FolderBackend,
}

impl StagingEventSink {
    /// A sink over the managed storage root `store`.
    #[must_use]
    pub fn new(store: FolderBackend) -> Self {
        Self { store }
    }
}

impl EventSink for StagingEventSink {
    fn write<'a>(&'a self, batch: &'a [ProductEvent]) -> EventWrite<'a> {
        Box::pin(async move {
            if batch.is_empty() {
                return Ok(());
            }
            let mut body = Vec::new();
            for event in batch {
                serde_json::to_writer(&mut body, event)
                    .map_err(|e| EventSinkError::Refused(e.to_string()))?;
                body.push(b'\n');
            }
            let unavailable =
                |e: crate::storage::StorageError| EventSinkError::Unavailable(e.to_string());
            let name = Uuid::now_v7().hyphenated();
            let key = Prefix::key(&format!("{EVENT_STAGING_PREFIX}{name}.ndjson"))
                .map_err(unavailable)?;
            self.store
                .put_staged_events(&key, body)
                .await
                .map_err(unavailable)
        })
    }
}
