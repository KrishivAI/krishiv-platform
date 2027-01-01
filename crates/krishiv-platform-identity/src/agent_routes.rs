// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of `/api/v1/org/agents` and of a workspace's agents: the entries and what each one answers. The
//! statements are [`crate::agent`]'s.
//!
//! - **Who.** An organization admin makes, deletes and transfers agents. Its owner (a person, or any person in the
//!   owning team) and an organization admin read and change one and hold its credentials. The route's access rule is
//!   "any principal of the organization", since who owns an agent is in its row: the handler reads that in the
//!   transaction of the change, and everyone else gets the `404` of an agent that does not exist.
//! - **Suspending.** The same people suspend and resume one. What an organization admin suspended, only an
//!   organization admin resumes; an agent nobody answers for is transferred first.
//! - **A workspace's admin** admits an agent, as a viewer, and takes it out. What it may use there is
//!   [`crate::agent_limits`]'s.
//! - **A credential** is made from a console session only, and its secret is in that answer only.
//! - **An agent is no service principal here.** Its id has the same prefix; each module's statements name their kind.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, FromRequest as _, Path, RawQuery, Request, State};
use axum::http::header::IF_MATCH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_agent::api::{
    AdmitAgent, Agent, AgentCredential, ChangeAgent, CreateAgent, CreateCredential, NewCredential,
    SuspendAgent, TransferAgent,
};
use krishiv_platform_agent::suspension::{ResumeRefused, Standing};
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, ETag, HttpError, IfMatch, Method, MountError, RouteEntry,
    VersionField,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    AgentCredentialId, ApiError, ErrorCode, FieldProblem, Page, PlatformId as _, PrincipalKind,
    PrincipalRef, ServicePrincipalId, WorkspaceId,
};
use uuid::Uuid;

use crate::agent::{self, Failure, MAX_LIVE_CREDENTIALS, Outcome, Refused};
use crate::authn::Signed;
use crate::common::{ORG_ADMIN, ORG_USE, WS_ADMIN, WS_USE};
use crate::oidc_sign_in::bodiless;
use crate::own::{
    Context, ListQuery, Paging, asked_name, credential_failure, may_change, next_token, open,
    paging, session_required, signed,
};
use crate::routes::{AuthApi, commit, internal, store_failure};

/// The class of `409` when a live agent has the name.
pub const AGENT_NAME_TAKEN: &str = "KRISHIV_AGENT_NAME_TAKEN";
/// The class of `409` when the agent has two live credentials.
pub const AGENT_CREDENTIAL_LIMIT: &str = "KRISHIV_AGENT_CREDENTIAL_LIMIT";
/// The class of `409` when the agent's owner is deactivated, or a team with no active member.
pub const AGENT_NO_OWNER: &str = "KRISHIV_AGENT_NO_OWNER";

const BY_NAME: &[&str] = &["name", "id"];
const DELETED: &[Answer] = &[Answer::empty(204, "Deleted.")];

/// `GET /api/v1/org/agents`.
pub static AGENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/agents",
    ORG_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(BY_NAME)
.doc(Doc {
    operation_id: "list_agents",
    summary: "Agents by name: all of the organization for its admins, and for anyone else those they answer for, \
              as the owner or in the owning team.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Agent>)],
});

/// `POST /api/v1/org/agents`.
pub static AGENT_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/agents",
    ORG_ADMIN,
    Audit::Action("agent.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "create_agent",
    summary: "Makes an agent with an owner, a person or a team, and a purpose. It has no credential and is in no \
              workspace. The name is fixed.",
    request: Some(schema::<CreateAgent>),
    answers: &[Answer::json(201, "The agent.", schema::<Agent>)],
});

/// `GET /api/v1/org/agents/{agent}`.
pub static AGENT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/agents/{agent}",
    ORG_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_agent",
    summary: "One agent, for its owner and the organization's admins; `404` for anyone else.",
    request: None,
    answers: &[Answer::json(200, "The agent.", schema::<Agent>)],
});

