// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The governed-tag routes of [`crate::tags`] (design `platform-id2-governed-tags.md` section 1, row ID2-3a):
//! `GET`/`POST /api/v1/w/{ws}/tags` and `GET`/`PATCH`/`DELETE /api/v1/w/{ws}/tags/{tag}`.
//!
//! **Seeing a tag** needs `USE` on it: its owner, a workspace admin and a grantee of `USE` (or of a verb that
//! covers it) see it; anyone else gets the `404` of a tag that is not there. A list holds only the tags the caller
//! sees, by `(key, id)`, decided in the list's own transaction.
//!
//! **Making one** needs `CREATE TAG` on the workspace, decided again under the workspace's permission lock and the
//! caller's principal lock (as `GrantRoutes::manage_in` does for `MANAGE`), so a right lost since the route's
//! gate read it writes nothing. The caller owns the new tag. A key that another tag of the workspace has, compared
//! as the catalog compares names, is `409 KRISHIV_TAG_EXISTS`.
//!
//! **Changing or deleting one** needs `MANAGE` on it (`GrantRoutes::manage_in`). A caller who cannot see the tag
//! gets the hidden `404`; one who sees it without `MANAGE` gets `403`. The routes record their own refusals, naming
//! the privilege the caller lacked (`CREATE TAG` or `MANAGE`); the access check records the hidden `404`.
//!
//! A `PATCH` locks the tag row first, so it and an assignment (which takes the row `FOR SHARE`, [`crate::tag_assignment_routes`]) are
//! ordered: removing a value that an assignment or a policy names, or giving the first values to a tag that is assigned without
//! one, is `409 KRISHIV_TAG_VALUE_IN_USE`, with the count. A `PATCH` that changes nothing writes nothing more.
//! `If-Match` is checked against the locked row, before the values are: a stale one is `412` and changes nothing, so
//! of two people who save the values they read at the same moment the second is told.
//!
//! A `DELETE` takes the tag's assignments and policies (the foreign keys cascade) and its grants ([`purge_grants`])
//! with its row, in one transaction. No `grant.*` record or event is written. What carried the tag may have been read through
//! it, so the workspace's permission version rises and a `tag.deleted` event drops the cached decisions. The
//! `tag.delete` record carries the counts. `If-Match` is checked against the locked row, as for a `PATCH`: a stale
//! one is `412` and deletes nothing. An assignment or a grant does not raise the tag's version.
//!
//! **Grants on a tag** ([`TagObject`]): `tag/tag_…` is the tag with any value, `tag/tag_…=<value>` one of its
//! allowed values, which lies under the tag, so `MANAGE` on the tag reaches it. A `READ` on either reads what
//! carries the tag ([`crate::read`]). A value that a grant names is in use as an assigned one is: a `PATCH` that
//! removes it is `409`.
//!
//! Each allowed change writes one record (`tag.create`, `tag.update`, `tag.delete`); one that was allowed and then
//! failed writes one `failed` record ([`Attempt`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError, RouteEntry, page,
};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, RecordTable,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::names::{name_key, nfc};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId, PlatformId,
    PrincipalKind, PrincipalRef, TagId, WorkspaceId,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::check::workspace_node;
use crate::decide::failure;
use crate::decision::{Kind, Node, Outcome, Verb};
use crate::grant_read::{Named, principal_refs};
use crate::grant_routes::{
    GrantRoutes, ListedFuture, ObjectPath, PathFuture, Removable, RemovableFuture, action,
    denial_minute, hidden_from, principal_party, problem, signed_in, workspace_named, workspace_of,
    write_denied,
};
use crate::purge::purge_grants;
use crate::read::{decide_many_in, lock_permissions, lock_principal};
use crate::tags::{self, NewTag, Tag, TagPatch};
use crate::write::tag_event;
use crate::{certification_routes, certifications};

/// The class of a `POST` whose key another tag of the workspace has.
pub const TAG_EXISTS: &str = "KRISHIV_TAG_EXISTS";

/// The class of a `PATCH` that removes a value an assignment names.
pub const TAG_VALUE_IN_USE: &str = "KRISHIV_TAG_VALUE_IN_USE";

/// The most allowed values a tag has.
const MAX_VALUES: usize = 100;

/// The longest key or value, in characters.
pub(crate) const MAX_WORD: usize = 255;

/// The longest description, in characters.
const MAX_DESCRIPTION: usize = 2000;

