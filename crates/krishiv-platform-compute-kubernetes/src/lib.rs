// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `kubernetes` compute backend: a member is one `KrishivCompute` object.
//!
//! - [`crd`]: the kind (TA2.5), shared with the operator (`krishiv-operator`), which owns only it.
//! - [`names`]: the object, Pod, Service, ConfigMap and Secret names of one member.
//! - [`settings`]: the member's engine settings (`engine.conf`), client certificates `optional`, no bearer method.
//! - [`doctor`]: the check of the definition in the cluster.
//! - [`backend`]: `ComputeBackend` over [`cluster`], the Kubernetes API calls `platformd` makes.
//!
//! The operator is the crate `krishiv-operator`.

pub mod backend;
pub mod cluster;
pub mod crd;
pub mod doctor;
pub mod names;
pub mod settings;
