// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../volumes/{vol}:credentials` (`get_volume_credentials`): a short-lived key of the object store for one
//! folder, or one file, of a volume.
//!
//! - **The rights.** The gate asks `read` on the volume; for a key that writes or deletes, the handler asks `write`
//!   ([`HoldsCheck`]), and only a person or a service principal gets one, as every write of a file.
//! - **The place.** The prefix is a path inside the volume. The volume's own `.staging/` and `.versions/` are refused
//!   here, and denied in the key's own policy when it covers the whole volume.
//! - **The quota.** A volume whose schema is over its limit gives no key that writes, and still one that deletes.
//!   What a key writes afterwards is not capped: a policy cannot count bytes.
//! - **What is kept.** The store's recorder writes one `vended_keys` row before the key goes out. The key is in no
//!   audit record or log, and the answer is not stored under an `Idempotency-Key`: a repeat asks again.
//! - **A refusal** leaves a `denied` record (`records::denied`). So does a prefix that is no path of a volume. A body that is
//!   not the request's shape and a `404` leave none.
//!
//! Only a store in key mode `sts` cuts keys for clients: the other modes' key is the install's own.
//!
//! A file whose copy is still pending has its bytes at a staged key, so a key on its path does not reach them yet.

use std::fmt;
use std::sync::Arc;

use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_ext::storage::{
    AccessMode, Caller as KeyCaller, KeyGrant, KeyMode, KeyRequest, Prefix, StorageBackend,
    StorageError, VendedKey,
};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, VolumeId, WorkspaceId};

use crate::quota::{self, SchemaRoom};
use crate::volumes::FilePath;
use crate::volumes::api::{CredentialsAnswer, CredentialsMode, CredentialsRequest};
use crate::volumes::files;
use crate::volumes::handles;
use crate::volumes::records;
use crate::volumes::route::{Files, failed, field_path_refusal, principal, refused, writable};
use crate::volumes::upload_route::{
    Call, NO_PUBLIC_ADDRESS_HINT, internal, over_quota, storage_refusal, to_its_end, unavailable,
};

/// The error class of a key that is not given: its place is not one a client may have, or the store refused it.
pub const KEY_REFUSED_CLASS: &str = "KRISHIV_STORAGE_KEY_REFUSED";

/// The error class of an install whose object store gives clients no keys.
pub const KEYS_UNAVAILABLE_CLASS: &str = "KRISHIV_STORAGE_KEYS_UNAVAILABLE";

/// `POST /api/v1/w/{ws}/volumes/{vol}:credentials`.
pub static CUT_CREDENTIALS: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/volumes/{vol}:credentials",
    Credential::Needs {
        verb: "read",
        resource_kind: "volume",
    },
    Audit::Action("volume.credentials"),
)
.records_own_denials()
.phase(2)
.doc(Doc {
    operation_id: "get_volume_credentials",
    summary: "Gives a short-lived key of the object store for one folder or file of a volume. A key that writes or \
              deletes needs `write` on the volume.",
    request: Some(schema::<CredentialsRequest>),
    answers: &[
        Answer::json(200, "The key.", schema::<CredentialsAnswer>),
        Answer::empty(409, "This install's object store gives no keys to clients."),
    ],
});

/// What the credentials route needs beside the store: the check of `write`, and where clients reach the bucket.
#[derive(Clone)]
pub struct ClientKeys {
    /// Answers whether the caller holds `write` on the volume.
    pub holds: Arc<dyn HoldsCheck>,
    /// The address clients reach the object store at, if it is set.
    pub endpoint: Option<String>,
    /// The store's region.
    pub region: String,
    /// The bucket the volumes are in.
    pub bucket: String,
}

impl fmt::Debug for ClientKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientKeys")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

/// The volume and the caller, read in one transaction.
struct Asked {
    location: String,
    kind: String,
    /// The caller's id as a key's record names it.
    principal_id: String,
    room: Option<SchemaRoom>,
    volume_kind: String,
}

impl CredentialsMode {
    const fn access(self) -> AccessMode {
        match self {
            Self::Read => AccessMode::Read,
            Self::WriteFiles => AccessMode::WriteFiles,
            Self::DeleteFiles => AccessMode::DeleteFiles,
        }
    }

