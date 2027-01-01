// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `loadTable`: `GET /v1/{prefix}/namespaces/{namespace}/tables/{table}`. The caller needs `READ` on the table; the
//! answer is its stored metadata file, read through
//! [`Commits::files`](crate::iceberg::commit::route::Commits::files) after the transaction ends, with the `ETag` a
//! commit answers and a `304` for an `If-None-Match` that holds it (decided before the file is read).
//!
//! `snapshots=refs` keeps only the snapshots a branch or tag points at, as Iceberg's
//! `TableMetadata.Builder.suppressHistoricalSnapshots`; `all` (the default) keeps every one.
//!
//! Through a branch's warehouse the answer is the table's stored metadata with the branch's head as `main`
//! ([`crate::branches::view::as_main`]).
//!
//! A table that a row filter or column mask applies to for the caller is `403` `KRISHIV_POLICY_REQUIRES_ENGINE`,
//! before the `ETag` is compared: its files hold the rows and values the policy keeps from the caller.
//!
//! **Keys.** A client that asks for them (`X-Iceberg-Access-Delegation: vended-credentials`) gets a storage key for
//! the table in `config` ([`crate::iceberg::keys`]), cut last, so an answer that fails leaves no key behind. The
//! `ETag` then names the key's ten minutes too, and a `304` is never given for a key about to end.
//!
//! **Not here yet:** the audited read (AU-T4b); a compute's own load of a table with a policy, which is refused as
//! everyone's is until the engine applies policies (ID2-4b).

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use crate::branches::through::Through;
use crate::iceberg::address::namespace_of_table;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::route::{defect, stored};
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Object, Verb};
use crate::iceberg::keys::{
    Access, Asker, KeyAsk, Refusals, TableKey, asks_for_keys, live_buckets,
};
use crate::iceberg::routes::{
    Asked, Call, Caught, IcebergState, Want, caller, no_table, open_any_for, path,
};
use crate::iceberg::trace::{Act, Subject};
use crate::iceberg::wire::LoadTableResponse;
use crate::iceberg::{EtagInputs, not_modified, table_etag};

/// Which snapshots a load answers (the `snapshots` query parameter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snapshots {
    /// Every snapshot.
    All,
    /// Only those a branch or tag points at.
    Refs,
}

impl Snapshots {
    /// The parameter's value; absent is `all`.
    ///
    /// # Errors
    /// [`IcebergError::BadRequest`] for any other value.
    pub fn parse(value: Option<&str>) -> Result<Self, IcebergError> {
        match value {
            None | Some("all") => Ok(Self::All),
            Some("refs") => Ok(Self::Refs),
            Some(other) => Err(IcebergError::BadRequest(format!(
                "`snapshots` is `all` or `refs`, not `{other}`"
            ))),
        }
    }
}

/// The metadata with only the snapshots `refs` point at, as Iceberg's `suppressHistoricalSnapshots`. The current
/// snapshot is the `main` branch's, so it stays.
#[must_use]
pub fn only_referenced(mut metadata: TableMetadata) -> TableMetadata {
    let map = metadata.as_map_mut();
    let mut kept: BTreeSet<i64> = BTreeSet::new();
    if let Some(Value::Object(refs)) = map.get("refs") {
        kept.extend(
            refs.values()
                .filter_map(|r| r.get("snapshot-id").and_then(Value::as_i64)),
        );
    }
    if let Some(current) = map.get("current-snapshot-id").and_then(Value::as_i64) {
        kept.insert(current);
    }
    let mut removed: BTreeSet<i64> = BTreeSet::new();
    if let Some(Value::Array(snapshots)) = map.get_mut("snapshots") {
        snapshots.retain(|s| {
            let id = s.get("snapshot-id").and_then(Value::as_i64);
            let keep = id.is_some_and(|id| kept.contains(&id));
            if !keep && let Some(id) = id {
                removed.insert(id);
            }
            keep
        });
    }
    // As `rewriteSnapshotsInternal`: a suppressed snapshot's statistics and partition statistics go with it.
    for list in ["statistics", "partition-statistics"] {
        if let Some(Value::Array(files)) = map.get_mut(list) {
            files.retain(|f| {
                f.get("snapshot-id")
                    .and_then(Value::as_i64)
                    .is_none_or(|id| !removed.contains(&id))
            });
        }
    }
    metadata
}

type Params = Query<std::collections::BTreeMap<String, String>>;

pub(crate) async fn load_table(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    raw: Result<Params, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let support_id = support_id.to_string();
    let result = load(&state, caught, names, raw, &headers, &support_id).await;
    state.answer_as(&support_id, result)
}

