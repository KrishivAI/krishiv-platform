// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the organization's teams (`/org/teams`; ID1-5): `GET`/`POST /api/v1/org/teams` ([`org::TEAMS`], [`org::TEAM_CREATE`]),
//! `GET`/`PATCH`/`DELETE /api/v1/org/teams/{team}` ([`org::TEAM`], [`org::TEAM_UPDATE`], [`org::TEAM_DELETE`])
//! and its members, `GET`/`POST .../{team}/members` and `DELETE .../members/{principal}` ([`org::TEAM_MEMBERS`],
//! [`org::TEAM_MEMBER_ADD`], [`org::TEAM_MEMBER_REMOVE`]), over [`crate::team`]'s reads and changes.
//!
//! **Who.** The team routes ask for an organization admin; the member routes for an organization admin or a
//! holder of `MANAGE` on the team (the entries' holder, `org_grants`); the router's access check decides either
//! before a handler runs (and refuses an agent the member routes). A change by a token needs scope
//! `write`, as on the `/me/` routes.
//!
//! **A change** runs in one organization transaction with its audit record (`team.create`, `.update`, `.delete`
//! with object `team`; `team.member_add`, `.member_remove` with object `team` and details `principal`), so the
//! row and the record commit together. A rename to the same name writes nothing and no record. A change
//! that is allowed and then refused or fails leaves one record with the outcome `failed`
//! (`krishiv_platform_api::audited::Attempt`); an unknown team or member leaves none.
//!
//! **The answers.** A team with its `ETag` (the version; `If-Match` on `PATCH` and `DELETE`, `412` on another),
//! `201` with `Location` for a create and a member add (both honour `Idempotency-Key`, stored in the change's own
//! transaction), `204` for a delete and a member removal. A name another team has is `409` [`TEAM_NAME_TAKEN`];
//! adding a member twice `409` [`TEAM_MEMBER_EXISTS`]; a principal that is not a person or service principal of
//! the organization `400` on `principal`; an unknown or malformed `{team}`, and a `{principal}` that is no member,
//! `404`. A change of a team a directory manages, or of its members, is `409`
//! [`crate::directory::MANAGED_BY_DIRECTORY`]. A delete of a team bound to the organization admin role is `409` with
//! the class [`crate::service_principal_routes::PRINCIPAL_IN_USE`].

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, RawQuery, State};
use axum::http::header::IF_MATCH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, ETag, HttpError, IfMatch, MountError, RouteEntry,
};
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PlatformId as _, ServicePrincipalId, TeamId,
};
use serde_json::{Map, Value};

use crate::agent;
use crate::authn::Signed;
use crate::directory::{Hold, Kind, hold_unmanaged};
use crate::org::{self, Member, Named, NewMember, Team};
use crate::own::{
    Context, ListQuery, Paging, asked_name, may_change, next_token, open, paging, signed,
};
use crate::routes::{AuthApi, commit, internal, store_failure};
use crate::service_principal_routes::{PRINCIPAL_IN_USE, holdings_words};
use crate::team::{self, Refused};

/// The class of `409` when another team has the name's fold.
pub const TEAM_NAME_TAKEN: &str = "KRISHIV_TEAM_NAME_TAKEN";

/// The class of `409` when the principal is a member of the team already.
pub const TEAM_MEMBER_EXISTS: &str = "KRISHIV_TEAM_MEMBER_EXISTS";

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &org::TEAMS,
        &org::TEAM_CREATE,
        &org::TEAM,
        &org::TEAM_UPDATE,
        &org::TEAM_DELETE,
        &org::TEAM_MEMBERS,
        &org::TEAM_MEMBER_ADD,
        &org::TEAM_MEMBER_REMOVE,
    ]
}

/// Mounts [`entries`]; the router needs an access check that decides the organization admin role and `MANAGE`
/// on a team, and the authentication layer ([`crate::authn`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&org::TEAMS, list)?
        .mount(&org::TEAM_CREATE, create)?
        .mount(&org::TEAM, get)?
        .mount(&org::TEAM_UPDATE, update)?
        .mount(&org::TEAM_DELETE, delete)?
        .mount(&org::TEAM_MEMBERS, list_members)?
        .mount(&org::TEAM_MEMBER_ADD, add_member)?
        .mount(&org::TEAM_MEMBER_REMOVE, remove_member)
}

