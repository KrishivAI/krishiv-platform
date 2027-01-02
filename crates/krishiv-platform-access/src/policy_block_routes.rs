// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The blocks that policies put on the views of pipelines (design `platform-0.3-mv-streaming-tables.md` section 7.2):
//! which views a policy or a tag would block, the blocks on the views of a source, and their release.
//! What a block does is [`crate::policy`]'s.
//!
//! **Asking** which views a change of a tag would block (`POST …/tags/{tag}/affected-views`) needs what the change needs
//! and is decided as it is: the change is made, looked at and taken back. A refusal is recorded as one of that change.
//! The count is always the whole count; a view is named only to a caller who may see it.
//!
//! **Listing** the open blocks of a source and **releasing** one need `MANAGE` on the source. The owner of the view has
//! no say. A release opens one source and policy on one view, takes a reason, and writes one `view.policy_released`
//! record; the view opens when no block is left. It raises the workspace's permission version with one
//! `policy.block_released` event, in the same transaction. A source in the trash is hidden, so it is taken out first.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    QueryParam, RouteEntry,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::{ApiError, PlatformId, TableId, TagPolicyId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::decide::failure;
use crate::decision::{Kind, Outcome, Verb};
use crate::grant_routes::{GrantRoutes, hidden, problem, signed_in, workspace_of};
use crate::policy::blocks::{self, Asked};
use crate::policy::dependents::{Watch, Would};
use crate::policy_routes::{checked, insert};
use crate::read::{lock_permissions, lock_principal, read_workspace_in};
use crate::tag_assignment_routes::TagAssignmentRoutes;
use crate::tag_routes::{Refusal, db, denied};
use crate::tags::{self, NewTagPolicy, TagAssignmentBody};
use crate::write::{lock_securable, tag_event};

const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The most characters of a reason.
const MAX_REASON: usize = 1000;
/// The most views an answer names.
const MAX_NAMED: usize = 200;
/// How long the storage credentials of a table load stay valid: `KEY_TTL_FLOOR` of `krishiv-platform-ext`, which
/// `platformd` gives its store of keys (a test of `platformd` compares them).
pub const CREDENTIALS_SECONDS: u32 = 900;

/// The change of a tag that is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TagChange {
    /// A new policy of the tag: `policy`.
    CreatePolicy,
    /// The tag put on `object`, or its value there changed.
    Assign,
    /// The tag taken off `object`.
    Unassign,
}

/// The body of `POST /api/v1/w/{ws}/tags/{tag}/affected-views`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AffectedViewsQuestion {
    /// The change.
    pub change: TagChange,
    /// The policy, for `create_policy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub policy: Option<NewTagPolicy>,
    /// The object (`<type>/<id>`), for `assign` and `unassign`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub object: Option<String>,
    /// A column of the object; absent for the object itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub column: Option<String>,
    /// The tag's value there, for `assign`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub value: Option<String>,
}

/// A table of a pipeline that the caller may see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AffectedView {
    /// The table (`tbl_…`).
    pub table: String,
    /// Its name: catalog, schema and table.
    pub name: String,
}

/// What a change of a tag would block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AffectedViews {
    /// How many views it would block, those the caller may not see among them.
    pub count: usize,
    /// The first 200 of them that the caller may see, by name.
    pub views: Vec<AffectedView>,
    /// How many tables of the same pipelines feed the tables it reaches and would **not** be filtered or masked: the
    /// rows can still be read there.
    pub uncovered_count: usize,
    /// The first 200 of those that the caller may see, by name.
    pub uncovered: Vec<AffectedView>,
    /// How long storage credentials that were handed out before the change can stay valid, in seconds.
    pub credentials_valid_seconds: u32,
}

