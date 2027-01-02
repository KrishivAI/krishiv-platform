// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's grants: `GET` ([`grants::ORG_GRANTS`]), `POST` ([`grants::ORG_GRANT_ADD`]) and `DELETE`
//! ([`grants::ORG_GRANT_REMOVE`]) of `/api/v1/org/grants`, and [`org_grant_write`], the one writer of
//! `org_grants` (section 6 "One writer").
//!
//! **Who.** An organization admin, for all three: the route table asks `manage` on the organization.
//!
//! **What an org grant is**: `MANAGE` on a team (`team/<team id>`), or `MANAGE` or `USE` on a service principal
//! (`service_principal/<sp id>`), `kind` the empty string. `MANAGE` on a team lets its holder add and remove the
//! team's members, on a service principal make and revoke its tokens; the access check of those routes reads
//! `org_grants` ([`crate::decide`]). `USE` on a service principal lets its holder have work run as it
//! ([`crate::run_as`]) and nothing else; `MANAGE` covers it. Any other verb, `USE` on a team, and a `kind`, is
//! `400`. The object is a team or a service principal of the organization (not an agent: its tokens are the
//! agents module's) *(mine)*; `404` when it is none. The grantee is a person, team or service principal of the
//! organization (`400` on `grantee` otherwise). **An agent is never granted either verb** (rule 8's grant-time
//! half): `400` [`AGENT_GRANT_NOT_ALLOWED`] with a denied record of the route's action, in a transaction of its
//! own.
//!
//! **A write**, in one organization transaction: an add that exists and a remove that does not are no change
//! (the row is unique, so two adders of one row write it once); one row per verb, and one organization record per
//! changed row (`org_grant.create` / `org_grant.delete`: the caller, the object, the verb, the row and the
//! grantee). No version table and no event: nothing the decision caches reads `org_grants`; the routes that read it
//! decide `MANAGE`, never served from rule 8's cache, and the run-as check reads `USE` each time it is asked. `POST` answers the object's grants after the change (`200`),
//! `DELETE` `204`.
//!
//! A write that was allowed and then fails leaves one `failed` record ([`Attempt`]).
//!
//! **The answer** ([`ObjectGrants`]): no owner, no warnings, each row `direct`, by `(granted_at, id)`;
//! `?grantee=` keeps the rows of that principal and of the teams it is in.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Extension;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, RouteEntry,
};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, RecordTable, write_record,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, ServicePrincipalId, TeamId};
use serde::Deserialize;
use uuid::Uuid;

use crate::decide::failure;
use crate::grant_read::{principal_refs, teams_of};
use crate::grant_routes::{
    AGENT_GRANT_NOT_ALLOWED, denial_minute, grantee_in, grantee_of, principal_party, problem,
    signed_in, write_denied,
};
use crate::grants::{self, Grant, GrantSource, ObjectGrants, OrgGrantChange};

/// A verb of an org grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OrgVerb {
    /// Manage the object: a team's members, a service principal's tokens.
    Manage,
    /// Have work run as the service principal.
    Use,
}

impl OrgVerb {
    /// The word of `org_grants.verb` and of the API.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            OrgVerb::Manage => "MANAGE",
            OrgVerb::Use => "USE",
        }
    }

    /// The verb of `word`, when an object of `kind` takes it.
    fn of(word: &str, kind: OrgKind) -> Option<Self> {
        match (word, kind) {
            ("MANAGE", _) => Some(OrgVerb::Manage),
            ("USE", OrgKind::ServicePrincipal) => Some(OrgVerb::Use),
            _ => None,
        }
    }
}

/// The kind of an organization object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OrgKind {
    /// A team.
    Team,
    /// A service principal (not an agent).
    ServicePrincipal,
}

impl OrgKind {
    /// The word of `<kind>/<id>` and of `org_grants.object_type`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            OrgKind::Team => "team",
            OrgKind::ServicePrincipal => "service_principal",
        }
    }

    /// `principals.kind` of an object of this kind.
    const fn principal_kind(self) -> &'static str {
        match self {
            OrgKind::Team => "team",
            OrgKind::ServicePrincipal => "service",
        }
    }
}

/// An organization object: its kind and principal id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrgObject {
    /// Its kind.
    pub kind: OrgKind,
    /// Its principal id (`org_grants.object_id`, as text).
    pub id: Uuid,
}

impl OrgObject {
    /// Its wire id (`team_…`, `sp_…`).
    #[must_use]
    pub fn wire(self) -> String {
        match self.kind {
            OrgKind::Team => TeamId::from_uuid(self.id).to_string(),
            OrgKind::ServicePrincipal => ServicePrincipalId::from_uuid(self.id).to_string(),
        }
    }
}