/// `PATCH /api/v1/org/agents/{agent}`.
pub static AGENT_UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/org/agents/{agent}",
    ORG_USE,
    Audit::Action("agent.update"),
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_agent",
    summary: "Changes an agent's purpose or stated software, for its owner and the organization's admins.",
    request: Some(schema::<ChangeAgent>),
    answers: &[Answer::json(200, "The agent.", schema::<Agent>)],
});

/// `DELETE /api/v1/org/agents/{agent}`.
pub static AGENT_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/org/agents/{agent}",
    ORG_ADMIN,
    Audit::Action("agent.delete"),
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_agent",
    summary: "Deletes an agent: its tokens and credentials end, and it leaves every workspace. Its name is free at \
              once.",
    request: None,
    answers: DELETED,
});

/// `POST /api/v1/org/agents/{agent}:transfer`.
pub static AGENT_TRANSFER: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/agents/{agent}:transfer",
    ORG_ADMIN,
    Audit::Action("agent.transfer"),
)
.phase(1)
.doc(Doc {
    operation_id: "transfer_agent",
    summary: "Gives an agent another owner and ends its credentials and tokens, which the owner before may know. A \
              suspended agent stays suspended; the owner it has already is answered as it is, with nothing ended and \
              no record.",
    request: Some(schema::<TransferAgent>),
    answers: &[Answer::json(200, "The agent.", schema::<Agent>)],
});

/// `POST /api/v1/org/agents/{agent}:suspend`.
pub static AGENT_SUSPEND: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/agents/{agent}:suspend",
    ORG_USE,
    Audit::Action("agent.suspend"),
)
.phase(1)
.optional_body()
.doc(Doc {
    operation_id: "suspend_agent",
    summary: "Stops an agent, for its owner and the organization's admins: it can no longer sign in, and its tokens \
              end. The body is optional. An agent already suspended is answered as it is, unless an admin takes \
              over its owner's suspension.",
    request: Some(schema::<SuspendAgent>),
    answers: &[Answer::json(200, "The agent.", schema::<Agent>)],
});

/// `POST /api/v1/org/agents/{agent}:resume`.
pub static AGENT_RESUME: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/agents/{agent}:resume",
    ORG_USE,
    Audit::Action("agent.resume"),
)
.phase(1)
.doc(Doc {
    operation_id: "resume_agent",
    summary: "Lets a suspended agent sign in again. What an organization admin suspended, only an admin resumes; \
              an agent whose owner is deactivated, or is a team with no active member, is transferred first. An \
              active agent is answered as it is, with no record.",
    request: None,
    answers: &[Answer::json(200, "The agent.", schema::<Agent>)],
});

/// `GET /api/v1/org/agents/{agent}/credentials`.
pub static AGENT_CREDENTIALS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/agents/{agent}/credentials",
    ORG_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_agent_credentials",
    summary: "An agent's live credentials, the oldest first: two at most, so one page. For its owner and the \
              organization's admins.",
    request: None,
    answers: &[Answer::json(200, "The credentials.", page_of::<AgentCredential>)],
});

/// `POST /api/v1/org/agents/{agent}/credentials`.
pub static AGENT_CREDENTIAL_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/agents/{agent}/credentials",
    ORG_USE,
    Audit::Action("agent_credential.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "create_agent_credential",
    summary: "Makes a credential for an agent, from a console session of its owner or an organization admin. The \
              secret is in this answer only. A third live one is `409`.",
    request: Some(schema::<CreateCredential>),
    answers: &[Answer::json(201, "The credential.", schema::<NewCredential>)],
});

/// `DELETE /api/v1/org/agents/{agent}/credentials/{credential}`.
pub static AGENT_CREDENTIAL_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/org/agents/{agent}/credentials/{credential}",
    ORG_USE,
    Audit::Action("agent_credential.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "delete_agent_credential",
    summary: "Ends a credential of an agent, for its owner and the organization's admins. A token made with it \
              before lives on until it expires, within minutes; suspend the agent to end those at once.",
    request: None,
    answers: DELETED,
});

/// `GET /api/v1/w/{ws}/agents`.
pub static WORKSPACE_AGENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/agents",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(BY_NAME)
.doc(Doc {
    operation_id: "list_workspace_agents",
    summary: "The agents admitted to the workspace, by name.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Agent>)],
});

