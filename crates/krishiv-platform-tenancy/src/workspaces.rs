// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace lifecycle (`tenancy.md` section 6, F 30): create as an organization operation, list, get,
//! rename, delete with a grace period, `:restore` and `:retry`. Every statement runs in the organization root's
//! transaction (`Store::organization`), where `workspaces` and `org_operations` are visible.
//!
//! **Who sees a workspace.** An organization admin (`org_role_bindings`, role `org_admin`) sees every workspace, a
//! `deleting` one too (by id, or the list with `state=deleting`). Any other caller sees the live workspaces it is a
//! member of (`workspace_members`, its own row or that of an active team it is in) or holds a role on
//! (`role_bindings`: a role is a set of grants on the workspace, and a service principal holds one with no
//! membership row, as the runner makes for a service creator), and a hidden one is `404`. As in the access check, an
//! active team's membership and roles count for everyone in it but an agent, a person's own role only while the
//! person is a member itself, and of an agent's own roles only `viewer`. Both are workspace tables, so they are read
//! in the workspace's own transaction, one per candidate (the list reads candidates in keyset batches and stops once
//! its page is full); the batch decision `decide_many` replaces that loop when it exists.
//!
//! **Who changes one.** Create, delete, `:restore` and `:retry` are an organization admin's (`ORG_ADMIN`); a
//! rename (`WS_ADMIN`) is also the workspace's admin's (`role_bindings`, role `admin`, rule 2). Anyone else gets
//! `403` on a workspace it sees and `404` on one it does not. The check reads the organization's transaction,
//! rolls it back, then the workspace's; the write opens its own transaction after, so a request holds one
//! connection at a time. The write finds the row by the id the check allowed and locks it (`FOR UPDATE`) before
//! the `If-Match` and state checks, so two changes of one version cannot both pass.
//!
//! **What waits for other rows.** The `workspace.created` event is written here; the catalog's and storage's
//! steps, the move to `active`, the 10-minute failure rule and the creator's admin binding are the operation's
//! runner ([`crate::runner`]). The purge is the housekeeping loop's.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{FromRef, Path, RawQuery, State};
use axum::handler::Handler;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::catalog_names::{CatalogNames, WorkspaceMade, WorkspaceNamed};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_api::page;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError, RouteEntry,
};
use krishiv_platform_identity::org::Named;
use krishiv_platform_identity::tenancy::{
    WORKSPACE, WORKSPACE_CREATE, WORKSPACE_DELETE, WORKSPACE_RESTORE, WORKSPACE_RETRY,
    WORKSPACE_UPDATE, WORKSPACES, Workspace, WorkspaceState,
};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::result_shares::{self, EndReason};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PageSize, PageToken, PlatformId, WorkspaceId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::{
    caller, denied, internal, is_org_admin, not_found, not_json, out_of_range, region, sql_error,
    store_error, time_text,
};
use crate::label::new_label;
use crate::names::workspace_name_key;

/// The grace period of a deleted workspace (section 6, 7 days, *mine* in the spec).
pub const GRACE_DAYS: i64 = 7;

/// Draws of a new label before giving up (a taken label of 129 random bits is not expected even once).
const LABEL_TRIES: usize = 3;

/// Whether an organization may have only one live workspace (the open build).
#[derive(Clone, Copy, Debug)]
struct SingleWorkspace(bool);

/// Mounts the seven workspace entries on `router`; `catalog` answers the three that give a workspace a name.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(
    router: ApiRouter<S>,
    catalog: &Arc<dyn CatalogNames>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    mount_with(router, catalog, SingleWorkspace(false))
}

/// [`mount`] for an install with one workspace per organization: a create, or a restore, that would make a
/// second live workspace is a conflict. Workspaces that exist already stay as they are.
///
/// # Errors
/// [`MountError`] as for [`mount`].
pub fn mount_single<S>(
    router: ApiRouter<S>,
    catalog: &Arc<dyn CatalogNames>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    mount_with(router, catalog, SingleWorkspace(true))
}