/// `team/<team id>` or `service_principal/<sp id>`; `400` on `object` otherwise.
fn org_object_of(object: &str) -> Result<OrgObject, ApiError> {
    let parsed = object.split_once('/').and_then(|(kind, id)| match kind {
        "team" => id.parse::<TeamId>().ok().map(|t| OrgObject {
            kind: OrgKind::Team,
            id: t.as_uuid(),
        }),
        "service_principal" => id.parse::<ServicePrincipalId>().ok().map(|s| OrgObject {
            kind: OrgKind::ServicePrincipal,
            id: s.as_uuid(),
        }),
        _ => None,
    });
    parsed.ok_or_else(|| {
        ApiError::invalid_fields(
            "The object is not a team or a service principal.",
            vec![problem(
                "object",
                "not team/<team id> or service_principal/<sp id>",
            )],
        )
    })
}

/// The body's verbs, each once: ones an object of `kind` takes, at least one, no `kind` and no `expires_at`.
fn verbs_of(body: &OrgGrantChange, kind: OrgKind) -> Result<BTreeSet<OrgVerb>, ApiError> {
    let bad = |field: &str, what: &str| {
        ApiError::invalid_fields(
            "The verbs are not ones this object takes.",
            vec![problem(field, what)],
        )
    };
    if body.kind.is_some() {
        return Err(bad("kind", "only with CREATE"));
    }
    if body.expires_at.is_some() {
        return Err(ApiError::invalid_fields(
            "A grant on the organization has no end.",
            vec![problem("expires_at", "only on an object of a workspace")],
        ));
    }
    if body.verbs.is_empty() {
        return Err(bad("verbs", "at least one verb"));
    }
    body.verbs
        .iter()
        .enumerate()
        .map(|(i, word)| {
            OrgVerb::of(word, kind).ok_or_else(|| {
                bad(
                    &format!("verbs[{i}]"),
                    "not a verb this object's kind takes",
                )
            })
        })
        .collect()
}

/// One call of [`org_grant_write`].
#[derive(Debug, Clone, Copy)]
pub struct OrgGrantWrite<'a> {
    /// The object.
    pub object: OrgObject,
    /// The grantee.
    pub grantee: Uuid,
    /// The verb. The caller has checked that the object's kind takes it.
    pub verb: OrgVerb,
    /// Add (`true`) or remove the grantee's `verb`.
    pub add: bool,
    /// Who grants (`org_grants.granted_by`).
    pub granted_by: Uuid,
    /// The record a changed row copies (principal, client, support id); its id, table, action, outcome, object,
    /// privilege and details are set here.
    pub record: AuditRecord<'a>,
}

/// Why [`org_grant_write`] refused.
#[derive(Debug, thiserror::Error)]
pub enum OrgWriteError {
    /// An add would give an agent a right on a team or a service principal (rule 8).
    #[error("an agent is never granted MANAGE or USE")]
    Agent,
    /// The grantee is no principal of the organization.
    #[error("no principal {0}")]
    NoGrantee(Uuid),
    /// The store's.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for OrgWriteError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}

/// The one writer of `org_grants`, in the caller's organization transaction; the caller has decided the call
/// (an organization admin) and that `object` exists. Answers whether a row changed.
///
/// # Errors
/// [`OrgWriteError::Agent`] for an add to an agent and [`OrgWriteError::NoGrantee`] for a grantee that is no
/// principal, both before anything is written; the store's.
pub async fn org_grant_write(
    tx: &mut TenantTx,
    call: &OrgGrantWrite<'_>,
) -> Result<bool, OrgWriteError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(call.grantee)
        .fetch_optional(&mut **tx)
        .await?;
    match kind.as_deref() {
        None => return Err(OrgWriteError::NoGrantee(call.grantee)),
        Some("agent") if call.add => return Err(OrgWriteError::Agent),
        Some(_) => {}
    }
    let object_id = call.object.id.to_string();
    let row: Option<Uuid> = if call.add {
        sqlx::query_scalar(
            "INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, '', $5, $6) \
             ON CONFLICT (org_id, object_type, object_id, verb, kind, grantee_id) DO NOTHING RETURNING id",
        )
        .bind(Uuid::new_v4())
        .bind(call.object.kind.word())
        .bind(&object_id)
        .bind(call.verb.word())
        .bind(call.grantee)
        .bind(call.granted_by)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar(
            "DELETE FROM org_grants WHERE object_type = $1 AND object_id = $2 AND verb = $3 \
             AND kind = '' AND grantee_id = $4 RETURNING id",
        )
        .bind(call.object.kind.word())
        .bind(&object_id)
        .bind(call.verb.word())
        .bind(call.grantee)
        .fetch_optional(&mut **tx)
        .await?
    };
    let Some(row) = row else {
        return Ok(false);
    };
    let (row, grantee, wire) = (
        row.to_string(),
        call.grantee.to_string(),
        call.object.wire(),
    );
    let details = [("grant_id", row.as_str()), ("grantee_id", grantee.as_str())];
    let mut record = call.record;
    record.id = Uuid::new_v4();
    record.table = RecordTable::Organization;
    record.action = if call.add {
        "org_grant.create"
    } else {
        "org_grant.delete"
    };
    record.outcome = RecordOutcome::Allowed;
    record.object = Some(Object {
        kind: call.object.kind.word(),
        id: Some(&wire),
        name: None,
    });
    record.privilege = Some(call.verb.word());
    record.details = &details;
    write_record(tx, &record).await?;
    Ok(true)
}

