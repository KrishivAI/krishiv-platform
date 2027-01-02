// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the organization's people (`/org/people`; ID1-5): `GET`/`POST /api/v1/org/people` ([`org::PEOPLE`], [`org::PERSON_ADD`]),
//! `GET`/`PATCH /api/v1/org/people/{person}` ([`org::PERSON`], [`org::PERSON_UPDATE`]) and
//! `POST .../{person}:reinvite` ([`org::PERSON_REINVITE`]), `:reset-credentials`, `sessions:revoke-all`,
//! `:deactivate` / `:reactivate` ([`org::PERSON_DEACTIVATE`], [`org::PERSON_REACTIVATE`]) and
//! `GET .../{person}/owned` ([`org::PERSON_OWNED`]), over [`crate::people`]'s reads, [`crate::person`]'s
//! changes and [`crate::invitation`]'s codes. What a person owns is read and moved through the kinds the modules
//! register ([`AuthApi::with_owned_kinds`], `krishiv_platform_store::owned`).
//!
//! **Who.** An organization admin; the router's access check decides before a handler runs. A change by a token
//! needs scope `write`, as on the `/me/` routes. An add, a reinvite and a reset answer a token
//! `403 session_required` (`session_only`): each hands out a code that makes credentials, and credentials are
//! made only from a console session (what the code makes would outlive a leaked token).
//!
//! **`:reset-credentials`** deletes the person's credentials and answers a code; the way back in is
//! `POST /auth/invitations/{code}:accept` ([`crate::accept`]).
//!
//! **A change** runs in one organization transaction with its audit record (`person.add`, `.update`,
//! `.reinvite`, object `person`), so the row, the code and the record commit together. A rename to the same name,
//! or a patch of no field, writes nothing and no record. A change that is allowed and then refused or fails leaves
//! one record with the outcome `failed` (`krishiv_platform_api::audited::Attempt`); an unknown person leaves none.
//!
//! **The email.** Where the organization has a mail server, an add and a reinvite send their link to the person after
//! the commit ([`crate::org_mail`]), and a reset does when the admin gives the person's address with it
//! ([`ResetSignIn`]); the answer says what happened and always has the link. A reinvite of a person who was
//! deactivated before sends none.
//!
//! **The role and the session again.** An add, a reinvite and a reset look in their transaction whether the caller is
//! still an admin with a live session (`still_admin`): the access check ran before the body was read.
//!
//! **The answers.** A person with its `ETag` (the version; `If-Match` on `PATCH`, `412` on another). An add is
//! `201` with `Location` and the person with the invitation's code ([`AddedPerson`]); a reinvite `200` with the new
//! code ([`OneUseCode`]). **`Idempotency-Key`:** the answers hold a code shown once, which a stored answer would keep in
//! clear text. A reinvite and a reset store that they are done ([`StoredAnswer::shown_once`]), so a retry is `409` and
//! neither voids the first link nor sends a second email; a retried add is `409` [`PERSON_EMAIL_TAKEN`] and the admin
//! reinvites. An address another person who is not deactivated has is `409` [`PERSON_EMAIL_TAKEN`]; a reinvite of
//! a person who is not `pending` `409` [`PERSON_NOT_PENDING`]; an unknown or malformed `{person}` `404`.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, FromRequest, Path, RawQuery, Request, State};
use axum::http::header::{IF_MATCH, LOCATION};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::{
    AnswerBy, ApiJson, ApiQuery, ApiRouter, ETag, HttpError, IfMatch, MountError, OptionalJson,
    RouteEntry,
};
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_store::{StoreError, TenantTx, ways_in};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, IdKind, Page, PersonId, PlatformId as _, ServicePrincipalId,
    WorkspaceId,
};
use uuid::Uuid;