fn mount_with<S>(
    router: ApiRouter<S>,
    catalog: &Arc<dyn CatalogNames>,
    single: SingleWorkspace,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    let catalog = Extension(Arc::clone(catalog));
    let single = Extension(single);
    router
        .mount(&WORKSPACES, list)
        .and_then(|r| {
            r.mount(
                &WORKSPACE_CREATE,
                create.layer(catalog.clone()).layer(single),
            )
        })
        .and_then(|r| r.mount(&WORKSPACE, get))
        .and_then(|r| r.mount(&WORKSPACE_UPDATE, rename.layer(catalog.clone())))
        .and_then(|r| r.mount(&WORKSPACE_DELETE, delete))
        .and_then(|r| r.mount(&WORKSPACE_RESTORE, restore.layer(catalog).layer(single)))
        .and_then(|r| r.mount(&WORKSPACE_RETRY, retry))
}

/// A `workspaces` row as the API reads it.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub(crate) id: Uuid,
    name: String,
    endpoint_label: String,
    pub(crate) state: String,
    version: i64,
    pub(crate) created_at: i64,
    deleted_at: Option<i64>,
    purge_after: Option<i64>,
}

impl Row {
    pub(crate) fn live(&self) -> bool {
        self.deleted_at.is_none()
    }

    fn to_api(&self) -> Result<Workspace, HttpError> {
        let state = match self.state.as_str() {
            "creating" => WorkspaceState::Creating,
            "active" => WorkspaceState::Active,
            "deleting" => WorkspaceState::Deleted,
            other => {
                return Err(internal(
                    Cause::new("a stored workspace state `")
                        .plain(other)
                        .words("`"),
                ));
            }
        };
        Ok(Workspace {
            id: WorkspaceId::from_uuid(self.id),
            name: self.name.clone(),
            endpoint_label: self.endpoint_label.clone(),
            state,
            version: self.version,
            created_at: time_text(self.created_at)?,
            deleted_at: self.deleted_at.map(time_text).transpose()?,
            purge_at: self.purge_after.map(time_text).transpose()?,
        })
    }

    fn answer(&self) -> Result<Response, HttpError> {
        let version = u64::try_from(self.version).map_err(out_of_range)?;
        Ok((ETag(version), ApiJson(self.to_api()?)).into_response())
    }
}

async fn by_id(tx: &mut TenantTx, id: Uuid) -> Result<Option<Row>, HttpError> {
    sqlx::query_as!(
        Row,
        "SELECT id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after \
         FROM workspaces WHERE id = $1",
        id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)
}

/// The row `id` names, locked for the change that follows (`FOR UPDATE`): a concurrent rename or delete waits
/// for this transaction, so the `If-Match` version checked on the row is the one the write replaces.
async fn locked_by_id(tx: &mut TenantTx, id: Uuid) -> Result<Option<Row>, HttpError> {
    sqlx::query_as!(
        Row,
        "SELECT id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after \
         FROM workspaces WHERE id = $1 FOR UPDATE",
        id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)
}

async fn live_by_key(tx: &mut TenantTx, key: &str) -> Result<Option<Row>, HttpError> {
    sqlx::query_as!(
        Row,
        "SELECT id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after \
         FROM workspaces WHERE name_key = $1 AND deleted_at IS NULL",
        key,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)
}

/// The row `{ws}` names: an id (any state) or a live workspace's name (section 3 rule 5).
async fn resolve(tx: &mut TenantTx, ws: &str) -> Result<Option<Row>, HttpError> {
    match ws.parse::<WorkspaceId>() {
        Ok(id) => by_id(tx, id.as_uuid()).await,
        Err(_) => live_by_key(tx, &ws.to_ascii_lowercase()).await,
    }
}

