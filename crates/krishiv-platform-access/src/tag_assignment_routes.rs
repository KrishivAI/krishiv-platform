// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tag assignment routes of [`crate::tags`] (design `platform-id2-governed-tags.md` sections 2 and 5, row
//! ID2-3a): `PUT`/`DELETE /api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}` and
//! `GET /api/v1/w/{ws}/tags/{tag}/assignments`.
//!
//! **Putting a tag on an object** (or one of its columns), changing its value there, or taking it off needs
//! `WRITE` on the tag and `MANAGE` on the object, both decided in the write's own transaction after the
//! workspace's permission lock and the caller's principal lock (as `GrantRoutes::manage_in` does), so a right
//! lost since the route's gate read it writes nothing. The object's row is then locked `FOR SHARE`, as a grant's is
//! ([`crate::write`]), so an object dropped or purged since it was resolved is the hidden `404` and a purge leaves no
//! assignment behind. Last, the tag's row is read `FOR SHARE`, which orders the write against a tag `PATCH` that
//! removes the value it names ([`crate::tag_routes`]).
//!
//! The answers, in this order: a tag the caller cannot see, or no tag, is the hidden `404` of the tag; an object
//! the caller cannot see, or no object, the hidden `404` of the object; a tag seen without `WRITE` is `403`, as is
//! an object seen without `MANAGE`. The routes record their own refusals, naming the privilege lacked (`WRITE` on
//! the tag, `MANAGE` on the object); the access check records the hidden `404`.
//!
//! An object is one of the eight kinds a tag goes on (catalog, foreign catalog, schema, table, view, materialized
//! view, streaming table, volume), resolved by the grant routes' resolvers, so the row names it as `grants` does
//! (`object_type`, `object_id` the node's id). A column goes only on a table, view, materialized view or
//! streaming table, and is checked for its form only (1 to 255 characters, no control character): whether the
//! object has such a column is not checked, so an assignment can name one that is added later.
//!
//! A tag with allowed values takes one of them; a tag with none takes no value. A `PUT` that changes nothing
//! writes nothing: no row and no record. Otherwise the assignment keeps its id, takes the new value and is
//! assigned again by the caller, and one `tag.assign` record is written; a `DELETE` writes one `tag.unassign`.
//! Both name the tag as their object and carry the key, the object, the column and the value. A grant on the tag reads
//! what carries it, so either also raises the workspace's permission version and writes one
//! `tag.assignment_changed` event, in the same transaction.
//!
//! A write that brings one of the tag's policies to a table whose rows a pipeline has copied blocks the pipeline's view
//! until the block is released ([`crate::policy::dependents`]); so does a `DELETE` that lets the assignment of the
//! schema or catalog do so.
//!
//! **Listing a tag's assignments** needs `USE` on the tag (else the `404` of a tag that is not there) and holds
//! only the objects the caller sees (`GrantRoutes::visible`), by `(assigned_at, id)`, in rounds of
//! [`ROUND`] rows, at most [`ROUNDS`]: a page the bound stops short says `truncated`.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, RouteEntry, page,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::names::nfc;
use krishiv_platform_types::{
    ApiError, FieldProblem, HiddenObject, PageSize, PageToken, PersonId, PlatformId, PrincipalKind,
    PrincipalRef, TagAssignmentId, TagId,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::certifications;
use crate::decide::failure;
use crate::decision::{Kind, Node, Outcome, Verb};
use crate::grant_read::{Named, principal_refs};
use crate::grant_routes::{GrantRoutes, hidden, problem, signed_in, workspace_of};
use crate::policy::dependents::{Watch, Would};
use crate::read::{decide_many_in, lock_permissions, lock_principal};
use crate::shared::{ROUND, ROUNDS};
use crate::tag_routes::{MAX_WORD, Refusal, TagRoutes, db, denied, has_control, tag_nodes, tag_of};
use crate::tags::{self, TagAssignment, TagAssignmentBody, TagAssignmentPage};
use crate::write::{Securable, lock_securable, tag_event};

/// The kinds a tag goes on.
const TAGGABLE: [Kind; 8] = [
    Kind::Catalog,
    Kind::ForeignCatalog,
    Kind::Schema,
    Kind::Table,
    Kind::View,
    Kind::MaterializedView,
    Kind::StreamingTable,
    Kind::Volume,
];

/// The kinds a tag goes on a column of.
const WITH_COLUMNS: [Kind; 4] = [
    Kind::Table,
    Kind::View,
    Kind::MaterializedView,
    Kind::StreamingTable,
];

/// A tag as an assignment reads it: id, key, allowed values, owner.
type TagRow = (Uuid, String, Vec<String>, Uuid);

/// An assignment row: id, object type, object id, column, value, assigned by, assigned at.
type AssignmentRow = (Uuid, String, String, String, String, Uuid, String);

/// The routes' state: the tag routes (store, clock) and the grant routes' object resolvers.
#[derive(Clone)]
pub struct TagAssignmentRoutes {
    tags: TagRoutes,
    objects: GrantRoutes,
}

impl std::fmt::Debug for TagAssignmentRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TagAssignmentRoutes")
            .field("tags", &self.tags)
            .finish_non_exhaustive()
    }
}