/// The grants of `object`, by `(granted_at, id)`; only those of `grantees` when given.
async fn object_grants(
    tx: &mut TenantTx,
    object: OrgObject,
    grantees: Option<&BTreeSet<Uuid>>,
) -> Result<ObjectGrants, StoreError> {
    let only: Option<Vec<Uuid>> = grantees.map(|g| g.iter().copied().collect());
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT grantee_id, verb FROM org_grants WHERE object_type = $1 AND object_id = $2 \
         AND ($3::uuid[] IS NULL OR grantee_id = ANY($3)) ORDER BY granted_at, id",
    )
    .bind(object.kind.word())
    .bind(object.id.to_string())
    .bind(only.as_deref())
    .fetch_all(&mut **tx)
    .await?;
    let ids: BTreeSet<Uuid> = rows.iter().map(|(id, _)| *id).collect();
    let refs = principal_refs(tx, &ids).await?;
    let items =
        rows.into_iter()
            .map(|(id, verb)| {
                let grantee = refs.get(&id).cloned().ok_or_else(|| {
                    StoreError::Schema("an org grant names no principal".to_owned())
                })?;
                Ok(Grant {
                    grantee,
                    verb,
                    kind: String::new(),
                    source: GrantSource::Direct,
                    expires_at: None,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(ObjectGrants {
        owner: None,
        items,
        warnings: Vec::new(),
    })
}

/// `?object=&grantee=` of `GET /api/v1/org/grants`.
#[derive(Debug, Deserialize)]
struct OrgGrantsQuery {
    object: String,
    #[serde(default)]
    grantee: Option<String>,
}

/// The routes' state.
#[derive(Debug, Clone)]
pub struct OrgGrantRoutes {
    store: Store,
    clock: Arc<dyn Clock>,
}

impl OrgGrantRoutes {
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

    async fn begin(&self, org: Uuid) -> Result<TenantTx, ApiError> {
        self.store.organization(org).await.map_err(|e| failure(&e))
    }

    /// `404` unless `object` is a principal of its kind in the organization.
    async fn exists(tx: &mut TenantTx, object: OrgObject) -> Result<(), ApiError> {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM principals WHERE id = $1 AND kind = $2)",
        )
        .bind(object.id)
        .bind(object.kind.principal_kind())
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| failure(&StoreError::from(e)))?;
        if found {
            Ok(())
        } else {
            Err(ApiError::not_found())
        }
    }

    async fn list(&self, caller: Caller, query: OrgGrantsQuery) -> Result<Response, ApiError> {
        let object = org_object_of(&query.object)?;
        let grantee = query
            .grantee
            .as_deref()
            .map(|g| grantee_of(g, "grantee"))
            .transpose()?;
        let mut tx = self.begin(caller.org_id).await?;
        Self::exists(&mut tx, object).await?;
        let grantees = match grantee {
            None => None,
            Some(g) => {
                let mut set: BTreeSet<Uuid> = teams_of(&mut tx, g)
                    .await
                    .map_err(|e| failure(&e))?
                    .into_iter()
                    .collect();
                set.insert(g);
                Some(set)
            }
        };
        let answer = object_grants(&mut tx, object, grantees.as_ref())
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    async fn change(
        &self,
        caller: Caller,
        recorder: &Recorder,
        body: OrgGrantChange,
        entry: &'static RouteEntry,
    ) -> Result<Response, ApiError> {
        let object = org_object_of(&body.object)?;
        let verbs = verbs_of(&body, object.kind)?;
        let grantee = grantee_of(&body.grantee, "grantee")?;
        let mut tx = self.begin(caller.org_id).await?;
        Self::exists(&mut tx, object).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let add = std::ptr::eq(entry, &grants::ORG_GRANT_ADD);
        let made = Self::write_change(
            attempt.tx(),
            caller,
            recorder,
            object,
            &body.grantee,
            &verbs,
            add,
        )
        .await;
        if let Err(error) = &made
            && error.class() == Some(AGENT_GRANT_NOT_ALLOWED)
        {
            drop(attempt);
            self.refused(caller, recorder, object, verbs.first().copied())
                .await?;
            return made;
        }
        let words: Vec<&str> = verbs.iter().map(|v| v.word()).collect();
        let on = Changed {
            table: RecordTable::Organization,
            object: Object {
                kind: object.kind.word(),
                id: Some(&object.wire()),
                name: None,
            },
            changes: &[],
            details: &[
                ("grantee_id", &grantee.to_string()),
                ("verbs", &words.join(",")),
            ],
            compute_id: None,
        };
        attempt
            .end(recorder, entry, &on, made.map_err(HttpError))
            .await
            .map_err(|e| e.0)
    }

    /// Adds or removes `verbs` on `object` for the principal `grantee` (a wire id) in `tx`, each with its record, and
    /// gives the route's answer. The caller commits.
    async fn write_change(
        tx: &mut TenantTx,
        caller: Caller,
        recorder: &Recorder,
        object: OrgObject,
        grantee: &str,
        verbs: &BTreeSet<OrgVerb>,
        add: bool,
    ) -> Result<Response, ApiError> {
        let grantee = grantee_in(tx, grantee, "grantee").await?;
        let principal = principal_party(tx, caller.principal_id).await?;
        let mut record = AuditRecord::new(
            Uuid::nil(),
            RecordTable::Organization,
            "",
            RecordOutcome::Allowed,
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        recorder.fill(&mut record);
        for &verb in verbs {
            org_grant_write(
                tx,
                &OrgGrantWrite {
                    object,
                    grantee,
                    verb,
                    add,
                    granted_by: caller.principal_id,
                    record,
                },
            )
            .await
            .map_err(|error| match error {
                OrgWriteError::Agent => ApiError::new(
                    ErrorCode::InvalidRequest,
                    "An agent is never granted MANAGE or USE on a team or a service principal.",
                )
                .with_class(AGENT_GRANT_NOT_ALLOWED, None),
                OrgWriteError::NoGrantee(_) => ApiError::invalid_fields(
                    "The grantee is not a principal of the organization.",
                    vec![problem("grantee", "no such principal")],
                ),
                OrgWriteError::Store(e) => failure(&e),
            })?;
        }
        if !add {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        let answer = object_grants(tx, object, None)
            .await
            .map_err(|e| failure(&e))?;
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    /// The denied `org_grant.create` record of an add to an agent, in a transaction of its own; `verb` is the first
    /// one asked for, since the call stops there.
    async fn refused(
        &self,
        caller: Caller,
        recorder: &Recorder,
        object: OrgObject,
        verb: Option<OrgVerb>,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin(caller.org_id).await?;
        let principal = principal_party(&mut tx, caller.principal_id).await?;
        let wire = object.wire();
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            "org_grant.create",
            RecordOutcome::Denied {
                chain: None,
                reason_class: Some(AGENT_GRANT_NOT_ALLOWED),
            },
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        record.object = Some(Object {
            kind: object.kind.word(),
            id: Some(&wire),
            name: None,
        });
        record.privilege = verb.map(OrgVerb::word);
        recorder.fill(&mut record);
        write_denied(&mut tx, &record, denial_minute(self.clock.as_ref())).await?;
        tx.commit().await.map_err(|e| failure(&e))
    }
}

/// Mounts [`grants::ORG_GRANTS`], [`grants::ORG_GRANT_ADD`] and [`grants::ORG_GRANT_REMOVE`] on `router`,
/// answered from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_org_grants<S>(
    router: ApiRouter<S>,
    routes: &OrgGrantRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, add, remove) = (routes.clone(), routes.clone(), routes.clone());
    router
        .mount(
            &grants::ORG_GRANTS,
            move |caller: Option<Extension<Caller>>,
                  ApiQuery(query): ApiQuery<OrgGrantsQuery>| async move {
                let caller = signed_in(caller)?;
                list.list(caller, query).await.map_err(HttpError)
            },
        )?
        .mount(
            &grants::ORG_GRANT_ADD,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  ApiJson(body): ApiJson<OrgGrantChange>| async move {
                let caller = signed_in(caller)?;
                add.change(caller, &recorder, body, &grants::ORG_GRANT_ADD)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &grants::ORG_GRANT_REMOVE,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  ApiJson(body): ApiJson<OrgGrantChange>| async move {
                let caller = signed_in(caller)?;
                remove
                    .change(caller, &recorder, body, &grants::ORG_GRANT_REMOVE)
                    .await
                    .map_err(HttpError)
            },
        )
}