/// What the caller is in a workspace: whether it sees it (a member, itself or through an active team, or the holder
/// of a role that counts, its own or an active team's), and whether one of those roles is `admin`. The module doc
/// says which roles count. Read in the workspace's own transaction, which is the only one held.
async fn membership(
    store: &Store,
    caller: Caller,
    workspace: Uuid,
) -> Result<(bool, bool), HttpError> {
    let mut tx = store
        .workspace(caller.org_id, workspace)
        .await
        .map_err(store_error)?;
    let found = sqlx::query!(
        "WITH memberships AS (SELECT m.member_id FROM workspace_memberships_of($2, $1) m), \
         held AS (SELECT b.role FROM role_bindings b JOIN principals p ON p.org_id = b.org_id AND p.id = $1 \
         WHERE b.workspace_id = $2 AND (b.principal_id IN (SELECT t.team_id FROM active_teams_of($1) t) \
         OR (b.principal_id = $1 AND CASE p.kind WHEN 'agent' THEN b.role = 'viewer' \
         WHEN 'person' THEN EXISTS (SELECT 1 FROM memberships WHERE member_id = $1) ELSE true END))) \
         SELECT EXISTS (SELECT 1 FROM memberships) OR EXISTS (SELECT 1 FROM held) AS \"sees!\", \
         EXISTS (SELECT 1 FROM held WHERE role = 'admin') AS \"admin!\"",
        caller.principal_id,
        workspace,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.rollback().await.map_err(store_error)?;
    Ok((found.sees, found.admin))
}

/// Whether the caller sees `row` (module doc). Call it with no other transaction open: it takes a connection.
pub(crate) async fn visible(
    store: &Store,
    caller: Caller,
    admin: bool,
    row: &Row,
) -> Result<bool, HttpError> {
    if admin {
        return Ok(true);
    }
    Ok(row.live() && membership(store, caller, row.id).await?.0)
}

/// What the caller is to a workspace it sees ([`standing`]).
pub(crate) struct Standing {
    /// The workspace's row as read.
    pub(crate) row: Row,
    /// The caller is an organization admin.
    pub(crate) org_admin: bool,
    /// The caller holds the workspace's `admin` role (read only for a caller that is not an organization admin).
    pub(crate) ws_admin: bool,
}

impl Standing {
    /// An organization admin, or the workspace's admin: who the entries that name `WS_ADMIN` let in.
    pub(crate) fn manages(&self) -> bool {
        self.org_admin || self.ws_admin
    }
}

/// The caller's standing on the workspace `{ws}` names, `None` when it does not see it (module doc). The
/// organization's transaction is rolled back before the workspace's opens, so one request never holds two of
/// the pool's connections at once; a change opens its own transaction after this.
pub(crate) async fn standing(
    store: &Store,
    caller: Caller,
    ws: &str,
) -> Result<Option<Standing>, HttpError> {
    let mut tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let org_admin = is_org_admin(&mut tx, caller.principal_id).await?;
    let row = resolve(&mut tx, ws).await?;
    tx.rollback().await.map_err(store_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if org_admin {
        return Ok(Some(Standing {
            row,
            org_admin,
            ws_admin: false,
        }));
    }
    if !row.live() {
        return Ok(None);
    }
    let (sees, ws_admin) = membership(store, caller, row.id).await?;
    Ok(sees.then_some(Standing {
        row,
        org_admin,
        ws_admin,
    }))
}

/// For a change of `{ws}`: `404` when the caller does not see it (hidden means absent), else `403
/// permission_denied` unless it is an organization admin, or (`ws_admin`, the entries that name `WS_ADMIN`) the
/// workspace's admin. The router checks no credential, so every handler calls this before it writes. Returns the
/// id of the workspace it allowed: the write finds its row by that id, never by `{ws}` again (a name can move to
/// another workspace between the check and the write).
async fn require_admin(
    store: &Store,
    caller: Caller,
    ws: &str,
    ws_admin: bool,
    what: &str,
) -> Result<Uuid, HttpError> {
    let standing = standing(store, caller, ws).await?.ok_or_else(not_found)?;
    let allowed = if ws_admin {
        standing.manages()
    } else {
        standing.org_admin
    };
    if allowed {
        return Ok(standing.row.id);
    }
    Err(denied(what))
}

/// Whether a live workspace other than `except` has `key`.
async fn name_taken(tx: &mut TenantTx, key: &str, except: Option<Uuid>) -> Result<bool, HttpError> {
    let taken = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM workspaces WHERE name_key = $1 AND deleted_at IS NULL \
         AND id IS DISTINCT FROM $2) AS \"taken!\"",
        key,
        except,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(taken)
}

/// Refuses a second live workspace. The lock makes two concurrent creates wait for each other.
async fn refuse_second(tx: &mut TenantTx, org_id: Uuid) -> Result<(), HttpError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('one_workspace:' || $1::text, 0))")
        .bind(org_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    let taken = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM workspaces WHERE deleted_at IS NULL)",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if taken {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::Conflict,
                "This install allows one workspace, and it exists.",
            )
            .with_hint("Use the existing workspace."),
        ));
    }
    Ok(())
}

fn name_conflict(name: &str) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            format!("A workspace named `{name}` exists."),
        )
        .with_hint("Choose another name."),
    )
}

