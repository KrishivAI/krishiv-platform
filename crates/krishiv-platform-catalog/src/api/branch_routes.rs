// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of zero-copy branches ([`crate::branches`]; 0.2 bundle C2, **draft**): create, list, get and discard.
//!
//! **Who may.** A workspace branch takes `CREATE BRANCH` on the workspace, since it pins tables its creator may not
//! see; a table branch takes `READ` on its table. A workspace branch shows to every member. A table branch shows to who
//! sees its table, and while the table is in the trash to its creator, who may see the table there, and to a workspace
//! admin. To anyone else it is absent: `404`, and left out of the list. The creator or a workspace admin discards it.
//!
//! **A create** is one transaction: the caller's rights under their locks, the branch's row ([`store::add`]), its
//! audit record and event, then the cut ([`store::cut`]). The cut holds the rows of the tables, and commits to them
//! wait, so nothing comes after it but the answer kept for the request's idempotency key and the `COMMIT`.
//!
//! **A discard** refuses the branch at once and answers an operation that ends when housekeeping has removed the
//! branch's refs and rows. Sent again by id it answers the operation that is still open.
//!
//! **Times.** A branch past its `expires_at` reads `live` until the sweep discards it: `expires_at` in the answer says
//! so, and the branch warehouse refuses it from that time on.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, RouteEntry, page, time_text,
};
use krishiv_platform_store::records::audit::PrincipalKind;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, BranchId, ErrorCode, OperationId, Page, PageToken, PlatformId, WorkspaceId,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::browse::{self, Level, Row, bad_token, named, parts, refused, seen, size_of};
use super::refusal::Refusal;
use super::routes;
use super::trash_gate::{Need, TrashGate, TrashRights};
use super::trash_routes::{LOCK_WAIT, apart, failure, internal};
use super::wire::{
    BranchCreate, BranchItem, BranchScopeWord, BranchStateWord, SecurableKind, dotted,
};
use crate::branches::store::{self, AddError, BranchKey, NewBranch};
use crate::branches::trail::{Act, By, left};
use crate::branches::{
    Branch, BranchName, BranchNameError, BranchScope, BranchState, MAX_LIFE_DAYS,
    MAX_LIVE_PER_WORKSPACE, ends_at,
};

/// The class of a create whose name a live branch has.
pub const BRANCH_EXISTS: &str = "KRISHIV_BRANCH_EXISTS";
/// The class of a create above [`MAX_LIVE_PER_WORKSPACE`].
pub const TOO_MANY_BRANCHES: &str = "KRISHIV_TOO_MANY_BRANCHES";
/// The class of a reserved name, as a workspace's.
pub const NAME_RESERVED: &str = "KRISHIV_NAME_RESERVED";
/// The operation kind of a discard. Its target is the branch.
pub const DISCARD: &str = "branch.discard";

/// The rows one round of the list reads.
const ROUND_ROWS: u32 = 1_000;
/// The rounds of one page.
const ROUNDS: usize = 10;

/// The state of the branch routes.
#[derive(Clone)]
pub struct BranchRoutes {
    store: Store,
    gate: Arc<dyn TrashGate>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for BranchRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchRoutes").finish_non_exhaustive()
    }
}

/// `?table=&page_size=&page_token=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    table: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// Why a request stopped: an answer, or a refusal of a caller who sees what it is about, which is recorded.
enum Stop {
    Answer(HttpError),
    Denied(Box<Denied>),
}

/// A refusal: the right that is missing and on what.
struct Denied {
    message: &'static str,
    hint: &'static str,
    action: &'static str,
    privilege: &'static str,
    party: (String, PrincipalKind),
    kind: &'static str,
    id: String,
}