/// `POST /api/v1/w/{ws}/agents`.
pub static WORKSPACE_AGENT_ADMIT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/agents",
    WS_ADMIN,
    Audit::Action("agent_membership.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "admit_agent",
    summary: "Admits an agent to the workspace, as a viewer. One that is in already keeps its role and is answered \
              as it is, with no record.",
    request: Some(schema::<AdmitAgent>),
    answers: &[Answer::json(201, "The agent.", schema::<Agent>)],
});

/// `DELETE /api/v1/w/{ws}/agents/{agent}`.
pub static WORKSPACE_AGENT_REMOVE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/agents/{agent}",
    WS_ADMIN,
    Audit::Action("agent_membership.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "remove_agent",
    summary: "Takes an agent out of the workspace: its tokens there end, and its roles and grants there go.",
    request: None,
    answers: DELETED,
});

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &AGENTS,
        &AGENT_CREATE,
        &AGENT,
        &AGENT_UPDATE,
        &AGENT_DELETE,
        &AGENT_TRANSFER,
        &AGENT_SUSPEND,
        &AGENT_RESUME,
        &AGENT_CREDENTIALS,
        &AGENT_CREDENTIAL_CREATE,
        &AGENT_CREDENTIAL_DELETE,
        &WORKSPACE_AGENTS,
        &WORKSPACE_AGENT_ADMIT,
        &WORKSPACE_AGENT_REMOVE,
    ]
}

/// Mounts [`entries`]; the router needs an access check that decides the organization and workspace roles and the
/// authentication layer ([`crate::authn`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&AGENTS, list)?
        .mount(&AGENT_CREATE, create)?
        .mount(&AGENT, get)?
        .mount(&AGENT_UPDATE, update)?
        .mount(&AGENT_DELETE, delete)?
        .mount(&AGENT_TRANSFER, transfer)?
        .mount(&AGENT_SUSPEND, suspend)?
        .mount(&AGENT_RESUME, resume)?
        .mount(&AGENT_CREDENTIALS, list_credentials)?
        .mount(&AGENT_CREDENTIAL_CREATE, create_credential)?
        .mount(&AGENT_CREDENTIAL_DELETE, delete_credential)?
        .mount(&WORKSPACE_AGENTS, list_admitted)?
        .mount(&WORKSPACE_AGENT_ADMIT, admit)?
        .mount(&WORKSPACE_AGENT_REMOVE, remove)
}

pub(crate) type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

pub(crate) fn not_found() -> HttpError {
    HttpError(ApiError::not_found())
}

/// The agent of the path; `404` for one that is not an id.
fn agent_id(path: Result<Path<String>, PathRejection>) -> Result<ServicePrincipalId, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse().ok())
        .ok_or_else(not_found)
}