/// A tag row's columns, as the answer reads them.
macro_rules! columns {
    () => {
        "id, key, allowed_values, description, owner_id, created_by, \
         to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
         to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), version"
    };
}

/// A tag row: id, key, allowed values, description, owner, maker, made, changed, version.
pub(crate) type Row = (
    Uuid,
    String,
    Vec<String>,
    Option<String>,
    Uuid,
    Uuid,
    String,
    String,
    i64,
);

/// A listed row: the key's comparison form (the page token's first part), then the [`Row`] columns.
type ListedRow = (
    String,
    Uuid,
    String,
    Vec<String>,
    Option<String>,
    Uuid,
    Uuid,
    String,
    String,
    i64,
);

/// The routes' state: the store and the clock denials are counted by.
#[derive(Debug, Clone)]
pub struct TagRoutes {
    store: Store,
    clock: Arc<dyn Clock>,
}

/// `?page_size=&page_token=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    pub(crate) page_size: Option<u32>,
    pub(crate) page_token: Option<PageToken>,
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

pub(crate) fn db(error: sqlx::Error) -> ApiError {
    failure(&StoreError::from(error))
}

/// The tag `wire` names, or `None` for text that is no tag id.
pub(crate) fn tag_of(wire: &str) -> Option<Uuid> {
    wire.parse::<TagId>().ok().map(|t| t.as_uuid())
}

/// The path a tag is decided on: the workspace, then the tag with its owner.
pub(crate) fn tag_nodes(workspace: Uuid, tag: Uuid, owner: Uuid) -> [Node; 2] {
    [
        workspace_node(workspace),
        Node {
            kind: Kind::Tag,
            id: tag.to_string(),
            owner: Some(owner),
        },
    ]
}

/// The tag's id or key and, for `<tag>=<value>`, the value in NFC, as a tag's values are stored. No key holds a `=`.
fn tag_and_value(wire: &str) -> (&str, Option<String>) {
    match wire.split_once('=') {
        Some((tag, value)) => (tag, Some(nfc(value))),
        None => (wire, None),
    }
}

/// The path of a tag, or of `value` of it, as the grant routes name it.
fn tag_path(workspace: Uuid, tag: Uuid, owner: Uuid, value: Option<&str>) -> Vec<Named> {
    let [_, node] = tag_nodes(workspace, tag, owner);
    let wire = TagId::from_uuid(tag).to_string();
    let under = value.map(|value| Named {
        node: Node {
            kind: Kind::Tag,
            id: format!("{tag}={value}"),
            owner: Some(owner),
        },
        wire: format!("{wire}={value}"),
    });
    let mut path = vec![workspace_named(workspace), Named { node, wire }];
    path.extend(under);
    path
}

/// Whether `text` holds a control character.
pub(crate) fn has_control(text: &str) -> bool {
    text.chars().any(char::is_control)
}

/// The key in NFC, or the field's problem.
fn checked_key(key: &str) -> Result<String, ApiError> {
    let key = nfc(key);
    let bad =
        |why: &str| ApiError::invalid_fields("The key is not valid.", vec![problem("key", why)]);
    let length = key.chars().count();
    if length == 0 || length > MAX_WORD {
        return Err(bad("must be 1 to 255 characters"));
    }
    if has_control(&key) || key.contains(['=', '/']) {
        return Err(bad("holds a control character, '=' or '/'"));
    }
    if key.trim() != key {
        return Err(bad("starts or ends with a space"));
    }
    if name_key(&key).is_empty() {
        return Err(bad("has no character a key compares by"));
    }
    if certifications::is_reserved(&key) {
        return Err(bad("starts with 'krishiv.', which is reserved"));
    }
    Ok(key)
}

