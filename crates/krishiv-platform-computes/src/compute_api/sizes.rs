// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `GET /api/v1/w/{ws}/compute-sizes` (`USE ON WORKSPACE`): the install's size list (held in memory), in the
//! list's order, each with its `available` flag, so the console's New compute form, the list, the detail and
//! the SQL picker show the sizes a create takes. The admin's own `cost_per_hour` is not in it (the Usage
//! page's). Phase 1 has no compute policies, so the caller's policy filters nothing yet.

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiJson, Caller, HttpError};
use serde::Serialize;
use utoipa::ToSchema;

use super::read::workspace;
use super::{ComputeApi, caller, invalid};

/// One size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeSize {
    /// The name a compute's `size` carries.
    pub name: String,
    /// CPU cores.
    pub cpu: u32,
    /// Memory in bytes.
    pub memory_bytes: u64,
    /// Local disk in bytes (0 = none).
    pub local_disk_bytes: u64,
    /// Machines per member.
    pub machines: u32,
    /// Credits an hour (cloud only; null in the open edition).
    pub credits_per_hour: Option<u32>,
    /// Whether a new compute may take it (existing ones keep running at it).
    pub available: bool,
}

/// The install's sizes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeSizeList {
    /// In the admin's order.
    pub items: Vec<ComputeSize>,
}

/// The list as the route answers it.
pub(super) fn size_list(api: &ComputeApi) -> ComputeSizeList {
    ComputeSizeList {
        items: api
            .rules
            .sizes
            .all()
            .iter()
            .map(|s| ComputeSize {
                name: s.name.clone(),
                cpu: s.cpu,
                memory_bytes: s.memory_bytes,
                local_disk_bytes: s.local_disk_bytes,
                machines: s.machines,
                credits_per_hour: s.credits_per_hour,
                available: s.available,
            })
            .collect(),
    }
}

/// `GET /api/v1/w/{ws}/compute-sizes`.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    caller(caught)?;
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    workspace(&ws)?;
    Ok(ApiJson(size_list(&api)).into_response())
}