async fn load(
    state: &IcebergState,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    raw: Result<Params, QueryRejection>,
    headers: &HeaderMap,
    support_id: &str,
) -> Result<Response, IcebergError> {
    let engine = caught.is_engine();
    let (caller, cap) = caller(caught)?;
    let (prefix, namespace, name) = path(names)?;
    let query = raw
        .map(|Query(q)| q)
        .map_err(|r| IcebergError::BadRequest(r.body_text()))?;
    let snapshots = Snapshots::parse(query.get("snapshots").map(String::as_str))?;
    let want = Want {
        state,
        support_id,
        act: Act::LoadTable,
        verb: Verb::Read,
    };
    let scope = open_any_for(&want, caller, &cap, &prefix).await?;
    let namespace = namespace_of_table(&namespace, &name)?;
    let (scope, schema) = scope.schema_for(&want, &namespace).await?;
    let (scope, table) = scope.table_for(&want, &schema, &name).await?;
    let object = Object::Table {
        catalog: &scope.catalog,
        schema: &schema,
        table: &table,
    };
    let read = Asked {
        act: Act::LoadTable,
        verb: Verb::Read,
        subject: Subject::table(&scope.catalog, &schema, &table),
    };
    if let Err(no) = scope.require(Verb::Read, object, "loading this table") {
        return Err(scope.refused(state, support_id, &read, no).await);
    }
    // An outside client gets one key for what it may do here; our engine asks `loadCredentials` when it writes.
    let writes = !engine
        && !scope.catalog.read_only()
        && scope
            .require(Verb::Write, object, "writing to this table")
            .is_ok();
    let access = if writes {
        Access::ReadWrite
    } else {
        Access::Read
    };
    let mut scope = scope
        .unpoliced(state, &caller, support_id, &read, (&schema, &table))
        .await?;
    let permission_version = scope.permission_version();
    let held = scope.held(&table).await?;
    let workspace_id = scope.writer.workspace_id;
    scope.tx.rollback().await?;
    let absent = || no_table(&schema, &name);
    let metadata_location = table.metadata_location.clone().ok_or_else(absent)?;
    let tag_of = |key_bucket| {
        table_etag(&EtagInputs {
            metadata_location: &metadata_location,
            permission_version,
            policy_version: table.policy_version,
            key_bucket,
            branch_id: held.as_ref().map(|h| h.branch_id),
        })
    };
    let asker = Asker::of(engine);
    let keys = state
        .commits
        .keys()
        .filter(|k| asks_for_keys(headers) && k.offers(caller.org_id, &table, asker));
    let asked = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok());
    let kept = match keys {
        None => Some(tag_of(None)).filter(|tag| not_modified(asked, tag)),
        // `*` says nothing about the key the client holds, so it gets a new one.
        Some(_) if asked.is_some_and(|a| a.trim() == "*") => None,
        Some(_) => live_buckets(state.clock.now())
            .map(|bucket| tag_of(Some(bucket)))
            .find(|tag| not_modified(asked, tag)),
    };
    if let Some(etag) = kept {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, tag(&etag)?)]).into_response());
    }
    let files = state
        .commits
        .files(caller.org_id, &Committer::caller(&caller, None), &table);
    let mut metadata = stored(&*files, &metadata_location).await?;
    if let Some(held) = &held {
        let place = (caller.org_id, workspace_id);
        let current = (metadata_location.as_str(), &metadata);
        metadata = Through::read(&state.store, place, &*files, held, current)
            .await?
            .seen(&metadata);
    }
    if snapshots == Snapshots::Refs {
        metadata = only_referenced(metadata);
    }
    // Last, so that a load that fails on its metadata leaves no key behind.
    let key = match keys {
        None => None,
        Some(keys) => {
            let ask = KeyAsk {
                org_id: caller.org_id,
                workspace_id,
                principal_id: caller.principal_id,
                table: &table,
                access,
                asker,
                support_id,
            };
            match keys.cut(ask).await {
                Ok(key) => key,
                Err(error) => {
                    let refusals = Refusals {
                        state,
                        caller,
                        cap: &cap,
                        prefix: &prefix,
                        support_id,
                    };
                    return Err(refusals.of(read.subject, access, error).await);
                }
            }
        }
    };
    let etag = tag(&tag_of(key.as_ref().map(TableKey::bucket)))?;
    let answer = LoadTableResponse {
        metadata_location: Some(metadata_location),
        metadata: Value::Object(metadata.as_map().clone()),
        config: key.as_ref().map(TableKey::config).unwrap_or_default(),
    };
    let mut response = ([(header::ETAG, etag)], Json(answer)).into_response();
    if key.is_some() {
        // A private cache may keep it for its own `If-None-Match`, a shared one may not.
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    }
    Ok(response)
}

fn tag(etag: &str) -> Result<HeaderValue, IcebergError> {
    HeaderValue::from_str(etag).map_err(|_| defect("the ETag is no header value"))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use serde_json::json;

    use super::*;

    #[test]
    fn the_snapshots_parameter_is_all_or_refs() {
        assert_eq!(Snapshots::parse(None).ok(), Some(Snapshots::All));
        assert_eq!(Snapshots::parse(Some("all")).ok(), Some(Snapshots::All));
        assert_eq!(Snapshots::parse(Some("refs")).ok(), Some(Snapshots::Refs));
        assert!(Snapshots::parse(Some("REFS")).is_err());
    }

    #[test]
    fn refs_keeps_the_snapshots_a_branch_or_tag_points_at() {
        let metadata = TableMetadata::from_value(json!({
            "current-snapshot-id": 3,
            "refs": {"main": {"snapshot-id": 3, "type": "branch"}, "t": {"snapshot-id": 1, "type": "tag"}},
            "snapshots": [{"snapshot-id": 1}, {"snapshot-id": 2}, {"snapshot-id": 3}],
            "statistics": [{"snapshot-id": 2, "statistics-path": "s2"}, {"snapshot-id": 3, "statistics-path": "s3"}],
            "partition-statistics": [{"snapshot-id": 2, "statistics-path": "p2"}, {"snapshot-id": 1, "statistics-path": "p1"}],
            "x-kept": true
        }))
        .expect("an object");
        let kept = only_referenced(metadata);
        assert_eq!(
            kept.as_map().get("snapshots"),
            Some(&json!([{"snapshot-id": 1}, {"snapshot-id": 3}]))
        );
        assert_eq!(
            kept.as_map().get("statistics"),
            Some(&json!([{"snapshot-id": 3, "statistics-path": "s3"}]))
        );
        assert_eq!(
            kept.as_map().get("partition-statistics"),
            Some(&json!([{"snapshot-id": 1, "statistics-path": "p1"}]))
        );
        assert_eq!(kept.as_map().get("x-kept"), Some(&json!(true)));
    }
}
