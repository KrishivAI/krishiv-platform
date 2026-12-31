// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's mail server: `GET`, `PUT` and `DELETE /api/v1/org/mail` ([`org::MAIL`], [`org::MAIL_PUT`],
//! [`org::MAIL_DELETE`]) and `POST /api/v1/org/mail:test` ([`org::MAIL_TEST`]), over [`crate::org_mail`].
//!
//! **Who.** An organization admin, and for a change or a test only in a console session (`403 session_required` for a
//! token): whoever chooses the mail server receives the links that make credentials.
//!
//! **The password** goes in and never comes out: a read says `has_password`. A `PUT` with a user name and no password
//! keeps the stored one only while host, port and user name stay the same, else it is `400`: a kept password would
//! be handed to a server it was not set for.
//!
//! **The test** goes to the caller's own address and takes no other, so it cannot be used to write to anyone.
//!
//! **Versions** start at 1 and never repeat: a deleted server leaves its version behind. `PUT` and `DELETE` take
//! `If-Match` (`412` on another version; `"0"` is an organization that has no server now).

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{FromRef, State};
use axum::http::header::IF_MATCH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::{ApiJson, ApiRouter, ETag, HttpError, IfMatch, MountError, RouteEntry};
use krishiv_platform_mail::Server;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, Secret};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::authn::Signed;
use crate::org::{self, EmailReason, EmailResult, MailServer, NewMailServer};
use crate::org_mail::{self, OrgMailer, PasswordOf, Row};
use crate::own::{Context, open, session_only, signed};
use crate::person;
use crate::routes::{AuthApi, commit, internal, store_failure};

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &org::MAIL,
        &org::MAIL_PUT,
        &org::MAIL_DELETE,
        &org::MAIL_TEST,
    ]
}

/// Mounts [`entries`]; the router needs an access check that decides the organization admin role and the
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
        .mount(&org::MAIL, get)?
        .mount(&org::MAIL_PUT, put)?
        .mount(&org::MAIL_DELETE, delete)?
        .mount(&org::MAIL_TEST, test)
}

fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// The install's mailer, or `503` without one.
fn mailer(api: &AuthApi) -> Result<&OrgMailer, HttpError> {
    api.mailer().ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unavailable,
            "Email is not available on this install.",
        ))
    })
}

/// The `503` of a password on an install whose secrets store does not answer.
fn no_seal(cause: Cause) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "A mail password cannot be stored on this install.",
        )
        .with_hint("It needs the secrets store. Ask the operator to set a root key, or use a mail server that asks for no password.")
        .with_cause(cause),
    )
}

fn invalid(problems: Vec<FieldProblem>) -> HttpError {
    HttpError(ApiError::invalid_fields(
        "The mail server is not accepted.",
        problems,
    ))
}

fn missing_password() -> HttpError {
    invalid(vec![FieldProblem {
        field: "password".to_owned(),
        problem: "must be given with a new host, port or user name".to_owned(),
    }])
}

/// The server with its `ETag`; a row this program cannot read is answered `500`.
fn answer(row: Row) -> Result<Response, HttpError> {
    let broken = || internal(Cause::new("the organization's mail server cannot be read"));
    let shown: MailServer = row.shown().ok_or_else(broken)?;
    let tag = u64::try_from(shown.version)
        .map(ETag)
        .map_err(|_| broken())?;
    Ok((tag, ApiJson(shown)).into_response())
}

/// `GET /api/v1/org/mail`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let mut tx = open(&api, signed.org_id).await?;
    let row = org_mail::read(&mut tx, signed.org_id).await.map_err(db)?;
    commit(tx).await?;
    answer(row.ok_or_else(|| HttpError(ApiError::not_found()))?)
}

/// The organization's row, locked and made when it is not there: the version of its server, 0 without one.
async fn locked(conn: &mut PgConnection, org_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query("INSERT INTO org_mail (org_id) VALUES ($1) ON CONFLICT (org_id) DO NOTHING")
        .bind(org_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query_scalar(
        "SELECT CASE WHEN host IS NULL THEN 0 ELSE version END FROM org_mail WHERE org_id = $1 FOR UPDATE",
    )
        .bind(org_id)
        .fetch_one(conn)
        .await
}

/// Refuses a caller who is no longer an active organization admin: the access check ran before this transaction, and
/// whoever sets the server gets the links that are sent through it. `403`, as the access check answers it.
async fn still_admin(conn: &mut PgConnection, context: &Context) -> Result<(), HttpError> {
    let caller = &context.signed;
    if person::holds_admin(conn, caller.org_id, caller.principal_id)
        .await
        .map_err(db)?
    {
        return Ok(());
    }
    Err(HttpError(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "Only an organization admin can do this.",
        )
        .with_hint("Ask an organization admin."),
    ))
}

