// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The certification routes ([`crate::certifications`]).
//!
//! A write needs a person (an agent or a service principal is refused whatever it holds), `WRITE` on the reserved tag
//! and `SELECT` on the object. An object the caller does not see is `404`. The list holds only the objects the caller
//! sees, and leaves out a replacement the caller does not see without saying so.

use std::collections::BTreeSet;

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
use krishiv_platform_types::{
    ApiError, ErrorCode, HiddenObject, PageSize, PageToken, PlatformId, TagId, names::name_key,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::certifications::{
    self, CERTIFICATION_TAG, Certification, CertificationBody, CertificationPage,
    CertificationStatus,
};
use crate::decide::failure;
use crate::decision::{Kind, Outcome, Verb};
use crate::grant_read::{Named, principal_refs};
use crate::grant_routes::{GrantRoutes, problem, signed_in, workspace_of};
use crate::read::{lock_permissions, lock_principal};
use crate::shared::{ROUND, ROUNDS};
use crate::tag_assignment_routes::{decide_one, named};
use crate::tag_routes::{Refusal, TagRoutes, db, denied, has_control, tag_nodes};
use crate::write::{Securable, lock_securable};

/// The kinds of object that can be certified.
const CERTIFIABLE: [Kind; 4] = [
    Kind::Table,
    Kind::View,
    Kind::MaterializedView,
    Kind::StreamingTable,
];

/// The longest note.
const MAX_NOTE: usize = 2000;

/// A certification row: object type, object id, status, note, replacement type, replacement id, certified by,
/// certified at, changed since.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Row {
    object_type: String,
    object_id: String,
    status: String,
    note: String,
    replacement_type: Option<String>,
    replacement_object_id: Option<String>,
    certified_by: Uuid,
    certified_at: String,
    changed_since: Option<String>,
}

/// The routes' state: the tag routes (store, clock) and the grant routes' object resolvers.
#[derive(Clone)]
pub struct CertificationRoutes {
    tags: TagRoutes,
    objects: GrantRoutes,
}

impl std::fmt::Debug for CertificationRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertificationRoutes")
            .field("tags", &self.tags)
            .finish_non_exhaustive()
    }
}

/// `?status=&changed=&page_size=&page_token=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    status: Option<String>,
    changed: Option<bool>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The object a write names.
struct Target<'a> {
    kind: Kind,
    /// `<kind>/<id>` as the path gives it.
    object: String,
    /// The id as the path gives it.
    id: &'a str,
}

/// What a write is allowed on: the object's path.
struct Allowed {
    path: Vec<Named>,
}

impl Allowed {
    /// The object's stored id.
    fn node_id(&self) -> String {
        self.path
            .last()
            .map_or("", |n| n.node.id.as_str())
            .to_owned()
    }
}

/// A replacement as it is stored: its kind, stored id and `<kind>/<wire id>`.
struct Replacement {
    kind: &'static str,
    node_id: String,
    object: String,
}

fn target_of<'a>(kind: &str, id: &'a str) -> Result<Target<'a>, ApiError> {
    let kind = certifiable(kind).ok_or_else(|| {
        ApiError::invalid_fields(
            "This kind of object is not certified.",
            vec![problem(
                "type",
                "is not table, view, materialized_view or streaming_table",
            )],
        )
    })?;
    Ok(Target {
        kind,
        object: format!("{}/{id}", kind.word()),
        id,
    })
}

fn certifiable(word: &str) -> Option<Kind> {
    Kind::from_word(word).filter(|k| CERTIFIABLE.contains(k))
}

/// The `404` of the object `wire_id` that the caller does not see.
fn hidden_target(kind: Kind, wire_id: &str) -> ApiError {
    ApiError::hidden_object(HiddenObject {
        kind: kind.word(),
        id: wire_id.to_owned(),
        privilege: "SELECT",
    })
}

fn person_required() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "Only a person certifies an object.",
    )
    .with_class("KRISHIV_CERTIFY_PERSON_REQUIRED", None)
    .with_hint("Sign in as a person, or use a person's API token.")
}

