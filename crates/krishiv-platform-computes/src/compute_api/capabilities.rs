// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/capabilities`: which engine views the compute has now, by the version of the
//! member that takes new sessions. Whoever may `USE` the compute reads it; hidden or deleted is `404`.

use std::collections::BTreeMap;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiJson, Caller, HttpError};
use serde::Serialize;
use utoipa::ToSchema;

use super::read::{found, no_store, workspace};
use super::{ComputeApi, caller, invalid};
use crate::engine::Version;

/// Whether the compute's engine has one view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeView {
    /// Whether the member that takes new sessions has it; false with no such member.
    pub available: bool,
    /// The engine version that adds the view; null while no released engine has it.
    pub since: Option<String>,
}

/// The engine views of a compute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeCapabilities {
    /// By view id: `sessions`, `workload`, `advisor`. A later server may send others.
    pub views: BTreeMap<String, ComputeView>,
}

/// The first engine release with a view: major, minor, patch.
type FirstRelease = (u32, u32, u32);

/// Each view and the first engine (major, minor, patch) that has it. The admin service lists sessions and resource
/// groups from 0.3.0; no release lists partition advice.
const VIEWS: [(&str, Option<FirstRelease>); 3] = [
    ("sessions", Some((0, 3, 0))),
    ("workload", Some((0, 3, 0))),
    ("advisor", None),
];

/// The views of a compute whose serving member runs `engine_version`: `None` with no such member, and for a
/// registered compute, whose admin service the platform cannot read.
pub(super) fn views(engine_version: Option<&str>) -> BTreeMap<String, ComputeView> {
    let running = engine_version
        .and_then(|v| Version::parse(v).ok())
        .map(|v| (v.major, v.minor));
    VIEWS
        .iter()
        .map(|(view, since)| {
            let available = match (running, since) {
                (Some(running), Some((major, minor, _))) => running >= (*major, *minor),
                _ => false,
            };
            let since = since.map(|(major, minor, patch)| format!("{major}.{minor}.{patch}"));
            ((*view).to_owned(), ComputeView { available, since })
        })
        .collect()
}

/// `GET /api/v1/w/{ws}/computes/{compute}/capabilities`.
pub(super) async fn get(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let (_, compute) = found(&api, &caller, workspace_id, &name, None).await?;
    let version = compute
        .engine_version
        .as_deref()
        .filter(|_| compute.backend != "registered");
    Ok(no_store(
        ApiJson(ComputeCapabilities {
            views: views(version),
        })
        .into_response(),
    ))
}

#[cfg(test)]
mod tests {
    use super::views;

    #[test]
    fn a_view_is_available_from_the_engine_that_adds_it() {
        let available = |version: Option<&str>| -> Vec<(String, bool)> {
            views(version)
                .into_iter()
                .map(|(id, view)| (id, view.available))
                .collect()
        };
        let all = |on: bool| {
            vec![
                ("advisor".to_owned(), false),
                ("sessions".to_owned(), on),
                ("workload".to_owned(), on),
            ]
        };
        for version in ["0.3.0", "0.3.2", "0.4.0", "1.0.0"] {
            assert_eq!(available(Some(version)), all(true), "{version}");
        }
        for version in [Some("0.2.0"), Some("not a version"), None] {
            assert_eq!(available(version), all(false), "{version:?}");
        }
        assert_eq!(views(None)["sessions"].since.as_deref(), Some("0.3.0"));
        assert_eq!(views(None)["advisor"].since, None);
    }
}