fn matches(if_match: &IfMatch, version: i64) -> Result<(), HttpError> {
    if_match
        .check(u64::try_from(version).unwrap_or_default())
        .map_err(|_| HttpError(ApiError::stale_version()))
}

/// The details of a record: where the mail goes and as whom, never the password.
fn details<'a>(server: &'a Server, port: &'a str) -> Vec<(&'static str, &'a str)> {
    let mut details = vec![
        ("host", server.host.as_str()),
        ("port", port),
        ("encryption", server.encryption.as_str()),
        ("from_address", server.from_address.as_str()),
    ];
    if let Some((username, _)) = &server.login {
        details.push(("username", username));
    }
    details
}

const fn object(host: Option<&str>) -> Object<'_> {
    Object {
        kind: "org_mail",
        id: Some("mail"),
        name: host,
    }
}

/// `PUT /api/v1/org/mail`.
async fn put(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewMailServer>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    session_only(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let mailer = mailer(&api)?;
    let org_id = context.signed.org_id;
    let keeps = body.username.is_some() && body.password.is_none();
    if body.username.is_none() && body.password.is_some() {
        return Err(invalid(vec![FieldProblem {
            field: "username".to_owned(),
            problem: "must be given with a password".to_owned(),
        }]));
    }
    // One spelling, so the password's binding and the operator's list of hosts compare equal.
    let host = body.host.trim_end_matches('.').to_ascii_lowercase();
    let server = Server {
        host,
        port: body.port,
        encryption: body.encryption,
        // A kept password was checked when it was set; the word stands in for it in the checks below only.
        login: body
            .username
            .map(|name| (name, body.password.unwrap_or_else(|| Secret::new("kept")))),
        from_address: body.from_address,
        from_name: body.from_name,
    };
    let problems = server.problems(mailer.sender().clear_text_allowed(&server.host));
    if !problems.is_empty() {
        return Err(invalid(
            problems
                .into_iter()
                .map(|p| FieldProblem {
                    field: p.field.to_owned(),
                    problem: p.problem,
                })
                .collect(),
        ));
    }
    // Before the change's transaction opens: the secrets store takes its own connection.
    let sealed = match &server.login {
        Some((username, password)) if !keeps => {
            let of = PasswordOf {
                org_id,
                host: &server.host,
                port: server.port,
                username,
            };
            let sealer = mailer
                .sealer()
                .ok_or_else(|| no_seal(Cause::new("the install has no root key")))?;
            Some(sealer.seal(of, password).await.map_err(|e| no_seal(e.0))?)
        }
        _ => None,
    };
    let port = server.port.to_string();
    let details = details(&server, &port);
    let username = server.login.as_ref().map(|(name, _)| name.as_str());
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        still_admin(tx, &context).await?;
        matches(&if_match, locked(tx, org_id).await.map_err(db)?)?;
        let sealed = if keeps {
            let stored = org_mail::read(tx, org_id).await.map_err(db)?;
            let same = stored.filter(|row| {
                row.host == server.host
                    && row.port == i32::from(server.port)
                    && row.username.as_deref() == username
            });
            Some(
                same.and_then(|row| row.password)
                    .ok_or_else(missing_password)?,
            )
        } else {
            sealed
        };
        sqlx::query(
            "UPDATE org_mail SET host = $2, port = $3, encryption = $4, username = $5, password = $6, \
                    from_address = $7, from_name = $8, version = version + 1, set_by = $9, set_at = now() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(&server.host)
        .bind(i32::from(server.port))
        .bind(server.encryption.as_str())
        .bind(username)
        .bind(sealed)
        .bind(&server.from_address)
        .bind(&server.from_name)
        .bind(context.signed.principal_id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        context
            .record(tx, &org::MAIL_PUT, object(Some(&server.host)), &details)
            .await?;
        org_mail::read(tx, org_id)
            .await
            .map_err(db)?
            .ok_or_else(|| HttpError(ApiError::not_found()))
    }
    .await;
    let row = context
        .end(
            attempt,
            &org::MAIL_PUT,
            object(Some(&server.host)),
            &details,
            made,
        )
        .await?;
    answer(row)
}

/// `DELETE /api/v1/org/mail`.
async fn delete(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    session_only(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        still_admin(tx, &context).await?;
        let version = locked(tx, org_id).await.map_err(db)?;
        let row = org_mail::read(tx, org_id)
            .await
            .map_err(db)?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        matches(&if_match, version)?;
        sqlx::query(
            "UPDATE org_mail SET host = NULL, port = NULL, encryption = NULL, username = NULL, password = NULL, \
                    from_address = NULL, from_name = NULL, version = version + 1, set_by = $2, set_at = now() \
             WHERE org_id = $1",
        )
        .bind(org_id)
        .bind(context.signed.principal_id)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
        context
            .record(tx, &org::MAIL_DELETE, object(Some(&row.host)), &[])
            .await
    }
    .await;
    context
        .end(attempt, &org::MAIL_DELETE, object(None), &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The answer of a test, as a retry with its key gets it.
fn stored(result: EmailResult) -> Result<serde_json::Value, HttpError> {
    serde_json::to_value(result).map_err(|_| internal("the result of an email is not JSON"))
}

/// `POST /api/v1/org/mail:test`. An email cannot be taken back, so what must be true of it is committed first: the
/// email of the day, its record, and under an `Idempotency-Key` the answer that its end is not known. A client that
/// goes away leaves no email without its record, and a retry sends no second one.
async fn test(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
) -> Result<ApiJson<EmailResult>, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    session_only(&context.signed)?;
    let mailer = mailer(&api)?;
    let org_id = context.signed.org_id;
    let unknown = EmailResult::failed(EmailReason::Timeout);
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        still_admin(tx, &context).await?;
        let (organization, address): (String, Option<String>) = sqlx::query_as(
            "SELECT o.name, p.email FROM principals p JOIN organizations o ON o.id = p.org_id \
             WHERE p.org_id = $1 AND p.id = $2",
        )
        .bind(org_id)
        .bind(context.signed.principal_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        let address = address.ok_or_else(|| internal("a signed-in person has no address"))?;
        let (row, stopped) = match mailer.reserve(tx, org_id).await.map_err(db)? {
            Ok(row) => (row, None),
            Err(stopped) => {
                let row = org_mail::read(tx, org_id).await.map_err(db)?;
                let row = row.ok_or_else(|| HttpError(ApiError::not_found()))?;
                (row, Some(stopped))
            }
        };
        let port = row.port.to_string();
        let mut details = vec![
            ("host", row.host.as_str()),
            ("port", port.as_str()),
            ("encryption", row.encryption.as_str()),
            ("from_address", row.from_address.as_str()),
            (
                "outcome",
                stopped.map_or("attempted", |s| s.outcome.as_str()),
            ),
        ];
        if let Some(username) = &row.username {
            details.push(("username", username));
        }
        context
            .record(tx, &org::MAIL_TEST, object(Some(&row.host)), &details)
            .await?;
        let answer = StoredAnswer::new(StatusCode::OK, stored(stopped.unwrap_or(unknown))?);
        idempotency::store_answer(tx, reservation.as_ref(), &answer)
            .await
            .map_err(HttpError)?;
        Ok((row, stopped, org_mail::test_letter(&organization, address)))
    }
    .await;
    let (row, stopped, letter) = context
        .end(attempt, &org::MAIL_TEST, object(None), &[], made)
        .await?;
    if let Some(stopped) = stopped {
        return Ok(ApiJson(stopped));
    }
    let result = mailer.deliver(org_id, row, &letter).await;
    if let Some(reservation) = &reservation
        && let Err(error) = keep(&api, org_id, reservation, result).await
    {
        // The email is out: its result is answered, and a retry gets the answer that the end is not known.
        let cause = error.0.cause().map_or("no cause", Cause::as_str);
        tracing::warn!(%cause, "the result of a test email was not kept for a retry");
    }
    Ok(ApiJson(result))
}

/// Gives a retry the `result` of the test that `reservation` stands for.
async fn keep(
    api: &AuthApi,
    org_id: Uuid,
    reservation: &Reservation,
    result: EmailResult,
) -> Result<(), HttpError> {
    let mut tx = open(api, org_id).await?;
    idempotency::replace_answer(&mut tx, reservation, &stored(result)?)
        .await
        .map_err(HttpError)?;
    commit(tx).await
}