/// Writes the audit record of `entry`'s change to the workspace `row`, in the organization's table: a workspace
/// that is being made or deleted has no table of its own to read.
async fn record(
    recorder: &Recorder,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    row: &Row,
    changes: &[Change<'_>],
    details: &[(&str, &str)],
) -> Result<(), HttpError> {
    let id = WorkspaceId::from_uuid(row.id).to_string();
    let object = Object {
        kind: "workspace",
        id: Some(&id),
        name: Some(&row.name),
    };
    recorder
        .record(
            tx,
            entry,
            &Changed {
                table: RecordTable::Organization,
                object,
                changes,
                details,
                compute_id: None,
            },
        )
        .await
}

/// What the record of a failed change names: the workspace by its id, or a create's by the name it asked for.
const fn attempted<'a>(id: Option<&'a str>, name: Option<&'a str>) -> Changed<'a> {
    Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "workspace",
            id,
            name,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    }
}

/// Writes one `workspace.<change>` event, its `seq` the row's new version.
async fn event(
    tx: &mut TenantTx,
    caller: Caller,
    kind: &str,
    row: &Row,
    data: Value,
) -> Result<(), HttpError> {
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::now_v7(),
            kind: kind.to_owned(),
            workspace_id: None,
            subject_type: "workspace".to_owned(),
            subject_id: row.id,
            seq: row.version,
            actor: json!({ "principal": caller.principal_id.to_string() }).to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
    .map_err(store_error)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    state: Option<String>,
}