impl Denied {
    fn stop(
        rights: &dyn TrashRights,
        action: &'static str,
        privilege: &'static str,
        (kind, id): (&'static str, String),
        message: &'static str,
        hint: &'static str,
    ) -> Stop {
        let (party, principal) = rights.party();
        Stop::Denied(Box::new(Self {
            message,
            hint,
            action,
            privilege,
            party: (party.to_owned(), principal),
            kind,
            id,
        }))
    }
}

impl From<ApiError> for Stop {
    fn from(e: ApiError) -> Self {
        Self::Answer(HttpError(e))
    }
}

impl From<HttpError> for Stop {
    fn from(e: HttpError) -> Self {
        Self::Answer(e)
    }
}

impl From<browse::Stop> for Stop {
    fn from(e: browse::Stop) -> Self {
        Self::Answer(browse::unrecorded(e))
    }
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        failure(&e).into()
    }
}

impl From<sqlx::Error> for Stop {
    fn from(e: sqlx::Error) -> Self {
        StoreError::from(e).into()
    }
}

type Rights = Box<dyn TrashRights>;

/// Who sent a request, to which workspace.
#[derive(Debug, Clone)]
struct Asked {
    caller: Caller,
    workspace: Uuid,
    recorder: Recorder,
}

/// A create's body, read.
struct Create {
    name: BranchName,
    /// The table of a table branch, as the body names it.
    table: Option<String>,
    expires_at: Option<Timestamp>,
}

impl Create {
    fn read(body: BranchCreate) -> Result<Self, ApiError> {
        let name = BranchName::new(&body.name).map_err(|e| {
            let error = refused("name", &e.to_string());
            match e {
                BranchNameError::Reserved => error.with_class(NAME_RESERVED, None),
                BranchNameError::Invalid | BranchNameError::IdForm => error,
            }
        })?;
        let table = match (body.scope, body.table) {
            (BranchScopeWord::Workspace, None) => None,
            (BranchScopeWord::Table, Some(table)) => Some(table),
            (BranchScopeWord::Workspace, Some(_)) => {
                return Err(refused("table", "is only for the scope `table`"));
            }
            (BranchScopeWord::Table, None) => {
                return Err(refused("table", "is needed for the scope `table`"));
            }
        };
        let expires_at = body
            .expires_at
            .map(|at| at.parse::<Timestamp>())
            .transpose()
            .map_err(|_| refused("expires_at", "is not an RFC 3339 time"))?;
        Ok(Self {
            name,
            table,
            expires_at,
        })
    }
}

impl BranchRoutes {
    /// The routes over `store`, with the caller's rights from `gate`.
    #[must_use]
    pub fn new(store: Store, gate: Arc<dyn TrashGate>) -> Self {
        Self {
            store,
            gate,
            clock: Arc::new(SystemClock),
        }
    }

