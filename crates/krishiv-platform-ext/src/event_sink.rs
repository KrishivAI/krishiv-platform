// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where product-analytics events go.

use std::future::Future;
use std::pin::Pin;

use krishiv_platform_types::events::ProductEvent;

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