/// `GET /api/v1/org/workspaces`: by `name` (byte order), then `id`; `state=deleting` lists the deleted ones (an
/// organization admin's view; anyone else gets an empty page).
async fn list(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let deleting = match query.state.as_deref() {
        None => false,
        Some("deleting") => true,
        Some(_) => {
            return Err(HttpError(ApiError::invalid_fields(
                "Unknown state filter.",
                vec![krishiv_platform_types::FieldProblem {
                    field: "state".to_owned(),
                    problem: "is not `deleting`".to_owned(),
                }],
            )));
        }
    };
    let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
    let filters = page::filters_of(raw.as_deref());
    let now = jiff::Timestamp::now();
    let (after_name, after_id) = match &query.page_token {
        Some(token) => {
            let key = page::decode(token, &filters, now)?;
            let text = |at: usize| key.get(at).and_then(Value::as_str).map(str::to_owned);
            let id = text(1)
                .and_then(|t| t.parse::<WorkspaceId>().ok())
                .map(|id| id.as_uuid());
            match (text(0), id) {
                (Some(name), Some(id)) => (Some(name), Some(id)),
                _ => return Err(internal("a page token without its key")),
            }
        }
        None => (None, None),
    };
    let mut tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let admin = is_org_admin(&mut tx, caller.principal_id).await?;
    tx.rollback().await.map_err(store_error)?;
    let mut items: Vec<Workspace> = Vec::new();
    if deleting && !admin {
        return Ok(ApiJson(Page::last(items)).into_response());
    }
    // Candidates come in keyset batches (no SQL limit of the page's size: rows the caller does not see would
    // push visible ones out); the loop stops once the page and one visible row after it are found.
    let batch = size.saturating_add(1);
    let limit = i64::try_from(batch).map_err(out_of_range)?;
    let (mut after_name, mut after_id) = (after_name, after_id);
    let mut more = false;
    let mut last: Option<(String, Uuid)> = None;
    'batches: loop {
        let mut tx = store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query_as!(
            Row,
            "SELECT id, name, endpoint_label, state, version, \
             (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
             (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after \
             FROM workspaces \
             WHERE (deleted_at IS NOT NULL) = $1 \
             AND ($2::text IS NULL OR (name COLLATE \"C\", id) > ($2 COLLATE \"C\", $3::uuid)) \
             ORDER BY name COLLATE \"C\", id LIMIT $4",
            deleting,
            after_name,
            after_id,
            limit,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let full = rows.len() == batch;
        let end = rows.last().map(|row| (row.name.clone(), row.id));
        for row in rows {
            if !visible(&store, caller, admin, &row).await? {
                continue;
            }
            if items.len() == size {
                more = true;
                break 'batches;
            }
            last = Some((row.name.clone(), row.id));
            items.push(row.to_api()?);
        }
        match end {
            Some((name, id)) if full => (after_name, after_id) = (Some(name), Some(id)),
            _ => break,
        }
    }
    let page = match last.filter(|_| more) {
        Some((name, id)) => Page::with_next(
            items,
            page::encode(
                vec![json!(name), json!(WorkspaceId::from_uuid(id).to_string())],
                &filters,
                now,
            ),
        ),
        None => Page::last(items),
    };
    Ok(ApiJson(page).into_response())
}

/// `POST /api/v1/org/workspaces`: the name's checks first (nothing is written for a refused name), then the
/// label, the `creating` row, the organization operation and the `workspace.created` event, in one transaction;
/// `202` with the operation.
async fn create(
    State(store): State<Store>,
    Extension(catalog): Extension<Arc<dyn CatalogNames>>,
    Extension(single): Extension<SingleWorkspace>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    ApiJson(body): ApiJson<Named>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let key = workspace_name_key(&body.name, &*catalog)?;
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let mut attempt = Attempt::begin(tx).await?;
    let made = create_in(
        single,
        attempt.tx(),
        &*catalog,
        caller,
        (&body.name, &key),
        (&recorder, reservation.as_ref()),
    )
    .await;
    let answer = attempt
        .end(
            &recorder,
            &WORKSPACE_CREATE,
            &attempted(None, Some(&body.name)),
            made,
        )
        .await?;
    Ok(answer.into_response())
}

/// The create, in its transaction.
async fn create_in(
    single: SingleWorkspace,
    tx: &mut TenantTx,
    catalog: &dyn CatalogNames,
    caller: Caller,
    (name, key): (&str, &str),
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
    if !is_org_admin(tx, caller.principal_id).await? {
        return Err(denied("make a workspace"));
    }
    if single.0 {
        refuse_second(tx, caller.org_id).await?;
    }
    if name_taken(tx, key, None).await? {
        return Err(name_conflict(name));
    }
    let region = region(tx, caller.org_id).await?;
    let mut label = None;
    for _ in 0..LABEL_TRIES {
        let candidate = new_label();
        // The application role has `INSERT` only: a taken label answers no row (tenancy.md section 5).
        let inserted = sqlx::query!(
            "INSERT INTO endpoint_labels (region, label) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            region,
            candidate,
        )
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?
        .rows_affected();
        if inserted == 1 {
            label = Some(candidate);
            break;
        }
    }
    let label = label.ok_or_else(|| internal("no free endpoint label"))?;
    let id = Uuid::now_v7();
    let row = sqlx::query_as!(
        Row,
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         RETURNING id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after",
        caller.org_id,
        id,
        name,
        key,
        label,
        region,
        caller.principal_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| unique_name(e, name))?;
    named(tx, catalog, caller, id, None, (name, key)).await?;
    let made = WorkspaceMade {
        org_id: caller.org_id,
        workspace_id: id,
        name,
        owner_id: caller.principal_id,
    };
    catalog.made(tx, made).await.map_err(HttpError)?;
    let op = operation::create(
        tx,
        caller.org_id,
        Scope::Organization,
        "workspace.create",
        ResourceRef::of(WorkspaceId::from_uuid(id)),
        caller.principal_id,
    )
    .await
    .map_err(HttpError)?;
    event(
        tx,
        caller,
        "workspace.created",
        &row,
        json!({ "state": "creating", "operation": op.id.to_string() }),
    )
    .await?;
    let answer = StoredAnswer::new(
        StatusCode::ACCEPTED,
        serde_json::to_value(&op).map_err(not_json)?,
    )
    .location(format!("/api/v1/org/operations/{}", op.id));
    record(
        recorder,
        tx,
        &WORKSPACE_CREATE,
        &row,
        &[],
        &[("operation", &op.id.to_string()), ("state", "accepted")],
    )
    .await?;
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}

/// The catalog's part of a name that was just written ([`CatalogNames::named`]): `new` is the name and its key.
async fn named(
    tx: &mut TenantTx,
    catalog: &dyn CatalogNames,
    caller: Caller,
    workspace_id: Uuid,
    old_key: Option<&str>,
    new: (&str, &str),
) -> Result<(), HttpError> {
    let (name, new_key) = new;
    let change = WorkspaceNamed {
        org_id: caller.org_id,
        workspace_id,
        name,
        old_key,
        new_key,
    };
    catalog.named(tx, change).await.map_err(HttpError)
}

/// A unique violation on the live-name index (a create or rename that raced another) is `409`.
fn unique_name(error: sqlx::Error, name: &str) -> HttpError {
    let live_name = error
        .as_database_error()
        .is_some_and(|d| d.constraint() == Some("workspaces_live_name"));
    if live_name {
        name_conflict(name)
    } else {
        sql_error(error)
    }
}

/// `GET /api/v1/org/workspaces/{ws}`.
async fn get(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    Path(ws): Path<String>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let mut tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let admin = is_org_admin(&mut tx, caller.principal_id).await?;
    let row = resolve(&mut tx, &ws).await?.ok_or_else(not_found)?;
    tx.rollback().await.map_err(store_error)?;
    if !visible(&store, caller, admin, &row).await? {
        return Err(not_found());
    }
    row.answer()
}

/// The live row `id` names, locked for a change; `404` for none or a deleted one, `409 not_ready` while
/// `creating`.
async fn live_for_change(tx: &mut TenantTx, id: Uuid) -> Result<Row, HttpError> {
    let row = locked_by_id(tx, id)
        .await?
        .filter(Row::live)
        .ok_or_else(not_found)?;
    if row.state == "creating" {
        return Err(HttpError(ApiError::new(
            ErrorCode::NotReady,
            "The workspace is still being made.",
        )));
    }
    Ok(row)
}

/// `PATCH /api/v1/org/workspaces/{ws}`: a rename, with the create's name checks (section 6).
async fn rename(
    State(store): State<Store>,
    Extension(catalog): Extension<Arc<dyn CatalogNames>>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    Path(ws): Path<String>,
    if_match: IfMatch,
    ApiJson(body): ApiJson<Named>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let key = workspace_name_key(&body.name, &*catalog)?;
    let id = require_admin(&store, caller, &ws, true, "rename a workspace").await?;
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let target = WorkspaceId::from_uuid(id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = rename_in(
        attempt.tx(),
        &*catalog,
        caller,
        (id, &if_match),
        (&body.name, &key),
        &recorder,
    )
    .await;
    let row = attempt
        .end(
            &recorder,
            &WORKSPACE_UPDATE,
            &attempted(Some(&target), None),
            made,
        )
        .await?;
    row.answer()
}

/// The rename, in its transaction.
async fn rename_in(
    tx: &mut TenantTx,
    catalog: &dyn CatalogNames,
    caller: Caller,
    (id, if_match): (Uuid, &IfMatch),
    (name, key): (&str, &str),
    recorder: &Recorder,
) -> Result<Row, HttpError> {
    let row = live_for_change(tx, id).await?;
    if_match.check(u64::try_from(row.version).map_err(out_of_range)?)?;
    if name_taken(tx, key, Some(row.id)).await? {
        return Err(name_conflict(name));
    }
    let before = row.name.clone();
    let old_key = before.to_ascii_lowercase();
    let row = sqlx::query_as!(
        Row,
        "UPDATE workspaces SET name = $2, name_key = $3, version = version + 1 WHERE id = $1 \
         RETURNING id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after",
        row.id,
        name,
        key,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| unique_name(e, name))?;
    named(tx, catalog, caller, id, Some(&old_key), (name, key)).await?;
    event(
        tx,
        caller,
        "workspace.renamed",
        &row,
        json!({ "name": row.name }),
    )
    .await?;
    let changes = [Change {
        field: "name",
        before: Some(&before),
        after: Some(&row.name),
        secret: false,
    }];
    record(recorder, tx, &WORKSPACE_UPDATE, &row, &changes, &[]).await?;
    Ok(row)
}

/// `DELETE /api/v1/org/workspaces/{ws}`: `deleting`, `deleted_at` now, `purge_after` the grace period on; the
/// name is free at once (the live-name index skips the row).
async fn delete(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    Path(ws): Path<String>,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let caller = caller(who)?;
    let id = require_admin(&store, caller, &ws, false, "delete a workspace").await?;
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let target = WorkspaceId::from_uuid(id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = delete_in(attempt.tx(), caller, (id, &if_match), &recorder).await;
    attempt
        .end(
            &recorder,
            &WORKSPACE_DELETE,
            &attempted(Some(&target), None),
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The delete, in its transaction. It ends the workspace's shared results; a restore brings none back. `409 not_ready`
/// while a pipeline of the workspace has a replication slot on a source: nobody would drop it there any more.
async fn delete_in(
    tx: &mut TenantTx,
    caller: Caller,
    (id, if_match): (Uuid, &IfMatch),
    recorder: &Recorder,
) -> Result<(), HttpError> {
    let row = live_for_change(tx, id).await?;
    if_match.check(u64::try_from(row.version).map_err(out_of_range)?)?;
    refuse_slots(tx, id).await?;
    let row = sqlx::query_as!(
        Row,
        "UPDATE workspaces SET state = 'deleting', deleted_at = now(), \
         purge_after = now() + make_interval(days => $2::int), version = version + 1 WHERE id = $1 \
         RETURNING id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after",
        row.id,
        i32::try_from(GRACE_DAYS).map_err(out_of_range)?,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    end_shares(tx, caller.org_id, id).await?;
    let purge_at = row.purge_after.map(time_text).transpose()?;
    event(
        tx,
        caller,
        "workspace.deleted",
        &row,
        json!({ "purge_at": purge_at }),
    )
    .await?;
    let purge = purge_at.as_deref().unwrap_or_default();
    record(
        recorder,
        tx,
        &WORKSPACE_DELETE,
        &row,
        &[],
        &[("purge_at", purge)],
    )
    .await?;
    Ok(())
}

/// Ends every shared result of the workspace, whose row the caller holds. The table is the workspace's, so the
/// organization's transaction enters the workspace for it and leaves it again.
async fn end_shares(tx: &mut TenantTx, org: Uuid, workspace: Uuid) -> Result<(), HttpError> {
    enter(tx, &workspace.to_string()).await?;
    result_shares::end_live(tx, (org, workspace), None, EndReason::WorkspaceClosed)
        .await
        .map_err(sql_error)?;
    enter(tx, "").await
}

/// Turns the organization's transaction to the rows of `workspace`, or of none when it is empty.
async fn enter(tx: &mut TenantTx, workspace: &str) -> Result<(), HttpError> {
    sqlx::query("SELECT set_config('krishiv.workspace_id', $1, true)")
        .bind(workspace)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

/// Refuses while the workspace, whose row the caller holds, has a slot that the platform made and has not dropped.
async fn refuse_slots(tx: &mut TenantTx, workspace: Uuid) -> Result<(), HttpError> {
    enter(tx, &workspace.to_string()).await?;
    let slots: i64 = sqlx::query_scalar(crate::purge::SLOTS_LEFT)
        .bind(workspace)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    enter(tx, "").await?;
    if slots == 0 {
        return Ok(());
    }
    let mut facts = serde_json::Map::new();
    facts.insert("slots".to_owned(), json!(slots));
    Err(HttpError(
        ApiError::new(
            ErrorCode::NotReady,
            "Pipelines of this workspace have replication slots on a source database. A slot that is left there \
             keeps the source's log until its disk is full.",
        )
        .with_hint(
            "Delete the pipelines that read changes and wait until their slots are dropped. Mark a slot that \
             could not be dropped as handled.",
        )
        .with_facts(facts),
    ))
}

/// The optional body of `:restore`: a new name when the old one was taken since the delete.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreBody {
    name: Option<String>,
}

/// `POST /api/v1/org/workspaces/{ws}:restore`: a deleted workspace inside its grace period comes back `active`;
/// `409 conflict` when a live workspace has its name now, and the request is sent again with `name`.
#[expect(
    clippy::too_many_arguments,
    reason = "axum handler: one argument per extractor"
)]
async fn restore(
    State(store): State<Store>,
    Extension(catalog): Extension<Arc<dyn CatalogNames>>,
    Extension(single): Extension<SingleWorkspace>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    Path(ws): Path<String>,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let body: RestoreBody = if body.is_empty() {
        RestoreBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| {
            HttpError(
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    "The body is not a restore request.",
                )
                .with_cause(
                    Cause::new("the body does not parse at line ")
                        .number(e.line())
                        .words(", column ")
                        .number(e.column()),
                ),
            )
        })?
    };
    let renamed = match &body.name {
        Some(name) => Some((name.clone(), workspace_name_key(name, &*catalog)?)),
        None => None,
    };
    let id = require_admin(&store, caller, &ws, false, "restore a workspace").await?;
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let target = WorkspaceId::from_uuid(id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = restore_in(
        single,
        attempt.tx(),
        &*catalog,
        caller,
        id,
        renamed,
        (&recorder, reservation.as_ref()),
    )
    .await;
    let answer = attempt
        .end(
            &recorder,
            &WORKSPACE_RESTORE,
            &attempted(Some(&target), None),
            made,
        )
        .await?;
    Ok(answer.into_response())
}

/// The restore, in its transaction.
async fn restore_in(
    single: SingleWorkspace,
    tx: &mut TenantTx,
    catalog: &dyn CatalogNames,
    caller: Caller,
    id: Uuid,
    renamed: Option<(String, String)>,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
    // Only an id names a deleted workspace; a name finds live ones alone (`require_admin` resolved it).
    let row = locked_by_id(tx, id)
        .await?
        .filter(|r| !r.live())
        .ok_or_else(not_found)?;
    // `clock_timestamp()`, not `now()`: the lock above may have waited past `purge_after`, and `now()` is the
    // transaction's start.
    let in_grace = sqlx::query_scalar!(
        "SELECT purge_after > clock_timestamp() AS \"in_grace!\" FROM workspaces WHERE id = $1",
        row.id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if !in_grace {
        return Err(not_found());
    }
    if single.0 {
        refuse_second(tx, caller.org_id).await?;
    }
    let before = row.name.clone();
    let old_key = before.to_ascii_lowercase();
    let (name, key) = renamed.unwrap_or_else(|| (before.clone(), old_key.clone()));
    if name_taken(tx, &key, Some(row.id)).await? {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::Conflict,
                format!("A workspace named `{name}` exists."),
            )
            .with_hint("Restore it with another `name`."),
        ));
    }
    let row = sqlx::query_as!(
        Row,
        "UPDATE workspaces SET state = 'active', deleted_at = NULL, purge_after = NULL, name = $2, \
         name_key = $3, version = version + 1 WHERE id = $1 \
         RETURNING id, name, endpoint_label, state, version, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
         (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_at, \
         (extract(epoch FROM purge_after) * 1000000)::bigint AS purge_after",
        row.id,
        name,
        key,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| unique_name(e, &name))?;
    named(tx, catalog, caller, id, Some(&old_key), (&name, &key)).await?;
    event(
        tx,
        caller,
        "workspace.restored",
        &row,
        json!({ "name": row.name }),
    )
    .await?;
    let answer = StoredAnswer::new(
        StatusCode::OK,
        serde_json::to_value(row.to_api()?).map_err(not_json)?,
    )
    .etag(format!("\"{}\"", row.version));
    let renamed = [Change {
        field: "name",
        before: Some(&before),
        after: Some(&row.name),
        secret: false,
    }];
    let changes: &[Change<'_>] = if before == row.name { &[] } else { &renamed };
    record(recorder, tx, &WORKSPACE_RESTORE, &row, changes, &[]).await?;
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}

/// `POST /api/v1/org/workspaces/{ws}:retry`: a new `workspace.create` operation for a workspace still
/// `creating` (section 6, D 9) whose last create ended; `409 not_ready` while one is open, `409 conflict` for any
/// other state.
async fn retry(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    Path(ws): Path<String>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let id = require_admin(&store, caller, &ws, false, "retry a workspace").await?;
    let tx = store
        .organization(caller.org_id)
        .await
        .map_err(store_error)?;
    let target = WorkspaceId::from_uuid(id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = retry_in(attempt.tx(), caller, id, (&recorder, reservation.as_ref())).await;
    let answer = attempt
        .end(
            &recorder,
            &WORKSPACE_RETRY,
            &attempted(Some(&target), None),
            made,
        )
        .await?;
    Ok(answer.into_response())
}

/// The retry, in its transaction.
async fn retry_in(
    tx: &mut TenantTx,
    caller: Caller,
    id: Uuid,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
    let row = locked_by_id(tx, id)
        .await?
        .filter(Row::live)
        .ok_or_else(not_found)?;
    if row.state != "creating" {
        return Err(HttpError(ApiError::new(
            ErrorCode::Conflict,
            "Only a workspace that is still being made can be retried.",
        )));
    }
    // One open create a workspace (the runner's module doc): a retry waits for the open one to end.
    let open = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM org_operations WHERE kind = 'workspace.create' AND target_id = $1 \
         AND state IN ('pending', 'running')) AS \"open!\"",
        row.id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if open {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::NotReady,
                "A create of the workspace is still running.",
            )
            .with_hint("Retry once its operation has ended."),
        ));
    }
    let op = operation::create(
        tx,
        caller.org_id,
        Scope::Organization,
        "workspace.create",
        ResourceRef::of(WorkspaceId::from_uuid(row.id)),
        caller.principal_id,
    )
    .await
    .map_err(HttpError)?;
    let answer = StoredAnswer::new(
        StatusCode::ACCEPTED,
        serde_json::to_value(&op).map_err(not_json)?,
    )
    .location(format!("/api/v1/org/operations/{}", op.id));
    record(
        recorder,
        tx,
        &WORKSPACE_RETRY,
        &row,
        &[],
        &[("operation", &op.id.to_string()), ("state", "accepted")],
    )
    .await?;
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}
