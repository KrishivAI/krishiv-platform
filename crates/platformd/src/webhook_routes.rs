// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhook routes under `/api/v1/w/{ws}/webhooks` (`api.md` section 8a): list, create, read, change (which
//! pauses and resumes), delete, and the delivery list. Each asks for `manage` on the workspace.
//!
//! **The signing secret** is made by a [`MintSecrets`] and shown once, in the answer of the create; the row keeps it
//! sealed. An install without a root key has [`NoSecrets`], and a create answers `503`. A create stores no
//! idempotency answer (it would keep the secret), and a repeat of it is a `409` for the name.
//!
//! **The address** is checked as the sender's client checks it: `https`, no user or password, and no address the
//! egress policy refuses. `http` is taken only for a host the install's policy names.

mod rows;

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::workspace_of;
use krishiv_platform_api::page as page_token;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, store_error,
};
use krishiv_platform_catalog::api::browse::secrets::VaultError;
use krishiv_platform_outbound::{Egress, Http, OutboundError, Resolve, Rules};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx, onboarding, outbox};
use krishiv_platform_types::names::resource_name_key;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId, PlatformId, Secret,
    ServicePrincipalId, WebhookId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use self::rows::Row;

/// The most event types of one endpoint.
pub const MAX_EVENT_TYPES: usize = 100;
/// The longest event type.
pub const MAX_EVENT_TYPE: usize = 100;
/// The longest address.
pub const MAX_URL: usize = 2048;
/// The longest a host name is looked up for.
const LOOKUP_LIMIT: Duration = Duration::from_secs(5);

/// A new signing secret: the sealed bytes the sender will open, and the value to show once.
#[derive(Debug)]
pub struct Minted {
    /// The sealed secret.
    pub sealed: Vec<u8>,
    /// The version of the organization's key it is sealed under.
    pub org_key_version: i32,
    /// The generation it is bound to.
    pub generation: i64,
    /// The secret itself.
    pub shown: Secret,
}

/// What [`MintSecrets::mint`] answers.
pub type MintFuture<'a> = Pin<Box<dyn Future<Output = Result<Minted, VaultError>> + Send + 'a>>;

/// Makes and seals an endpoint's signing secret.
pub trait MintSecrets: Send + Sync + fmt::Debug {
    /// The first secret of the new endpoint `id` of a workspace. Called with no transaction open.
    fn mint(&self, org_id: Uuid, workspace_id: Uuid, id: Uuid) -> MintFuture<'_>;
}

/// The secrets of an install without a root key: none can be made.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSecrets;

impl MintSecrets for NoSecrets {
    fn mint(&self, _: Uuid, _: Uuid, _: Uuid) -> MintFuture<'_> {
        Box::pin(async { Err(VaultError::NotSet) })
    }
}

/// Where a webhook may go under the install's egress policy: an `https` address, or an `http` one of a host the
/// admin named. The routes ask it when an address is saved and the sender at each delivery.
#[must_use]
pub fn rules(egress: &Egress) -> Rules {
    Rules {
        egress: egress.clone(),
        http: Http::NamedHosts,
    }
}

/// What the webhook routes share.
#[derive(Debug, Clone)]
pub struct Webhooks {
    store: Store,
    rules: Rules,
    resolver: Arc<dyn Resolve>,
    secrets: Arc<dyn MintSecrets>,
}

/// An endpoint as the API answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Webhook {
    /// `whk_...`.
    pub id: String,
    /// Its name, unique in the workspace.
    pub name: String,
    /// The address events are sent to.
    pub url: String,
    /// The event types it gets.
    pub events: Vec<String>,
    /// `active`, `paused` or `failing`.
    pub state: String,
    /// Why the server stopped it: `owner_gone` or `retries_exhausted`.
    pub state_reason: Option<String>,
    /// The principal whose view decides what is sent: `usr_...` or `sp_...`.
    pub owner: String,
    /// The version, also the `ETag`.
    pub version: i64,
    /// When it was made.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
}