/// `?column=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ColumnQuery {
    column: Option<String>,
}

/// `?page_size=&page_token=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The place an assignment is: the object as the path names it, and the column (`""` for the object itself).
struct Target<'a> {
    kind: Kind,
    /// `<kind>/<id>` as the path gives it.
    object: String,
    /// The id as the path gives it.
    id: &'a str,
    column: String,
}

/// What a write is allowed on: the tag's row, locked `FOR SHARE`, and the object's path.
struct Allowed {
    tag: TagRow,
    path: Vec<Named>,
}

/// The `tag.assignment_changed` event of a changed assignment of the tag on `object`: a grant on the tag may read
/// more or less now, so the permission version rises with it.
async fn told(
    tx: &mut TenantTx,
    workspace: Uuid,
    caller: Caller,
    (tag, object): (&str, &str),
) -> Result<(), HttpError> {
    let data = serde_json::json!({ "tag_id": tag, "object": object });
    tag_event(
        tx,
        workspace,
        caller.principal_id,
        "tag.assignment_changed",
        &data,
    )
    .await
    .map_err(|e| HttpError(failure(&e)))
}

fn bad_token() -> ApiError {
    ApiError::invalid_fields(
        "The page token is not one this server wrote.",
        vec![FieldProblem {
            field: "page_token".to_owned(),
            problem: "is not valid".to_owned(),
        }],
    )
}

/// The target `type`/`id`/`column` names, or the field's problem.
fn target_of<'a>(kind: &str, id: &'a str, column: Option<&str>) -> Result<Target<'a>, ApiError> {
    let kind = Kind::from_word(kind)
        .filter(|k| TAGGABLE.contains(k))
        .ok_or_else(|| {
            ApiError::invalid_fields(
                "A tag does not go on this kind of object.",
                vec![problem(
                    "type",
                    "is not catalog, foreign_catalog, schema, table, view, materialized_view, \
                     streaming_table or volume",
                )],
            )
        })?;
    let column = match column {
        None => String::new(),
        Some(column) => {
            let bad = |why: &str| {
                ApiError::invalid_fields("The column is not valid.", vec![problem("column", why)])
            };
            if !WITH_COLUMNS.contains(&kind) {
                return Err(bad(
                    "only a table, view, materialized view or streaming table has columns",
                ));
            }
            let length = column.chars().count();
            if length == 0 || length > MAX_WORD {
                return Err(bad("must be 1 to 255 characters"));
            }
            if has_control(column) {
                return Err(bad("holds a control character"));
            }
            column.to_owned()
        }
    };
    Ok(Target {
        kind,
        object: format!("{}/{id}", kind.word()),
        id,
        column,
    })
}

/// The value an assignment of `tag` stores (`""` for none; `value` is composed), or the field's problem.
fn value_of(tag: &TagRow, value: Option<String>) -> Result<String, ApiError> {
    let bad = |why: &str| {
        ApiError::invalid_fields("The value is not valid.", vec![problem("value", why)])
    };
    match (tag.2.is_empty(), value) {
        (true, None) => Ok(String::new()),
        (true, Some(_)) => Err(bad("the tag takes no value")),
        (false, None) => Err(bad("the tag takes one of its allowed values")),
        (false, Some(value)) => {
            if tag.2.contains(&value) {
                Ok(value)
            } else {
                Err(bad("is not one of the tag's allowed values"))
            }
        }
    }
}