use crate::agent;
use crate::auth::InvitationPurpose;
use crate::authn::Signed;
use crate::invitation;
use crate::oidc_sign_in::bodiless;
use crate::org::{
    self, AddedPerson, Deactivate, EmailResult, NewPerson, OneUseCode, OwnedObject, Person,
    PersonPatch, ResetSignIn,
};
use crate::org_mail::{self, Letter};
use crate::own::{
    Context, ListQuery, Paging, asked_name, may_change, next_token, open, paging, session_only,
    signed, still_admin,
};
use crate::people::{self, After};
use crate::person::{self, Refused};
use crate::routes::{AuthApi, internal, store_failure};

pub use krishiv_platform_store::ways_in::ADMINS_WOULD_LOSE_ACCESS;

/// The class of `409` when a person who is not deactivated has the address.
pub const PERSON_EMAIL_TAKEN: &str = "KRISHIV_PERSON_EMAIL_TAKEN";

/// The class of `409` when a reinvite names a person who is not `pending`.
pub const PERSON_NOT_PENDING: &str = "KRISHIV_PERSON_NOT_PENDING";

/// The class of `409` when a reset names a person who is not `active`.
pub const PERSON_NOT_ACTIVE: &str = "KRISHIV_PERSON_NOT_ACTIVE";

/// The class of `400` when an admin's reset names the caller themself (`reset_self`).
pub const RESET_SELF: &str = "KRISHIV_RESET_SELF";

/// The class of `409` when a reset is asked under `oidc_only` (`reset_oidc_only`).
pub const RESET_OIDC_ONLY: &str = "KRISHIV_RESET_OIDC_ONLY";

/// The class of `409` when a reset of only the second step names a person with no password to keep.
pub const RESET_NO_PASSWORD: &str = "KRISHIV_RESET_NO_PASSWORD";

/// The class of `400` when an admin's deactivation names the caller themself (`deactivate_self`).
pub const DEACTIVATE_SELF: &str = "KRISHIV_DEACTIVATE_SELF";

/// The class of `409` when the person is the organization's last active admin (`last_admin`; the class of
/// `krishiv-platform-access`'s role change too).
pub const LAST_ADMIN: &str = "KRISHIV_LAST_ADMIN";

/// The class of `400` when `reassign_to` names the person being deactivated (`reassign_self`).
pub const REASSIGN_SELF: &str = "KRISHIV_REASSIGN_SELF";

/// The class of `400` when `reassign_to` names no principal of the organization (`reassign_unknown`).
pub const REASSIGN_UNKNOWN: &str = "KRISHIV_REASSIGN_UNKNOWN";

/// The class of `400` when `reassign_to` names a `pending` or deactivated principal (`reassign_inactive`).
pub const REASSIGN_INACTIVE: &str = "KRISHIV_REASSIGN_INACTIVE";

/// The class of `400` when `reassign_to` names a team or an agent (`reassign_kind`).
pub const REASSIGN_KIND: &str = "KRISHIV_REASSIGN_KIND";

/// The class of `409` when the new owner is not a member of an owning workspace (`reassign_not_member`); the
/// details' `workspaces` lists them.
pub const REASSIGN_NOT_MEMBER: &str = "KRISHIV_REASSIGN_NOT_MEMBER";

/// The most moved objects a `person.deactivate` record names; its `moved_count` has them all.
const MOVED_NAMED: usize = 100;

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &org::PEOPLE,
        &org::PERSON_ADD,
        &org::PERSON,
        &org::PERSON_UPDATE,
        &org::PERSON_REINVITE,
        &org::PERSON_RESET,
        &org::PERSON_RESET_SECOND,
        &org::PERSON_REVOKE_ALL,
        &org::PERSON_DEACTIVATE,
        &org::PERSON_REACTIVATE,
        &org::PERSON_OWNED,
    ]
}

/// Mounts [`entries`]; the router needs an access check that decides the organization admin role, and the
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
        .mount(&org::PEOPLE, list)?
        .mount(&org::PERSON_ADD, add)?
        .mount(&org::PERSON, get)?
        .mount(&org::PERSON_UPDATE, update)?
        .mount(&org::PERSON_REINVITE, reinvite)?
        .mount(&org::PERSON_RESET, reset)?
        .mount(&org::PERSON_RESET_SECOND, reset_second)?
        .mount(&org::PERSON_REVOKE_ALL, revoke_all)?
        .mount(&org::PERSON_DEACTIVATE, deactivate)?
        .mount(&org::PERSON_REACTIVATE, reactivate)?
        .mount(&org::PERSON_OWNED, owned)
}

