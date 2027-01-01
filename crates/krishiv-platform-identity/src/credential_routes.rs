// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the caller's own credentials (ID1-m): `GET /api/v1/me/credentials` ([`me::CREDENTIALS`]),
//! `DELETE /api/v1/me/credentials/{credential}` ([`me::CREDENTIAL_DELETE`]), `POST
//! /api/v1/me/credentials/{credential}:rename` ([`me::CREDENTIAL_RENAME`]) and `POST
//! /api/v1/me/credentials/password:change` ([`me::PASSWORD_CHANGE`]). The work is [`crate::credential`]'s and
//! [`crate::password_change`]'s; this module reads the request, writes the audit record in the change's
//! transaction and answers.
//!
//! A credential is changed only from a console session (section 3): a token is `403` [`SESSION_REQUIRED`]. Another
//! person's credential, and an id that is no credential, is `404`. The delete that would leave the person no way in
//! that the organization's `sign_in.methods` takes is `409` [`LAST_SECOND_STEP`]; a password or the recovery codes
//! renamed is `400` [`NOT_RENAMABLE`]; a wrong current password is `400` [`WRONG_PASSWORD`] (not `401`, which the
//! console reads as signed out). `password:change` is rate-limited as `/auth/password` is: per peer address and
//! per person.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed as Change, Recorder};
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, MountError};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::{ApiError, CredentialId, ErrorCode};

use crate::authn::Signed;
use crate::credential::{self, CredentialError, DeleteRefused, RenameRefused};
use crate::me::{self, CredentialKind};
use crate::own::{Context, credential_failure, open, session_ended, session_required, signed};
use crate::password_change::{self, ChangeError};
use crate::routes::{AuthApi, PASSWORD_SIGN_IN_OFF, commit, field, store_failure};

pub use crate::own::SESSION_REQUIRED;

/// The class of `400` when `password:change`'s `current` is not the caller's password.
pub const WRONG_PASSWORD: &str = "KRISHIV_WRONG_PASSWORD";

/// The class of `409` when a delete would leave the person no way in that the organization's `sign_in.methods`
/// takes (section 6a rule 1a).
pub const LAST_SECOND_STEP: &str = "KRISHIV_LAST_SECOND_STEP";

/// The class of `400` when a password or the recovery codes, which carry no name, are renamed.
pub const NOT_RENAMABLE: &str = "KRISHIV_NOT_RENAMABLE";

/// Mounts the four routes (in [`crate::own::entries`]); the router needs an access check first (the `/me/` entries need a grant).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_me<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&me::CREDENTIALS, list)?
        .mount(&me::PASSWORD_CHANGE, change_password)?
        .mount(&me::CREDENTIAL_DELETE, delete)?
        .mount(&me::CREDENTIAL_RENAME, rename)
}

/// The record's object: the credential, by its kind.
fn object<'a>(kind: &'static str, id: &'a str) -> Object<'a> {
    Object {
        kind,
        id: Some(id),
        name: None,
    }
}

/// The record's name of a credential kind.
const fn kind_text(kind: CredentialKind) -> &'static str {
    match kind {
        CredentialKind::Password => "password",
        CredentialKind::Passkey => "passkey",
        CredentialKind::Totp => "totp",
        CredentialKind::Recovery => "recovery",
    }
}

/// The credential id of a path, else `404`.
fn credential_id(
    path: Result<Path<String>, PathRejection>,
) -> Result<(CredentialId, String), HttpError> {
    let Path(text) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let id: CredentialId = text.parse().map_err(|_| HttpError(ApiError::not_found()))?;
    let text = id.to_string();
    Ok((id, text))
}

/// `GET /api/v1/me/credentials`: the caller's credentials, never a secret (a service principal has none).
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
) -> Result<ApiJson<me::Credentials>, HttpError> {
    let signed = signed(signed_in)?;
    let mut tx = open(&api, signed.org_id).await?;
    let items = credential::list(&mut tx, signed.org_id, signed.principal_id)
        .await
        .map_err(credential_failure)?;
    commit(tx).await?;
    Ok(ApiJson(items))
}

