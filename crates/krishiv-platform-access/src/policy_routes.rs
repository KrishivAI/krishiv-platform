// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tag policy routes of [`crate::tags`] (design `platform-id2-governed-tags.md` sections 4 and 5, row ID2-4a):
//! `GET`/`POST /api/v1/w/{ws}/tags/{tag}/policies` and `DELETE …/policies/{id}`. What a policy does to a read is
//! [`crate::policy`]'s.
//!
//! **Making and deleting** a policy need `MANAGE` on the tag, decided as a change of the tag is
//! ([`crate::tag_routes`]) with the tag's row locked, so the value a policy names is one of the tag's as it is made,
//! and a tag has at most [`MAX_POLICIES`]. The expression is checked before anything is read or written
//! ([`crate::policy::expression::check`]), and `except_teams` names teams of the organization. A policy is never
//! changed: it is deleted and made again.
//!
//! A policy that reaches a table whose rows a pipeline has copied blocks the pipeline's view until the block is released
//! ([`crate::policy::dependents`], [`crate::policy_block_routes`]).
//!
//! Each change writes one `policy.create` or `policy.delete` record, whose object is the tag and whose details carry
//! the policy, and raises the workspace's permission version with one `policy.created` or `policy.deleted` event,
//! in the same transaction. `policy.create` carries the expression too: a policy that is gone can be read there.
//!
//! **Listing** needs `USE` on the tag, else the `404` of a tag that is not there, by `(created_at, id)`.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, page};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::names::nfc;
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PageSize, PlatformId, PrincipalRef, TagId, TagPolicyId, TeamId,
};
use serde_json::Value;
use uuid::Uuid;

use crate::decide::failure;
use crate::decision::{Outcome, Verb};
use crate::grant_read::principal_refs;
use crate::grant_routes::{problem, signed_in, workspace_of};
use crate::policy::dependents::Watch;
use crate::policy::expression;
use crate::policy::read::kind_of;
use crate::tag_assignment_routes::{after_of, decide_one, named};
use crate::tag_routes::{ListQuery, Row, TagRoutes, db, read_row, tag_nodes, tag_of};
use crate::tags::{self, NewTagPolicy, TagPolicy, TagPolicyKind};
use crate::write::tag_event;

/// The most policies one tag has.
pub const MAX_POLICIES: i64 = 100;
/// The most teams one policy leaves out.
const MAX_TEAMS: usize = 100;

/// `(id, value, kind, expression, except_team_ids, created_by, created_at)`.
type PolicyRow = (
    Uuid,
    Option<String>,
    String,
    String,
    Vec<Uuid>,
    Uuid,
    String,
);

/// The policy routes' state; cheap to clone.
#[derive(Clone, Debug)]
pub struct TagPolicyRoutes {
    tags: TagRoutes,
}

/// A checked [`NewTagPolicy`].
pub(crate) struct New {
    value: Option<String>,
    kind: TagPolicyKind,
    expression: String,
    teams: Vec<Uuid>,
}

impl TagPolicyKind {
    /// As `tag_policies` and the audit record write it.
    fn word(self) -> &'static str {
        match self {
            Self::Mask => "mask",
            Self::RowFilter => "row_filter",
        }
    }
}

impl From<TagPolicyKind> for expression::Kind {
    fn from(kind: TagPolicyKind) -> Self {
        match kind {
            TagPolicyKind::Mask => Self::Mask,
            TagPolicyKind::RowFilter => Self::RowFilter,
        }
    }
}

impl From<expression::Kind> for TagPolicyKind {
    fn from(kind: expression::Kind) -> Self {
        match kind {
            expression::Kind::Mask => Self::Mask,
            expression::Kind::RowFilter => Self::RowFilter,
        }
    }
}

/// The problem `why` of a new policy's `field`.
fn invalid(field: &str, why: impl Into<String>) -> ApiError {
    ApiError::invalid_fields(
        "The policy is not valid.",
        vec![problem(field, &why.into())],
    )
}

/// `body` as far as it can be checked without the tag.
pub(crate) fn checked(body: NewTagPolicy) -> Result<New, ApiError> {
    expression::check(body.kind.into(), &body.expression)
        .map_err(|p| invalid("expression", p.to_string()))?;
    if body.except_teams.len() > MAX_TEAMS {
        return Err(invalid("except_teams", "more than 100 teams"));
    }
    let teams = body
        .except_teams
        .iter()
        .map(|wire| {
            wire.parse::<TeamId>()
                .map(|id| id.as_uuid())
                .map_err(|_| invalid("except_teams", "holds what is not a team's id"))
        })
        .collect::<Result<BTreeSet<Uuid>, ApiError>>()?;
    Ok(New {
        value: body.value.as_deref().map(nfc),
        kind: body.kind,
        expression: body.expression,
        teams: teams.into_iter().collect(),
    })
}

impl TagPolicyRoutes {
    /// Over the tag routes' store and clock.
    #[must_use]
    pub fn new(tags: TagRoutes) -> Self {
        Self { tags }
    }