/// The person of the path; `404` for one that is not a person id.
fn person_id(path: Result<Path<String>, PathRejection>) -> Result<Uuid, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse::<PersonId>().ok())
        .map(|id| id.as_uuid())
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The `ETag` of `person`; a negative version is a broken row, answered `500` rather than hidden.
fn tag(person: &Person) -> Result<ETag, HttpError> {
    u64::try_from(person.version).map(ETag).map_err(|_| {
        internal(
            Cause::new("person ")
                .plain(&person.id.to_string())
                .words(" has version ")
                .plain(&person.version.to_string()),
        )
    })
}

/// A person with its `ETag`, under `status`.
fn answer(status: StatusCode, person: Person) -> Result<Response, HttpError> {
    let tag = tag(&person)?;
    Ok((status, tag, ApiJson(person)).into_response())
}

/// A refusal as its answer.
fn refusal(refused: Refused) -> HttpError {
    HttpError(match refused {
        Refused::NotFound => ApiError::not_found(),
        Refused::StaleVersion => ApiError::stale_version(),
        Refused::AddressTaken => ApiError::new(
            ErrorCode::Conflict,
            "Someone in your organization already uses this email address.",
        )
        .with_class(PERSON_EMAIL_TAKEN, None)
        .with_hint("If they have not signed in yet, send them a new invitation from the People page."),
        Refused::NotPending => ApiError::new(
            ErrorCode::Conflict,
            "Only people who have not signed in yet can get a new invitation.",
        )
        .with_class(PERSON_NOT_PENDING, None),
        Refused::NotActive => ApiError::new(
            ErrorCode::Conflict,
            "Only active people can have their sign-in reset.",
        )
        .with_class(PERSON_NOT_ACTIVE, None)
        .with_hint(
            "Send someone who has not signed in yet a new invitation from the People page; reactivate a \
             deactivated person first.",
        ),
        Refused::LastAdmin => ApiError::new(
            ErrorCode::Conflict,
            "The organization keeps at least one active admin.",
        )
        .with_class(LAST_ADMIN, None)
        .with_hint("Make another person an organization admin first."),
        Refused::NoWayIn(id, name) => {
            let mut facts = serde_json::Map::new();
            facts.insert(
                "admins".to_owned(),
                serde_json::json!([{ "id": PersonId::from_uuid(id).to_string(), "name": name }]),
            );
            ApiError::new(
                ErrorCode::Conflict,
                "The person would be an organization admin with no way to sign in; `details.admins` names them.",
            )
            .with_class(ADMINS_WOULD_LOSE_ACCESS, None)
            .with_facts(facts)
            .with_hint(
                "Take their organization admin role away first. Once they are active, reset their sign-in; when \
                 they have signed in again, give the role back.",
            )
        }
        Refused::ReassignSelf => reassign_refused(
            REASSIGN_SELF,
            "The new owner is the person being deactivated.",
        ),
        Refused::ReassignUnknown => reassign_refused(
            REASSIGN_UNKNOWN,
            "The new owner is not in your organization.",
        ),
        Refused::ReassignInactive => reassign_refused(
            REASSIGN_INACTIVE,
            "The new owner has not signed in yet or is deactivated. Pick an active person or service principal.",
        ),
        Refused::ReassignKind => reassign_refused(
            REASSIGN_KIND,
            "A team cannot own things. Pick a person or a service principal.",
        ),
        Refused::ReassignNotMember(workspaces) => {
            let mut facts = serde_json::Map::new();
            facts.insert(
                "workspaces".to_owned(),
                serde_json::Value::Array(
                    workspaces
                        .into_iter()
                        .map(|w| serde_json::Value::String(WorkspaceId::from_uuid(w).to_string()))
                        .collect(),
                ),
            );
            ApiError::new(
                ErrorCode::Conflict,
                "The new owner is not a member of every workspace where the person owns objects; nothing moved.",
            )
            .with_class(REASSIGN_NOT_MEMBER, None)
            .with_facts(facts)
            .with_hint("Add the new owner to those workspaces first, or pick another.")
        }
        Refused::Invalid { field, problem } => ApiError::invalid_fields(
            invalid_sentence(field),
            vec![FieldProblem {
                field: field.to_owned(),
                problem,
            }],
        ),
    })
}