/// `DELETE /api/v1/me/credentials/{credential}`.
async fn delete(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    if context.signed.session().is_none() {
        return Err(session_required());
    }
    let (id, text) = credential_id(path)?;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let kind = match credential::delete(
            tx,
            context.signed.org_id,
            context.signed.principal_id,
            context.signed.presented,
            id,
        )
        .await
        .map_err(credential_failure)?
        {
            Ok(kind) => kind,
            Err(DeleteRefused::NotFound) => return Err(HttpError(ApiError::not_found())),
            Err(DeleteRefused::SessionRequired) => return Err(session_required()),
            Err(DeleteRefused::LastSecondStep) => {
                return Err(HttpError(
                    ApiError::new(
                        ErrorCode::Conflict,
                        "Deleting this credential would leave you no way to sign in that the organization takes.",
                    )
                    .with_class(LAST_SECOND_STEP, None)
                    .with_hint("Add another passkey or one-time code first."),
                ));
            }
        };
        context
            .record(
                tx,
                &me::CREDENTIAL_DELETE,
                object("credential", &text),
                &[("kind", kind_text(kind))],
            )
            .await?;
        Ok(())
    }
    .await;
    context
        .end(
            attempt,
            &me::CREDENTIAL_DELETE,
            object("credential", &text),
            &[],
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/v1/me/credentials/{credential}:rename`.
async fn rename(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<me::CredentialRename>,
) -> Result<ApiJson<me::Credential>, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    if context.signed.session().is_none() {
        return Err(session_required());
    }
    let (id, text) = credential_id(path)?;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let renamed = match credential::rename(
            tx,
            context.signed.org_id,
            context.signed.principal_id,
            context.signed.presented,
            id,
            &body.name,
        )
        .await
        .map_err(credential_failure)?
        {
            Ok(renamed) => renamed,
            Err(RenameRefused::NotFound) => return Err(HttpError(ApiError::not_found())),
            Err(RenameRefused::SessionRequired) => return Err(session_required()),
            Err(RenameRefused::NotRenamable) => {
                return Err(HttpError(
                    ApiError::new(
                        ErrorCode::InvalidRequest,
                        "A password and the recovery codes carry no name.",
                    )
                    .with_class(NOT_RENAMABLE, None)
                    .with_hint("Name a passkey or the one-time code app."),
                ));
            }
            Err(RenameRefused::Name(why)) => {
                return Err(field("name", why, "The name is not accepted."));
            }
        };
        let kind = kind_text(renamed.kind);
        let name = renamed.name.as_deref().unwrap_or_default();
        context
            .record(
                tx,
                &me::CREDENTIAL_RENAME,
                Object {
                    kind: "credential",
                    id: Some(&text),
                    name: Some(name),
                },
                &[("kind", kind)],
            )
            .await?;
        Ok(renamed)
    }
    .await;
    let renamed = context
        .end(
            attempt,
            &me::CREDENTIAL_RENAME,
            object("credential", &text),
            &[],
            made,
        )
        .await?;
    Ok(ApiJson(renamed))
}

/// The answer of a password change that changed nothing.
fn change_refusal(error: ChangeError) -> HttpError {
    match error {
        ChangeError::PasswordSignInOff => HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "Your organization does not sign in with a password. Use the other way to sign in.",
            )
            .with_class(PASSWORD_SIGN_IN_OFF, None),
        ),
        ChangeError::WrongPassword => HttpError(
            ApiError::new(ErrorCode::InvalidRequest, "The current password is wrong.")
                .with_class(WRONG_PASSWORD, None)
                .with_hint("Type the password you sign in with now."),
        ),
        ChangeError::SessionEnded => session_ended(),
        ChangeError::Credential(CredentialError::PasswordTooShort) => field(
            "new",
            format!(
                "is shorter than {} characters",
                credential::password::MIN_PASSWORD_CHARS
            ),
            "The new password is not accepted.",
        ),
        ChangeError::Credential(CredentialError::PasswordTooLong) => field(
            "new",
            format!(
                "is longer than {} bytes",
                credential::password::MAX_PASSWORD_BYTES
            ),
            "The new password is not accepted.",
        ),
        ChangeError::Credential(CredentialError::PasswordBlank) => {
            field("new", "is only spaces", "The new password is not accepted.")
        }
        ChangeError::Credential(e) => credential_failure(e),
        ChangeError::Store(e) => store_failure(&e),
    }
}

/// `POST /api/v1/me/credentials/password:change`: the new password replaces the old, every other session and CLI
/// token of the caller ends, and this session stays.
async fn change_password(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<me::PasswordChange>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    let Some(this_session) = context.signed.session() else {
        return Err(session_required());
    };
    let principal = context.principal();
    let limits = api.limits();
    let path = me::PASSWORD_CHANGE.path;
    if let Err(refused) = limits
        .peer(path, context.from.address)
        .and_then(|_| limits.address(path, &principal))
    {
        return Ok(refused.into_response());
    }
    let on = Change {
        table: RecordTable::Organization,
        object: object("principal", &principal),
        changes: &[],
        details: &[("kind", "password")],
        compute_id: None,
    };
    let changed = match password_change::change(
        api.store(),
        context.signed.org_id,
        context.signed.principal_id,
        this_session,
        body.current.expose(),
        body.new.expose(),
    )
    .await
    {
        Ok(changed) => changed,
        Err(error) => {
            let attempt = context.attempt(&api).await?;
            return Err(attempt
                .failed(
                    &context.recorder,
                    &me::PASSWORD_CHANGE,
                    &on,
                    change_refusal(error),
                )
                .await);
        }
    };
    let mut tx = changed.tx;
    let credential = changed.credential_id.to_string();
    let ended = changed.ended.to_string();
    context
        .record(
            &mut tx,
            &me::PASSWORD_CHANGE,
            object("credential", &credential),
            &[("kind", "password"), ("ended", &ended)],
        )
        .await?;
    commit(tx).await?;
    // A password that changes forgets the person's failed tries.
    limits.succeeded(path, &principal);
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_password_change_says_what_to_do() {
        for (error, code, message) in [
            (
                ChangeError::PasswordSignInOff,
                ErrorCode::PermissionDenied,
                "Your organization does not sign in with a password. Use the other way to sign in.",
            ),
            (
                ChangeError::WrongPassword,
                ErrorCode::InvalidRequest,
                "The current password is wrong.",
            ),
            (
                ChangeError::SessionEnded,
                ErrorCode::Unauthenticated,
                "Sign in to continue.",
            ),
            (
                ChangeError::Credential(CredentialError::PasswordTooShort),
                ErrorCode::InvalidRequest,
                "The new password is not accepted.",
            ),
            (
                ChangeError::Credential(CredentialError::PasswordTooLong),
                ErrorCode::InvalidRequest,
                "The new password is not accepted.",
            ),
            (
                ChangeError::Credential(CredentialError::PasswordBlank),
                ErrorCode::InvalidRequest,
                "The new password is not accepted.",
            ),
        ] {
            let HttpError(refused) = change_refusal(error);
            assert_eq!((refused.code(), refused.message()), (code, message));
        }
    }
}