/// The `404` of a tag the caller may not see for a write.
fn hidden_tag(wire: &str) -> ApiError {
    ApiError::hidden_object(HiddenObject {
        kind: Kind::Tag.word(),
        id: wire.to_owned(),
        privilege: "WRITE",
    })
}

/// Text that is empty as `None`.
fn some(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

impl TagAssignmentRoutes {
    /// The routes over `tags`' store and clock, resolving objects with `objects`' resolvers.
    #[must_use]
    pub fn new(tags: TagRoutes, objects: GrantRoutes) -> Self {
        Self { tags, objects }
    }

    /// Takes the locks of a write on `target` and decides `WRITE` on the tag and `MANAGE` on the object (module
    /// doc): the tag's row and the object's path when the caller may write, both rows locked `FOR SHARE`. A refusal is
    /// recorded here.
    async fn allowed(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire): (Uuid, &str),
        target: &Target<'_>,
        entry: &'static RouteEntry,
    ) -> Result<(TenantTx, Allowed), ApiError> {
        let tag = tag_of(wire).ok_or_else(ApiError::not_found)?;
        let found = self
            .objects
            .resolve(caller.org_id, workspace, &target.object)
            .await?;
        let mut tx = self.tags.begin(caller, workspace).await?;
        lock_permissions(&mut tx, workspace)
            .await
            .map_err(|e| failure(&e))?;
        lock_principal(&mut tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?;
        let Some(owner) = read_tag(&mut tx, tag, false).await?.map(|row| row.3) else {
            return Err(ApiError::not_found());
        };
        let tag_path = tag_nodes(workspace, tag, owner);
        let object_path = GrantRoutes::nodes(workspace, &target.object, found.as_deref());
        let on_tag = decide_one(&mut tx, caller, workspace, Verb::Write, &tag_path).await?;
        let on_object = decide_one(&mut tx, caller, workspace, Verb::Manage, &object_path).await?;
        let tag_wire = TagId::from_uuid(tag).to_string();
        if on_tag == Outcome::Hidden {
            return Err(hidden_tag(&tag_wire));
        }
        let Some(path) = found.filter(|_| on_object != Outcome::Hidden) else {
            return Err(hidden(target.kind, target.id));
        };
        let refused = if on_tag != Outcome::Allowed {
            Some((("tag", tag_wire.as_str()), "WRITE"))
        } else if on_object != Outcome::Allowed {
            Some(((target.kind.word(), target.id), "MANAGE"))
        } else {
            None
        };
        if let Some((object, privilege)) = refused {
            drop(tx);
            self.tags
                .refused(&Refusal {
                    caller,
                    recorder,
                    workspace,
                    entry,
                    object,
                    privilege,
                })
                .await?;
            return Err(denied());
        }
        // The object was resolved before this transaction: a drop or a purge may have committed since.
        let node = path.last().map_or("", |n| n.node.id.as_str());
        match lock_securable(&mut tx, (caller.org_id, workspace), target.kind, node)
            .await
            .map_err(|e| failure(&e))?
        {
            Securable::Live | Securable::NoTrash => {}
            Securable::Gone | Securable::InTrash | Securable::ValueGone => {
                return Err(hidden(target.kind, target.id));
            }
        }
        // The row as it is under the share lock: a `PATCH` that ran while this one waited is seen.
        let tag = read_tag(&mut tx, tag, true)
            .await?
            .ok_or_else(ApiError::not_found)?;
        if certifications::is_reserved(&tag.1) {
            return Err(certifications::reserved());
        }
        Ok((tx, Allowed { tag, path }))
    }

    /// What putting `tag` on `object` (`<type>/<id>`) or its column, with the value of `body`, would bring a policy to;
    /// with `remove`, taking it off. Decided as the write is, and taken back.
    pub(crate) async fn would(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, object, wire): (Uuid, &str, &str),
        body: TagAssignmentBody,
        remove: bool,
    ) -> Result<(TenantTx, Would), ApiError> {
        let (kind, id) = object.split_once('/').unwrap_or((object, ""));
        let target = target_of(kind, id, body.column.as_deref())?;
        let entry = if remove {
            &tags::TAG_UNASSIGN
        } else {
            &tags::TAG_ASSIGN
        };
        let (mut tx, allowed) = self
            .allowed(caller, recorder, (workspace, wire), &target, entry)
            .await?;
        let node = allowed
            .path
            .last()
            .map_or("", |n| n.node.id.as_str())
            .to_owned();
        let watch = Watch::assignment(&mut tx, allowed.tag.0).await?;
        let before = Watch::tables(&mut tx, allowed.tag.0).await?;
        sqlx::query("SAVEPOINT would")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if remove {
            sqlx::query(
                "DELETE FROM tag_assignments WHERE tag_id = $1 AND object_type = $2 AND object_id = $3 \
                 AND column_name = $4",
            )
            .bind(allowed.tag.0)
            .bind(target.kind.word())
            .bind(&node)
            .bind(&target.column)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        } else {
            let value = value_of(&allowed.tag, body.value.as_deref().map(nfc))?;
            let put = Put {
                tag: allowed.tag.0,
                kind: target.kind.word(),
                object_id: &node,
                column: &target.column,
                value: &value,
            };
            put_row(&mut tx, caller, workspace, &put).await?;
        }
        let would = watch.would(&mut tx, &before).await?;
        sqlx::query("ROLLBACK TO SAVEPOINT would")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        Ok((tx, would))
    }

    /// The routes the objects of a tag are resolved with, and the tags'.
    pub(crate) const fn parts(&self) -> (&TagRoutes, &GrantRoutes) {
        (&self.tags, &self.objects)
    }

    /// `PUT …/objects/{type}/{id}/tags/{tag}`.
    async fn assign(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, kind, id, wire): (Uuid, &str, &str, &str),
        body: TagAssignmentBody,
    ) -> Result<Response, ApiError> {
        let target = target_of(kind, id, body.column.as_deref())?;
        // Counted as it is stored and as a tag's own values are: composed.
        let value = body.value.as_deref().map(nfc);
        if let Some(value) = &value
            && value.chars().count() > MAX_WORD
        {
            return Err(ApiError::invalid_fields(
                "The value is not valid.",
                vec![problem("value", "more than 255 characters")],
            ));
        }
        let (tx, allowed) = self
            .allowed(
                caller,
                recorder,
                (workspace, wire),
                &target,
                &tags::TAG_ASSIGN,
            )
            .await?;
        let value = value_of(&allowed.tag, value)?;
        let object = object_of(&allowed.path, &target);
        let node_id = allowed
            .path
            .last()
            .map_or("", |n| n.node.id.as_str())
            .to_owned();
        let tag_wire = TagId::from_uuid(allowed.tag.0).to_string();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made = put_watched(
            attempt.tx(),
            caller,
            workspace,
            &Put {
                tag: allowed.tag.0,
                kind: target.kind.word(),
                object_id: &node_id,
                column: &target.column,
                value: &value,
            },
        )
        .await;
        let made = match made {
            Ok((row, changed)) => answer(attempt.tx(), &allowed.tag, &object, None, row)
                .await
                .map(|a| (a, changed)),
            Err(error) => Err(error),
        };
        let details = [
            ("key", allowed.tag.1.as_str()),
            ("object", object.as_str()),
            ("column", target.column.as_str()),
            ("value", value.as_str()),
        ];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&tag_wire),
                name: Some(&allowed.tag.1),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match made {
            Ok((answer, false)) => Ok((StatusCode::OK, axum::Json(answer)).into_response()),
            Ok((answer, true)) => match recorder.record(attempt.tx(), &tags::TAG_ASSIGN, &on).await
            {
                Ok(()) => told(attempt.tx(), workspace, caller, (&tag_wire, &object))
                    .await
                    .map(|()| (StatusCode::OK, axum::Json(answer)).into_response()),
                Err(error) => Err(error),
            },
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &tags::TAG_ASSIGN, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `DELETE …/objects/{type}/{id}/tags/{tag}?column=`.
    async fn unassign(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, kind, id, wire): (Uuid, &str, &str, &str),
        query: ColumnQuery,
    ) -> Result<Response, ApiError> {
        let target = target_of(kind, id, query.column.as_deref())?;
        let (tx, allowed) = self
            .allowed(
                caller,
                recorder,
                (workspace, wire),
                &target,
                &tags::TAG_UNASSIGN,
            )
            .await?;
        let object = object_of(&allowed.path, &target);
        let node_id = allowed
            .path
            .last()
            .map_or("", |n| n.node.id.as_str())
            .to_owned();
        let tag_wire = TagId::from_uuid(allowed.tag.0).to_string();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let (value, removed) = take_off(
            attempt.tx(),
            caller.principal_id,
            allowed.tag.0,
            (target.kind.word(), &node_id, &target.column),
        )
        .await;
        let details = [
            ("key", allowed.tag.1.as_str()),
            ("object", object.as_str()),
            ("column", target.column.as_str()),
            ("value", value.as_str()),
        ];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&tag_wire),
                name: Some(&allowed.tag.1),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match removed {
            Ok(true) => match recorder
                .record(attempt.tx(), &tags::TAG_UNASSIGN, &on)
                .await
            {
                Ok(()) => told(attempt.tx(), workspace, caller, (&tag_wire, &object))
                    .await
                    .map(|()| StatusCode::NO_CONTENT.into_response()),
                Err(error) => Err(error),
            },
            Ok(false) => Err(HttpError(ApiError::not_found())),
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &tags::TAG_UNASSIGN, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `GET …/tags/{tag}/assignments` (module doc).
    async fn list(
        &self,
        caller: Caller,
        (workspace, wire): (Uuid, &str),
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Response, ApiError> {
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let tag = tag_of(wire).ok_or_else(ApiError::not_found)?;
        let filters = page::filters_of(raw);
        let mut after = match &query.page_token {
            None => None,
            Some(token) => Some(after_of(&page::decode(
                token,
                &filters,
                jiff::Timestamp::now(),
            )?)?),
        };
        let mut tx = self.tags.begin(caller, workspace).await?;
        let tag_row = read_tag(&mut tx, tag, false)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let nodes = tag_nodes(workspace, tag, tag_row.3);
        if decide_one(&mut tx, caller, workspace, Verb::Use, &nodes).await? != Outcome::Allowed {
            return Err(ApiError::not_found());
        }
        tx.commit().await.map_err(|e| failure(&e))?;
        let round_rows = usize::try_from(ROUND).unwrap_or(usize::MAX);
        let mut kept: Vec<(AssignmentRow, String, String)> = Vec::new();
        let mut full = false;
        let mut ended = false;
        for _ in 0..ROUNDS {
            // Ended before `visible`, which opens its own: a request never holds two connections, so that requests
            // cannot wait on one another for a pool's last one.
            let mut tx = self.tags.begin(caller, workspace).await?;
            let mut round = next_rows(&mut tx, tag, after.as_ref()).await?;
            tx.commit().await.map_err(|e| failure(&e))?;
            // One row past the round says whether the rows go on.
            let more = round.len() > round_rows;
            round.truncate(round_rows);
            let objects: Vec<(&str, &str)> =
                round.iter().map(|r| (r.1.as_str(), r.2.as_str())).collect();
            let visible = self.objects.visible(caller, workspace, &objects).await?;
            for (row, listed) in round.into_iter().zip(visible) {
                after = Some((row.6.clone(), row.0));
                if let Some(listed) = listed {
                    let object = listed.path.last().map(Named::object).unwrap_or_default();
                    kept.push((row, object, listed.name));
                    if kept.len() == size {
                        full = true;
                        break;
                    }
                }
            }
            if full {
                break;
            }
            if !more {
                ended = true;
                break;
            }
        }
        let by: BTreeSet<Uuid> = kept.iter().map(|(r, _, _)| r.5).collect();
        let mut tx = self.tags.begin(caller, workspace).await?;
        let refs = principal_refs(&mut tx, &by)
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;
        let tag_wire = TagId::from_uuid(tag).to_string();
        let items: Vec<TagAssignment> = kept
            .into_iter()
            .map(|(row, object, name)| TagAssignment {
                id: TagAssignmentId::from_uuid(row.0),
                tag: tag_wire.clone(),
                key: tag_row.1.clone(),
                object,
                name: Some(name),
                column: some(&row.3).map(str::to_owned),
                value: some(&row.4).map(str::to_owned),
                assigned_by: named(&refs, row.5),
                assigned_at: row.6,
            })
            .collect();
        let next_page_token = if full {
            items.last().map(|last| {
                page::encode(
                    vec![
                        Value::String(last.assigned_at.clone()),
                        Value::String(last.id.as_uuid().to_string()),
                    ],
                    &filters,
                    jiff::Timestamp::now(),
                )
            })
        } else {
            None
        };
        let answer = TagAssignmentPage {
            items,
            next_page_token,
            truncated: !full && !ended,
        };
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }
}

/// The caller's `verb` decision on `nodes` in `tx`.
pub(crate) async fn decide_one(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    verb: Verb,
    nodes: &[Node],
) -> Result<Outcome, ApiError> {
    let decided = decide_many_in(tx, workspace, caller.principal_id, verb, &[nodes])
        .await
        .map_err(|e| failure(&e))?;
    Ok(decided.first().map_or(Outcome::Hidden, |d| d.outcome))
}

/// The tag `id`'s row, `FOR SHARE` when `lock`.
async fn read_tag(tx: &mut TenantTx, id: Uuid, lock: bool) -> Result<Option<TagRow>, ApiError> {
    const READ: &str = "SELECT id, key, allowed_values, owner_id FROM tags WHERE id = $1";
    const LOCK: &str = "SELECT id, key, allowed_values, owner_id FROM tags WHERE id = $1 FOR SHARE";
    sqlx::query_as(if lock { LOCK } else { READ })
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)
}