/// The allowed values in NFC, in the order given, or the field's problem.
fn checked_values(values: &[String]) -> Result<Vec<String>, ApiError> {
    let bad = |why: &str| {
        ApiError::invalid_fields(
            "The allowed values are not valid.",
            vec![problem("allowed_values", why)],
        )
    };
    if values.len() > MAX_VALUES {
        return Err(bad("more than 100 values"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        let value = nfc(value);
        let length = value.chars().count();
        if length == 0 || length > MAX_WORD {
            return Err(bad("a value must be 1 to 255 characters"));
        }
        if has_control(&value) {
            return Err(bad("a value holds a control character"));
        }
        if !seen.insert(value.clone()) {
            return Err(bad("a value is given twice"));
        }
        out.push(value);
    }
    Ok(out)
}

/// The description, or the field's problem; an empty one is none.
fn checked_description(description: Option<&str>) -> Result<Option<String>, ApiError> {
    match description {
        None | Some("") => Ok(None),
        Some(text) if text.chars().count() > MAX_DESCRIPTION => Err(ApiError::invalid_fields(
            "The description is too long.",
            vec![problem("description", "more than 2,000 characters")],
        )),
        // Postgres text holds no U+0000; a line break or a tab is fine in free text.
        Some(text) if text.contains('\0') => Err(ApiError::invalid_fields(
            "The description is not valid.",
            vec![problem("description", "holds a U+0000 character")],
        )),
        Some(text) => Ok(Some(text.to_owned())),
    }
}

/// The `403` of a refused write.
pub(crate) fn denied() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "You do not have the access this needs.",
    )
    .with_hint("Ask the tag's owner or an admin of the workspace.")
}

/// A refusal a write records itself ([the module](self)).
pub(crate) struct Refusal<'a> {
    pub(crate) caller: Caller,
    pub(crate) recorder: &'a Recorder,
    pub(crate) workspace: Uuid,
    pub(crate) entry: &'static RouteEntry,
    /// The object refused and its wire id.
    pub(crate) object: (&'static str, &'a str),
    pub(crate) privilege: &'static str,
}

