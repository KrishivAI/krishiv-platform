// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `KrishivCompute` operator: it owns only that kind and reconciles each
//! object of its install into one Pod (restart `Never`) and one Service. It holds no credential and no right on
//! Secrets, and never connects to Postgres (wall TA3.8 (c)).
//!
//! - [`config`]: the `[operator]` TOML the `krishiv` chart writes (install id, namespace, image allow-list, its
//!   own image, the engine's minimum version, the fetch's entry count).
//! - [`admit`]: whether an object is this install's and whether its spec is taken.
//! - [`fetch`]: the environment fetch's unpack: hash, zstd and tar in one pass, hard counts, staged.
//! - [`settings`]: the member's engine settings as `--conf` arguments, fail closed.
//! - [`pod`]: the object's one Pod and one Service.
//! - [`stage`]: `krishiv-operator stage`: the engine's Secret files copied into memory at mode `0400`.
//! - [`reconcile`]: one pass of one object, pure: the new `status` and the one call to make.
//!
//! - [`cluster`], [`kube_cluster`]: the API calls, and kube-rs behind them.
//! - [`pass`]: one object's reads and writes in order; [`run`]: the watch loop of `krishiv-operator --config <file>`.
//!
//! Each object is decoded on its own (undecoded watch, then one decode per object), so an object that does not
//! decode is reported alone and every other member keeps being reconciled.

pub mod admit;
pub mod cluster;
pub mod config;
pub mod fetch;
pub mod kube_cluster;
pub mod pass;
pub mod pod;
pub mod reconcile;
pub mod run;
pub mod settings;
pub mod stage;