/// The sentence of a refused person field: its rule.
fn invalid_sentence(field: &str) -> String {
    match field {
        "email" => format!(
            "The email address must be at most {} bytes, with text on both sides of one @ and no spaces.",
            crate::setup::MAX_EMAIL_BYTES
        ),
        _ => format!(
            "The name must be 1 to {} characters, with no control characters.",
            crate::setup::MAX_NAME_CHARS
        ),
    }
}

/// A `400` on `reassign_to`, with its class.
fn reassign_refused(class: &'static str, message: &str) -> ApiError {
    ApiError::invalid_fields(
        message.to_owned(),
        vec![FieldProblem {
            field: "reassign_to".to_owned(),
            problem: message.to_owned(),
        }],
    )
    .with_class(class, None)
}

/// A database failure of a change.
fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// The record of a change to the person `id` named `name`.
async fn record(
    context: &Context,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    id: Uuid,
    name: &str,
    details: &[(&str, &str)],
) -> Result<(), HttpError> {
    let id = PersonId::from_uuid(id).to_string();
    context
        .record(
            tx,
            entry,
            Object {
                kind: "person",
                id: Some(&id),
                name: Some(name),
            },
            details,
        )
        .await
}

/// `GET /api/v1/org/people`: one page by name, then id.
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Person>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.map(|(name_key, id)| After { name_key, id });
    let page = people::list(api.store(), signed.org_id, after.as_ref(), size)
        .await
        .map_err(|e| store_failure(&e))?;
    Ok(ApiJson(Page {
        items: page.people,
        next_page_token: next_token(page.next.map(|a| (a.name_key, a.id)), &filters),
    }))
}

/// `GET /api/v1/org/people/{person}`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let id = person_id(path)?;
    let found = people::get(api.store(), signed.org_id, id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    answer(StatusCode::OK, found)
}

/// The person `id` as the list shows them, read after the change committed.
async fn reread(api: &AuthApi, org_id: Uuid, id: Uuid) -> Result<Person, HttpError> {
    people::get(api.store(), org_id, id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// `POST /api/v1/org/people`: a `pending` person and their invitation, shown once.
async fn add(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    due: AnswerBy,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewPerson>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    session_only(&context.signed)?;
    let org_id = context.signed.org_id;
    let code = invitation::generate(org_id)?;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        still_admin(tx, &context, None).await?;
        let added = person::add(tx, org_id, &body)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        let id = added.id.as_uuid();
        let invitation = invitation::issue(
            tx,
            org_id,
            id,
            context.signed.principal_id,
            InvitationPurpose::Invite,
            code,
            &api.origin(),
        )
        .await
        .map_err(db)?;
        record(&context, tx, &org::PERSON_ADD, id, &added.name, &[]).await?;
        Ok((added, invitation))
    }
    .await;
    let object = Object {
        kind: "person",
        id: None,
        name: asked_name(&body.name),
    };
    let (added, mut invitation) = context
        .end(attempt, &org::PERSON_ADD, object, &[], made)
        .await?;
    org_mail::send_code(
        &api,
        org_id,
        added.id.as_uuid(),
        context.signed.principal_id,
        Letter::Invitation,
        &mut invitation,
        due,
    )
    .await;
    let tag = tag(&added)?;
    let location = HeaderValue::from_str(&format!("/api/v1/org/people/{}", added.id))
        .map_err(|_| internal("the person's address is not a header value"))?;
    Ok((
        StatusCode::CREATED,
        [(LOCATION, location)],
        tag,
        ApiJson(AddedPerson {
            person: added,
            invitation,
        }),
    )
        .into_response())
}

/// `PATCH /api/v1/org/people/{person}`: a rename.
async fn update(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(patch): ApiJson<PersonPatch>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = person_id(path)?;
    let org_id = context.signed.org_id;
    let person = PersonId::from_uuid(id).to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let renamed = person::rename(tx, org_id, id, &if_match, &patch)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        if let Some(name) = renamed {
            record(&context, tx, &org::PERSON_UPDATE, id, &name, &[]).await?;
        }
        Ok(())
    }
    .await;
    let object = Object {
        kind: "person",
        id: Some(&person),
        name: None,
    };
    context
        .end(attempt, &org::PERSON_UPDATE, object, &[], made)
        .await?;
    answer(StatusCode::OK, reread(&api, org_id, id).await?)
}