impl TagRoutes {
    /// The routes over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            clock: Arc::new(SystemClock),
        }
    }

    /// Counts denials in the minutes of `clock` ([`SystemClock`] by default; a test pins it).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub(crate) async fn begin(
        &self,
        caller: Caller,
        workspace: Uuid,
    ) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(|e| failure(&e))
    }

    /// Writes the denied record of `refusal`, in a transaction of its own.
    pub(crate) async fn refused(&self, refusal: &Refusal<'_>) -> Result<(), ApiError> {
        let mut tx = self.begin(refusal.caller, refusal.workspace).await?;
        let principal = principal_party(&mut tx, refusal.caller.principal_id).await?;
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            action(refusal.entry),
            RecordOutcome::Denied {
                chain: None,
                reason_class: Some(ErrorCode::PermissionDenied.as_str()),
            },
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        record.object = Some(Object {
            kind: refusal.object.0,
            id: Some(refusal.object.1),
            name: None,
        });
        record.privilege = Some(refusal.privilege);
        refusal.recorder.fill(&mut record);
        write_denied(&mut tx, &record, denial_minute(self.clock.as_ref())).await?;
        tx.commit().await.map_err(|e| failure(&e))
    }

    /// `GET …/tags`.
    async fn list(
        &self,
        caller: Caller,
        workspace: Uuid,
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Response, ApiError> {
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let filters = page::filters_of(raw);
        // Listed before anyone certifies, so that the right to certify can be granted.
        certification_routes::ensure_certification_tag(self, caller, workspace).await?;
        let mut after = match &query.page_token {
            None => None,
            Some(token) => {
                let key = page::decode(token, &filters, jiff::Timestamp::now())?;
                let norm = key.first().and_then(Value::as_str).map(str::to_owned);
                let id = key
                    .get(1)
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok());
                match (norm, id) {
                    (Some(norm), Some(id)) => Some((norm, id)),
                    _ => return Err(bad_token()),
                }
            }
        };
        let mut tx = self.begin(caller, workspace).await?;
        // Rows the caller sees, each with its compare key; one more than a page tells there is a next one.
        let mut kept: Vec<(String, Row)> = Vec::with_capacity(size + 1);
        let batch = i64::try_from(size + 1).unwrap_or(i64::MAX);
        while kept.len() <= size {
            let rows = next_rows(&mut tx, after.as_ref(), batch).await?;
            let short = rows.len() < usize::try_from(batch).unwrap_or(usize::MAX);
            let paths: Vec<[Node; 2]> = rows
                .iter()
                .map(|(_, row)| tag_nodes(workspace, row.0, row.4))
                .collect();
            let refs: Vec<&[Node]> = paths.iter().map(<[Node; 2]>::as_slice).collect();
            let decided = decide_many_in(&mut tx, workspace, caller.principal_id, Verb::Use, &refs)
                .await
                .map_err(|e| failure(&e))?;
            if let Some((norm, row)) = rows.last() {
                after = Some((norm.clone(), row.0));
            }
            for (row, decision) in rows.into_iter().zip(decided) {
                if decision.outcome == Outcome::Allowed {
                    kept.push(row);
                }
            }
            if short {
                break;
            }
        }
        let more = kept.len() > size;
        kept.truncate(size);
        let rows: Vec<Row> = kept.iter().map(|(_, row)| row.clone()).collect();
        let items = answers(&mut tx, rows).await?;
        tx.commit().await.map_err(|e| failure(&e))?;
        let next_page_token = kept.last().filter(|_| more).map(|(norm, row)| {
            page::encode(
                vec![
                    Value::String(norm.clone()),
                    Value::String(row.0.to_string()),
                ],
                &filters,
                jiff::Timestamp::now(),
            )
        });
        let answer = Page {
            items,
            next_page_token,
        };
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    /// `GET …/tags/{tag}`.
    async fn get(&self, caller: Caller, workspace: Uuid, wire: &str) -> Result<Response, ApiError> {
        let tag = tag_of(wire).ok_or_else(ApiError::not_found)?;
        let mut tx = self.begin(caller, workspace).await?;
        let row = read_row(&mut tx, tag, false)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let nodes = tag_nodes(workspace, tag, row.4);
        let decided = decide_many_in(
            &mut tx,
            workspace,
            caller.principal_id,
            Verb::Use,
            &[&nodes],
        )
        .await
        .map_err(|e| failure(&e))?;
        if decided.first().map(|d| d.outcome) != Some(Outcome::Allowed) {
            return Err(ApiError::not_found());
        }
        let answer = answers(&mut tx, vec![row])
            .await?
            .pop()
            .ok_or_else(ApiError::not_found)?;
        tx.commit().await.map_err(|e| failure(&e))?;
        Ok(tag_answer(answer))
    }

    /// `POST …/tags`.
    async fn create(
        &self,
        caller: Caller,
        recorder: &Recorder,
        workspace: Uuid,
        body: NewTag,
    ) -> Result<Response, ApiError> {
        let key = checked_key(&body.key)?;
        let values = checked_values(&body.allowed_values)?;
        let description = checked_description(body.description.as_deref())?;
        let mut tx = self.begin(caller, workspace).await?;
        lock_permissions(&mut tx, workspace)
            .await
            .map_err(|e| failure(&e))?;
        lock_principal(&mut tx, caller.principal_id)
            .await
            .map_err(|e| failure(&e))?;
        let nodes = [workspace_node(workspace)];
        let decided = decide_many_in(
            &mut tx,
            workspace,
            caller.principal_id,
            Verb::Create(Kind::Tag),
            &[&nodes],
        )
        .await
        .map_err(|e| failure(&e))?;
        match decided.first().map_or(Outcome::Hidden, |d| d.outcome) {
            Outcome::Allowed => {}
            Outcome::Hidden => return Err(ApiError::not_found()),
            Outcome::Denied | Outcome::Inactive(_) => {
                drop(tx);
                let wire = WorkspaceId::from_uuid(workspace).to_string();
                self.refused(&Refusal {
                    caller,
                    recorder,
                    workspace,
                    entry: &tags::TAG_CREATE,
                    object: ("workspace", &wire),
                    privilege: "CREATE TAG",
                })
                .await?;
                return Err(denied());
            }
        }
        let id = Uuid::new_v4();
        let wire = TagId::from_uuid(id).to_string();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made = insert_tag(
            attempt.tx(),
            caller,
            workspace,
            &NewRow {
                id,
                key: &key,
                values: &values,
                description: description.as_deref(),
            },
        )
        .await;
        let details = [("key", key.as_str())];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&wire),
                name: Some(&key),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match made {
            Ok(tag) => recorder
                .record(attempt.tx(), &tags::TAG_CREATE, &on)
                .await
                .map(|()| (StatusCode::CREATED, axum::Json(tag)).into_response()),
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &tags::TAG_CREATE, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// Takes the locks of a change to the tag `wire` and decides `MANAGE` on it: the tag's row, locked, when the
    /// caller may change it. A refusal is recorded here.
    pub(crate) async fn managed(
        &self,
        mut tx: TenantTx,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire): (Uuid, &str),
        entry: &'static RouteEntry,
    ) -> Result<(TenantTx, Row), ApiError> {
        let tag = tag_of(wire).ok_or_else(ApiError::not_found)?;
        let Some(owner) = read_row(&mut tx, tag, false).await?.map(|row| row.4) else {
            return Err(ApiError::not_found());
        };
        let nodes = tag_nodes(workspace, tag, owner);
        match GrantRoutes::manage_in(&mut tx, caller, workspace, &nodes).await? {
            Outcome::Allowed => {}
            Outcome::Hidden => return Err(hidden_from(Kind::Tag, wire, "MANAGE")),
            Outcome::Denied | Outcome::Inactive(_) => {
                drop(tx);
                let wire = TagId::from_uuid(tag).to_string();
                self.refused(&Refusal {
                    caller,
                    recorder,
                    workspace,
                    entry,
                    object: ("tag", &wire),
                    privilege: "MANAGE",
                })
                .await?;
                return Err(denied());
            }
        }
        // The row as it is under the lock: a change that ran while this one waited is seen.
        let row = read_row(&mut tx, tag, true)
            .await?
            .ok_or_else(ApiError::not_found)?;
        if certifications::is_reserved(&row.1) {
            return Err(certifications::reserved());
        }
        Ok((tx, row))
    }

    /// `PATCH …/tags/{tag}`.
    async fn update(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire): (Uuid, &str),
        (if_match, body): (&IfMatch, TagPatch),
    ) -> Result<Response, ApiError> {
        let values = body
            .allowed_values
            .as_deref()
            .map(checked_values)
            .transpose()?;
        let description = body
            .description
            .as_deref()
            .map(|d| checked_description(Some(d)))
            .transpose()?;
        let tx = self.begin(caller, workspace).await?;
        let (tx, row) = self
            .managed(tx, caller, recorder, (workspace, wire), &tags::TAG_UPDATE)
            .await?;
        let wire = TagId::from_uuid(row.0).to_string();
        let new_values = values.unwrap_or_else(|| row.2.clone());
        let new_description = description.unwrap_or_else(|| row.3.clone());
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let current = version_of(row.8).and_then(|v| if_match.check(v).map_err(|e| e.0));
        let made = match current {
            Ok(()) => update_tag(attempt.tx(), &row, &new_values, new_description.as_deref()).await,
            Err(error) => Err(error),
        };
        let mut changed = Vec::new();
        if new_values != row.2 {
            changed.push("allowed_values");
        }
        if new_description != row.3 {
            changed.push("description");
        }
        let fields = changed.join(",");
        let details = [("key", row.1.as_str()), ("fields", fields.as_str())];
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&wire),
                name: Some(&row.1),
            },
            changes: &[],
            details: &details,
            compute_id: None,
        };
        let made = match made {
            Ok(tag) if changed.is_empty() => Ok(tag_answer(tag)),
            Ok(tag) => recorder
                .record(attempt.tx(), &tags::TAG_UPDATE, &on)
                .await
                .map(|()| tag_answer(tag)),
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &tags::TAG_UPDATE, &on, made)
            .await
            .map_err(|e| e.0)
    }

    /// `DELETE …/tags/{tag}`.
    async fn delete(
        &self,
        caller: Caller,
        recorder: &Recorder,
        (workspace, wire): (Uuid, &str),
        if_match: &IfMatch,
    ) -> Result<Response, ApiError> {
        let tx = self.begin(caller, workspace).await?;
        let (tx, row) = self
            .managed(tx, caller, recorder, (workspace, wire), &tags::TAG_DELETE)
            .await?;
        let wire = TagId::from_uuid(row.0).to_string();
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let current = version_of(row.8).and_then(|v| if_match.check(v).map_err(|e| e.0));
        let made = match current {
            Ok(()) => delete_tag(attempt.tx(), caller.org_id, workspace, row.0).await,
            Err(error) => Err(error),
        };
        let (assignments, grants, policies) = made.as_ref().map_or((0, 0, 0), |counts| *counts);
        let (assignments, grants) = (assignments.to_string(), grants.to_string());
        let policies = policies.to_string();
        let details = [
            ("key", row.1.as_str()),
            ("assignments", assignments.as_str()),
            ("grants", grants.as_str()),
            ("policies", policies.as_str()),
        ];
        // What a delete took along: a refused one took nothing, and a zero would read as a count.
        let details = if made.is_ok() {
            &details[..]
        } else {
            &details[..1]
        };
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "tag",
                id: Some(&wire),
                name: Some(&row.1),
            },
            changes: &[],
            details,
            compute_id: None,
        };
        let made = match made {
            Ok(_) => {
                let data = serde_json::json!({ "tag_id": wire });
                let by = caller.principal_id;
                match recorder.record(attempt.tx(), &tags::TAG_DELETE, &on).await {
                    Ok(()) => tag_event(attempt.tx(), workspace, by, "tag.deleted", &data)
                        .await
                        .map(|()| StatusCode::NO_CONTENT.into_response())
                        .map_err(|e| HttpError(failure(&e))),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(HttpError(error)),
        };
        attempt
            .end(recorder, &tags::TAG_DELETE, &on, made)
            .await
            .map_err(|e| e.0)
    }
}