/// The answer of a create: the endpoint and its signing secret, which no later answer carries.
#[derive(Serialize, utoipa::ToSchema)]
pub struct CreatedWebhook {
    /// The endpoint.
    #[serde(flatten)]
    pub webhook: Webhook,
    /// The key of the `Krishiv-Signature` header.
    pub signing_secret: String,
}

impl fmt::Debug for CreatedWebhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedWebhook")
            .field("webhook", &self.webhook)
            .finish_non_exhaustive()
    }
}

/// The body of a create.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewWebhook {
    /// 1 to 63 letters, digits, `-` and `_`, beginning with a letter.
    pub name: String,
    /// An `https` address.
    pub url: String,
    /// The event types to send, as `compute.state`.
    pub events: Vec<String>,
}

/// The body of a change; a field left out is kept.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WebhookChange {
    /// A new name.
    pub name: Option<String>,
    /// A new address.
    pub url: Option<String>,
    /// The event types to send from now on.
    pub events: Option<Vec<String>>,
    /// `paused` stops sending; `active` resumes, from where it stopped.
    pub state: Option<String>,
    /// A new owner, a member of the workspace: `usr_...` or `sp_...`.
    pub owner: Option<String>,
}

/// One attempt to send an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct WebhookDelivery {
    /// The event's id, as the `Krishiv-Event-Id` header carries it.
    pub event_id: String,
    /// 1 for the first attempt.
    pub attempt: i32,
    /// The receiver's HTTP status; none when it gave no answer.
    pub status: Option<i32>,
    /// How long the attempt took.
    pub duration_ms: i64,
    /// When it was made.
    pub at: String,
}

const MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// `GET /api/v1/w/{ws}/webhooks`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/webhooks",
    MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_webhooks",
    summary: "The webhooks of the workspace, by name.",
    request: None,
    answers: &[Answer::json(200, "The webhooks.", page_of::<Webhook>)],
});

/// `POST /api/v1/w/{ws}/webhooks`.
pub static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/webhooks",
    MANAGE,
    Audit::Action("webhook.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_webhook",
    summary: "Adds a webhook. The signing secret is in this answer only. `503` while the install has no root \
              key.",
    request: Some(schema::<NewWebhook>),
    answers: &[Answer::json(
        201,
        "The webhook and its signing secret.",
        schema::<CreatedWebhook>,
    )],
});

/// `GET /api/v1/w/{ws}/webhooks/{webhook}`.
pub static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/webhooks/{webhook}",
    MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_webhook",
    summary: "One webhook.",
    request: None,
    answers: &[Answer::json(200, "The webhook.", schema::<Webhook>)],
});

/// `PATCH /api/v1/w/{ws}/webhooks/{webhook}`.
pub static UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/webhooks/{webhook}",
    MANAGE,
    Audit::Action("webhook.update"),
)
.phase(2)
.doc(Doc {
    operation_id: "update_webhook",
    summary: "Changes a webhook: its name, address, events or owner, or pauses and resumes it with `state`.",
    request: Some(schema::<WebhookChange>),
    answers: &[Answer::json(200, "The webhook.", schema::<Webhook>)],
});

/// `DELETE /api/v1/w/{ws}/webhooks/{webhook}`.
pub static DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/webhooks/{webhook}",
    MANAGE,
    Audit::Action("webhook.delete"),
)
.phase(2)
.doc(Doc {
    operation_id: "delete_webhook",
    summary: "Removes a webhook and its delivery records.",
    request: None,
    answers: &[Answer::empty(204, "The webhook is removed.")],
});

/// `GET /api/v1/w/{ws}/webhooks/{webhook}/deliveries`.
pub static DELIVERIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/webhooks/{webhook}/deliveries",
    MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["at", "attempt", "id"])