/// An open block on a view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PolicyBlock {
    /// The view's id in its pipeline, which a release names.
    #[schema(value_type = String)]
    pub dataset_id: Uuid,
    /// The block's own id, which a release names. A policy that reaches the source again after a release makes a block
    /// with another id.
    #[schema(value_type = String)]
    pub block_id: Uuid,
    /// The view; absent when the caller may not see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub view: Option<AffectedView>,
    /// The source (`tbl_…`).
    pub source: String,
    /// The policy that reached it (`tgp_…`); it may be deleted since.
    pub policy: String,
    /// Since when.
    #[schema(format = DateTime)]
    pub since: String,
}

/// `GET /api/v1/w/{ws}/policy-blocks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PolicyBlocks {
    /// The open blocks, oldest first, at most 1,000.
    pub items: Vec<PolicyBlock>,
}

/// The body of `POST /api/v1/w/{ws}/policy-blocks:release`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyBlockRelease {
    /// The view's id, as the list of blocks gives it.
    #[schema(value_type = String)]
    pub dataset_id: Uuid,
    /// The source (`tbl_…`).
    pub source: String,
    /// The block's id, as the list of blocks gives it. One that is not open any more answers 404.
    #[schema(value_type = String)]
    pub block_id: Uuid,
    /// Why its rows may be read without the policy: 1 to 1,000 characters, kept in the audit log.
    pub reason: String,
}

/// `POST /api/v1/w/{ws}/tags/{tag}/affected-views`.
pub static AFFECTED_VIEWS: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/tags/{tag}/affected-views",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "list_affected_views",
    summary: "Which views of pipelines a new policy of the tag, or a change of where the tag is, would block. Changes \
              nothing; needs what the change needs.",
    request: Some(schema::<AffectedViewsQuestion>),
    answers: &[Answer::json(200, "The views.", schema::<AffectedViews>)],
});

/// `GET /api/v1/w/{ws}/policy-blocks`.
pub static POLICY_BLOCKS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/policy-blocks",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(&[QueryParam::required("source", "The source table (`tbl_…`).")])
.doc(Doc {
    operation_id: "list_policy_blocks",
    summary: "The views that are blocked because a policy reached this source of theirs; needs `MANAGE` on the source.",
    request: None,
    answers: &[Answer::json(200, "The open blocks.", schema::<PolicyBlocks>)],
});

/// `POST /api/v1/w/{ws}/policy-blocks:release`.
pub static POLICY_BLOCK_RELEASE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/policy-blocks:release",
    WS_USE,
    Audit::Action("view.policy_released"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "release_policy_block",
    summary: "Releases one block on a view: its rows can be read without the policy by everyone who may read the view, \
              once no other block is left. Needs `MANAGE` on the source.",
    request: Some(schema::<PolicyBlockRelease>),
    answers: &[Answer::empty(204, "Released.")],
});

/// The entries of the blocks.
pub(crate) fn entries() -> [&'static RouteEntry; 3] {
    [&AFFECTED_VIEWS, &POLICY_BLOCKS, &POLICY_BLOCK_RELEASE]
}

/// `?source=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceQuery {
    source: String,
}

/// The routes' state; cheap to clone.
#[derive(Clone, Debug)]
pub struct PolicyBlockRoutes {
    assignments: TagAssignmentRoutes,
}

fn invalid(field: &str, why: &str) -> ApiError {
    ApiError::invalid_fields("The request is not valid.", vec![problem(field, why)])
}

impl PolicyBlockRoutes {
    /// Over the store and the resolvers of `assignments`.
    #[must_use]
    pub fn new(assignments: TagAssignmentRoutes) -> Self {
        Self { assignments }
    }

