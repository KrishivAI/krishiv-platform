// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/workload`: the resource groups the member that takes new sessions runs with,
//! in the engine's order, read when they are asked for.
//!
//! The settings take `USE`; the counters (what runs, queues, holds and has scanned) take `MANAGE` and are left out
//! without it. The engine answers the platform's certificate with every group's counters and does not say which groups
//! hold the caller's own statements, so there is nothing in between to show.
//!
//! A page is the engine's page: its token carries the member and the engine's own token, and stops being valid when
//! another member takes over.

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, HttpError, page};
use krishiv_platform_engine_client::admin::INVALID_REQUEST;
use krishiv_platform_engine_client::proto;
use krishiv_platform_types::{PageSize, PageToken};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::engine_views::{asked, client, ready};
use super::read::{no_store, workspace};
use super::wire::Privilege;
use super::{ComputeApi, caller, internal, invalid};

/// The largest whole number a JSON reader keeps exactly, 2^53 - 1.
const EXACT_MAX: i64 = 9_007_199_254_740_991;

/// A resource group of a compute's engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ResourceGroup {
    /// The group's id.
    pub group_id: String,
    /// The group above it; empty for the root.
    pub parent_id: String,
    /// `active`, or `removed` while statements still run in a group that the configuration no longer has.
    pub state: String,
    /// How its children share what it has.
    pub scheduling_policy: String,
    /// Its share beside its siblings.
    pub scheduling_weight: i32,
    /// Its place before its siblings.
    pub priority: i32,
    /// The class of work it is for.
    pub workload_class: String,
    /// The most statements it runs at once.
    #[schema(minimum = 1)]
    pub hard_concurrency_limit: i32,
    /// The most statements that wait in it.
    pub max_queued: i32,
    /// The memory above which it starts no statement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soft_memory_limit_bytes: Option<i64>,
    /// The most memory one of its statements gets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_query_memory_limit_bytes: Option<i64>,
    /// The most bytes it scans in a window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_quota_bytes: Option<i64>,
    /// The window's length in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_quota_period_s: Option<i64>,
    /// The statements that run in it now. Absent without `MANAGE`, as every counter below.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<i32>,
    /// The statements that wait in it now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<i32>,
    /// The memory its statements hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_reserved_bytes: Option<i64>,
    /// The bytes it has scanned in this window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_bytes_in_window: Option<i64>,
    /// When the next window starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime)]
    pub scan_window_resets_at: Option<String>,
    /// The fields whose value is above 9007199254740991 and is given as that; absent when there is none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clamped: Vec<String>,
}

/// A page of a compute's resource groups, in the engine's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ResourceGroupList {
    /// The groups.
    pub items: Vec<ResourceGroup>,
    /// The next page's token; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkloadQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The engine's `group` on the wire, with its counters when `counters`.
fn wire(group: proto::ResourceGroup, counters: bool) -> ResourceGroup {
    let mut clamped = Vec::new();
    let mut exact = |field: &str, value: Option<i64>| {
        if value.is_some_and(|v| v > EXACT_MAX) {
            clamped.push(field.to_owned());
        }
        value.map(|v| v.min(EXACT_MAX))
    };
    let resets_at = group
        .scan_window_resets_at
        .filter(|_| counters)
        .and_then(|t| Timestamp::new(t.seconds, t.nanos).ok());
    ResourceGroup {
        soft_memory_limit_bytes: exact("soft_memory_limit_bytes", group.soft_memory_limit_bytes),
        per_query_memory_limit_bytes: exact(
            "per_query_memory_limit_bytes",
            group.per_query_memory_limit_bytes,
        ),
        scan_quota_bytes: exact("scan_quota_bytes", group.scan_quota_bytes),
        scan_quota_period_s: exact("scan_quota_period_s", group.scan_quota_period_s),
        memory_reserved_bytes: exact(
            "memory_reserved_bytes",
            group.memory_reserved_bytes.filter(|_| counters),
        ),
        scan_bytes_in_window: exact(
            "scan_bytes_in_window",
            group.scan_bytes_in_window.filter(|_| counters),
        ),
        group_id: group.group_id,
        parent_id: group.parent_id,
        state: group.state,
        scheduling_policy: group.scheduling_policy,
        scheduling_weight: group.scheduling_weight,
        priority: group.priority,
        workload_class: group.workload_class,
        hard_concurrency_limit: group.hard_concurrency_limit,
        max_queued: group.max_queued,
        running: group.running.filter(|_| counters),
        queued: group.queued.filter(|_| counters),
        scan_window_resets_at: resets_at.map(|t| t.to_string()),
        clamped,
    }
}