fn bad_replacement(why: &str) -> ApiError {
    ApiError::invalid_fields(
        "The replacement is not valid.",
        vec![problem("replacement", why)],
    )
}

fn bad_token() -> ApiError {
    ApiError::invalid_fields(
        "The page token is not one this server wrote.",
        vec![problem("page_token", "is not valid")],
    )
}

fn check_note(note: &str) -> Result<(), ApiError> {
    let bad =
        |why: &str| ApiError::invalid_fields("The note is not valid.", vec![problem("note", why)]);
    let length = note.chars().count();
    if length == 0 || length > MAX_NOTE {
        return Err(bad("must be 1 to 2000 characters"));
    }
    if has_control(note) {
        return Err(bad("holds a control character"));
    }
    Ok(())
}

/// The reserved tag's id and owner, making the tag if the workspace has none yet. It commits on its own, so that a
/// refused request's record names a tag that is there.
///
/// The nil owner is nobody: only `MANAGE` held on the workspace or by a grant reaches it.
pub(crate) async fn ensure_certification_tag(
    tags: &TagRoutes,
    caller: Caller,
    workspace: Uuid,
) -> Result<(Uuid, Uuid), ApiError> {
    const FIND: &str = "SELECT id, owner_id FROM tags WHERE key_norm = $1";
    let norm = name_key(CERTIFICATION_TAG);
    let mut tx = tags.begin(caller, workspace).await?;
    let found: Option<(Uuid, Uuid)> = sqlx::query_as(FIND)
        .bind(&norm)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
    if let Some(found) = found {
        return Ok(found);
    }
    sqlx::query(
        "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, description, owner_id, created_by) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, $6, $6) \
         ON CONFLICT (org_id, workspace_id, key_norm) DO NOTHING",
    )
    .bind(workspace)
    .bind(Uuid::new_v4())
    .bind(CERTIFICATION_TAG)
    .bind(&norm)
    .bind("Grant WRITE on this tag to the people who may certify. It is never put on an object.")
    .bind(Uuid::nil())
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    let made: (Uuid, Uuid) = sqlx::query_as(FIND)
        .bind(&norm)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(|e| failure(&e))?;
    Ok(made)
}

async fn is_person(tx: &mut TenantTx, principal: Uuid) -> Result<bool, ApiError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(principal)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    Ok(kind.as_deref() == Some("person"))
}

async fn read_row(tx: &mut TenantTx, kind: Kind, node_id: &str) -> Result<Option<Row>, ApiError> {
    const SQL: &str = concat!(
        "SELECT object_type, object_id, status, note, replacement_type, replacement_object_id, certified_by, ",
        "to_char(certified_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS certified_at, ",
        "to_char(changed_since AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS changed_since ",
        "FROM certifications WHERE object_type = $1 AND object_id = $2 FOR UPDATE"
    );
    sqlx::query_as(SQL)
        .bind(kind.word())
        .bind(node_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)
}

async fn put_row(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    (kind, node_id): (Kind, &str),
    body: &CertificationBody,
    replacement: Option<&Replacement>,
) -> Result<Row, ApiError> {
    const SQL: &str = concat!(
        "INSERT INTO certifications (org_id, workspace_id, object_type, object_id, status, note, replacement_type, ",
        "replacement_object_id, certified_by) VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, ",
        "$6, $7, $8) ON CONFLICT (org_id, workspace_id, object_type, object_id) DO UPDATE SET ",
        "status = EXCLUDED.status, note = EXCLUDED.note, replacement_type = EXCLUDED.replacement_type, ",
        "replacement_object_id = EXCLUDED.replacement_object_id, certified_by = EXCLUDED.certified_by, ",
        "certified_at = now(), changed_since = NULL ",
        "RETURNING object_type, object_id, status, note, replacement_type, replacement_object_id, certified_by, ",
        "to_char(certified_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS certified_at, ",
        "to_char(changed_since AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS changed_since"
    );
    sqlx::query_as(SQL)
        .bind(workspace)
        .bind(kind.word())
        .bind(node_id)
        .bind(body.status.word())
        .bind(&body.note)
        .bind(replacement.map(|r| r.kind))
        .bind(replacement.map(|r| r.node_id.as_str()))
        .bind(caller.principal_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)
}