/// The team of the path; `404` for one that is not a team id.
fn team_id(path: Result<Path<String>, PathRejection>) -> Result<TeamId, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse::<TeamId>().ok())
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The team and the principal text of a `.../members/{principal}` path; `404` for a malformed team.
fn member_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(TeamId, String), HttpError> {
    path.ok()
        .and_then(|Path((team, principal))| Some((team.parse().ok()?, principal)))
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The `ETag` of `team`; a negative version is a broken row, answered `500` rather than hidden.
fn tag(team: &Team) -> Result<ETag, HttpError> {
    u64::try_from(team.version).map(ETag).map_err(|_| {
        internal(
            Cause::new("team ")
                .plain(&team.id.to_string())
                .words(" has version ")
                .plain(&team.version.to_string()),
        )
    })
}

/// A team with its `ETag`, under `status`.
fn answer(status: StatusCode, team: Team) -> Result<Response, HttpError> {
    let tag = tag(&team)?;
    Ok((status, tag, ApiJson(team)).into_response())
}

/// `1 job`, `2 jobs`.
fn counted(count: i64, one: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} {one}{end}")
}

/// A refusal as its answer.
pub(crate) fn refusal(refused: Refused) -> HttpError {
    HttpError(match refused {
        Refused::NotFound | Refused::NotMember => ApiError::not_found(),
        Refused::StaleVersion => ApiError::stale_version(),
        Refused::NameTaken(name) => ApiError::new(
            ErrorCode::Conflict,
            format!("A team named `{name}` exists."),
        )
        .with_class(TEAM_NAME_TAKEN, None)
        .with_hint("Choose another name."),
        Refused::AlreadyMember => ApiError::new(
            ErrorCode::Conflict,
            "The principal is a member of the team already.",
        )
        .with_class(TEAM_MEMBER_EXISTS, None),
        Refused::Name { name, why } => why.into_api_error("team", "name", &name),
        Refused::Invalid { field, problem } => ApiError::invalid_fields(
            "A team's members are people and service principals of your organization; give one's id.",
            vec![FieldProblem {
                field: field.to_owned(),
                problem,
            }],
        ),
        Refused::Charged(charged) => {
            let mut facts = Map::new();
            facts.insert("jobs".to_owned(), Value::from(charged.jobs));
            facts.insert(
                "workspace_defaults".to_owned(),
                Value::from(charged.defaults),
            );
            ApiError::new(
                ErrorCode::Conflict,
                format!(
                    "Costs are charged to this team: {} and {}.",
                    counted(charged.jobs, "job"),
                    counted(charged.defaults, "workspace default"),
                ),
            )
            .with_class(PRINCIPAL_IN_USE, None)
            .with_hint(
                "Give the jobs another owner team and change the workspaces' default owner team, then delete the \
                 team. You may not see all of them: ask the workspaces' admins.",
            )
            .with_facts(facts)
        }
        Refused::InUse(tables) => {
            let named = holdings_words(&tables);
            let mut facts = Map::new();
            facts.insert(
                "holdings".to_owned(),
                Value::Array(tables.iter().map(|t| Value::from(*t)).collect()),
            );
            ApiError::new(
                ErrorCode::Conflict,
                format!("This team still has access that must be removed first: {named}."),
            )
            .with_class(PRINCIPAL_IN_USE, None)
            .with_hint(if tables.contains(&"agents") {
                "Give the team's agents another owner and remove its organization role, then delete the team. An agent \
                 that was deleted while the team owned it counts too: the team stays until its record is purged."
            } else {
                "Remove the team's organization role on the Organization page, then delete the team."
            })
            .with_facts(facts)
        }
    })
}

/// `GET /api/v1/org/teams`: one page by name, then id.
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Team>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.as_ref().map(|(key, id)| (key.as_str(), *id));
    let (items, more) = team::list(api.store(), signed.org_id, after, size)
        .await
        .map_err(|e| store_failure(&e))?;
    let next = if more {
        items.last().map(|t| {
            (
                krishiv_platform_types::names::name_key(&t.name),
                t.id.as_uuid(),
            )
        })
    } else {
        None
    };
    Ok(ApiJson(Page {
        items,
        next_page_token: next_token(next, &filters),
    }))
}