/// The two ids of a path; `404` for either malformed.
pub(crate) fn two_ids<A: std::str::FromStr, B: std::str::FromStr>(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(A, B), HttpError> {
    path.ok()
        .and_then(|Path((a, b))| Some((a.parse().ok()?, b.parse().ok()?)))
        .ok_or_else(not_found)
}

/// The caller's standing on the agent; `404` for none, as for no such agent.
pub(crate) async fn standing(
    tx: &mut TenantTx,
    signed: &Signed,
    id: ServicePrincipalId,
) -> Result<Standing, HttpError> {
    agent::standing(tx, signed.org_id, signed.principal_id, id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)
}

/// [`standing`] for a change, read once the agent's row is locked: a transfer that commits first has taken the old
/// owner's standing away.
async fn standing_to_change(
    tx: &mut TenantTx,
    signed: &Signed,
    id: ServicePrincipalId,
) -> Result<Standing, HttpError> {
    agent::locked(tx, signed.org_id, id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)?;
    standing(tx, signed, id).await
}

fn failure(failure: Failure) -> HttpError {
    match failure {
        Failure::Store(error) => store_failure(&error),
        Failure::Credential(error) => credential_failure(error),
    }
}

/// What a change answered, or its refusal or failure as the answer.
pub(crate) fn done<T>(outcome: Outcome<T>) -> Result<T, HttpError> {
    outcome.map_err(failure)?.map_err(refusal)
}

/// A refusal as its answer.
fn refusal(refused: Refused) -> HttpError {
    HttpError(match refused {
        Refused::NotFound => ApiError::not_found(),
        Refused::StaleVersion => ApiError::stale_version(),
        Refused::Invalid { field, problem } => ApiError::invalid_fields(
            format!("The agent's `{field}` is not valid: {problem}"),
            vec![FieldProblem {
                field: field.to_owned(),
                problem,
            }],
        ),
        Refused::NameTaken(name) => ApiError::new(
            ErrorCode::Conflict,
            format!("This organization already has an agent named \"{name}\"."),
        )
        .with_class(AGENT_NAME_TAKEN, None)
        .with_hint("Choose another name, or delete the other agent first."),
        Refused::TooManyCredentials => ApiError::new(
            ErrorCode::Conflict,
            format!("This agent already has {MAX_LIVE_CREDENTIALS} live credentials."),
        )
        .with_class(AGENT_CREDENTIAL_LIMIT, None)
        .with_hint("Delete the credential that is no longer used, then make the new one."),
        Refused::Resume(refused) => match refused {
            ResumeRefused::ByAdmin => {
                ApiError::new(ErrorCode::PermissionDenied, sentence(&refused.to_string()))
            }
            ResumeRefused::NoOwner => {
                ApiError::new(ErrorCode::Conflict, sentence(&refused.to_string()))
                    .with_class(AGENT_NO_OWNER, None)
                    .with_hint("Transfer the agent to another owner first.")
            }
        },
    })
}

/// An error's text as a sentence of an answer: a capital first and a period last.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), chars.as_str())
    })
}

/// The agent as the JSON body that a repeat of the request gets too.
fn body_of(agent: &Agent) -> Result<serde_json::Value, HttpError> {
    serde_json::to_value(agent).map_err(crate::routes::bad_json(
        "the agent cannot be written as JSON",
    ))
}

/// The agent's version as its tag.
fn tag(agent: &Agent) -> Result<ETag, HttpError> {
    u64::try_from(agent.version).map(ETag).map_err(|_| {
        internal(
            Cause::new("agent ")
                .plain(&agent.id.to_string())
                .words(" has version ")
                .plain(&agent.version.to_string()),
        )
    })
}

fn answer(agent: Agent) -> Result<Response, HttpError> {
    let tag = tag(&agent)?;
    Ok((StatusCode::OK, tag, ApiJson(agent)).into_response())
}

/// One page as its answer.
fn page((items, more): (Vec<Agent>, bool), filters: &str) -> ApiJson<Page<Agent>> {
    let next = if more {
        items.last().map(|a| {
            (
                krishiv_platform_types::names::name_key(&a.name),
                a.id.as_uuid(),
            )
        })
    } else {
        None
    };
    ApiJson(Page {
        items,
        next_page_token: next_token(next, filters),
    })
}

/// An owner as a record's details name it.
fn owner_kind(owner: &PrincipalRef) -> &'static str {
    match owner.kind {
        PrincipalKind::Team => "team",
        _ => "person",
    }
}

/// `GET /api/v1/org/agents`.
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Agent>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let mut tx = open(&api, signed.org_id).await?;
    let admin = agent::is_org_admin(&mut tx, signed.org_id, signed.principal_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let found = agent::list(
        &mut tx,
        signed.org_id,
        (!admin).then_some(signed.principal_id),
        after.as_ref().map(|(key, id)| (key.as_str(), *id)),
        size,
    )
    .await
    .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    Ok(page(found, &filters))
}

/// `POST /api/v1/org/agents`.
async fn create(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    ApiJson(body): ApiJson<CreateAgent>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let agent = done(agent::create(tx, org_id, context.signed.principal_id, &body).await)?;
        let id = agent.id.to_string();
        context
            .record(
                tx,
                &AGENT_CREATE,
                object(&id, Some(&agent.name)),
                &[
                    ("owner", &agent.owner.id),
                    ("owner_kind", owner_kind(&agent.owner)),
                ],
            )
            .await?;
        let tag = tag(&agent)?;
        let stored = StoredAnswer::new(StatusCode::CREATED, body_of(&agent)?)
            .location(format!("/api/v1/org/agents/{id}"))
            .etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok::<_, HttpError>(stored)
    }
    .await;
    let refused_create = Object {
        kind: "agent",
        id: None,
        name: asked_name(&body.name),
    };
    let stored = context
        .end(attempt, &AGENT_CREATE, refused_create, &[], made)
        .await?;
    Ok(stored.into_response())
}