    /// The verb the caller must hold on the volume.
    const fn verb(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::WriteFiles | Self::DeleteFiles => "write",
        }
    }
}

impl<B: StorageBackend> Files<B> {
    async fn credentials(
        &self,
        call: &Call,
        body: CredentialsRequest,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let error = match self.cut_credentials(call, &body).await {
            Ok(answer) => return Ok(Json(answer).into_response()),
            Err(error) => error,
        };
        let reason = match (error.code(), error.class()) {
            (_, Some(KEY_REFUSED_CLASS)) => KEY_REFUSED_CLASS,
            (
                code @ (ErrorCode::InvalidRequest
                | ErrorCode::PermissionDenied
                | ErrorCode::QuotaExceeded
                | ErrorCode::RateLimited),
                _,
            ) => code.as_str(),
            _ => return Err(error),
        };
        // The key is refused whether or not its record can be written; without the record the answer is that failure.
        records::denied(
            &self.store,
            call,
            recorder,
            &CUT_CREDENTIALS,
            body.mode.verb(),
            reason,
        )
        .await?;
        Err(error)
    }

    async fn cut_credentials(
        &self,
        call: &Call,
        body: &CredentialsRequest,
    ) -> Result<CredentialsAnswer, ApiError> {
        let asked = self.asked(call).await?;
        if body.mode != CredentialsMode::Read
            && !matches!(asked.kind.as_str(), "person" | "service")
        {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Only a person or a service principal writes files.",
            ));
        }
        // Without the check of `write` no key goes out, one that reads neither.
        let (Some(keys), KeyMode::Sts) = (&self.keys, self.backend.key_mode()) else {
            return Err(no_keys());
        };
        if body.mode != CredentialsMode::Read {
            // No transaction is open here: the check opens one of its own.
            let params = [
                (
                    "ws".to_owned(),
                    WorkspaceId::from_uuid(call.workspace_id).to_string(),
                ),
                (
                    "vol".to_owned(),
                    VolumeId::from_uuid(call.volume_id).to_string(),
                ),
            ];
            if !keys
                .holds
                .holds(&call.caller, body.mode.verb(), "volume", &params)
                .await?
            {
                return Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "You do not have the access this needs.",
                )
                .with_hint("Ask an admin of the workspace or the organization."));
            }
        }
        if body.mode != CredentialsMode::Read {
            writable(&asked.volume_kind)?;
        }
        let endpoint = keys.endpoint.clone().ok_or_else(no_public_address)?;
        let prefix = key_prefix(&asked.location, &body.prefix)?;
        if body.mode == CredentialsMode::WriteFiles
            && let Some(room) = &asked.room
        {
            room.admit(1).map_err(|over| over_quota(&over))?;
        }
        let request = KeyRequest {
            org_id: call.caller.org_id.to_string(),
            workspace_id: call.workspace_id.to_string(),
            principal_id: asked.principal_id,
            object_id: VolumeId::from_uuid(call.volume_id).to_string(),
            prefix: prefix.clone(),
            mode: body.mode.access(),
            caller: KeyCaller::Client,
            member_id: None,
            support_id: call.support_id.clone(),
        };
        match self.backend.cut_key(&request).await {
            Ok(KeyGrant::Key(key)) => answer(keys, endpoint, &prefix, key),
            Ok(KeyGrant::None) => Err(no_keys()),
            Err(error) => Err(key_refusal(&error)),
        }
    }

    async fn asked(&self, call: &Call) -> Result<Asked, ApiError> {
        let id = call.caller.principal_id;
        let mut tx = self
            .store
            .workspace(call.caller.org_id, call.workspace_id)
            .await
            .map_err(failed)?;
        let volume = files::volume_at(&mut tx, call.volume_id)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        let (kind, name): (String, String) =
            sqlx::query_as("SELECT kind, name FROM principals WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed)?
                .ok_or_else(ApiError::not_found)?;
        let room = quota::read_of(&mut tx, call.volume_id)
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(Asked {
            location: volume.location,
            volume_kind: volume.volume_kind,
            principal_id: principal(id, &kind, name).map_err(failed)?.id,
            kind,
            room,
        })
    }
}