    /// `POST …/tags/{tag}/affected-views`.
    async fn affected(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, tag): (Uuid, &str),
        body: AffectedViewsQuestion,
    ) -> Result<Response, ApiError> {
        let (mut tx, would) = match body.change {
            TagChange::CreatePolicy => {
                if body.object.is_some() || body.column.is_some() || body.value.is_some() {
                    return Err(invalid("change", "create_policy takes only a policy"));
                }
                let policy = body.policy.ok_or_else(|| invalid("policy", "is missing"))?;
                self.policy(caller, recorder, (workspace, tag), policy)
                    .await?
            }
            change @ (TagChange::Assign | TagChange::Unassign) => {
                let object = body.object.ok_or_else(|| invalid("object", "is missing"))?;
                if body.policy.is_some() {
                    return Err(invalid("policy", "goes only with create_policy"));
                }
                let remove = change == TagChange::Unassign;
                if remove && body.value.is_some() {
                    return Err(invalid("value", "goes only with assign"));
                }
                let assignment = TagAssignmentBody {
                    value: body.value,
                    column: body.column,
                };
                self.assignments
                    .would(
                        caller,
                        recorder,
                        (workspace, &object, tag),
                        assignment,
                        remove,
                    )
                    .await?
            }
        };
        let answer = answer(&mut tx, caller, workspace, &would).await?;
        Ok(axum::Json(answer).into_response())
    }

    /// What the new policy would reach, decided as its creation is, and taken back.
    async fn policy(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire): (Uuid, &str),
        policy: NewTagPolicy,
    ) -> Result<(TenantTx, Would), ApiError> {
        let (tags, _) = self.assignments.parts();
        let new = checked(policy)?;
        let tx = tags.begin(caller, workspace).await?;
        let (mut tx, tag) = tags
            .managed(
                tx,
                caller,
                recorder,
                (workspace, wire),
                &tags::TAG_POLICY_CREATE,
            )
            .await?;
        let watch = Watch::policy(&mut tx, tag.0).await?;
        let before = Watch::tables(&mut tx, tag.0).await?;
        sqlx::query("SAVEPOINT would")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        insert(
            &mut tx,
            workspace,
            &tag,
            Uuid::now_v7(),
            &new,
            caller.principal_id,
        )
        .await?;
        let would = watch.would(&mut tx, &before).await?;
        sqlx::query("ROLLBACK TO SAVEPOINT would")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        Ok((tx, would))
    }

    /// Decides `MANAGE` on the source `wire` in a transaction of its own, with the locks of a write: its id. The
    /// table's row is locked before its path is read: a move takes no permission lock, so the decision is on where the
    /// table is until the transaction ends.
    async fn managed(
        &self,
        caller: Caller,
        workspace: Uuid,
        wire: &str,
        refusal: Option<(&Recorder, &'static RouteEntry)>,
    ) -> Result<(TenantTx, Uuid), ApiError> {
        let (tags, _) = self.assignments.parts();
        let source: TableId = wire
            .parse()
            .map_err(|_| invalid("source", "is not a table's id"))?;
        let id = source.as_uuid().to_string();
        let mut tx = tags.begin(caller, workspace).await?;
        lock_permissions(&mut tx, workspace)
            .await
            .map_err(|e| failure(&e))?;
        lock_principal(&mut tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?;
        lock_securable(&mut tx, (caller.org_id, workspace), Kind::Table, &id)
            .await
            .map_err(|e| failure(&e))?;
        let found = blocks::table_path(&mut tx, workspace, source.as_uuid())
            .await
            .map_err(|e| failure(&e))?;
        // A table that is not there is decided as one the caller may not see.
        let object = format!("{}/{id}", Kind::Table.word());
        let nodes = match &found {
            Some(path) => path.clone(),
            None => GrantRoutes::nodes(workspace, &object, None),
        };
        let outcome = GrantRoutes::manage_unlocked_in(&mut tx, caller, workspace, &nodes).await?;
        if found.is_none() || outcome == Outcome::Hidden {
            return Err(hidden(Kind::Table, &source.to_string()));
        }
        if outcome != Outcome::Allowed {
            drop(tx);
            if let Some((recorder, entry)) = refusal {
                tags.refused(&Refusal {
                    caller,
                    recorder,
                    workspace,
                    entry,
                    object: (Kind::Table.word(), &source.to_string()),
                    privilege: "MANAGE",
                })
                .await?;
            }
            return Err(denied());
        }
        Ok((tx, source.as_uuid()))
    }

    /// `GET …/policy-blocks?source=`.
    async fn list(
        &self,
        caller: Caller,
        workspace: Uuid,
        query: SourceQuery,
    ) -> Result<Response, ApiError> {
        let (mut tx, source) = self.managed(caller, workspace, &query.source, None).await?;
        let rows: Vec<(Uuid, Uuid, Option<Uuid>, Uuid, String)> = sqlx::query_as(
            "SELECT d.id, (e->>'id')::uuid, d.table_id, (e->>'policy')::uuid, \
                    to_char((e->>'since')::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
             FROM pipeline_datasets d CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) e \
             WHERE d.policy_block <> '[]'::jsonb AND e->>'source' = $1::uuid::text \
               AND e->>'released_at' IS NULL \
             ORDER BY (e->>'since')::timestamptz, d.id, e->>'policy' LIMIT 1000",
        )
        .bind(source)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let tables: BTreeSet<Uuid> = rows.iter().filter_map(|r| r.2).collect();
        let names = named(&mut tx, caller, workspace, &tables).await?;
        let wire = TableId::from_uuid(source).to_string();
        let items = rows
            .into_iter()
            .map(|(dataset_id, block_id, table, policy, since)| PolicyBlock {
                dataset_id,
                block_id,
                view: table.and_then(|t| names.get(&t).cloned()),
                source: wire.clone(),
                policy: TagPolicyId::from_uuid(policy).to_string(),
                since,
            })
            .collect();
        Ok(axum::Json(PolicyBlocks { items }).into_response())
    }

    /// `POST …/policy-blocks:release`.
    async fn release(
        &self,
        caller: Caller,
        recorder: &Recorder,
        workspace: Uuid,
        body: PolicyBlockRelease,
    ) -> Result<Response, ApiError> {
        let entry = &POLICY_BLOCK_RELEASE;
        let reason = body.reason.trim();
        if reason.is_empty() || reason.chars().count() > MAX_REASON {
            return Err(invalid("reason", "must be 1 to 1,000 characters"));
        }
        let (tx, source) = self
            .managed(caller, workspace, &body.source, Some((recorder, entry)))
            .await?;
        let asked = Asked {
            dataset: body.dataset_id,
            source,
            block: body.block_id,
        };
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let Some(released) =
            blocks::release(attempt.tx(), caller.principal_id, &asked, reason).await?
        else {
            return Err(ApiError::not_found());
        };
        let (kind, id) = blocks::audited(released.pipeline, released.table);
        let policy = TagPolicyId::from_uuid(released.policy).to_string();
        let source = TableId::from_uuid(source).to_string();
        let details = [
            ("policy", policy.as_str()),
            ("source", source.as_str()),
            ("reason", reason),
        ];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind,
                id: Some(&id),
                name: Some(&released.name),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let data = serde_json::json!({ "policy_id": policy, "source": source });
        let made = match recorder.record(attempt.tx(), entry, &on).await {
            Ok(()) => tag_event(
                attempt.tx(),
                workspace,
                caller.principal_id,
                "policy.block_released",
                &data,
            )
            .await
            .map(|()| StatusCode::NO_CONTENT.into_response())
            .map_err(|e| HttpError(failure(&e))),
            Err(error) => Err(error),
        };
        attempt
            .end(recorder, entry, &on, made)
            .await
            .map_err(|e| e.0)
    }
}