/// `POST /api/v1/org/people/{person}:reinvite`: a new code for a `pending` person; the earlier one is void. A person
/// who was deactivated before ([`person::was_deactivated`]) gets no email: the link may open an account that was in use,
/// so it goes only to the admin, as a reset's does.
async fn reinvite(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    (IdempotentRequest(reservation), due): (IdempotentRequest, AnswerBy),
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<ApiJson<OneUseCode>, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    session_only(&context.signed)?;
    let id = person_id(path)?;
    let org_id = context.signed.org_id;
    let code = invitation::generate(org_id)?;
    let person = PersonId::from_uuid(id).to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        still_admin(tx, &context, Some(id)).await?;
        let name = person::pending(tx, org_id, id)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        let was_deactivated = person::was_deactivated(tx, org_id, id).await.map_err(db)?;
        let code = invitation::issue(
            tx,
            org_id,
            id,
            context.signed.principal_id,
            InvitationPurpose::Invite,
            code,
            &api.origin(),
        )
        .await
        .map_err(db)?;
        record(&context, tx, &org::PERSON_REINVITE, id, &name, &[]).await?;
        done_once(tx, reservation.as_ref()).await?;
        Ok((code, was_deactivated))
    }
    .await;
    let object = Object {
        kind: "person",
        id: Some(&person),
        name: None,
    };
    let (mut code, was_deactivated) = context
        .end(attempt, &org::PERSON_REINVITE, object, &[], made)
        .await?;
    if was_deactivated {
        code.email = EmailResult::not_requested();
        return Ok(ApiJson(code));
    }
    org_mail::send_code(
        &api,
        org_id,
        id,
        context.signed.principal_id,
        Letter::Invitation,
        &mut code,
        due,
    )
    .await;
    Ok(ApiJson(code))
}

