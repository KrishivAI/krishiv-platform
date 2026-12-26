// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `kubernetes` compute backend: a member is one `KrishivCluster` object, run by the engine's operator.
//!
//! - [`engine_cluster`]: the parts of the engine's `KrishivCluster` kind that `platformd` uses.
//! - [`crd`]: the kind of the platform's own operator (`krishiv-operator`), which the backend no longer makes.
//! - [`names`]: the object, Pod, Service, ConfigMap and Secret names of one member.
//! - [`settings`]: the member's engine settings (`engine.conf`), client certificates `optional`, no bearer method.
//! - [`doctor`]: the check of the definition in the cluster.
//! - [`backend`]: `ComputeBackend` over [`cluster`], the Kubernetes API calls `platformd` makes.

pub mod backend;
pub mod cluster;
pub mod crd;
pub mod doctor;
pub mod engine_cluster;
pub mod names;
pub mod settings;
