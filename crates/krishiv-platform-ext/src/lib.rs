// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform extension points (layer 1). Every extension point is a trait here, with a suite in
//! `krishiv-platform-ext-tests` that any implementation passes.
//!
//! - [`storage`]: the [`StorageBackend`](storage::StorageBackend) trait (key cutting, listing, delete, copy), its
//!   types ([`AccessMode`](storage::AccessMode), [`Prefix`](storage::Prefix), [`KeyRequest`](storage::KeyRequest)),
//!   the session-policy templates of lock 1 and the open `folder` backend.
//! - [`EventSink`]: where product-analytics events go, and the open [`StagingEventSink`].
//! - The root key of the secrets' store: [`RootKey`], what wraps organization keys,
//!   outside the database.
//!
//! This crate is a public surface towards the closed repository: an item changes by adding the new one, moving the
//! callers and then removing the old one. It never depends on the store.

mod event_sink;
mod root_key;
pub mod storage;

pub use event_sink::{
    EVENT_STAGING_PREFIX, EventSink, EventSinkError, EventStaging, EventWrite, StagingEventSink,
};
pub use root_key::{Key32, MAP_AAD_KEY, RootKey, RootKeyError, RootKeyRef, Wrapped, map_aad_value};