/// The object as an answer names it: its path's end, `<kind>/<wire id>`.
fn object_of(path: &[Named], target: &Target<'_>) -> String {
    path.last()
        .map_or_else(|| target.object.clone(), Named::object)
}

/// An assignment to put.
struct Put<'a> {
    tag: Uuid,
    kind: &'static str,
    object_id: &'a str,
    column: &'a str,
    value: &'a str,
}

/// Puts `put` in, or changes the value of the one already there (which keeps its id): the row after, and whether
/// anything changed. An assignment with the same value is left as it is.
async fn put_row(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    put: &Put<'_>,
) -> Result<(AssignmentRow, bool), ApiError> {
    const FIND: &str = concat!(
        "SELECT id, object_type, object_id, column_name, value, assigned_by, ",
        "to_char(assigned_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') ",
        "FROM tag_assignments WHERE tag_id = $1 AND object_type = $2 AND object_id = $3 AND column_name = $4 ",
        "FOR UPDATE"
    );
    const UPSERT: &str = concat!(
        "INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, column_name, value, ",
        "assigned_by) VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, $6, $7, $8) ",
        "ON CONFLICT (org_id, workspace_id, tag_id, object_type, object_id, column_name) DO UPDATE SET ",
        "value = EXCLUDED.value, assigned_by = EXCLUDED.assigned_by, assigned_at = now() ",
        "RETURNING id, object_type, object_id, column_name, value, assigned_by, ",
        "to_char(assigned_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    );
    let there: Option<AssignmentRow> = sqlx::query_as(FIND)
        .bind(put.tag)
        .bind(put.kind)
        .bind(put.object_id)
        .bind(put.column)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    if let Some(row) = there.filter(|row| row.4 == put.value) {
        return Ok((row, false));
    }
    let row: AssignmentRow = sqlx::query_as(UPSERT)
        .bind(workspace)
        .bind(Uuid::new_v4())
        .bind(put.tag)
        .bind(put.kind)
        .bind(put.object_id)
        .bind(put.column)
        .bind(put.value)
        .bind(caller.principal_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    Ok((row, true))
}

/// [`put_row`], and blocks the datasets that hold rows of a table it brings a policy to.
async fn put_watched(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    put: &Put<'_>,
) -> Result<(AssignmentRow, bool), ApiError> {
    let watch = Watch::assignment(tx, put.tag).await?;
    let made = put_row(tx, caller, workspace, put).await?;
    if made.1 {
        watch.block(tx, caller.principal_id).await?;
    }
    Ok(made)
}

/// Takes `tag` off the object or the column `on` (type, id, column): the value it had there (empty for none, kept for
/// the record of a refusal), and whether it was there. Blocks the datasets that hold rows of a table to which the
/// assignment above it then brings a policy.
async fn take_off(
    tx: &mut TenantTx,
    by: Uuid,
    tag: Uuid,
    on: (&str, &str, &str),
) -> (String, Result<bool, ApiError>) {
    let watch = match Watch::assignment(tx, tag).await {
        Ok(watch) => watch,
        Err(error) => return (String::new(), Err(error)),
    };
    let removed: Result<Option<String>, ApiError> = sqlx::query_scalar(
        "DELETE FROM tag_assignments WHERE tag_id = $1 AND object_type = $2 AND object_id = $3 \
         AND column_name = $4 RETURNING value",
    )
    .bind(tag)
    .bind(on.0)
    .bind(on.1)
    .bind(on.2)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db);
    match removed {
        Ok(Some(value)) => (value, watch.block(tx, by).await.map(|()| true)),
        Ok(None) => (String::new(), Ok(false)),
        Err(error) => (String::new(), Err(error)),
    }
}

/// A principal as an answer names it; one removed since keeps its id, as a person's.
pub(crate) fn named(refs: &BTreeMap<Uuid, PrincipalRef>, id: Uuid) -> PrincipalRef {
    refs.get(&id).cloned().unwrap_or_else(|| PrincipalRef {
        kind: PrincipalKind::Person,
        id: PersonId::from_uuid(id).to_string(),
        name: None,
    })
}

/// The answer of the assignment `row` of `tag` on `object`.
async fn answer(
    tx: &mut TenantTx,
    tag: &TagRow,
    object: &str,
    name: Option<String>,
    row: AssignmentRow,
) -> Result<TagAssignment, ApiError> {
    let refs = principal_refs(tx, &BTreeSet::from([row.5]))
        .await
        .map_err(|e| failure(&e))?;
    Ok(TagAssignment {
        id: TagAssignmentId::from_uuid(row.0),
        tag: TagId::from_uuid(tag.0).to_string(),
        key: tag.1.clone(),
        object: object.to_owned(),
        name,
        column: some(&row.3).map(str::to_owned),
        value: some(&row.4).map(str::to_owned),
        assigned_by: named(&refs, row.5),
        assigned_at: row.6,
    })
}

/// The key a token resumes after: `(assigned_at, id)`.
pub(crate) fn after_of(key: &[Value]) -> Result<(String, Uuid), ApiError> {
    let at = key.first().and_then(Value::as_str).map(str::to_owned);
    let id = key
        .get(1)
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    match (at, id) {
        (Some(at), Some(id)) => Ok((at, id)),
        _ => Err(bad_token()),
    }
}

/// The next [`ROUND`] + 1 assignments of `tag` after `after`, by `(assigned_at, id)`.
async fn next_rows(
    tx: &mut TenantTx,
    tag: Uuid,
    after: Option<&(String, Uuid)>,
) -> Result<Vec<AssignmentRow>, ApiError> {
    const SQL: &str = concat!(
        "SELECT id, object_type, object_id, column_name, value, assigned_by, ",
        "to_char(assigned_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') ",
        "FROM tag_assignments WHERE tag_id = $1 ",
        "AND ($2::timestamptz IS NULL OR (assigned_at, id) > ($2::timestamptz, $3::uuid)) ",
        "ORDER BY assigned_at, id LIMIT $4"
    );
    sqlx::query_as(SQL)
        .bind(tag)
        .bind(after.map(|a| a.0.as_str()))
        .bind(after.map_or(Uuid::nil(), |a| a.1))
        .bind(ROUND + 1)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)
}

/// Mounts [`tags::TAG_ASSIGN`], [`tags::TAG_UNASSIGN`] and [`tags::TAG_ASSIGNMENTS`] on `router`, answered from
/// `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_tag_assignments<S>(
    router: ApiRouter<S>,
    routes: &TagAssignmentRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (a, b, c) = (routes.clone(), routes.clone(), routes.clone());
    router
        .mount(
            &tags::TAG_ASSIGN,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, kind, id, tag)): Path<(String, String, String, String)>,
                  ApiJson(body): ApiJson<TagAssignmentBody>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                a.assign(caller, &recorder, (ws, &kind, &id, &tag), body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_UNASSIGN,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, kind, id, tag)): Path<(String, String, String, String)>,
                  ApiQuery(query): ApiQuery<ColumnQuery>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                b.unassign(caller, &recorder, (ws, &kind, &id, &tag), query)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_ASSIGNMENTS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, tag)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                c.list(caller, (ws, &tag), raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )
}