/// `POST /api/v1/org/people/{person}:reset-credentials`: deletes the person's credentials, sessions, tokens and MCP
/// token ids and makes a reset code, shown once; a second reset voids the first code. The caller themself is
/// `400 reset_self`, `oidc_only` is `409 reset_oidc_only`.
async fn reset(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    frame: (IdempotentRequest, AnswerBy),
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<ApiJson<OneUseCode>, HttpError> {
    let context = Context::new(signed(signed_in)?, request.headers(), peer, recorder);
    reset_sign_in(&api, context, frame, path, request, Reset::All).await
}

/// `POST /api/v1/org/people/{person}:reset-second-step`: the same, but the password and the tokens stay
/// ([`person::reset_second_step`]). A person with no password to keep is `409 reset_no_password`.
async fn reset_second(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    frame: (IdempotentRequest, AnswerBy),
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<ApiJson<OneUseCode>, HttpError> {
    let context = Context::new(signed(signed_in)?, request.headers(), peer, recorder);
    reset_sign_in(&api, context, frame, path, request, Reset::SecondStep).await
}

/// Makes a retry with the same `Idempotency-Key` a `409`: a second code would void the first, which may be on its way by
/// email, and the first cannot be answered again.
async fn done_once(tx: &mut TenantTx, reservation: Option<&Reservation>) -> Result<(), HttpError> {
    idempotency::store_answer(tx, reservation, &StoredAnswer::shown_once())
        .await
        .map_err(HttpError)
}

/// What a reset removes.
#[derive(Clone, Copy)]
enum Reset {
    All,
    SecondStep,
}

/// The person's own address when the admin gave it to email the link to, `None` when no email was asked for; another
/// address is `400`. A stored address is nobody's proof: it may be mistyped or given to someone else since, and the
/// link replaces the person's credentials. So the platform emails it only where the admin says.
async fn address_to_email(
    tx: &mut TenantTx,
    org_id: Uuid,
    id: Uuid,
    asked: &ResetSignIn,
) -> Result<Option<String>, HttpError> {
    let Some(given) = &asked.email_to else {
        return Ok(None);
    };
    let own = person::address(tx, org_id, id).await.map_err(db)?;
    own.filter(|own| same_address(own, given.trim()))
        .map(Some)
        .ok_or_else(|| {
            HttpError(ApiError::invalid_fields(
                "The link is emailed only to the person's own address.",
                vec![FieldProblem {
                    field: "email_to".to_owned(),
                    problem: "is not the address of this person".to_owned(),
                }],
            ))
        })
}

/// Whether two addresses are one mailbox: the domain in any case, the part before it exactly, because a mail server
/// may give `Ana@` and `ana@` to two people.
fn same_address(one: &str, other: &str) -> bool {
    match (one.rsplit_once('@'), other.rsplit_once('@')) {
        (Some((name, domain)), Some((other_name, other_domain))) => {
            name == other_name && domain.eq_ignore_ascii_case(other_domain)
        }
        _ => false,
    }
}

async fn reset_sign_in(
    api: &AuthApi,
    context: Context,
    (IdempotentRequest(reservation), due): (IdempotentRequest, AnswerBy),
    path: Result<Path<String>, PathRejection>,
    request: Request,
    what: Reset,
) -> Result<ApiJson<OneUseCode>, HttpError> {
    let entry = match what {
        Reset::All => &org::PERSON_RESET,
        Reset::SecondStep => &org::PERSON_RESET_SECOND,
    };
    session_only(&context.signed)?;
    let id = person_id(path)?;
    let OptionalJson(asked) = OptionalJson::<ResetSignIn>::from_request(request, &()).await?;
    let org_id = context.signed.org_id;
    let code = invitation::generate(org_id)?;
    let person = PersonId::from_uuid(id).to_string();
    let mut attempt = context.attempt(api).await?;
    let made = async {
        let tx = attempt.tx();
        // The code is for the method read below, so that stays until the commit; in the order of `ways_in`.
        person::lock_admin_bindings(tx, org_id).await.map_err(db)?;
        ways_in::hold_methods(tx, org_id).await.map_err(db)?;
        still_admin(tx, &context, Some(id)).await?;
        if id == context.signed.principal_id {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    "You cannot reset your own sign-in here.",
                )
                .with_class(RESET_SELF, None)
                .with_hint("Change your own credentials on your security page."),
            ));
        }
        if crate::sign_in::methods(tx, org_id).await.map_err(db)? == "oidc_only" {
            // A person who is not there is `404` here too, and leaves no record.
            person::named(tx, org_id, id)
                .await
                .map_err(db)?
                .map_err(refusal)?;
            let message =
                "The organization signs in with OIDC only, so its provider holds the credentials.";
            return Err(HttpError(
                ApiError::new(ErrorCode::Conflict, message)
                    .with_class(RESET_OIDC_ONLY, None)
                    .with_hint("Sign them out everywhere, or deactivate them."),
            ));
        }
        let name = person::active(tx, org_id, id)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        let to = address_to_email(tx, org_id, id, &asked).await?;
        match what {
            Reset::All => person::reset(tx, org_id, id).await.map_err(db)?,
            Reset::SecondStep => {
                if !keeps_a_password(tx, org_id, id).await.map_err(db)? {
                    let method = crate::sign_in::methods(tx, org_id).await.map_err(db)?;
                    let message = if method == crate::sign_in::PASSWORD_METHOD {
                        "This person has no password to keep."
                    } else {
                        "This organization does not sign in with passwords."
                    };
                    return Err(HttpError(
                        ApiError::new(ErrorCode::Conflict, message)
                            .with_class(RESET_NO_PASSWORD, None)
                            .with_hint("Reset their sign-in instead."),
                    ));
                }
                person::reset_second_step(tx, org_id, id)
                    .await
                    .map_err(db)?;
            }
        }
        let code = invitation::issue(
            tx,
            org_id,
            id,
            context.signed.principal_id,
            InvitationPurpose::Reset,
            code,
            &api.origin(),
        )
        .await
        .map_err(db)?;
        let details: &[(&str, &str)] = match to {
            Some(_) => &[("email", "requested")],
            None => &[],
        };
        record(&context, tx, entry, id, &name, details).await?;
        done_once(tx, reservation.as_ref()).await?;
        Ok((code, to))
    }
    .await;
    let object = Object {
        kind: "person",
        id: Some(&person),
        name: None,
    };
    let (mut code, to) = context.end(attempt, entry, object, &[], made).await?;
    let Some(to) = to else {
        code.email = EmailResult::not_requested();
        return Ok(ApiJson(code));
    };
    org_mail::send_code(
        api,
        org_id,
        id,
        context.signed.principal_id,
        Letter::Reset { to },
        &mut code,
        due,
    )
    .await;
    Ok(ApiJson(code))
}