.doc(Doc {
    operation_id: "list_webhook_deliveries",
    summary: "The attempts to send events to a webhook, newest first; they are kept 7 days.",
    request: None,
    answers: &[Answer::json(
        200,
        "The attempts.",
        page_of::<WebhookDelivery>,
    )],
});

/// The entries of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&LIST, &CREATE, &GET, &UPDATE, &DELETE, &DELIVERIES]
}

/// Mounts the routes.
///
/// # Errors
/// As [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Webhooks: FromRef<S>,
{
    router
        .mount(&LIST, list)?
        .mount(&CREATE, create)?
        .mount(&GET, get)?
        .mount(&UPDATE, update)?
        .mount(&DELETE, delete)?
        .mount(&DELIVERIES, deliveries)
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// A page's size, its list's filters and the sort key it starts after.
fn paging(
    query: &ListQuery,
    raw: Option<&str>,
) -> Result<(usize, String, Option<Vec<Value>>), ApiError> {
    let size = PageSize::new(query.page_size)?.get() as usize;
    let filters = page_token::filters_of(raw);
    let after = query
        .page_token
        .as_ref()
        .map(|token| page_token::decode(token, &filters, Timestamp::now()))
        .transpose()?;
    Ok((size, filters, after))
}

fn bad_token() -> ApiError {
    bad_field("page_token", "is not one this server wrote for this list")
}

/// One row more than the page was read: cuts it, and makes the next token from the last row kept.
fn page<T>(
    mut items: Vec<T>,
    size: usize,
    filters: &str,
    key: impl Fn(&T) -> Vec<Value>,
) -> (Vec<T>, Option<PageToken>) {
    let more = items.len() > size;
    items.truncate(size);
    let next = items
        .last()
        .filter(|_| more)
        .map(|last| page_token::encode(key(last), filters, Timestamp::now()));
    (items, next)
}

fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

fn caller_of(caught: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caught.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

/// The workspace and the endpoint of a path; `404` for a malformed one.
fn one_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(Uuid, Uuid), HttpError> {
    let Path((ws, webhook)) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let id = webhook
        .parse::<WebhookId>()
        .map_err(|_| HttpError(ApiError::not_found()))?;
    Ok((workspace_of(&ws).map_err(HttpError)?, id.as_uuid()))
}

fn workspace_path(path: Result<Path<String>, PathRejection>) -> Result<Uuid, HttpError> {
    let Path(ws) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    workspace_of(&ws).map_err(HttpError)
}

fn failure(error: StoreError) -> HttpError {
    HttpError(store_error(error))
}

/// Whether a principal of `kind` is written `sp_...`: a service principal or an agent.
fn is_machine(kind: &str) -> bool {
    matches!(kind, "service" | "agent")
}

fn owner_text(kind: &str, id: Uuid) -> String {
    if is_machine(kind) {
        ServicePrincipalId::from_uuid(id).to_string()
    } else {
        PersonId::from_uuid(id).to_string()
    }
}

/// The principal that `text` names as an owner, and whether its prefix is `sp_`.
fn owner_of(text: &str) -> Option<(Uuid, bool)> {
    text.parse::<PersonId>()
        .map(|id| (id.as_uuid(), false))
        .or_else(|_| {
            text.parse::<ServicePrincipalId>()
                .map(|id| (id.as_uuid(), true))
        })
        .ok()
}

fn time(micros: i64) -> String {
    Timestamp::from_microsecond(micros)
        .map(|t| t.to_string())
        .unwrap_or_default()
}

fn webhook(row: Row) -> Webhook {
    Webhook {
        id: WebhookId::from_uuid(row.id).to_string(),
        owner: owner_text(&row.owner_kind, row.owner_id),
        name: row.name,
        url: row.url,
        events: row.event_types,
        state: row.state,
        state_reason: row.state_reason,
        version: row.version,
        created_at: time(row.created_us),
        updated_at: time(row.updated_us),
    }
}

fn etag(row: &Row) -> ETag {
    ETag(row.version.unsigned_abs())
}

/// The key of a name, or why it is refused.
fn name_of(name: &str) -> Result<String, ApiError> {
    resource_name_key(name).map_err(|why| why.into_api_error("webhook", "name", name))
}

/// The event types, sorted and each once. An event type is lower case words joined by dots.
fn events_of(events: &[String]) -> Result<Vec<String>, ApiError> {
    let word = |w: &str| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    let good = |e: &String| e.len() <= MAX_EVENT_TYPE && e.contains('.') && e.split('.').all(word);
    let kept: BTreeSet<&String> = events.iter().collect();
    if kept.is_empty() || kept.len() > MAX_EVENT_TYPES || !kept.iter().all(|e| good(e)) {
        return Err(bad_field(
            "events",
            "takes 1 to 100 event types, each as `compute.state`",
        ));
    }
    if kept.iter().any(|e| *e == onboarding::CHANGED) {
        return Err(bad_field(
            "events",
            "cannot take `onboarding.changed`: it carries one person's own setup steps",
        ));
    }
    Ok(kept.into_iter().cloned().collect())
}

fn taken(name: &str) -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        format!("A webhook named `{name}` exists."),
    )
    .with_hint("Choose another name.")
}