/// `GET /api/v1/org/teams/{team}`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let id = team_id(path)?;
    team::get(api.store(), signed.org_id, id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(|| HttpError(ApiError::not_found()))
        .and_then(|t| answer(StatusCode::OK, t))
}

/// `team` with its workspaces, read after the change committed.
async fn completed(api: &AuthApi, org_id: uuid::Uuid, team: Team) -> Result<Team, HttpError> {
    let mut teams = [team];
    team::with_workspaces(api.store(), org_id, &mut teams)
        .await
        .map_err(|e| store_failure(&e))?;
    let [team] = teams;
    Ok(team)
}

/// The record of a change to `team`, with `details`.
async fn record(
    context: &Context,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    team: &Team,
    details: &[(&str, &str)],
) -> Result<(), HttpError> {
    let id = team.id.to_string();
    context
        .record(
            tx,
            entry,
            Object {
                kind: "team",
                id: Some(&id),
                name: Some(&team.name),
            },
            details,
        )
        .await
}

/// `POST /api/v1/org/teams`: makes a team with no members; its answer is stored under the request's key.
async fn create(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Named>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let made = team::create(tx, org_id, &body)
            .await
            .map_err(|e| store_failure(&StoreError::from(e)))?
            .map_err(refusal)?;
        record(&context, tx, &org::TEAM_CREATE, &made, &[]).await?;
        let tag = tag(&made)?;
        let location = format!("/api/v1/org/teams/{}", made.id);
        let body = serde_json::to_value(&made)
            .map_err(|_| internal("the team cannot be written as JSON"))?;
        let stored = StoredAnswer::new(StatusCode::CREATED, body)
            .location(location)
            .etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    let object = Object {
        kind: "team",
        id: None,
        name: asked_name(&body.name),
    };
    let stored = context
        .end(attempt, &org::TEAM_CREATE, object, &[], made)
        .await?;
    Ok(stored.into_response())
}

/// `PATCH /api/v1/org/teams/{team}`: a rename.
async fn update(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(patch): ApiJson<Named>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = team_id(path)?;
    let org_id = context.signed.org_id;
    let team = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let sources = api.store().directory_sources();
        hold_unmanaged(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change, sources).await?;
        let (changed, wrote) = team::rename(tx, org_id, id, &if_match, &patch)
            .await
            .map_err(|e| store_failure(&StoreError::from(e)))?
            .map_err(refusal)?;
        if wrote {
            record(&context, tx, &org::TEAM_UPDATE, &changed, &[]).await?;
        }
        Ok(changed)
    }
    .await;
    let object = Object {
        kind: "team",
        id: Some(&team),
        name: None,
    };
    let changed = context
        .end(attempt, &org::TEAM_UPDATE, object, &[], made)
        .await?;
    answer(StatusCode::OK, completed(&api, org_id, changed).await?)
}

