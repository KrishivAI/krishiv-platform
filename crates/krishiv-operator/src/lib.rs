// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `KrishivCompute` operator (`computes.md` §5.2, #190 K1.2): it owns only that kind (OD2) and reconciles each
//! object of its install into one Pod (restart `Never`) and one Service. It holds no credential and no right on
//! Secrets (F4), and never connects to Postgres (wall TA3.8 (c)).
//!
//! - [`config`]: the `[operator]` TOML the `krishiv` chart writes (install id, namespace, image allow-list, its
//!   own image, the engine's minimum version, the fetch's entry count).
//! - [`admit`]: whether an object is this install's and whether its spec is taken.
//! - [`fetch`]: the environment fetch's unpack: hash, zstd and tar in one pass, hard counts, staged.
//! - [`settings`]: the member's engine settings as `--conf` arguments, fail closed.
//! - [`pod`]: the object's one Pod and one Service.
//! - [`reconcile`]: one pass of one object, pure: the new `status` and the one call to make (D1).
//!
//! The reconcile loop and the `krishiv-operator --config <file>` binary come in later steps. The loop decodes each
//! object on its own (a `DynamicObject` list, then one decode per object), so an object that does not decode is
//! reported alone and every other member keeps being reconciled (review d755a152 F5).

pub mod admit;
pub mod config;
pub mod fetch;
pub mod pod;
pub mod reconcile;
pub mod settings;