/// The answer for `would`: every view counted, and named where the caller may see it.
async fn answer(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    would: &Would,
) -> Result<AffectedViews, ApiError> {
    let datasets: BTreeSet<Uuid> = would.hits.iter().map(|h| h.dataset).collect();
    let asked: Vec<Uuid> = datasets.iter().copied().collect();
    // A temporary view has no row: it is no view that is blocked, what reads through it is.
    let rows: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT table_id FROM pipeline_datasets WHERE id = ANY($1)")
            .bind(&asked)
            .fetch_all(&mut **tx)
            .await
            .map_err(db)?;
    // The tables of the same pipeline that the reached tables are made from, unless they are reached too.
    let reached: Vec<Uuid> = would.tables.iter().copied().collect();
    let uncovered: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT r.table_id FROM dataset_sources s \
         JOIN pipeline_datasets made ON made.id = s.dataset_id \
         JOIN pipeline_datasets r ON r.pipeline_id = s.pipeline_id AND r.table_id = s.source_table_id \
         WHERE made.table_id = ANY($1) AND s.retired_at IS NULL AND r.retired_at IS NULL \
           AND r.table_id <> ALL($1)",
    )
    .bind(&reached)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    let count = rows.len();
    let views: BTreeSet<Uuid> = rows.into_iter().flatten().collect();
    let uncovered: BTreeSet<Uuid> = uncovered.into_iter().collect();
    Ok(AffectedViews {
        count,
        views: first(named(tx, caller, workspace, &views).await?),
        uncovered_count: uncovered.len(),
        uncovered: first(named(tx, caller, workspace, &uncovered).await?),
        credentials_valid_seconds: CREDENTIALS_SECONDS,
    })
}