/// The details of a deletion's record. No `grant.delete` or `role_binding.set` record is written for what went with the
/// team: its counts are here.
pub(crate) fn removed_details(removed: &team::Removed) -> [(&'static str, String); 7] {
    [
        ("members", removed.members.to_string()),
        ("org_grants", removed.org_grants.to_string()),
        ("grants", removed.grants.to_string()),
        ("role_bindings", removed.role_bindings.to_string()),
        ("workspace_memberships", removed.memberships.to_string()),
        ("workspace_defaults", removed.defaults.to_string()),
        ("workspace_jobs", removed.jobs.to_string()),
    ]
}

/// `DELETE /api/v1/org/teams/{team}`: its memberships, grants and bindings go with it.
async fn delete(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = team_id(path)?;
    let org_id = context.signed.org_id;
    let team = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let sources = api.store().directory_sources();
        hold_unmanaged(tx, org_id, id.as_uuid(), Kind::Team, Hold::Delete, sources).await?;
        let (gone, removed) = team::delete(tx, org_id, id, &if_match, context.signed.principal_id)
            .await
            .map_err(|e| store_failure(&e))?
            .map_err(refusal)?;
        let counts = removed_details(&removed);
        let details: Vec<(&str, &str)> = counts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        record(&context, tx, &org::TEAM_DELETE, &gone, &details).await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "team",
        id: Some(&team),
        name: None,
    };
    context
        .end(attempt, &org::TEAM_DELETE, object, &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/v1/org/teams/{team}/members`: one page by name, then id.
async fn list_members(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Member>>, HttpError> {
    let signed = signed(signed_in)?;
    let id = team_id(path)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.as_ref().map(|(key, id)| (key.as_str(), *id));
    let mut tx = open(&api, signed.org_id).await?;
    let (page, more) = team::members(&mut tx, signed.org_id, id, after, size)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    commit(tx).await?;
    let next = if more {
        page.last().map(|(key, _)| key.clone())
    } else {
        None
    };
    Ok(ApiJson(Page {
        items: page.into_iter().map(|(_, m)| m).collect(),
        next_page_token: next_token(next, &filters),
    }))
}

/// The record of a member change of the team `id`, read again in `tx` for its name, with the agents it suspended.
async fn record_member(
    context: &Context,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    org_id: uuid::Uuid,
    id: TeamId,
    member: &Member,
    suspended: &[ServicePrincipalId],
) -> Result<(), HttpError> {
    let team = team::row(tx, org_id, id)
        .await
        .map_err(|e| store_failure(&StoreError::from(e)))?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let agents = agent::suspended_details(suspended);
    let mut details = vec![("principal", member.id.as_str())];
    if let Some((count, ids)) = &agents {
        details.extend([
            ("suspended_count", count.as_str()),
            ("suspended_agents", ids.as_str()),
        ]);
    }
    record(context, tx, entry, &team, &details).await
}

/// `POST /api/v1/org/teams/{team}/members`: adds a person or a service principal; its answer is stored under the
/// request's key.
#[expect(
    clippy::too_many_arguments,
    reason = "an axum handler takes one argument per extractor: the path beside `create`'s seven"
)]
async fn add_member(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<NewMember>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = team_id(path)?;
    let org_id = context.signed.org_id;
    let team = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let sources = api.store().directory_sources();
        hold_unmanaged(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change, sources).await?;
        let added = team::add_member(tx, org_id, id, &body.principal)
            .await
            .map_err(|e| store_failure(&e))?
            .map_err(refusal)?;
        record_member(&context, tx, &org::TEAM_MEMBER_ADD, org_id, id, &added, &[]).await?;
        let location = format!("/api/v1/org/teams/{id}/members/{}", added.id);
        let body = serde_json::to_value(&added)
            .map_err(|_| internal("the team member cannot be written as JSON"))?;
        let stored = StoredAnswer::new(StatusCode::CREATED, body).location(location);
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    // The body's text: kept only when it can stand in a record.
    let details: Vec<(&str, &str)> = asked_name(&body.principal)
        .map(|principal| ("principal", principal))
        .into_iter()
        .collect();
    let object = Object {
        kind: "team",
        id: Some(&team),
        name: None,
    };
    let stored = context
        .end(attempt, &org::TEAM_MEMBER_ADD, object, &details, made)
        .await?;
    Ok(stored.into_response())
}

/// `DELETE /api/v1/org/teams/{team}/members/{principal}`.
async fn remove_member(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let (id, principal) = member_path(path)?;
    let org_id = context.signed.org_id;
    let team = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let sources = api.store().directory_sources();
        hold_unmanaged(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change, sources).await?;
        let (removed, suspended) =
            team::remove_member(tx, org_id, id, &principal, context.signed.principal_id)
                .await
                .map_err(|e| store_failure(&e))?
                .map_err(refusal)?;
        record_member(
            &context,
            tx,
            &org::TEAM_MEMBER_REMOVE,
            org_id,
            id,
            &removed,
            &suspended,
        )
        .await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "team",
        id: Some(&team),
        name: None,
    };
    context
        .end(attempt, &org::TEAM_MEMBER_REMOVE, object, &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