/// The key's prefix in the store: `asked` is empty for the whole volume, ends in `/` for a folder, and is one exact
/// file otherwise.
fn key_prefix(location: &str, asked: &str) -> Result<Prefix, ApiError> {
    let volume = handles::folder(location);
    let made = if asked.is_empty() {
        Prefix::folder(volume)
    } else {
        let path = FilePath::new(asked.strip_suffix('/').unwrap_or(asked))
            .map_err(|e| field_path_refusal("prefix", &e))?;
        if !path.visible() {
            return Err(place_refused());
        }
        let full = format!("{volume}/{}", path.as_str());
        if asked.ends_with('/') {
            Prefix::folder(&full)
        } else {
            Prefix::key(&full)
        }
    };
    made.map_err(|e| key_refusal(&e))
}

fn answer(
    keys: &ClientKeys,
    endpoint: String,
    prefix: &Prefix,
    key: VendedKey,
) -> Result<CredentialsAnswer, ApiError> {
    // A key without a session or an end is not a cut one: it may be the install's own.
    let (Some(session_token), Some(expires_at)) = (key.session_token, key.expires_at) else {
        return Err(internal(Cause::new("the store gave a key with no end")));
    };
    Ok(CredentialsAnswer {
        endpoint,
        region: keys.region.clone(),
        bucket: keys.bucket.clone(),
        prefix: prefix.as_str().to_owned(),
        access_key_id: key.access_key_id,
        secret_access_key: key.secret_access_key,
        session_token,
        expires_at: expires_at.to_string(),
    })
}

fn no_keys() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "This install's object store gives no keys to clients.",
    )
    .with_class(KEYS_UNAVAILABLE_CLASS, None)
    .with_hint(
        "Use the file routes, or ask the person who runs the install to set the store's key mode to `sts`.",
    )
}

fn no_public_address() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "The public address of this install's object store is not set, so a key would not be of use.",
    )
    .with_class(KEYS_UNAVAILABLE_CLASS, None)
    .with_hint(NO_PUBLIC_ADDRESS_HINT)
}

fn place_refused() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "No key is given for this place in the volume.",
    )
    .with_class(KEY_REFUSED_CLASS, None)
    .with_hint("`.staging` and `.versions` are kept by the server. Ask for another folder.")
}

/// A failed cut as the route answers it. What the store or a rule refused is a `403` that a retry does not change.
fn key_refusal(error: &StorageError) -> ApiError {
    let refusal = |cause| {
        ApiError::new(
            ErrorCode::PermissionDenied,
            "The object store does not give this key.",
        )
        .with_class(KEY_REFUSED_CLASS, None)
        .with_cause(cause)
    };
    match error {
        StorageError::ReservedPrefix { .. } => place_refused(),
        StorageError::InvalidPrefix { .. } | StorageError::PrefixTooLong { .. } => refused(
            "The prefix is not one a key can be cut for.",
            "prefix",
            "is too long, or is not a plain path",
        ),
        StorageError::PolicyTooLarge { .. } | StorageError::PackedPolicyTooLarge { .. } => {
            refusal(Cause::new("the key's policy is over the STS's limit"))
                .with_hint("Ask for a folder with a shorter path.")
        }
        StorageError::PatternInPath { .. } => {
            refusal(Cause::new("the store's policies cannot name the path"))
                .with_hint("This install's store gives no key for a path with `*`, `?` or `${` in it. Ask for the folder above, or use the file routes.")
        }
        StorageError::ModeRefused { .. } => {
            refusal(Cause::new("the key's mode is not one for clients"))
        }
        StorageError::Refused { status, .. } if is_refusal(*status) => {
            refusal(Cause::new("the STS refused with HTTP ").number(usize::from(*status)))
                .with_hint("Ask the person who runs the install to check the object store's role.")
        }
        StorageError::Refused { status, .. } => {
            unavailable(Cause::new("the STS failed with HTTP ").number(usize::from(*status)))
        }
        StorageError::Unsupported { .. } | StorageError::ModeNotAvailable { .. } => no_keys(),
        StorageError::NoPublicAddress { .. } => no_public_address(),
        other => storage_refusal(other),
    }
}