/// `200` with `tag` and its `ETag`.
fn tag_answer(tag: Tag) -> Response {
    (StatusCode::OK, ETag(tag.version), axum::Json(tag)).into_response()
}

/// The next `limit` tags after `after` by `(key_norm, id)`, each with its compare key.
async fn next_rows(
    tx: &mut TenantTx,
    after: Option<&(String, Uuid)>,
    limit: i64,
) -> Result<Vec<(String, Row)>, ApiError> {
    const SQL: &str = concat!(
        "SELECT key_norm, ",
        columns!(),
        " FROM tags WHERE $1::text IS NULL OR (key_norm, id) > ($1, $2) ORDER BY key_norm, id LIMIT $3"
    );
    let read: Vec<ListedRow> = sqlx::query_as(SQL)
        .bind(after.map(|(norm, _)| norm.as_str()))
        .bind(after.map_or(Uuid::nil(), |(_, id)| *id))
        .bind(limit)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)?;
    Ok(read
        .into_iter()
        .map(
            |(norm, id, key, values, description, owner, by, at, updated, version)| {
                (
                    norm,
                    (
                        id,
                        key,
                        values,
                        description,
                        owner,
                        by,
                        at,
                        updated,
                        version,
                    ),
                )
            },
        )
        .collect())
}