impl Webhooks {
    /// Over `store`: an address is checked against `rules` with `resolver`, and `secrets` makes the signing
    /// secrets.
    #[must_use]
    pub fn new(
        store: Store,
        rules: Rules,
        resolver: Arc<dyn Resolve>,
        secrets: Arc<dyn MintSecrets>,
    ) -> Self {
        Self {
            store,
            rules,
            resolver,
            secrets,
        }
    }

    /// The address to store, in the parser's one spelling; refuses one the sender's client would not request.
    /// It looks the host up, so it is called outside a transaction. The sender checks again at each send.
    async fn check_url(&self, url: &str) -> Result<String, ApiError> {
        let not_an_address = || {
            bad_field(
                "url",
                "is not an `https` address without a user or password",
            )
        };
        // The parser would mend these: what it mends is not what the caller wrote.
        let written = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .ok_or_else(not_an_address)?;
        let authority = written.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains('@')
            || authority.contains('\\')
            || url.trim() != url
            || url.chars().any(char::is_control)
        {
            return Err(not_an_address());
        }
        let lookup = self.rules.check(url, self.resolver.as_ref());
        let checked = tokio::time::timeout(LOOKUP_LIMIT, lookup)
            .await
            .map_err(|_| bad_field("url", "has a host name that did not resolve in time"))?
            .map_err(|e| match e {
                OutboundError::Unresolved { .. } => {
                    bad_field("url", "has a host name that does not resolve")
                }
                OutboundError::Refused { .. } => {
                    bad_field("url", "names an address that webhooks may not reach")
                }
                OutboundError::BadUrl(_) if url.starts_with("http://") => {
                    bad_field("url", "is not an `https` address")
                }
                _ => not_an_address(),
            })?;
        let url = String::from(checked.url);
        if url.len() > MAX_URL {
            return Err(bad_field("url", "has at most 2048 characters"));
        }
        Ok(url)
    }

    async fn workspace(&self, caller: &Caller, ws: Uuid) -> Result<TenantTx, HttpError> {
        self.store
            .workspace(caller.org_id, ws)
            .await
            .map_err(failure)
    }
}

