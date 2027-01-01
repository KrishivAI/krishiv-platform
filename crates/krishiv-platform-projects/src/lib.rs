// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Project deployments (layer 3): what the platform does for `krishiv plan`, `krishiv deploy` and
//! `krishiv rollback`. The command line reads `krishiv.yaml` and sends the resolved resources; nothing here parses
//! YAML or unpacks a bundle.

pub mod apply;
pub mod bundles;
pub mod by;
pub mod compare;
pub mod deploy;
pub mod download;
pub mod drift;
pub mod order;
pub mod plan;
pub mod planned;
pub mod reads;
pub mod room;
pub mod routes;
pub mod stored;
pub mod suffix;