/// The tag `id`'s row, `FOR UPDATE` when `lock`.
pub(crate) async fn read_row(
    tx: &mut TenantTx,
    id: Uuid,
    lock: bool,
) -> Result<Option<Row>, ApiError> {
    const READ: &str = concat!("SELECT ", columns!(), " FROM tags WHERE id = $1");
    const LOCK: &str = concat!("SELECT ", columns!(), " FROM tags WHERE id = $1 FOR UPDATE");
    sqlx::query_as(if lock { LOCK } else { READ })
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)
}

/// A row's `version` as the answer and the `ETag` hold it.
fn version_of(version: i64) -> Result<u64, ApiError> {
    u64::try_from(version).map_err(|_| {
        failure(&StoreError::Schema(
            "a tag's version is negative".to_owned(),
        ))
    })
}

/// The answers of `rows`, in their order, each principal named.
async fn answers(tx: &mut TenantTx, rows: Vec<Row>) -> Result<Vec<Tag>, ApiError> {
    let ids: BTreeSet<Uuid> = rows.iter().flat_map(|row| [row.4, row.5]).collect();
    let refs = principal_refs(tx, &ids).await.map_err(|e| failure(&e))?;
    // A principal removed since keeps its id: a person's, the kind a removed one most likely was.
    let named = |id: Uuid| {
        refs.get(&id).cloned().unwrap_or_else(|| PrincipalRef {
            kind: PrincipalKind::Person,
            id: PersonId::from_uuid(id).to_string(),
            name: None,
        })
    };
    rows.into_iter()
        .map(
            |(id, key, allowed_values, description, owner, by, created_at, updated_at, version)| {
                Ok(Tag {
                    id: TagId::from_uuid(id).to_string(),
                    key,
                    allowed_values,
                    description,
                    owner: named(owner),
                    created_by: named(by),
                    created_at,
                    updated_at,
                    version: version_of(version)?,
                })
            },
        )
        .collect()
}

/// A tag to insert.
struct NewRow<'a> {
    id: Uuid,
    key: &'a str,
    values: &'a [String],
    description: Option<&'a str>,
}