/// `GET /api/v1/w/{ws}/webhooks`.
async fn list(
    State(api): State<Webhooks>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Webhook>>, HttpError> {
    let caller = caller_of(caught)?;
    let ws = workspace_path(path)?;
    let (size, filters, after) = paging(&query, raw.as_deref()).map_err(HttpError)?;
    let after = after
        .map(|key| match key.first().and_then(Value::as_str) {
            Some(name) => Ok(name.to_owned()),
            None => Err(HttpError(bad_token())),
        })
        .transpose()?;
    let mut tx = api.workspace(&caller, ws).await?;
    let rows = rows::list(&mut tx, after.as_deref(), size as i64 + 1)
        .await
        .map_err(failure)?;
    tx.rollback().await.map_err(failure)?;
    let (rows, next_page_token) = page(rows, size, &filters, |row| {
        vec![Value::from(row.name_key.as_str())]
    });
    Ok(ApiJson(Page {
        items: rows.into_iter().map(webhook).collect(),
        next_page_token,
    }))
}

/// `GET /api/v1/w/{ws}/webhooks/{webhook}`.
async fn get(
    State(api): State<Webhooks>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let (ws, id) = one_path(path)?;
    let mut tx = api.workspace(&caller, ws).await?;
    let row = rows::get(&mut tx, id)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    tx.rollback().await.map_err(failure)?;
    Ok((etag(&row), ApiJson(webhook(row))).into_response())
}

/// What the record of a change says of the endpoint.
fn changed<'a>(id: &'a str, name: Option<&'a str>, changes: &'a [Change<'a>]) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "webhook",
            id: Some(id),
            name,
        },
        changes,
        details: &[],
        compute_id: None,
    }
}

fn change<'a>(field: &'a str, before: Option<&'a str>, after: Option<&'a str>) -> Change<'a> {
    Change {
        field,
        before,
        after,
        secret: field == "url",
    }
}

/// `POST /api/v1/w/{ws}/webhooks`.
async fn create(
    State(api): State<Webhooks>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
    ApiJson(body): ApiJson<NewWebhook>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let ws = workspace_path(path)?;
    let id = Uuid::now_v7();
    let wire = WebhookId::from_uuid(id).to_string();
    // A refused name or event list stays out of the record: it may be long, or hold what the database refuses.
    let name = name_of(&body.name).is_ok().then_some(body.name.as_str());
    let events = events_of(&body.events).ok().map(|events| events.join(","));
    let changes = [
        change("name", None, name),
        change("url", None, Some(&body.url)),
        change("events", None, events.as_deref()),
    ];
    let on = changed(&wire, name, &changes);
    let ready = ready(&api, &caller, ws, id, &body).await;
    let mut attempt = Attempt::begin(api.workspace(&caller, ws).await?).await?;
    let made = match ready {
        Ok(ready) => add(attempt.tx(), &caller, ws, id, &body.name, ready).await,
        Err(refused) => Err(HttpError(refused)),
    };
    let made = match made {
        Ok(created) => recorder
            .record(attempt.tx(), &CREATE, &on)
            .await
            .map(|()| created),
        Err(error) => Err(error),
    };
    let (row, secret) = attempt.end(&recorder, &CREATE, &on, made).await?;
    let location = format!("/api/v1/w/{}/webhooks/{wire}", WorkspaceId::from_uuid(ws));
    let tag = etag(&row);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        tag,
        ApiJson(CreatedWebhook {
            webhook: webhook(row),
            signing_secret: secret.expose().to_owned(),
        }),
    )
        .into_response())
}

/// What a create needs before its transaction.
struct Ready {
    name_key: String,
    events: Vec<String>,
    url: String,
    minted: Minted,
}

/// Checks the body, then mints the secret: a sealed value is made with no transaction open, and none for a body that
/// is refused.
async fn ready(
    api: &Webhooks,
    caller: &Caller,
    ws: Uuid,
    id: Uuid,
    body: &NewWebhook,
) -> Result<Ready, ApiError> {
    Ok(Ready {
        name_key: name_of(&body.name)?,
        events: events_of(&body.events)?,
        url: api.check_url(&body.url).await?,
        minted: api.secrets.mint(caller.org_id, ws, id).await?,
    })
}

