// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `kubernetes` compute backend (`computes.md` §5.2, T9 K1.2): a member is one `KrishivCompute` object.
//!
//! - [`crd`]: the kind (TA2.5), shared with the operator (`krishiv-operator`), which owns only it (OD2).
//! - [`names`]: the object, Pod, Service, ConfigMap and Secret names of one member.
//! - [`settings`]: the member's engine settings (`engine.conf`), client certificates `optional`, no bearer method.
//!
//! The backend itself (`ComputeBackend` over the Kubernetes API) and the operator come in later steps of #190.

pub mod crd;
pub mod names;
pub mod settings;