/// Inserts `tag`, owned and made by the caller, and answers it.
async fn insert_tag(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    tag: &NewRow<'_>,
) -> Result<Tag, ApiError> {
    let inserted = sqlx::query(
        "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, allowed_values, description, owner_id, \
                           created_by) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, $6, $7, $7)",
    )
    .bind(workspace)
    .bind(tag.id)
    .bind(tag.key)
    .bind(name_key(tag.key))
    .bind(tag.values)
    .bind(tag.description)
    .bind(caller.principal_id)
    .execute(&mut **tx)
    .await;
    if let Err(error) = inserted {
        let taken = error
            .as_database_error()
            .is_some_and(|e| e.constraint() == Some("tags_key"));
        if taken {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Another tag of the workspace has this key.",
            )
            .with_class(TAG_EXISTS, None)
            .with_hint("Pick another key, or change the tag that has it."));
        }
        return Err(db(error));
    }
    let row = read_row(tx, tag.id, false).await?.ok_or_else(|| {
        failure(&StoreError::Schema(
            "an inserted tag is not read".to_owned(),
        ))
    })?;
    answers(tx, vec![row])
        .await?
        .pop()
        .ok_or_else(|| failure(&StoreError::Schema("a tag has no answer".to_owned())))
}

/// Sets the locked tag `row`'s values and description; `409` when an assignment would be left with a value the tag
/// no longer takes: a removed one, or none once the tag has allowed values. Answers the tag after.
async fn update_tag(
    tx: &mut TenantTx,
    row: &Row,
    values: &[String],
    description: Option<&str>,
) -> Result<Tag, ApiError> {
    // What assignments may hold now and not after; a tag without allowed values has the empty value on each.
    let mut dropped: Vec<&str> = row
        .2
        .iter()
        .filter(|v| !values.contains(v))
        .map(String::as_str)
        .collect();
    let first_values = row.2.is_empty() && !values.is_empty();
    if first_values {
        dropped.push("");
    }
    if !dropped.is_empty() {
        let used: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tag_assignments WHERE tag_id = $1 AND value = ANY($2)",
        )
        .bind(row.0)
        .bind(&dropped)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        if used > 0 {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                if first_values {
                    format!(
                        "{used} assignments have no value, and the change makes the tag take one."
                    )
                } else {
                    format!("{used} assignments name a value the change removes.")
                },
            )
            .with_class(TAG_VALUE_IN_USE, None)
            .with_hint("Change or remove those assignments first."));
        }
        let named: Vec<String> = dropped.iter().map(|v| format!("{}={v}", row.0)).collect();
        let granted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM grants WHERE object_type = 'tag' AND object_id = ANY($1) \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(&named)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        if granted > 0 {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                format!("{granted} grants name a value the change removes."),
            )
            .with_class(TAG_VALUE_IN_USE, None)
            .with_hint("Remove those grants first."));
        }
        let policies: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tag_policies WHERE tag_id = $1 AND value = ANY($2)",
        )
        .bind(row.0)
        .bind(&dropped)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        if policies > 0 {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                format!("{policies} policies name a value the change removes."),
            )
            .with_class(TAG_VALUE_IN_USE, None)
            .with_hint("Delete those policies first."));
        }
    }
    if values == row.2.as_slice() && description == row.3.as_deref() {
        return answers(tx, vec![row.clone()])
            .await?
            .pop()
            .ok_or_else(|| failure(&StoreError::Schema("a tag has no answer".to_owned())));
    }
    sqlx::query(
        "UPDATE tags SET allowed_values = $2, description = $3, version = version + 1, updated_at = now() \
         WHERE id = $1",
    )
    .bind(row.0)
    .bind(values)
    .bind(description)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    let row = read_row(tx, row.0, false)
        .await?
        .ok_or_else(|| failure(&StoreError::Schema("an updated tag is not read".to_owned())))?;
    answers(tx, vec![row])
        .await?
        .pop()
        .ok_or_else(|| failure(&StoreError::Schema("a tag has no answer".to_owned())))
}