/// Whether the organization signs in with passwords and this person has one.
async fn keeps_a_password(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    if crate::sign_in::methods(conn, org_id).await? != crate::sign_in::PASSWORD_METHOD {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'password')",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(conn)
    .await
}

/// `POST /api/v1/org/people/{person}/sessions:revoke-all`: ends every session, CLI token and waiting sign-in of the
/// person (personal tokens stay, as the person's own sign out everywhere); `204` also when there was none.
async fn revoke_all(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = person_id(path)?;
    let org_id = context.signed.org_id;
    let person = PersonId::from_uuid(id).to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let name = person::any(tx, org_id, id)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        crate::session::end_all(tx, org_id, id)
            .await
            .map_err(crate::own::credential_failure)?;
        record(&context, tx, &org::PERSON_REVOKE_ALL, id, &name, &[]).await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "person",
        id: Some(&person),
        name: None,
    };
    context
        .end(attempt, &org::PERSON_REVOKE_ALL, object, &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/org/people/{person}:deactivate`: the person's sessions, tokens and MCP token ids go and the
/// decision denies them everything; with `reassign_to` what they own moves first ([`person::deactivate`]). The body
/// is JSON (`{}` without a new owner). The caller themself is `400 deactivate_self`, the last active organization
/// admin `409 last_admin`. A person deactivated already is answered as they are with no record, unless objects
/// moved. One record (`person.deactivate`) names the new owner, how many objects moved and the first
/// [`MOVED_NAMED`] of them, and the agents that were suspended because nobody answers for them now.
async fn deactivate(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let body = if bodiless(&headers) {
        Deactivate::default()
    } else {
        let ApiJson(body) = ApiJson::<Deactivate>::from_request(request, &()).await?;
        body
    };
    let id = person_id(path)?;
    let org_id = context.signed.org_id;
    let person = PersonId::from_uuid(id).to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        if id == context.signed.principal_id {
            return Err(HttpError(
                ApiError::new(ErrorCode::InvalidRequest, "You cannot deactivate yourself.")
                    .with_class(DEACTIVATE_SELF, None)
                    .with_hint("Another organization admin can deactivate you."),
            ));
        }
        let done = person::deactivate(
            tx,
            api.owned_kinds(),
            org_id,
            id,
            context.signed.principal_id,
            body.reassign_to.as_deref(),
        )
        .await
        .map_err(|e| store_failure(&e))?
        .map_err(refusal)?;
        let moved = done
            .moved
            .as_ref()
            .filter(|moved| !moved.objects.is_empty());
        if done.changed || moved.is_some() {
            let (owner, objects) = moved.map_or((None, String::new()), |moved| {
                let owner = if moved.service {
                    ServicePrincipalId::from_uuid(moved.owner).to_string()
                } else {
                    PersonId::from_uuid(moved.owner).to_string()
                };
                let objects = moved
                    .objects
                    .iter()
                    .take(MOVED_NAMED)
                    .map(|(workspace, object)| {
                        format!(
                            "{}/{}/{}",
                            WorkspaceId::from_uuid(*workspace),
                            object.kind,
                            object_id(&object.kind, object.id)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                (Some(owner), objects)
            });
            let count = moved.map_or(0, |m| m.objects.len()).to_string();
            let mut details: Vec<(&str, &str)> = match owner.as_deref() {
                Some(owner) => vec![
                    ("reassigned_to", owner),
                    ("moved_count", count.as_str()),
                    ("moved", objects.as_str()),
                ],
                None => Vec::new(),
            };
            let agents = agent::suspended_details(&done.suspended_agents);
            if let Some((count, ids)) = &agents {
                details.extend([
                    ("suspended_count", count.as_str()),
                    ("suspended_agents", ids.as_str()),
                ]);
            }
            record(
                &context,
                tx,
                &org::PERSON_DEACTIVATE,
                id,
                &done.name,
                &details,
            )
            .await?;
        }
        Ok(())
    }
    .await;
    let object = Object {
        kind: "person",
        id: Some(&person),
        name: None,
    };
    context
        .end(attempt, &org::PERSON_DEACTIVATE, object, &[], made)
        .await?;
    answer(StatusCode::OK, reread(&api, org_id, id).await?)
}

/// The id of an owned object as the API writes it: with its kind's prefix when the kind has one
/// ([`IdKind::named`]), else the plain id.
fn object_id(kind: &str, id: Uuid) -> String {
    IdKind::named(kind).map_or_else(|| id.to_string(), |k| k.format(id))
}

/// `POST /api/v1/org/people/{person}:reactivate`: a deactivated person is `active` again ([`person::reactivate`]);
/// their old sessions and tokens stay deleted. Any other state is answered as it is, with no record. An address
/// another person took meanwhile is `409` [`PERSON_EMAIL_TAKEN`], and an organization admin who would have no way to
/// sign in is `409` [`ADMINS_WOULD_LOSE_ACCESS`].
async fn reactivate(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = person_id(path)?;
    let org_id = context.signed.org_id;
    let person = PersonId::from_uuid(id).to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let (name, changed) = person::reactivate(tx, org_id, id, context.signed.principal_id)
            .await
            .map_err(|e| store_failure(&e))?
            .map_err(refusal)?;
        if changed {
            record(&context, tx, &org::PERSON_REACTIVATE, id, &name, &[]).await?;
        }
        Ok(())
    }
    .await;
    let object = Object {
        kind: "person",
        id: Some(&person),
        name: None,
    };
    context
        .end(attempt, &org::PERSON_REACTIVATE, object, &[], made)
        .await?;
    answer(StatusCode::OK, reread(&api, org_id, id).await?)
}

/// `GET /api/v1/org/people/{person}/owned`: every live object of the registered kinds the person owns
/// ([`AuthApi::with_owned_kinds`]), by workspace, kind and id, in one page (the list is the reassignment's, so it
/// is not cut). An unknown person is `404`.
async fn owned(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<ApiJson<Page<OwnedObject>>, HttpError> {
    let signed = signed(signed_in)?;
    let id = person_id(path)?;
    let org_id = signed.org_id;
    let mut tx = open(&api, org_id).await?;
    person::named(&mut tx, org_id, id)
        .await
        .map_err(db)?
        .map_err(refusal)?;
    let objects = person::owned_objects(&mut tx, api.owned_kinds(), org_id, id)
        .await
        .map_err(db)?;
    tx.rollback().await.map_err(|e| store_failure(&e))?;
    Ok(ApiJson(Page {
        items: objects
            .into_iter()
            .map(|(workspace, object)| OwnedObject {
                workspace: WorkspaceId::from_uuid(workspace),
                id: object_id(&object.kind, object.id),
                kind: object.kind,
                name: object.name,
            })
            .collect(),
        next_page_token: None,
    }))
}