/// The create's change: adds the row.
async fn add(
    tx: &mut TenantTx,
    caller: &Caller,
    ws: Uuid,
    id: Uuid,
    name: &str,
    ready: Ready,
) -> Result<(Row, Secret), HttpError> {
    // From now: an endpoint is not sent what happened before it existed.
    let position = outbox::start_position(tx).await.map_err(failure)?;
    let new = rows::New {
        org_id: caller.org_id,
        workspace_id: ws,
        id,
        name,
        name_key: &ready.name_key,
        url: &ready.url,
        event_types: &ready.events,
        signing_sealed: &ready.minted.sealed,
        signing_org_key_version: ready.minted.org_key_version,
        signing_generation: ready.minted.generation,
        position,
        owner_id: caller.principal_id,
    };
    if !rows::insert(tx, &new).await.map_err(failure)? {
        return Err(HttpError(taken(name)));
    }
    let row = rows::get(tx, id)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    Ok((row, ready.minted.shown))
}

/// `PATCH /api/v1/w/{ws}/webhooks/{webhook}`.
async fn update(
    State(api): State<Webhooks>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<WebhookChange>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let (ws, id) = one_path(path)?;
    // Looked up before the row is locked. It counts only when the address differs from the stored one.
    let url = match &body.url {
        Some(url) => Some(api.check_url(url).await),
        None => None,
    };
    let mut attempt = Attempt::begin(api.workspace(&caller, ws).await?).await?;
    let old = rows::lock(attempt.tx(), id)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let wire = WebhookId::from_uuid(id).to_string();
    let made = edit(attempt.tx(), ws, &old, &if_match, body, url).await;
    let new = made.as_ref().ok().cloned().flatten();
    let owners = new.as_ref().map(|new| {
        (
            owner_text(&old.owner_kind, old.owner_id),
            owner_text(&new.owner_kind, new.owner_id),
        )
    });
    let events = new
        .as_ref()
        .map(|new| (old.event_types.join(","), new.event_types.join(",")));
    let mut changes = Vec::new();
    if let (Some(new), Some(owners), Some(events)) = (&new, &owners, &events) {
        let fields = [
            ("name", &old.name, &new.name),
            ("url", &old.url, &new.url),
            ("events", &events.0, &events.1),
            ("state", &old.state, &new.state),
            ("owner", &owners.0, &owners.1),
        ];
        changes = fields
            .into_iter()
            .filter(|(_, before, after)| before != after)
            .map(|(field, before, after)| change(field, Some(before), Some(after)))
            .collect();
    }
    let on = changed(&wire, Some(&old.name), &changes);
    let made = match made {
        Ok(Some(new)) => recorder
            .record(attempt.tx(), &UPDATE, &on)
            .await
            .map(|()| new),
        // A change that changes nothing keeps the version and leaves no record.
        Ok(None) => Ok(old.clone()),
        Err(error) => Err(error),
    };
    let row = attempt.end(&recorder, &UPDATE, &on, made).await?;
    Ok((etag(&row), ApiJson(webhook(row))).into_response())
}