/// The next [`ROUND`] + 1 certifications after `after`, by `(certified_at, object_id, object_type)`.
async fn next_rows(
    tx: &mut TenantTx,
    status: Option<&str>,
    changed: Option<bool>,
    after: Option<&(String, String, String)>,
) -> Result<Vec<Row>, ApiError> {
    const SQL: &str = concat!(
        "SELECT object_type, object_id, status, note, replacement_type, replacement_object_id, certified_by, ",
        "to_char(certified_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS certified_at, ",
        "to_char(changed_since AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS changed_since ",
        "FROM certifications WHERE ($1::text IS NULL OR status = $1) ",
        "AND ($2::boolean IS NULL OR (changed_since IS NOT NULL) = $2) ",
        "AND ($3::timestamptz IS NULL OR (certified_at, object_id, object_type) > ($3::timestamptz, $4, $5)) ",
        "ORDER BY certified_at, object_id, object_type LIMIT $6"
    );
    sqlx::query_as(SQL)
        .bind(status)
        .bind(changed)
        .bind(after.map(|a| a.0.as_str()))
        .bind(after.map_or("", |a| a.1.as_str()))
        .bind(after.map_or("", |a| a.2.as_str()))
        .bind(ROUND + 1)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)
}

fn after_of(key: &[Value]) -> Result<(String, String, String), ApiError> {
    let text = |at: usize| key.get(at).and_then(Value::as_str).map(str::to_owned);
    match (text(0), text(1), text(2)) {
        (Some(at), Some(id), Some(kind)) => Ok((at, id, kind)),
        _ => Err(bad_token()),
    }
}

/// The row as an answer gives it.
fn answer(
    row: Row,
    refs: &std::collections::BTreeMap<Uuid, krishiv_platform_types::PrincipalRef>,
    (object, name): (String, Option<String>),
    replacement: Option<String>,
) -> Result<Certification, ApiError> {
    let status = CertificationStatus::from_word(&row.status).ok_or_else(|| {
        ApiError::new(ErrorCode::Internal, "A certification has no known status.")
    })?;
    Ok(Certification {
        id: row.object_id,
        object,
        name,
        status,
        note: row.note,
        replacement,
        certified_by: named(refs, row.certified_by),
        certified_at: row.certified_at,
        changed_since: row.changed_since,
    })
}

/// A row of the list: the mark, the object's short and full names, and the replacement's name.
type Kept = (Row, (String, Option<String>), Option<String>);

impl CertificationRoutes {
    /// The routes over `tags`' store and clock, resolving objects with `objects`' resolvers.
    #[must_use]
    pub fn new(tags: TagRoutes, objects: GrantRoutes) -> Self {
        Self { tags, objects }
    }