/// An agent as a record's object.
pub(crate) fn object<'a>(id: &'a str, name: Option<&'a str>) -> Object<'a> {
    Object {
        kind: "agent",
        id: Some(id),
        name,
    }
}

/// A credential of an agent as a record's object.
const fn credential_object(id: Option<&str>) -> Object<'_> {
    Object {
        kind: "agent_credential",
        id,
        name: None,
    }
}

/// `GET /api/v1/org/agents/{agent}`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let id = agent_id(path)?;
    let mut tx = open(&api, signed.org_id).await?;
    standing(&mut tx, &signed, id).await?;
    let found = agent::get(&mut tx, signed.org_id, id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)?;
    commit(tx).await?;
    answer(found)
}

/// `PATCH /api/v1/org/agents/{agent}`.
async fn update(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ChangeAgent>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = agent_id(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        standing_to_change(tx, &context.signed, id).await?;
        let (agent, wrote) = done(agent::update(tx, org_id, id, &body, &if_match).await)?;
        if wrote {
            context
                .record(
                    tx,
                    &AGENT_UPDATE,
                    object(&id.to_string(), Some(&agent.name)),
                    &[],
                )
                .await?;
        }
        Ok::<_, HttpError>(agent)
    }
    .await;
    let agent = context
        .end(
            attempt,
            &AGENT_UPDATE,
            object(&id.to_string(), None),
            &[],
            made,
        )
        .await?;
    answer(agent)
}

