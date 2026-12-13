// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `KrishivCompute` operator (`computes.md` §5.2, #190 K1.2): it owns only that kind (OD2) and reconciles each
//! object of its install into one Pod (restart `Never`) and one Service. It holds no credential and no right on
//! Secrets (F4), and never connects to Postgres (wall TA3.8 (c)).
//!
//! - [`config`]: the `[operator]` TOML the `krishiv` chart writes (install id, image allow-list, fetch image).
//! - [`admit`]: whether an object is this install's and whether its spec is taken.
//! - [`pod`]: the object's one Pod and one Service.
//! - [`reconcile`]: one pass of one object, pure: the new `status` and the one call to make (D1).
//!
//! The reconcile loop and the `krishiv-operator --config <file>` binary come in later steps.

pub mod admit;
pub mod config;
pub mod pod;
pub mod reconcile;