    /// A transaction for a read, and the caller's rights in it.
    async fn open(&self, from: &Asked) -> Result<(TenantTx, Rights), Stop> {
        let mut tx = self
            .store
            .workspace(from.caller.org_id, from.workspace)
            .await?;
        let rights = self
            .gate
            .rights_unlocked(&mut tx, &from.caller, from.workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((tx, rights))
    }

    /// A transaction for a change, whose locks wait [`LOCK_WAIT`] at most, and the caller's rights, which no one
    /// changes until it ends.
    async fn open_to_write(&self, from: &Asked) -> Result<(TenantTx, Rights), Stop> {
        let mut tx = self
            .store
            .workspace(from.caller.org_id, from.workspace)
            .await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(LOCK_WAIT)
            .execute(&mut *tx)
            .await?;
        let rights = self
            .gate
            .rights(&mut tx, &from.caller, from.workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((tx, rights))
    }

    async fn create(
        &self,
        from: &Asked,
        create: Create,
        reservation: Option<&Reservation>,
    ) -> Result<Response, Stop> {
        let now = self.clock.now();
        let expires_at = ends_at(now, create.expires_at).map_err(|_| {
            refused(
                "expires_at",
                &format!("is not after now and at most {MAX_LIFE_DAYS} days later"),
            )
        })?;
        let (mut tx, rights) = self.open_to_write(from).await?;
        let scope = match &create.table {
            None if rights.may_branch() => BranchScope::Workspace,
            None => {
                return Err(Denied::stop(
                    rights.as_ref(),
                    "branch.create",
                    "CREATE BRANCH",
                    ("workspace", from.workspace.to_string()),
                    "You may not create a branch of the whole workspace.",
                    "Ask a workspace admin for CREATE BRANCH, or branch one table.",
                ));
            }
            Some(table) => {
                let row = table_of(&mut tx, rights.as_ref(), &from.caller, "table", table).await?;
                if !row.may(rights.as_ref(), Need::Read)? {
                    return Err(Denied::stop(
                        rights.as_ref(),
                        "branch.create",
                        "READ",
                        ("table", row.id.to_string()),
                        "You may not read this table.",
                        "Ask its owner for READ on it.",
                    ));
                }
                if !store::holds(&mut tx, row.id).await? {
                    return Err(refused("table", "is not a managed Iceberg table").into());
                }
                BranchScope::Table { table_id: row.id }
            }
        };
        let new = NewBranch {
            id: Uuid::now_v7(),
            name: create.name,
            scope,
            created_by: from.caller.principal_id,
            now,
            expires_at,
        };
        store::add(&mut tx, from.caller.org_id, from.workspace, &new)
            .await
            .map_err(add_refused)?;
        let branch = store::find(&mut tx, &BranchKey::Id(new.id))
            .await?
            .ok_or_else(|| internal(Cause::new("a branch was not there after its insert")))?;
        let item = item(&branch, &workspace_name(&mut tx, from.workspace).await?)?;
        left(&mut tx, by(from, rights.as_ref()), Act::Created, &branch).await?;
        let body = serde_json::to_value(&item)
            .map_err(|_| internal(Cause::new("a branch does not serialise")))?;
        let answer = StoredAnswer::new(StatusCode::CREATED, body).location(format!(
            "/api/v1/w/{}/branches/{}",
            WorkspaceId::from_uuid(from.workspace),
            item.id
        ));
        // Last: commits to the tables of the branch wait from here to the `COMMIT` (module doc).
        let table = match scope {
            BranchScope::Workspace => None,
            BranchScope::Table { table_id } => Some(table_id),
        };
        if store::cut(&mut tx, new.id, table).await? == 0 && table.is_some() {
            // The table went while the create ran; the transaction, rolled back, leaves nothing.
            return Err(ApiError::not_found().into());
        }
        idempotency::commit(tx, reservation, &answer).await?;
        Ok(answer.into_response())
    }

    async fn list(
        &self,
        from: &Asked,
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<Page<BranchItem>, Stop> {
        let filters = page::filters_of(raw);
        let size = size_of(query.page_size)?;
        let mut after = query
            .page_token
            .map(|token| after_of(&page::decode(&token, &filters, self.clock.now())?))
            .transpose()?;
        let (mut tx, rights) = self.open(from).await?;
        let table = match &query.table {
            None => None,
            Some(table) => Some(
                table_of(&mut tx, rights.as_ref(), &from.caller, "table", table)
                    .await?
                    .id,
            ),
        };
        let workspace = workspace_name(&mut tx, from.workspace).await?;
        // As the browse lists: a full page has a token only when a visible branch follows it, and a short page in the
        // middle goes on.
        let mut items = Vec::new();
        let mut next = None;
        let mut more = true;
        'page: for _ in 0..ROUNDS {
            let round = store::page(&mut tx, table, after, ROUND_ROWS).await?;
            let ended = round.len() < usize::try_from(ROUND_ROWS).unwrap_or(usize::MAX);
            for branch in round {
                let shown = shown_to(&branch, &from.caller, rights.as_ref());
                after = Some(branch.id);
                if items.len() < size {
                    next = after;
                    if shown {
                        items.push(item(&branch, &workspace)?);
                    }
                } else if shown {
                    break 'page;
                }
            }
            if ended {
                more = false;
                break;
            }
        }
        tx.commit().await?;
        Ok(Page {
            items,
            next_page_token: next
                .filter(|_| more)
                .map(|id| page::encode(vec![id.to_string().into()], &filters, self.clock.now())),
        })
    }

    async fn get(&self, from: &Asked, branch: &str) -> Result<BranchItem, Stop> {
        let key = key_of(branch)?;
        let (mut tx, rights) = self.open(from).await?;
        let branch = seen_branch(&mut tx, rights.as_ref(), &from.caller, &key).await?;
        let workspace = workspace_name(&mut tx, from.workspace).await?;
        tx.commit().await?;
        Ok(item(&branch, &workspace)?)
    }

    async fn discard(&self, from: &Asked, branch: &str) -> Result<Response, Stop> {
        let key = key_of(branch)?;
        let (mut tx, rights) = self.open_to_write(from).await?;
        let branch = seen_branch(&mut tx, rights.as_ref(), &from.caller, &key).await?;
        if branch.created_by != from.caller.principal_id && !rights.admin() {
            return Err(Denied::stop(
                rights.as_ref(),
                "branch.discard",
                "MANAGE",
                ("branch", BranchId::from_uuid(branch.id).to_string()),
                "Only the one who created the branch or a workspace admin discards it.",
                "Ask them, or leave it: it is discarded when it expires.",
            ));
        }
        let scope = Scope::Workspace(from.workspace);
        // In any state, so what is read of its operation holds until the commit. Two discards are already ordered by
        // the permission lock of `open_to_write`; work that takes no such lock is not.
        if !store::lock(&mut tx, branch.id).await? {
            return Err(ApiError::not_found().into());
        }
        let first = store::discard(&mut tx, branch.id, self.clock.now()).await?;
        let open = store::open_discard(&mut tx, branch.id).await?;
        let operation = match open {
            Some(id) => operation::get(&mut tx, scope, OperationId::from_uuid(id)).await?,
            // The first discard, or one by the sweep, which makes no operation.
            None => {
                operation::create(
                    &mut tx,
                    from.caller.org_id,
                    scope,
                    DISCARD,
                    ResourceRef::of(BranchId::from_uuid(branch.id)),
                    from.caller.principal_id,
                )
                .await?
            }
        };
        if first {
            left(&mut tx, by(from, rights.as_ref()), Act::Discarded, &branch).await?;
        }
        let body = serde_json::to_value(&operation)
            .map_err(|_| internal(Cause::new("an operation does not serialise")))?;
        let answer = StoredAnswer::new(StatusCode::ACCEPTED, body).location(format!(
            "/api/v1/w/{}/operations/{}",
            WorkspaceId::from_uuid(from.workspace),
            operation.id
        ));
        tx.commit().await?;
        Ok(answer.into_response())
    }

    /// The answer of a request, its refusal recorded.
    async fn answered<T>(&self, result: Result<T, Stop>, from: &Asked) -> Result<T, ApiError> {
        match result {
            Ok(answer) => Ok(answer),
            Err(Stop::Answer(e)) => Err(e.0),
            Err(Stop::Denied(denied)) => {
                Refusal {
                    org: from.caller.org_id,
                    workspace: from.workspace,
                    action: denied.action,
                    privilege: Some(denied.privilege),
                    policies: &[],
                    party: &denied.party,
                    kind: denied.kind,
                    id: &denied.id,
                    recorder: &from.recorder,
                }
                .record(&self.store, self.clock.now())
                .await
                .map_err(|e| failure(&e))?;
                Err(ApiError::new(ErrorCode::PermissionDenied, denied.message)
                    .with_hint(denied.hint))
            }
        }
    }
}

/// The live table `text` names, by its id or its dotted name, when the caller sees it; else `404`.
async fn table_of(
    tx: &mut TenantTx,
    rights: &dyn TrashRights,
    caller: &Caller,
    field: &str,
    text: &str,
) -> Result<Row, Stop> {
    let row = if let Ok(id) = Uuid::try_parse(text) {
        Some(seen(tx, rights, Level::Object, id).await?)
    } else {
        let parts = parts(text)
            .filter(|p| matches!(p.len(), 2 | 3))
            .ok_or_else(|| refused(field, "is neither an id nor a table's dotted name"))?;
        named(tx, caller, &parts)
            .await?
            .into_iter()
            .find(|row| matches!(row.kind(), Ok(SecurableKind::Table)))
    };
    match row {
        Some(row) if row.kind()? == SecurableKind::Table && row.may(rights, Need::See)? => Ok(row),
        _ => Err(ApiError::not_found().into()),
    }
}

/// The branch `key` names, when the caller sees it; else `404`.
async fn seen_branch(
    tx: &mut TenantTx,
    rights: &dyn TrashRights,
    caller: &Caller,
    key: &BranchKey,
) -> Result<Branch, Stop> {
    store::find(tx, key)
        .await?
        .filter(|branch| shown_to(branch, caller, rights))
        .ok_or_else(|| ApiError::not_found().into())
}

/// Who sees a branch (module doc).
fn shown_to(branch: &Branch, caller: &Caller, rights: &dyn TrashRights) -> bool {
    let Some(table) = &branch.table else {
        return true;
    };
    (table.live || rights.admin() || branch.created_by == caller.principal_id)
        && rights.may(Need::See, &table.path, false)
}

/// An id, or the name of a live branch; anything else names none. A name never has the form of an id.
fn key_of(branch: &str) -> Result<BranchKey, ApiError> {
    if let Ok(id) = branch.parse::<BranchId>() {
        return Ok(BranchKey::Id(id.as_uuid()));
    }
    BranchName::stored(branch)
        .map(BranchKey::Name)
        .map_err(|_| ApiError::not_found())
}

/// The key of the list's token; one this list did not write is refused.
fn after_of(key: &[Value]) -> Result<Uuid, ApiError> {
    match key {
        [Value::String(id)] => Uuid::try_parse(id).map_err(|_| bad_token()),
        _ => Err(bad_token()),
    }
}

async fn workspace_name(tx: &mut TenantTx, workspace: Uuid) -> Result<String, Stop> {
    Ok(
        sqlx::query_scalar("SELECT name FROM workspaces WHERE id = $1")
            .bind(workspace)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// The branch as the API answers it. Its warehouse names the table's catalog; for a workspace branch the workspace's
/// default catalog, by its alias `workspace`.
fn item(branch: &Branch, workspace: &str) -> Result<BranchItem, ApiError> {
    let table = branch.table.as_ref();
    let catalog = table.map_or("workspace", |t| t.names[0].as_str());
    Ok(BranchItem {
        id: BranchId::from_uuid(branch.id).to_string(),
        name: branch.name.as_str().to_owned(),
        scope: match branch.scope {
            BranchScope::Workspace => BranchScopeWord::Workspace,
            BranchScope::Table { .. } => BranchScopeWord::Table,
        },
        table_id: match branch.scope {
            BranchScope::Workspace => None,
            BranchScope::Table { table_id } => Some(table_id.to_string()),
        },
        table_name: table.map(|t| dotted(&t.names)),
        state: match branch.state {
            BranchState::Live => BranchStateWord::Live,
            BranchState::Discarding => BranchStateWord::Discarding,
        },
        created_by: branch.created_by.to_string(),
        created_at: time_text(branch.created_at.as_microsecond())?,
        expires_at: time_text(branch.expires_at.as_microsecond())?,
        warehouse: format!("{workspace}@{}/{catalog}", branch.name.as_str()),
    })
}

fn add_refused(refused: AddError) -> Stop {
    match refused {
        AddError::Exists => ApiError::new(ErrorCode::Conflict, "A live branch has this name.")
            .with_class(BRANCH_EXISTS, None)
            .with_hint("Choose another name, or discard that branch first.")
            .into(),
        AddError::TooMany => ApiError::new(
            ErrorCode::Conflict,
            format!(
                "The workspace has {MAX_LIVE_PER_WORKSPACE} live branches, the most it can have."
            ),
        )
        .with_class(TOO_MANY_BRANCHES, None)
        .with_hint("Discard a branch that is not needed.")
        .into(),
        AddError::NoSuchTable => ApiError::not_found().into(),
        AddError::Store(e) => e.into(),
    }
}

/// Who the change's record and event name: the caller.
fn by<'a>(from: &'a Asked, rights: &'a dyn TrashRights) -> By<'a> {
    let (party, kind) = rights.party();
    By::Caller {
        party,
        kind,
        principal_id: from.caller.principal_id,
        recorder: &from.recorder,
    }
}

type Who = Option<Extension<Caller>>;

fn from(caller: Who, ws: &str, recorder: Recorder) -> Result<Asked, HttpError> {
    Ok(Asked {
        caller: signed_in(caller).map_err(HttpError)?,
        workspace: workspace_of(ws).map_err(HttpError)?,
        recorder,
    })
}

/// The entries [`mount_branches`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &routes::BRANCH_CREATE,
        &routes::BRANCHES,
        &routes::BRANCH,
        &routes::BRANCH_DISCARD,
    ]
}

/// Mounts the branch routes on `router`. The router needs the access check and, for a create's key, the idempotency
/// middleware.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_branches<S>(
    router: ApiRouter<S>,
    branches: &BranchRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (create, list, get, discard) = (
        branches.clone(),
        branches.clone(),
        branches.clone(),
        branches.clone(),
    );
    router
        .mount(
            &routes::BRANCH_CREATE,
            move |caller: Who,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<BranchCreate>| async move {
                let from = from(caller, &ws, recorder)?;
                let body = Create::read(body).map_err(HttpError)?;
                apart(async move {
                    let made = create.create(&from, body, reservation.as_ref()).await;
                    create.answered(made, &from).await
                })
                .await
            },
        )?
        .mount(
            &routes::BRANCHES,
            move |caller: Who,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let from = from(caller, &ws, recorder)?;
                let page = list.list(&from, raw.as_deref(), query).await;
                let page = list.answered(page, &from).await;
                page.map(axum::Json).map_err(HttpError)
            },
        )?
        .mount(
            &routes::BRANCH,
            move |caller: Who, recorder: Recorder, Path((ws, branch)): Path<(String, String)>| async move {
                let from = from(caller, &ws, recorder)?;
                let item = get.get(&from, &branch).await;
                let item = get.answered(item, &from).await;
                item.map(axum::Json).map_err(HttpError)
            },
        )?
        .mount(
            &routes::BRANCH_DISCARD,
            move |caller: Who, recorder: Recorder, Path((ws, branch)): Path<(String, String)>| async move {
                let from = from(caller, &ws, recorder)?;
                apart(async move {
                    let gone = discard.discard(&from, &branch).await;
                    discard.answered(gone, &from).await
                })
                .await
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(scope: BranchScopeWord, table: Option<&str>, expires_at: Option<&str>) -> BranchCreate {
        BranchCreate {
            name: "dev".to_owned(),
            scope,
            table: table.map(str::to_owned),
            expires_at: expires_at.map(str::to_owned),
        }
    }

    #[test]
    fn a_create_names_a_table_exactly_for_the_scope_table() {
        use BranchScopeWord::{Table, Workspace};
        assert!(Create::read(body(Workspace, None, None)).is_ok());
        assert!(Create::read(body(Table, Some("c.s.t"), Some("2026-12-20T00:00:00Z"))).is_ok());
        for refused in [
            body(Workspace, Some("c.s.t"), None),
            body(Table, None, None),
            body(Workspace, None, Some("tomorrow")),
        ] {
            let code = Create::read(refused).err().map(|e| e.code());
            assert_eq!(code, Some(ErrorCode::InvalidRequest));
        }
    }

    #[test]
    fn a_path_names_a_branch_by_its_id_or_its_name() {
        let id = BranchId::from_uuid(Uuid::from_u128(7));
        assert_eq!(
            key_of(&id.to_string()).ok(),
            Some(BranchKey::Id(id.as_uuid()))
        );
        // A name reserved since is still a name; a UUID with a letter first is a name too, never an id.
        for name in ["dev", "admin", "a0000000-0000-0000-0000-000000000007"] {
            assert!(matches!(key_of(name), Ok(BranchKey::Name(_))), "{name}");
        }
        for none in ["", "1dev", "a b"] {
            assert!(key_of(none).is_err(), "{none}");
        }
    }

    #[test]
    fn a_token_of_another_list_is_refused() {
        let id = Uuid::from_u128(7);
        assert_eq!(after_of(&[id.to_string().into()]).ok(), Some(id));
        for key in [
            vec![],
            vec!["x".into()],
            vec!["a".into(), id.to_string().into()],
        ] {
            assert!(after_of(&key).is_err());
        }
    }
}