/// `DELETE /api/v1/org/agents/{agent}`.
async fn delete(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = agent_id(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let gone =
            done(agent::delete(tx, org_id, id, &if_match, context.signed.principal_id).await)?;
        context
            .record(
                tx,
                &AGENT_DELETE,
                object(&id.to_string(), Some(&gone.name)),
                &[],
            )
            .await?;
        Ok::<_, HttpError>(())
    }
    .await;
    context
        .end(
            attempt,
            &AGENT_DELETE,
            object(&id.to_string(), None),
            &[],
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/org/agents/{agent}:transfer`.
#[expect(
    clippy::too_many_arguments,
    reason = "an axum handler takes one argument per extractor"
)]
async fn transfer(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    ApiJson(body): ApiJson<TransferAgent>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = agent_id(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let (agent, wrote) =
            done(agent::transfer(tx, org_id, id, context.signed.principal_id, &body.owner).await)?;
        if wrote {
            context
                .record(
                    tx,
                    &AGENT_TRANSFER,
                    object(&id.to_string(), Some(&agent.name)),
                    &[
                        ("owner", &agent.owner.id),
                        ("owner_kind", owner_kind(&agent.owner)),
                    ],
                )
                .await?;
        }
        let tag = tag(&agent)?;
        let stored = StoredAnswer::new(StatusCode::OK, body_of(&agent)?).etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok::<_, HttpError>(stored)
    }
    .await;
    let stored = context
        .end(
            attempt,
            &AGENT_TRANSFER,
            object(&id.to_string(), None),
            &[],
            made,
        )
        .await?;
    Ok(stored.into_response())
}

/// `POST /api/v1/org/agents/{agent}:suspend`. The body is optional.
#[expect(
    clippy::too_many_arguments,
    reason = "each is a part of the request that axum extracts"
)]
async fn suspend(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = agent_id(path)?;
    let body = if bodiless(&headers) {
        SuspendAgent::default()
    } else {
        let ApiJson(body) = ApiJson::<SuspendAgent>::from_request(request, &()).await?;
        body
    };
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let standing = standing_to_change(tx, &context.signed, id).await?;
        let (agent, wrote) = done(
            agent::suspend_on_request(
                tx,
                context.signed.org_id,
                id,
                context.signed.principal_id,
                standing,
                body.reason.as_deref(),
            )
            .await,
        )?;
        if wrote {
            let mut details = vec![("suspended_as", standing.as_str())];
            if let Some(reason) = agent.suspension_reason.as_deref() {
                details.push(("reason", reason));
            }
            context
                .record(
                    tx,
                    &AGENT_SUSPEND,
                    object(&id.to_string(), Some(&agent.name)),
                    &details,
                )
                .await?;
        }
        let tag = tag(&agent)?;
        let stored = StoredAnswer::new(StatusCode::OK, body_of(&agent)?).etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok::<_, HttpError>(stored)
    }
    .await;
    let stored = context
        .end(
            attempt,
            &AGENT_SUSPEND,
            object(&id.to_string(), None),
            &[],
            made,
        )
        .await?;
    Ok(stored.into_response())
}

/// `POST /api/v1/org/agents/{agent}:resume`. A compute accepts the agent's old tokens again until they expire: what it
/// checks is the token and whether the principal is active. So a compromised agent is deleted or transferred, not
/// resumed.
async fn resume(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = agent_id(path)?;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        // The standing is read inside, under the agent's lock.
        let (agent, wrote, standing) =
            done(agent::resume(tx, context.signed.org_id, id, context.signed.principal_id).await)?;
        if wrote {
            context
                .record(
                    tx,
                    &AGENT_RESUME,
                    object(&id.to_string(), Some(&agent.name)),
                    &[("resumed_as", standing.as_str())],
                )
                .await?;
        }
        let tag = tag(&agent)?;
        let stored = StoredAnswer::new(StatusCode::OK, body_of(&agent)?).etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok::<_, HttpError>(stored)
    }
    .await;
    let stored = context
        .end(
            attempt,
            &AGENT_RESUME,
            object(&id.to_string(), None),
            &[],
            made,
        )
        .await?;
    Ok(stored.into_response())
}

/// `GET /api/v1/org/agents/{agent}/credentials`.
async fn list_credentials(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<AgentCredential>>, HttpError> {
    let signed = signed(signed_in)?;
    let id = agent_id(path)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let mut tx = open(&api, signed.org_id).await?;
    standing(&mut tx, &signed, id).await?;
    let mut items = agent::credentials(&mut tx, signed.org_id, id)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    let key = |c: &AgentCredential| (c.created_at.to_string(), c.id.as_uuid());
    // Two at most: a page is cut here, not in the statement. The cut keeps what sorts after
    // the cursor, as the statement's order does, so a cursor credential that expired or was
    // deleted between two pages still continues the list.
    if let Some((at, id)) = after {
        let at: jiff::Timestamp = at.parse().map_err(|_| {
            HttpError(ApiError::invalid_fields(
                "The page token is not one this server wrote.",
                vec![FieldProblem {
                    field: "page_token".to_owned(),
                    problem: "is not valid".to_owned(),
                }],
            ))
        })?;
        items.retain(|c| (c.created_at, c.id.as_uuid()) > (at, id));
    }
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = items.len() > size;
    items.truncate(size);
    let next = if more { items.last().map(key) } else { None };
    Ok(ApiJson(Page {
        items,
        next_page_token: next_token(next, &filters),
    }))
}

/// `POST /api/v1/org/agents/{agent}/credentials`. Its answer is never stored for a replay.
async fn create_credential(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<CreateCredential>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    if context.signed.session().is_none() {
        return Err(session_required());
    }
    let id = agent_id(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        standing_to_change(tx, &context.signed, id).await?;
        let made = done(
            agent::create_credential(tx, org_id, id, body.expires_at, context.signed.principal_id)
                .await,
        )?;
        let credential = made.credential.id.to_string();
        context
            .record(
                tx,
                &AGENT_CREDENTIAL_CREATE,
                credential_object(Some(&credential)),
                &[("agent", &id.to_string())],
            )
            .await?;
        Ok::<_, HttpError>(made)
    }
    .await;
    let made = context
        .end(
            attempt,
            &AGENT_CREDENTIAL_CREATE,
            credential_object(None),
            &[("agent", &id.to_string())],
            made,
        )
        .await?;
    Ok((StatusCode::CREATED, ApiJson(made)).into_response())
}

/// `DELETE /api/v1/org/agents/{agent}/credentials/{credential}`.
async fn delete_credential(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let (id, credential) = two_ids::<ServicePrincipalId, AgentCredentialId>(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        standing_to_change(tx, &context.signed, id).await?;
        if !agent::delete_credential(tx, org_id, id, credential)
            .await
            .map_err(|e| store_failure(&e))?
        {
            return Err(not_found());
        }
        context
            .record(
                tx,
                &AGENT_CREDENTIAL_DELETE,
                credential_object(Some(&credential.to_string())),
                &[("agent", &id.to_string())],
            )
            .await?;
        Ok::<_, HttpError>(())
    }
    .await;
    context
        .end(
            attempt,
            &AGENT_CREDENTIAL_DELETE,
            credential_object(Some(&credential.to_string())),
            &[("agent", &id.to_string())],
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A transaction of the workspace.
pub(crate) async fn in_workspace(
    api: &AuthApi,
    org_id: Uuid,
    ws: Uuid,
) -> Result<TenantTx, HttpError> {
    api.store()
        .workspace(org_id, ws)
        .await
        .map_err(|e| store_failure(&e))
}

pub(crate) fn workspace_id(path: Result<Path<String>, PathRejection>) -> Result<Uuid, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse::<WorkspaceId>().ok())
        .map(|ws| ws.as_uuid())
        .ok_or_else(not_found)
}

/// `GET /api/v1/w/{ws}/agents`.
async fn list_admitted(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Agent>>, HttpError> {
    let signed = signed(signed_in)?;
    let ws = workspace_id(path)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let mut tx = in_workspace(&api, signed.org_id, ws).await?;
    let found = agent::list_admitted(
        &mut tx,
        signed.org_id,
        ws,
        after.as_ref().map(|(key, id)| (key.as_str(), *id)),
        size,
    )
    .await
    .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    Ok(page(found, &filters))
}

/// `POST /api/v1/w/{ws}/agents`.
#[expect(
    clippy::too_many_arguments,
    reason = "an axum handler takes one argument per extractor"
)]
async fn admit(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    ApiJson(body): ApiJson<AdmitAgent>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let ws = workspace_id(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = Attempt::begin(in_workspace(&api, org_id, ws).await?).await?;
    let made = async {
        let tx = attempt.tx();
        let (agent, admitted) =
            done(agent::admit(tx, org_id, ws, body.agent, context.signed.principal_id).await)?;
        let id = agent.id.to_string();
        if admitted {
            context
                .record_in_workspace(
                    tx,
                    &WORKSPACE_AGENT_ADMIT,
                    object(&id, Some(&agent.name)),
                    &[("role", "viewer")],
                )
                .await?;
        }
        let stored = StoredAnswer::new(StatusCode::CREATED, body_of(&agent)?).location(format!(
            "/api/v1/w/{}/agents/{id}",
            WorkspaceId::from_uuid(ws)
        ));
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok::<_, HttpError>(stored)
    }
    .await;
    let stored = context
        .end_in_workspace(
            attempt,
            &WORKSPACE_AGENT_ADMIT,
            object(&body.agent.to_string(), None),
            &[],
            made,
        )
        .await?;
    Ok(stored.into_response())
}

/// `DELETE /api/v1/w/{ws}/agents/{agent}`.
async fn remove(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let (ws, id) = two_ids::<WorkspaceId, ServicePrincipalId>(path)?;
    let ws = ws.as_uuid();
    let org_id = context.signed.org_id;
    let mut attempt = Attempt::begin(in_workspace(&api, org_id, ws).await?).await?;
    let made = async {
        let tx = attempt.tx();
        let agent = done(agent::remove(tx, org_id, ws, id, context.signed.principal_id).await)?;
        context
            .record_in_workspace(
                tx,
                &WORKSPACE_AGENT_REMOVE,
                object(&id.to_string(), Some(&agent.name)),
                &[],
            )
            .await?;
        Ok::<_, HttpError>(())
    }
    .await;
    context
        .end_in_workspace(
            attempt,
            &WORKSPACE_AGENT_REMOVE,
            object(&id.to_string(), None),
            &[],
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