    /// `POST …/tags/{tag}/policies`.
    async fn create(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire): (Uuid, &str),
        body: NewTagPolicy,
    ) -> Result<Response, ApiError> {
        let entry = &tags::TAG_POLICY_CREATE;
        let new = checked(body)?;
        let tx = self.tags.begin(caller, workspace).await?;
        let (tx, tag) = self
            .tags
            .managed(tx, caller, recorder, (workspace, wire), entry)
            .await?;
        let wire = TagId::from_uuid(tag.0).to_string();
        let id = Uuid::now_v7();
        let policy = TagPolicyId::from_uuid(id).to_string();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made =
            insert_watched(attempt.tx(), workspace, &tag, id, &new, caller.principal_id).await;
        let teams: Vec<String> = new
            .teams
            .iter()
            .map(|t| TeamId::from_uuid(*t).to_string())
            .collect();
        let teams = teams.join(",");
        let mut details = vec![
            ("key", tag.1.as_str()),
            ("policy", policy.as_str()),
            ("kind", new.kind.word()),
            ("expression", new.expression.as_str()),
        ];
        if let Some(value) = &new.value {
            details.push(("value", value));
        }
        if !teams.is_empty() {
            details.push(("except_teams", &teams));
        }
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&wire),
                name: Some(&tag.1),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match made {
            Ok(answer) => {
                let data = serde_json::json!({"tag_id": wire, "policy_id": policy});
                match recorder.record(attempt.tx(), entry, &on).await {
                    Ok(()) => tag_event(
                        attempt.tx(),
                        workspace,
                        caller.principal_id,
                        "policy.created",
                        &data,
                    )
                    .await
                    .map(|()| (StatusCode::CREATED, axum::Json(answer)).into_response())
                    .map_err(|e| HttpError(failure(&e))),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, entry, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `DELETE …/tags/{tag}/policies/{id}`.
    async fn delete(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire, policy): (Uuid, &str, &str),
    ) -> Result<Response, ApiError> {
        let entry = &tags::TAG_POLICY_DELETE;
        let tx = self.tags.begin(caller, workspace).await?;
        let (tx, tag) = self
            .tags
            .managed(tx, caller, recorder, (workspace, wire), entry)
            .await?;
        let id = policy
            .parse::<TagPolicyId>()
            .map_err(|_| ApiError::not_found())?
            .as_uuid();
        let wire = TagId::from_uuid(tag.0).to_string();
        let policy = TagPolicyId::from_uuid(id).to_string();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let gone: Result<Option<(String, Option<String>)>, ApiError> = sqlx::query_as(
            "DELETE FROM tag_policies WHERE tag_id = $1 AND id = $2 RETURNING kind, value",
        )
        .bind(tag.0)
        .bind(id)
        .fetch_optional(&mut **attempt.tx())
        .await
        .map_err(db);
        let mut details = vec![("key", tag.1.as_str()), ("policy", policy.as_str())];
        if let Ok(Some((kind, value))) = &gone {
            details.push(("kind", kind));
            if let Some(value) = value {
                details.push(("value", value));
            }
        }
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&wire),
                name: Some(&tag.1),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match &gone {
            Ok(Some(_)) => {
                let data = serde_json::json!({"tag_id": wire, "policy_id": policy});
                match recorder.record(attempt.tx(), entry, &on).await {
                    Ok(()) => tag_event(
                        attempt.tx(),
                        workspace,
                        caller.principal_id,
                        "policy.deleted",
                        &data,
                    )
                    .await
                    .map(|()| StatusCode::NO_CONTENT.into_response())
                    .map_err(|e| HttpError(failure(&e))),
                    Err(error) => Err(error),
                }
            }
            Ok(None) => Err(HttpError(ApiError::not_found())),
            Err(error) => Err(HttpError(error.clone())),
        };
        attempt
            .end(recorder, entry, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `GET …/tags/{tag}/policies`.
    async fn list(
        &self,
        caller: Caller,
        (workspace, wire): (Uuid, &str),
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Response, ApiError> {
        const SQL: &str = concat!(
            "SELECT id, value, kind, expression, except_team_ids, created_by, ",
            "to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') ",
            "FROM tag_policies WHERE tag_id = $1 ",
            "AND ($2::timestamptz IS NULL OR (created_at, id) > ($2::timestamptz, $3::uuid)) ",
            "ORDER BY created_at, id LIMIT $4"
        );
        let size = PageSize::new(query.page_size)?.get();
        let tag = tag_of(wire).ok_or_else(ApiError::not_found)?;
        let filters = page::filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => Some(after_of(&page::decode(token, &filters, now)?)?),
        };
        let mut tx = self.tags.begin(caller, workspace).await?;
        let tag = read_row(&mut tx, tag, false)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let nodes = tag_nodes(workspace, tag.0, tag.4);
        if decide_one(&mut tx, caller, workspace, Verb::Use, &nodes).await? != Outcome::Allowed {
            return Err(ApiError::not_found());
        }
        let mut rows: Vec<PolicyRow> = sqlx::query_as(SQL)
            .bind(tag.0)
            .bind(after.as_ref().map(|a| a.0.as_str()))
            .bind(after.as_ref().map_or(Uuid::nil(), |a| a.1))
            .bind(i64::from(size) + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let more = rows.len() > size;
        rows.truncate(size);
        let items = answers(&mut tx, &tag, rows).await?;
        tx.commit().await.map_err(|e| failure(&e))?;
        let next_page_token = items.last().filter(|_| more).map(|last| {
            page::encode(
                vec![
                    Value::String(last.created_at.clone()),
                    Value::String(last.id.as_uuid().to_string()),
                ],
                &filters,
                now,
            )
        });
        let answer = Page {
            items,
            next_page_token,
        };
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }
}

/// [`insert`], and blocks the datasets that hold rows of a table the policy reaches.
async fn insert_watched(
    tx: &mut TenantTx,
    workspace: Uuid,
    tag: &Row,
    id: Uuid,
    new: &New,
    by: Uuid,
) -> Result<TagPolicy, ApiError> {
    let watch = Watch::policy(tx, tag.0).await?;
    let made = insert(tx, workspace, tag, id, new, by).await?;
    watch.block(tx, by).await?;
    Ok(made)
}

/// Writes `new` as the policy `id` of the locked `tag`.
pub(crate) async fn insert(
    tx: &mut TenantTx,
    workspace: Uuid,
    tag: &Row,
    id: Uuid,
    new: &New,
    by: Uuid,
) -> Result<TagPolicy, ApiError> {
    if let Some(value) = &new.value {
        if tag.2.is_empty() {
            return Err(invalid("value", "the tag takes no value"));
        }
        if !tag.2.contains(value) {
            return Err(invalid("value", "is not one of the tag's allowed values"));
        }
    }
    let found: i64 =
        sqlx::query_scalar("SELECT count(*) FROM principals WHERE id = ANY($1) AND kind = 'team'")
            .bind(&new.teams)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
    if usize::try_from(found).ok() != Some(new.teams.len()) {
        return Err(invalid("except_teams", "holds a team that is not there"));
    }
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM tag_policies WHERE tag_id = $1")
        .bind(tag.0)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    if held >= MAX_POLICIES {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            format!("The tag has {held} policies, the most one tag takes."),
        )
        .with_hint("Delete one first."));
    }
    let row: PolicyRow = sqlx::query_as(
        "INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, value, kind, expression, \
         except_team_ids, created_by) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, $6, $7, $8) \
         RETURNING id, value, kind, expression, except_team_ids, created_by, \
         to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(workspace)
    .bind(id)
    .bind(tag.0)
    .bind(&new.value)
    .bind(new.kind.word())
    .bind(&new.expression)
    .bind(&new.teams)
    .bind(by)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let mut made = answers(tx, tag, vec![row]).await?;
    made.pop().ok_or_else(ApiError::not_found)
}

/// The answers for `rows` of `tag`.
async fn answers(
    tx: &mut TenantTx,
    tag: &Row,
    rows: Vec<PolicyRow>,
) -> Result<Vec<TagPolicy>, ApiError> {
    let ids: BTreeSet<Uuid> = rows
        .iter()
        .flat_map(|r| r.4.iter().copied().chain([r.5]))
        .collect();
    let refs: BTreeMap<Uuid, PrincipalRef> =
        principal_refs(tx, &ids).await.map_err(|e| failure(&e))?;
    let wire = TagId::from_uuid(tag.0).to_string();
    rows.into_iter()
        .map(|row| {
            Ok(TagPolicy {
                id: TagPolicyId::from_uuid(row.0),
                tag: wire.clone(),
                key: tag.1.clone(),
                value: row.1,
                kind: kind_of(&row.2).map_err(|e| failure(&e))?.into(),
                expression: row.3,
                except_teams: row.4.iter().filter_map(|t| refs.get(t).cloned()).collect(),
                created_by: named(&refs, row.5),
                created_at: row.6,
            })
        })
        .collect()
}

/// Mounts [`tags::TAG_POLICIES`], [`tags::TAG_POLICY_CREATE`] and [`tags::TAG_POLICY_DELETE`] on `router`, answered
/// from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_tag_policies<S>(
    router: ApiRouter<S>,
    routes: &TagPolicyRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (a, b, c) = (routes.clone(), routes.clone(), routes.clone());
    router
        .mount(
            &tags::TAG_POLICIES,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, tag)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                a.list(caller, (ws, &tag), raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_POLICY_CREATE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, tag)): Path<(String, String)>,
                  ApiJson(body): ApiJson<NewTagPolicy>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                b.create(caller, &recorder, (ws, &tag), body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_POLICY_DELETE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, tag, id)): Path<(String, String, String)>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                c.delete(caller, &recorder, (ws, &tag, &id))
                    .await
                    .map_err(HttpError)
            },
        )
}