/// Deletes the locked tag `id` with its assignments, grants and policies; the counts of the three.
async fn delete_tag(
    tx: &mut TenantTx,
    org: Uuid,
    workspace: Uuid,
    id: Uuid,
) -> Result<(i64, i64, i64), ApiError> {
    let assignments: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tag_assignments WHERE tag_id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM grants WHERE object_type = 'tag' AND (object_id COLLATE \"C\" = $1 \
           OR (object_id COLLATE \"C\" >= $1 || '=' AND object_id COLLATE \"C\" < $1 || '>'))",
    )
    .bind(id.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let policies: i64 = sqlx::query_scalar("SELECT count(*) FROM tag_policies WHERE tag_id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    purge_grants(tx, org, workspace, id)
        .await
        .map_err(|e| failure(&e))?;
    sqlx::query("DELETE FROM tags WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok((assignments, grants, policies))
}

/// The kind `tag` for the grant routes: a tag of the route's workspace by its `tag_…` id or its key, or one of its
/// values as `tag_…=<value>` or `<key>=<value>` (module doc).
#[derive(Debug, Clone, Copy, Default)]
pub struct TagObject;

/// The path of the tag or value `wire`. A value must be one the tag takes, unless `any_value`: a grant on a value
/// the tag took before can still be revoked.
async fn resolve(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    wire: &str,
    any_value: bool,
) -> Result<Option<Vec<Named>>, StoreError> {
    let (tag, value) = tag_and_value(wire);
    let value = value.as_deref();
    // A text column takes no U+0000, and no value has a control character.
    if value.is_some_and(|v| v.is_empty() || has_control(v)) {
        return Ok(None);
    }
    let (id, key) = match tag_of(tag) {
        Some(id) => (Some(id), None),
        None if tag.contains('\0') => return Ok(None),
        None => (None, Some(name_key(tag))),
    };
    let mut tx = store.workspace(org, workspace).await?;
    let row: Option<(Uuid, Uuid, Vec<String>)> = sqlx::query_as(
        "SELECT id, owner_id, allowed_values FROM tags WHERE id = $1 OR key_norm = $2",
    )
    .bind(id)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row
        .filter(|(.., values)| value.is_none_or(|v| any_value || values.iter().any(|a| a == v)))
        .map(|(tag, owner, _)| tag_path(workspace, tag, owner, value)))
}

impl ObjectPath for TagObject {
    fn is_id(&self, id: &str) -> bool {
        // With a value it counts as a name: an answer never tells which values a hidden tag takes.
        tag_of(id).is_some()
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(resolve(store, org, workspace, id, false))
    }

    fn removable<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> RemovableFuture<'a> {
        Box::pin(async move {
            let path = resolve(store, org, workspace, id, true).await?;
            Ok(path.map(|path| Removable {
                path,
                dropped: None,
            }))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            // A node id is the tag's uuid, with `=<value>` for one value.
            let split = |id: &'a String| -> Option<(Uuid, Option<&'a str>)> {
                match id.split_once('=') {
                    Some((tag, value)) => Some((Uuid::parse_str(tag).ok()?, Some(value))),
                    None => Some((Uuid::parse_str(id).ok()?, None)),
                }
            };
            let wanted: Vec<Uuid> = ids.iter().filter_map(split).map(|(tag, _)| tag).collect();
            if wanted.is_empty() {
                return Ok(vec![None; ids.len()]);
            }
            let mut tx = store.workspace(org, workspace).await?;
            let read: Vec<(Uuid, String, Uuid, Vec<String>)> = sqlx::query_as(
                "SELECT id, key, owner_id, allowed_values FROM tags WHERE id = ANY($1)",
            )
            .bind(&wanted)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(ids
                .iter()
                .map(|id| {
                    let (id, value) = split(id)?;
                    let (tag, key, owner, values) = read.iter().find(|(tag, ..)| *tag == id)?;
                    if value.is_some_and(|v| !values.iter().any(|a| a == v)) {
                        return None;
                    }
                    Some(crate::grant_routes::Listed {
                        path: tag_path(workspace, *tag, *owner, value),
                        name: match value {
                            Some(value) => format!("{key}={value}"),
                            None => key.clone(),
                        },
                    })
                })
                .collect())
        })
    }
}

/// Mounts the five entries of [`tags`] on `router`, answered from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_tags<S>(router: ApiRouter<S>, routes: &TagRoutes) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (a, b, c, d, e) = (
        routes.clone(),
        routes.clone(),
        routes.clone(),
        routes.clone(),
        routes.clone(),
    );
    router
        .mount(
            &tags::TAGS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                a.list(caller, ws, raw.as_deref(), query)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_CREATE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(body): ApiJson<NewTag>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                b.create(caller, &recorder, ws, body)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, tag)): Path<(String, String)>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                c.get(caller, ws, &tag).await.map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_UPDATE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, tag)): Path<(String, String)>,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<TagPatch>| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                d.update(caller, &recorder, (ws, &tag), (&if_match, body))
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &tags::TAG_DELETE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, tag)): Path<(String, String)>,
                  if_match: IfMatch| async move {
                let caller = signed_in(caller)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                e.delete(caller, &recorder, (ws, &tag), &if_match)
                    .await
                    .map_err(HttpError)
            },
        )
}