/// `GET /api/v1/w/{ws}/computes/{compute}/workload`.
pub(super) async fn get(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<WorkloadQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let size =
        i32::try_from(PageSize::new(query.page_size).map_err(HttpError)?.get()).unwrap_or(i32::MAX);
    let filters = page::filters_of(raw.as_deref());
    let now = Timestamp::now();
    let from = match &query.page_token {
        None => None,
        Some(token) => {
            let key = page::decode(token, &filters, now).map_err(HttpError)?;
            match (
                key.first().and_then(Value::as_str),
                key.get(1).and_then(Value::as_str),
            ) {
                (Some(member), Some(engines)) => Some((member.to_owned(), engines.to_owned())),
                _ => return Err(internal("a page token without its key")),
            }
        }
    };
    let compute = ready(&api, &caller, workspace_id, &name, "workload", false).await?;
    let member = compute.serving()?;
    let member_id = member.id.to_string();
    let engines_token = match from {
        None => String::new(),
        Some((of, token)) if of == member_id => token,
        Some(_) => return Err(HttpError(page::no_longer_valid())),
    };
    let admin = client(&api, member).await?;
    let answer = asked(admin.resource_groups_page(size, &engines_token))
        .await
        .map_err(|e| {
            if !engines_token.is_empty() && e.is(INVALID_REQUEST) {
                HttpError(page::no_longer_valid())
            } else {
                e.answer()
            }
        })?;
    let counters = compute.may(Privilege::Manage);
    let next = Some(answer.next_page_token).filter(|t| !t.is_empty());
    Ok(no_store(
        ApiJson(ResourceGroupList {
            items: answer
                .groups
                .into_iter()
                .map(|g| wire(g, counters))
                .collect(),
            next_page_token: next.map(|token| {
                page::encode(vec![json!(member_id), json!(token)], &filters, now)
                    .as_str()
                    .to_owned()
            }),
        })
        .into_response(),
    ))
}

#[cfg(test)]
mod tests {
    use super::{EXACT_MAX, proto, wire};

    fn group() -> proto::ResourceGroup {
        proto::ResourceGroup {
            group_id: "root".into(),
            soft_memory_limit_bytes: Some(EXACT_MAX),
            scan_quota_bytes: Some(i64::MAX),
            running: Some(0),
            memory_reserved_bytes: Some(i64::MAX),
            scan_window_resets_at: Some(proto::Timestamp {
                seconds: 1_766_000_000,
                nanos: 0,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_number_json_cannot_keep_is_clamped_and_named() {
        let all = wire(group(), true);
        assert_eq!(all.soft_memory_limit_bytes, Some(EXACT_MAX));
        assert_eq!(all.scan_quota_bytes, Some(EXACT_MAX));
        assert_eq!(all.clamped, ["scan_quota_bytes", "memory_reserved_bytes"]);
        assert_eq!(all.running, Some(0));
        assert_eq!(
            all.scan_window_resets_at.as_deref(),
            Some("2025-12-17T19:33:20Z")
        );
    }

    #[test]
    fn without_the_counters_none_is_there_or_named() {
        let settings = wire(group(), false);
        assert_eq!(settings.running, None);
        assert_eq!(settings.memory_reserved_bytes, None);
        assert_eq!(settings.scan_window_resets_at, None);
        assert_eq!(settings.clamped, ["scan_quota_bytes"]);
    }
}