/// The change of `old`: the row as it is after, or `None` when nothing differs.
async fn edit(
    tx: &mut TenantTx,
    ws: Uuid,
    old: &Row,
    if_match: &IfMatch,
    body: WebhookChange,
    checked: Option<Result<String, ApiError>>,
) -> Result<Option<Row>, HttpError> {
    if_match.check(old.version.unsigned_abs())?;
    let mut new = old.clone();
    if let Some(name) = body.name {
        new.name_key = name_of(&name).map_err(HttpError)?;
        new.name = name;
    }
    if let Some(events) = body.events {
        new.event_types = events_of(&events).map_err(HttpError)?;
    }
    if let (Some(sent), Some(checked)) = (body.url, checked)
        && sent != old.url
    {
        new.url = checked.map_err(HttpError)?;
    }
    if let Some(state) = body.state {
        if state != "active" && state != "paused" {
            return Err(HttpError(bad_field("state", "takes `active` or `paused`")));
        }
        new.state = state;
    }
    if let Some(owner) = body.owner {
        let not_member = || {
            HttpError(
                bad_field("owner", "is not a member of the workspace")
                    .with_hint("Add them to the workspace first, or name a member."),
            )
        };
        let (id, machine) = owner_of(&owner).ok_or_else(not_member)?;
        // A new owner is an active member; the owner it has is kept, whatever became of it.
        let kind = if id == old.owner_id {
            old.owner_kind.clone()
        } else {
            rows::member_kind(tx, ws, id)
                .await
                .map_err(failure)?
                .ok_or_else(not_member)?
        };
        if is_machine(&kind) != machine {
            return Err(not_member());
        }
        new.owner_id = id;
        new.owner_kind = kind;
    }
    let restate = new.state != old.state;
    if !restate
        && new.name == old.name
        && new.url == old.url
        && new.event_types == old.event_types
        && new.owner_id == old.owner_id
    {
        return Ok(None);
    }
    if new.name_key != old.name_key
        && rows::name_taken(tx, &new.name_key, old.id)
            .await
            .map_err(failure)?
    {
        return Err(HttpError(taken(&new.name)));
    }
    rows::update(tx, &new, restate).await.map_err(failure)?;
    rows::get(tx, old.id).await.map_err(failure)
}

/// `DELETE /api/v1/w/{ws}/webhooks/{webhook}`.
async fn delete(
    State(api): State<Webhooks>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let caller = caller_of(caught)?;
    let (ws, id) = one_path(path)?;
    let mut attempt = Attempt::begin(api.workspace(&caller, ws).await?).await?;
    let old = rows::lock(attempt.tx(), id)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let wire = WebhookId::from_uuid(id).to_string();
    let on = changed(&wire, Some(&old.name), &[]);
    let made = async {
        if_match.check(old.version.unsigned_abs())?;
        rows::delete(attempt.tx(), id).await.map_err(failure)?;
        recorder.record(attempt.tx(), &DELETE, &on).await
    }
    .await;
    attempt.end(&recorder, &DELETE, &on, made).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/w/{ws}/webhooks/{webhook}/deliveries`.
async fn deliveries(
    State(api): State<Webhooks>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<WebhookDelivery>>, HttpError> {
    let caller = caller_of(caught)?;
    let (ws, id) = one_path(path)?;
    let (size, filters, after) = paging(&query, raw.as_deref()).map_err(HttpError)?;
    let after = after
        .map(|key| {
            let parsed = (|| {
                let at = Timestamp::from_microsecond(key.first()?.as_i64()?).ok()?;
                let event = Uuid::parse_str(key.get(1)?.as_str()?).ok()?;
                let attempt = i32::try_from(key.get(2)?.as_i64()?).ok()?;
                Some((at, event, attempt))
            })();
            parsed.ok_or_else(|| HttpError(bad_token()))
        })
        .transpose()?;
    let mut tx = api.workspace(&caller, ws).await?;
    rows::get(&mut tx, id)
        .await
        .map_err(failure)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let rows = rows::deliveries(&mut tx, id, after, size as i64 + 1)
        .await
        .map_err(failure)?;
    tx.rollback().await.map_err(failure)?;
    let (rows, next_page_token) = page(rows, size, &filters, |row| {
        vec![
            Value::from(row.at_us),
            Value::from(row.event_id.to_string()),
            Value::from(row.attempt),
        ]
    });
    Ok(ApiJson(Page {
        items: rows
            .into_iter()
            .map(|row| WebhookDelivery {
                event_id: row.event_id.to_string(),
                attempt: row.attempt,
                status: row.status,
                duration_ms: row.duration_ms,
                at: time(row.at_us),
            })
            .collect(),
        next_page_token,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_without_a_caller_is_told_to_sign_in() {
        let refused = caller_of(None).err().map(|HttpError(e)| e);
        assert_eq!(
            refused.as_ref().map(|e| (e.code(), e.message())),
            Some((ErrorCode::Unauthenticated, "Sign in to continue."))
        );
    }
}