/// Whether an STS answer is a decision, not a busy or broken server.
const fn is_refusal(status: u16) -> bool {
    matches!(status, 400..=499) && !matches!(status, 408 | 429)
}

pub(crate) fn mount<S, B>(
    router: ApiRouter<S>,
    files: &Files<B>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let files = files.clone();
    router.mount(
        &CUT_CREDENTIALS,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol)): Path<(String, String)>,
              recorder: Recorder,
              ApiJson(body): ApiJson<CredentialsRequest>| {
            let files = files.clone();
            async move {
                let call = Call::new(caller, &ws, &vol).map_err(HttpError)?;
                to_its_end(async move { files.credentials(&call, body, &recorder).await }).await
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const VOLUME: &str = "org/ws/volumes/v1/";

    fn prefix_of(asked: &str) -> Result<String, Option<String>> {
        key_prefix(VOLUME, asked)
            .map(|p| p.as_str().to_owned())
            .map_err(|e| e.class().map(str::to_owned))
    }

    #[test]
    fn a_prefix_is_the_volume_a_folder_or_one_file() {
        assert_eq!(prefix_of(""), Ok("org/ws/volumes/v1/".into()));
        assert_eq!(
            prefix_of("reports/"),
            Ok("org/ws/volumes/v1/reports/".into())
        );
        assert_eq!(prefix_of("reports"), Ok("org/ws/volumes/v1/reports".into()));
        assert_eq!(prefix_of("a/b.csv"), Ok("org/ws/volumes/v1/a/b.csv".into()));
    }

    #[test]
    fn a_prefix_never_leaves_the_volume() {
        for asked in ["/", "..", "../v2/", "a/../../v2/", "a//b", "/a", "a//"] {
            let error = key_prefix(VOLUME, asked).map_err(|e| e.code());
            assert_eq!(error.err(), Some(ErrorCode::InvalidRequest), "{asked}");
        }
        for asked in [".staging", ".staging/", ".versions/", ".versions/a/b"] {
            assert_eq!(
                prefix_of(asked),
                Err(Some(KEY_REFUSED_CLASS.into())),
                "{asked}"
            );
        }
    }

    #[test]
    fn a_store_refusal_is_a_403_and_a_failure_a_503() {
        let of = |status| {
            let error = key_refusal(&StorageError::Refused {
                operation: "AssumeRole",
                key: String::new(),
                status,
                code: "AccessDenied".into(),
            });
            (error.code(), error.class().map(str::to_owned))
        };
        assert_eq!(
            of(403),
            (ErrorCode::PermissionDenied, Some(KEY_REFUSED_CLASS.into()))
        );
        for status in [408, 429, 500, 503] {
            assert_eq!(of(status).0, ErrorCode::Unavailable, "{status}");
        }
        let busy = key_refusal(&StorageError::TooManyCuts {
            retry_after: Duration::from_secs(3),
        });
        assert_eq!(busy.code(), ErrorCode::RateLimited);
    }

    #[test]
    fn a_key_with_no_end_is_not_handed_out() {
        #[derive(Debug)]
        struct Nobody;
        impl HoldsCheck for Nobody {
            fn holds<'a>(
                &'a self,
                _: &'a Caller,
                _: &'static str,
                _: &'static str,
                _: &'a [(String, String)],
            ) -> krishiv_platform_api::access::HoldsFuture<'a> {
                Box::pin(async { Ok(false) })
            }
        }
        let keys = ClientKeys {
            holds: Arc::new(Nobody),
            endpoint: None,
            region: "r".into(),
            bucket: "b".into(),
        };
        let own = VendedKey {
            access_key_id: "install".into(),
            secret_access_key: "canary".into(),
            session_token: None,
            expires_at: None,
        };
        let made = Prefix::folder("a").map(|p| answer(&keys, "http://s3".into(), &p, own));
        assert!(matches!(made, Ok(Err(e)) if e.code() == ErrorCode::Internal));
    }
}
