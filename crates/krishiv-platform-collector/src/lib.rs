// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform collector (layer 1): reads a compute member's engine event file and posts its records to
//! records ingest.
//!
//! The engine's `krishiv.event.v1` format is parsed with the platform's own types in [`event`]; no engine crate.

pub mod buffer;
pub mod event;
pub mod post;
pub mod reader;
pub mod retry;
pub mod run;
pub mod sidecar;
