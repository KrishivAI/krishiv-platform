// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Krishiv Platform extension points (layer 1). Every extension point is a trait here, with a suite in
//! `krishiv-platform-ext-tests` that any implementation passes.
//!
//! - [`storage`]: the [`StorageBackend`](storage::StorageBackend) trait (key cutting, listing, delete, copy), its
//!   types ([`AccessMode`](storage::AccessMode), [`Prefix`](storage::Prefix), [`KeyRequest`](storage::KeyRequest)),
//!   the session-policy templates of lock 1 and the open `folder` backend.

pub mod storage;