    /// Takes the locks of a write on `target` and checks who asks: the object's path when the caller may write, its
    /// row locked. A refusal is recorded here.
    async fn allowed(
        &self,
        caller: Caller,
        recorder: &Recorder,
        workspace: Uuid,
        target: &Target<'_>,
        entry: &'static RouteEntry,
    ) -> Result<(TenantTx, Allowed), ApiError> {
        let found = self
            .objects
            .resolve(caller.org_id, workspace, &target.object)
            .await?;
        let (tag, tag_owner) = ensure_certification_tag(&self.tags, caller, workspace).await?;
        let mut tx = self.tags.begin(caller, workspace).await?;
        lock_permissions(&mut tx, workspace)
            .await
            .map_err(|e| failure(&e))?;
        lock_principal(&mut tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?;
        let object_path = GrantRoutes::nodes(workspace, &target.object, found.as_deref());
        let on_object = decide_one(&mut tx, caller, workspace, Verb::Read, &object_path).await?;
        let Some(path) = found else {
            return Err(ApiError::not_found());
        };
        // The record names the object by its id, also when the call named it by its name.
        let object_wire = path.last().map_or(target.id, |n| n.wire.as_str());
        if on_object == Outcome::Hidden {
            return Err(hidden_target(target.kind, object_wire));
        }
        let tag_path = tag_nodes(workspace, tag, tag_owner);
        let on_tag = decide_one(&mut tx, caller, workspace, Verb::Write, &tag_path).await?;
        let person = is_person(&mut tx, caller.principal_id).await?;
        let tag_wire = TagId::from_uuid(tag).to_string();
        let refused = if !person {
            Some((
                (target.kind.word(), object_wire),
                "SELECT",
                person_required(),
            ))
        } else if on_tag != Outcome::Allowed {
            Some((("tag", tag_wire.as_str()), "WRITE", denied()))
        } else if on_object != Outcome::Allowed {
            Some(((target.kind.word(), object_wire), "SELECT", denied()))
        } else {
            None
        };
        if let Some((object, privilege, error)) = refused {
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
            return Err(error);
        }
        let allowed = Allowed { path };
        // The object was resolved before this transaction: a drop or a purge may have committed since.
        match lock_securable(
            &mut tx,
            (caller.org_id, workspace),
            target.kind,
            &allowed.node_id(),
        )
        .await
        .map_err(|e| failure(&e))?
        {
            Securable::Live | Securable::NoTrash => {}
            Securable::Gone | Securable::InTrash | Securable::ValueGone => {
                return Err(ApiError::not_found());
            }
        }
        // A change of the view's definition waits for this write, so its trigger finds the mark.
        sqlx::query("SELECT 1 FROM views WHERE object_id::text = $1 FOR SHARE")
            .bind(allowed.node_id())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        Ok((tx, allowed))
    }

    /// The object `body` names as the replacement: one the caller sees, of a certifiable kind, not `target` itself.
    async fn replacement(
        &self,
        caller: Caller,
        workspace: Uuid,
        target: &Target<'_>,
        wire: &str,
    ) -> Result<Replacement, ApiError> {
        let Some((word, id)) = wire.split_once('/') else {
            return Err(bad_replacement("is not <kind>/<id>"));
        };
        let Some(kind) = certifiable(word) else {
            return Err(bad_replacement(
                "is not a table, view, materialized_view or streaming_table",
            ));
        };
        if kind == target.kind && id == target.id {
            return Err(bad_replacement("is the object itself"));
        }
        let unseen = || bad_replacement("names no object you see");
        let Some(found) = self
            .objects
            .resolve(caller.org_id, workspace, &format!("{}/{id}", kind.word()))
            .await?
        else {
            return Err(unseen());
        };
        let node_id = found.last().map_or("", |n| n.node.id.as_str()).to_owned();
        let seen = self
            .objects
            .visible(caller, workspace, &[(kind.word(), node_id.as_str())])
            .await?;
        if !seen.iter().any(Option::is_some) {
            return Err(unseen());
        }
        Ok(Replacement {
            kind: kind.word(),
            object: found.last().map(Named::object).unwrap_or_default(),
            node_id,
        })
    }

    /// `PUT …/objects/{type}/{id}/certification`.
    async fn set(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, kind, id): (Uuid, &str, &str),
        body: CertificationBody,
    ) -> Result<Response, ApiError> {
        let target = target_of(kind, id)?;
        check_note(&body.note)?;
        // Read before the write's transaction: a request never holds two connections.
        let replacement = match &body.replacement {
            None => None,
            Some(wire) => Some(self.replacement(caller, workspace, &target, wire).await?),
        };
        let (tx, allowed) = self
            .allowed(
                caller,
                recorder,
                workspace,
                &target,
                &certifications::CERTIFICATION_SET,
            )
            .await?;
        let node_id = allowed.node_id();
        // Again on the resolved ids: two spellings of one id pass the check above.
        if replacement.as_ref().is_some_and(|r| r.node_id == node_id) {
            return Err(bad_replacement("is the object itself"));
        }
        let object = allowed
            .path
            .last()
            .map_or_else(|| target.object.clone(), Named::object);
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let before = read_row(attempt.tx(), target.kind, &node_id).await;
        let old_status = before
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map_or("", |row| row.status.as_str())
            .to_owned();
        // The same mark on an object that has not changed since is left as it is.
        let same = before
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .is_some_and(|row| {
                row.status == body.status.word()
                    && row.note == body.note
                    && row.replacement_object_id.as_deref()
                        == replacement.as_ref().map(|r| r.node_id.as_str())
                    && row.changed_since.is_none()
            });
        let row = match before {
            Ok(Some(row)) if same => Ok(row),
            Ok(_) => {
                put_row(
                    attempt.tx(),
                    caller,
                    workspace,
                    (target.kind, &node_id),
                    &body,
                    replacement.as_ref(),
                )
                .await
            }
            Err(error) => Err(error),
        };
        let made = match row {
            Ok(row) => {
                match principal_refs(attempt.tx(), &BTreeSet::from([row.certified_by])).await {
                    Ok(refs) => answer(
                        row,
                        &refs,
                        (object.clone(), None),
                        replacement.as_ref().map(|r| r.object.clone()),
                    ),
                    Err(error) => Err(failure(&error)),
                }
            }
            Err(error) => Err(error),
        };
        let details = [
            ("old_status", old_status.as_str()),
            ("status", body.status.word()),
            ("note", body.note.as_str()),
        ];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: target.kind.word(),
                id: Some(&node_id),
                name: None,
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match made {
            Ok(answer) => {
                let recorded = if same {
                    Ok(())
                } else {
                    recorder
                        .record(attempt.tx(), &certifications::CERTIFICATION_SET, &on)
                        .await
                };
                recorded.map(|()| (StatusCode::OK, axum::Json(answer)).into_response())
            }
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &certifications::CERTIFICATION_SET, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `DELETE …/objects/{type}/{id}/certification`.
    async fn remove(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, kind, id): (Uuid, &str, &str),
    ) -> Result<Response, ApiError> {
        let target = target_of(kind, id)?;
        let (tx, allowed) = self
            .allowed(
                caller,
                recorder,
                workspace,
                &target,
                &certifications::CERTIFICATION_REMOVE,
            )
            .await?;
        let node_id = allowed.node_id();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let removed: Result<Option<(String, String)>, ApiError> = sqlx::query_as(
            "DELETE FROM certifications WHERE object_type = $1 AND object_id = $2 RETURNING status, note",
        )
        .bind(target.kind.word())
        .bind(&node_id)
        .fetch_optional(&mut **attempt.tx())
        .await
        .map_err(db);
        let (old_status, note) = removed.as_ref().ok().cloned().flatten().unwrap_or_default();
        let details = [("old_status", old_status.as_str()), ("note", note.as_str())];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: target.kind.word(),
                id: Some(&node_id),
                name: None,
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match removed {
            Ok(Some(_)) => recorder
                .record(attempt.tx(), &certifications::CERTIFICATION_REMOVE, &on)
                .await
                .map(|()| StatusCode::NO_CONTENT.into_response()),
            Ok(None) => Err(HttpError(ApiError::not_found())),
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &certifications::CERTIFICATION_REMOVE, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `GET …/certifications`.
    async fn list(
        &self,
        caller: Caller,
        workspace: Uuid,
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Response, ApiError> {
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let status = match query.status.as_deref() {
            None => None,
            Some(word) => Some(CertificationStatus::from_word(word).ok_or_else(|| {
                ApiError::invalid_fields(
                    "The status is not valid.",
                    vec![problem("status", "is not certified or deprecated")],
                )
            })?),
        };
        let filters = page::filters_of(raw);
        let mut after = match &query.page_token {
            None => None,
            Some(token) => Some(after_of(&page::decode(
                token,
                &filters,
                jiff::Timestamp::now(),
            )?)?),
        };
        // Makes the reserved tag, so that whoever looks for the certified objects can also grant the right.
        ensure_certification_tag(&self.tags, caller, workspace).await?;
        let round_rows = usize::try_from(ROUND).unwrap_or(usize::MAX);
        let mut kept: Vec<Kept> = Vec::new();
        let mut full = false;
        let mut ended = false;
        for _ in 0..ROUNDS {
            // Ended before `visible`, which opens its own: a request never holds two connections.
            let mut tx = self.tags.begin(caller, workspace).await?;
            let mut round = next_rows(
                &mut tx,
                status.map(CertificationStatus::word),
                query.changed,
                after.as_ref(),
            )
            .await?;
            tx.commit().await.map_err(|e| failure(&e))?;
            // One row past the round says whether the rows go on.
            let more = round.len() > round_rows;
            round.truncate(round_rows);
            let mut objects: Vec<(&str, &str)> = round
                .iter()
                .map(|r| (r.object_type.as_str(), r.object_id.as_str()))
                .collect();
            let rows = objects.len();
            // The replacements are asked for in the same call, after the rows' own objects.
            objects.extend(round.iter().filter_map(|r| {
                r.replacement_type
                    .as_deref()
                    .zip(r.replacement_object_id.as_deref())
            }));
            let mut visible = self.objects.visible(caller, workspace, &objects).await?;
            let mut replacements = visible.split_off(rows).into_iter();
            for (row, listed) in round.into_iter().zip(visible) {
                after = Some((
                    row.certified_at.clone(),
                    row.object_id.clone(),
                    row.object_type.clone(),
                ));
                let replacement = if row.replacement_object_id.is_some() {
                    replacements
                        .next()
                        .flatten()
                        .and_then(|l| l.path.last().map(Named::object))
                } else {
                    None
                };
                if let Some(listed) = listed {
                    let object = listed.path.last().map(Named::object).unwrap_or_default();
                    kept.push((row, (object, Some(listed.name)), replacement));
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
        let next_page_token = if full {
            kept.last().map(|(row, _, _)| {
                page::encode(
                    vec![
                        Value::String(row.certified_at.clone()),
                        Value::String(row.object_id.clone()),
                        Value::String(row.object_type.clone()),
                    ],
                    &filters,
                    jiff::Timestamp::now(),
                )
            })
        } else {
            None
        };
        let by: BTreeSet<Uuid> = kept.iter().map(|(r, _, _)| r.certified_by).collect();
        let mut tx = self.tags.begin(caller, workspace).await?;
        let refs = principal_refs(&mut tx, &by)
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;
        let items = kept
            .into_iter()
            .map(|(row, object, replacement)| answer(row, &refs, object, replacement))
            .collect::<Result<Vec<_>, _>>()?;
        let page = CertificationPage {
            items,
            next_page_token,
            truncated: !full && !ended,
        };
        Ok((StatusCode::OK, axum::Json(page)).into_response())
    }
}

/// Mounts [`certifications::CERTIFICATION_SET`], [`certifications::CERTIFICATION_REMOVE`] and
/// [`certifications::CERTIFICATIONS`] on `router`, answered from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_certifications<S>(
    router: ApiRouter<S>,
    routes: &CertificationRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (a, b, c) = (routes.clone(), routes.clone(), routes.clone());
    router
        .mount(
            &certifications::CERTIFICATION_SET,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, kind, id)): Path<(String, String, String)>,
                  ApiJson(body): ApiJson<CertificationBody>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                a.set(caller, &recorder, (ws, &kind, &id), body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &certifications::CERTIFICATION_REMOVE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, kind, id)): Path<(String, String, String)>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                b.remove(caller, &recorder, (ws, &kind, &id))
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &certifications::CERTIFICATIONS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                c.list(caller, ws, raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )
}