/// The first [`MAX_NAMED`] of `views` by name.
fn first(views: BTreeMap<Uuid, AffectedView>) -> Vec<AffectedView> {
    let mut views: Vec<AffectedView> = views.into_values().collect();
    views.sort_by(|a, b| (&a.name, &a.table).cmp(&(&b.name, &b.table)));
    views.truncate(MAX_NAMED);
    views
}

/// Those of `tables` that the caller sees, with their names.
async fn named(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    tables: &BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, AffectedView>, ApiError> {
    if tables.is_empty() {
        return Ok(BTreeMap::new());
    }
    let read = read_workspace_in(tx, workspace, caller.principal_id)
        .await
        .map_err(|e| failure(&e))?;
    let asked: Vec<Uuid> = tables.iter().copied().collect();
    let names: BTreeMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT o.id, c.name || '.' || s.name || '.' || o.name \
         FROM objects o JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id \
         WHERE o.id = ANY($1)",
    )
    .bind(&asked)
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?
    .into_iter()
    .collect();
    let mut seen = BTreeMap::new();
    for (table, name) in names {
        let Some(path) = blocks::table_path(tx, workspace, table)
            .await
            .map_err(|e| failure(&e))?
        else {
            continue;
        };
        if matches!(
            read.decide(workspace, &path, Verb::Use).outcome,
            Outcome::Allowed | Outcome::Denied
        ) {
            let view = AffectedView {
                table: TableId::from_uuid(table).to_string(),
                name,
            };
            seen.insert(table, view);
        }
    }
    Ok(seen)
}

/// Mounts [`AFFECTED_VIEWS`], [`POLICY_BLOCKS`] and [`POLICY_BLOCK_RELEASE`] on `router`, answered from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_policy_blocks<S>(
    router: ApiRouter<S>,
    routes: &PolicyBlockRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (a, b, c) = (routes.clone(), routes.clone(), routes.clone());
    router
        .mount(
            &AFFECTED_VIEWS,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, tag)): Path<(String, String)>,
                  ApiJson(body): ApiJson<AffectedViewsQuestion>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                a.affected(caller, &recorder, (ws, &tag), body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &POLICY_BLOCKS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  ApiQuery(query): ApiQuery<SourceQuery>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                b.list(caller, ws, query).await.map_err(HttpError)
            },
        )?
        .mount(
            &POLICY_BLOCK_RELEASE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(body): ApiJson<PolicyBlockRelease>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                c.release(caller, &recorder, ws, body)
                    .await
                    .map_err(HttpError)
            },
        )
}
