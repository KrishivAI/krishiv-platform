// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Temporary object store keys for one table: what `loadTable` puts in its `config`, and `loadCredentials`
//! (`GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials`).
//!
//! **Who gets which key.** Every call checks the caller's access first; a key already cut is no way around it.
//! `loadTable` gives keys when `X-Iceberg-Access-Delegation` names `vended-credentials`: one that reads the table,
//! or, for a client outside the platform that holds `WRITE`, one that also adds files. Our engine (a caller of the
//! compute-internal listener) gets a reading key there and asks `loadCredentials` with `X-Krishiv-Access: write`
//! when it writes. No key deletes or overwrites a file.
//!
//! **A key outlives a revoke.** Revoking a grant stops the next key, not one already handed out: that one works
//! until its end, 15 minutes at most after it was cut.
//!
//! **An install without keys** (a folder, one shared store key, or, for a client outside the platform, no public
//! address of the store; our computes use the store's own address) answers with an empty `config` and an empty list. A store that gives keys but failed now is a `503`, never a load without them:
//! a client would take that for an install without keys and fail on its first read.
//!
//! **`304` and keys.** A client that kept its answer kept its key, so the `ETag` holds the ten minutes the key ends
//! in, and a `304` is given only for a key with two minutes or more left (`live_buckets`).

use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_ext::storage::{AccessMode, KeyGrant, StorageError, VendedKey};
use krishiv_platform_types::log::Cause;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::iceberg::address::namespace_of_table;
use crate::iceberg::cap::Cap;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Object, Verb};
use crate::iceberg::routes::{
    Asked, Call, Caught, IcebergState, Want, caller, open_any, open_any_for, path,
};
use crate::iceberg::store::TableRow;
use crate::iceberg::trace::{Act, Subject};
use crate::iceberg::wire::{LoadCredentialsResponse, StorageCredential};

/// The header a client asks for keys with.
pub const DELEGATION: &str = "x-iceberg-access-delegation";
/// The one way of [`DELEGATION`] this catalog has.
const VENDED: &str = "vended-credentials";
/// The header `loadCredentials` asks for a writing key with: `read` (the default) or `write`.
pub const ACCESS: &str = "x-krishiv-access";

/// The seconds one `ETag` bucket of key ends covers.
const BUCKET_SECS: i64 = 600;
/// A `304` leaves the client's key at least this long.
const LEFT_SECS: i64 = 120;
/// No key ends later than this after now.
const LONGEST_SECS: i64 = 900;

/// What a key is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Reads and lists the table's files.
    Read,
    /// Reads them and adds new ones.
    ReadWrite,
}

impl Access {
    /// The store's mode for it.
    #[must_use]
    pub const fn mode(self) -> AccessMode {
        match self {
            Self::Read => AccessMode::Read,
            Self::ReadWrite => AccessMode::Write,
        }
    }

    const fn verb(self) -> Verb {
        match self {
            Self::Read => Verb::Read,
            Self::ReadWrite => Verb::Write,
        }
    }
}

/// Where the key is used, which decides the store address it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// A client outside the platform: it needs the store's public address.
    Client,
    /// One of our computes, inside the install's network.
    Compute,
}

impl Asker {
    /// By whether the caller is one of our engines.
    pub(crate) const fn of(engine: bool) -> Self {
        if engine { Self::Compute } else { Self::Client }
    }
}

/// One key asked for, after the caller's access was checked.
#[derive(Debug, Clone, Copy)]
pub struct KeyAsk<'a> {
    /// The caller's organization.
    pub org_id: Uuid,
    /// The table's workspace.
    pub workspace_id: Uuid,
    /// Who gets the key.
    pub principal_id: Uuid,
    /// The table.
    pub table: &'a TableRow,
    /// What it is for.
    pub access: Access,
    /// Where it is used.
    pub asker: Asker,
    /// The request's support id, for the key's record.
    pub support_id: &'a str,
}

/// Where the key's holder finds the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePlace {
    /// The store's address as the holder reaches it.
    pub endpoint: String,
    /// Its region.
    pub region: String,
}

/// A temporary key for one table's files.
#[derive(Clone, PartialEq, Eq)]
pub struct TableKey {
    /// The address the key reaches, ending in `/`.
    prefix: String,
    place: StorePlace,
    access_key_id: String,
    secret_access_key: String,
    session_token: String,
    expires_at: Timestamp,
}

impl fmt::Debug for TableKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TableKey")
            .field("prefix", &self.prefix)
            .field("place", &self.place)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl TableKey {
    /// `key` as a key to the files under `location`.
    ///
    /// # Errors
    /// [`KeyError::Unavailable`] for a key without a session or an end: it may be the install's own.
    pub fn new(location: &str, place: StorePlace, key: VendedKey) -> Result<Self, KeyError> {
        let (Some(session_token), Some(expires_at)) = (key.session_token, key.expires_at) else {
            return Err(KeyError::Unavailable(Cause::new(
                "the store gave a key with no end",
            )));
        };
        Ok(Self {
            prefix: format!("{}/", location.trim_end_matches('/')),
            place,
            access_key_id: key.access_key_id,
            secret_access_key: key.secret_access_key,
            session_token,
            expires_at,
        })
    }

    /// The bucket of the key's end, for the `ETag`.
    pub(crate) fn bucket(&self) -> i64 {
        bucket_of(self.expires_at.as_second())
    }

    /// The settings Iceberg's file clients read (Java's `S3FileIO` and `PyIceberg` have the same names). They hold
    /// the secret: only for the answer to the client the key was cut for.
    #[must_use]
    pub fn config(&self) -> Map<String, Value> {
        let end = self.expires_at.as_millisecond().to_string();
        [
            ("s3.endpoint", self.place.endpoint.as_str()),
            ("s3.path-style-access", "true"),
            ("client.region", self.place.region.as_str()),
            ("s3.region", self.place.region.as_str()),
            ("s3.access-key-id", self.access_key_id.as_str()),
            ("s3.secret-access-key", self.secret_access_key.as_str()),
            ("s3.session-token", self.session_token.as_str()),
            ("s3.session-token-expires-at-ms", end.as_str()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), Value::String(value.to_owned())))
        .collect()
    }

    fn credential(&self) -> StorageCredential {
        StorageCredential {
            prefix: self.prefix.clone(),
            config: self.config(),
        }
    }
}

/// Why a store that gives keys gave none.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The STS or a rule of ours refused it: a retry changes nothing.
    #[error("the object store does not give this key")]
    Refused,
    /// The STS does not answer, is not checked yet, or the key could not be recorded. The cause is for the log.
    #[error("the object store gives no keys now")]
    Unavailable(Cause),
    /// Too many keys were cut just now.
    #[error("too many storage keys were asked for")]
    TooMany {
        /// When to ask again.
        retry_after: Duration,
    },
}

/// What a cut came to: a key, `None` where the store gives none, or the refusal.
///
/// # Errors
/// [`KeyError`] by what the client can do about it.
pub fn granted(cut: Result<KeyGrant, StorageError>) -> Result<Option<VendedKey>, KeyError> {
    let error = match cut {
        Ok(KeyGrant::Key(key)) => return Ok(Some(key)),
        Ok(KeyGrant::None) => return Ok(None),
        Err(error) => error,
    };
    Err(match error {
        StorageError::Unsupported { .. }
        | StorageError::ModeNotAvailable { .. }
        | StorageError::NoPublicAddress { .. } => return Ok(None),
        StorageError::ReservedPrefix { .. }
        | StorageError::InvalidPrefix { .. }
        | StorageError::PrefixTooLong { .. }
        | StorageError::PolicyTooLarge { .. }
        | StorageError::PackedPolicyTooLarge { .. }
        | StorageError::PatternInPath { .. }
        | StorageError::ModeRefused { .. } => KeyError::Refused,
        StorageError::Refused { status, .. }
            if (400..500).contains(&status) && !matches!(status, 408 | 429) =>
        {
            KeyError::Refused
        }
        StorageError::Refused { status, .. } => KeyError::Unavailable(
            Cause::new("the STS failed with HTTP ").number(usize::from(status)),
        ),
        StorageError::TooManyCuts { retry_after } => KeyError::TooMany { retry_after },
        StorageError::NotProbed => {
            KeyError::Unavailable(Cause::new("the STS has not passed its check yet"))
        }
        StorageError::NotRecorded { .. } => {
            KeyError::Unavailable(Cause::new("the key's record could not be written"))
        }
        _ => KeyError::Unavailable(Cause::new("the STS did not give a usable answer")),
    })
}

/// A cut's future.
pub type KeyFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<TableKey>, KeyError>> + Send + 'a>>;

/// Cuts the keys of tables; `platformd` implements it over the install's object store.
pub trait TableKeys: Send + Sync {
    /// Whether this table's store gives keys to `asker`, so that one asking for them gets one or an error.
    fn offers(&self, org_id: Uuid, table: &TableRow, asker: Asker) -> bool;

    /// The key asked for, or `None` where the store gives none. The caller's access was checked in this request; the
    /// key's record is committed before it is returned.
    fn cut<'a>(&'a self, ask: KeyAsk<'a>) -> KeyFuture<'a>;
}

/// Whether the client asks for keys in the answer of a load.
pub(crate) fn asks_for_keys(headers: &HeaderMap) -> bool {
    headers
        .get_all(DELEGATION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|way| way.trim().eq_ignore_ascii_case(VENDED))
}

/// The access `loadCredentials` was asked for.
fn asked_access(headers: &HeaderMap) -> Result<Access, IcebergError> {
    let mut values = headers.get_all(ACCESS).iter();
    let value = values.next().map(HeaderValue::as_bytes);
    match (value, values.next()) {
        (None | Some(b"read"), None) => Ok(Access::Read),
        (Some(b"write"), None) => Ok(Access::ReadWrite),
        _ => Err(IcebergError::BadRequest(
            "`X-Krishiv-Access` is `read` or `write`".to_owned(),
        )),
    }
}

const fn bucket_of(second: i64) -> i64 {
    second.div_euclid(BUCKET_SECS) * BUCKET_SECS
}

/// The buckets a `304` may be given for at `now`: every key that ends in one has two minutes or more left, and no
/// key alive ends in a later one.
pub(crate) fn live_buckets(now: Timestamp) -> impl Iterator<Item = i64> {
    let now = now.as_second();
    let last = bucket_of(now + LONGEST_SECS);
    [last - BUCKET_SECS, last]
        .into_iter()
        .filter(move |b| *b >= now + LEFT_SECS)
}

/// A refused key's record: the refusal comes after the call's transaction ended, so it opens one of its own.
pub(crate) struct Refusals<'a> {
    pub(crate) state: &'a IcebergState,
    pub(crate) caller: Caller,
    pub(crate) cap: &'a Cap,
    pub(crate) prefix: &'a str,
    pub(crate) support_id: &'a str,
}

impl Refusals<'_> {
    /// `error` as the call's refusal, recorded unless the store is what failed.
    pub(crate) async fn of(
        self,
        subject: Subject,
        access: Access,
        error: KeyError,
    ) -> IcebergError {
        let refused = match error {
            KeyError::Unavailable(cause) => return IcebergError::KeysUnavailable(cause),
            KeyError::Refused => IcebergError::KeyRefused,
            KeyError::TooMany { retry_after } => IcebergError::TooManyKeys { retry_after },
        };
        let asked = Asked {
            act: Act::LoadTable,
            verb: access.verb(),
            subject,
        };
        match open_any(self.state, self.caller, self.cap, self.prefix).await {
            Ok(scope) => {
                scope
                    .refused(self.state, self.support_id, &asked, refused)
                    .await
            }
            Err(e) => e,
        }
    }
}

pub(crate) async fn load_credentials(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    headers: HeaderMap,
) -> Response {
    let support_id = support_id.to_string();
    let result = credentials(&state, caught, names, &headers, &support_id)
        .await
        .map(|answer| ([(header::CACHE_CONTROL, "no-store")], Json(answer)).into_response());
    state.answer_as(&support_id, result)
}

async fn credentials(
    state: &IcebergState,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    headers: &HeaderMap,
    support_id: &str,
) -> Result<LoadCredentialsResponse, IcebergError> {
    let asker = Asker::of(caught.is_engine());
    let (caller, cap) = caller(caught)?;
    let (prefix, namespace, name) = path(names)?;
    let access = asked_access(headers)?;
    let want = Want {
        state,
        support_id,
        act: Act::LoadTable,
        verb: access.verb(),
    };
    let scope = open_any_for(&want, caller, &cap, &prefix).await?;
    let namespace = namespace_of_table(&namespace, &name)?;
    let (scope, schema) = scope.schema_for(&want, &namespace).await?;
    let (scope, table) = scope.table_for(&want, &schema, &name).await?;
    let subject = Subject::table(&scope.catalog, &schema, &table);
    let object = Object::Table {
        catalog: &scope.catalog,
        schema: &schema,
        table: &table,
    };
    // A writing key reads too, so it needs both.
    let mut allowed = scope.require(Verb::Read, object, "a storage key for this table");
    let mut verb = Verb::Read;
    if allowed.is_ok() && access == Access::ReadWrite {
        verb = Verb::Write;
        allowed = scope.require(verb, object, "a storage key that writes to this table");
        if allowed.is_ok() && scope.catalog.read_only() {
            allowed = Err(IcebergError::ReadOnlyCatalog);
        }
    }
    let asked = Asked {
        act: Act::LoadTable,
        verb,
        subject,
    };
    if let Err(no) = allowed {
        return Err(scope.refused(state, support_id, &asked, no).await);
    }
    // A key reaches whole files, so a caller that a row filter or a column mask applies to gets none.
    let scope = scope
        .unpoliced(state, &caller, support_id, &asked, (&schema, &table))
        .await?;
    let workspace_id = scope.writer.workspace_id;
    // No transaction is open while the STS is asked.
    scope.tx.rollback().await?;
    let Some(keys) = state.commits.keys() else {
        return Ok(LoadCredentialsResponse::default());
    };
    let cut = keys
        .cut(KeyAsk {
            org_id: caller.org_id,
            workspace_id,
            principal_id: caller.principal_id,
            table: &table,
            access,
            asker,
            support_id,
        })
        .await;
    match cut {
        Ok(key) => Ok(LoadCredentialsResponse {
            storage_credentials: key.iter().map(TableKey::credential).collect(),
        }),
        Err(error) => {
            let refusals = Refusals {
                state,
                caller,
                cap: &cap,
                prefix: &prefix,
                support_id,
            };
            Err(refusals.of(asked.subject, access, error).await)
        }
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "a test")]

    use krishiv_platform_ext::storage::{Caller as KeyCaller, KeyMode};

    use super::*;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).expect("a time")
    }

    fn key(session: Option<&str>, end: Option<i64>) -> VendedKey {
        VendedKey {
            access_key_id: "canary-id".to_owned(),
            secret_access_key: "canary-secret".to_owned(),
            session_token: session.map(str::to_owned),
            expires_at: end.map(at),
        }
    }

    fn place() -> StorePlace {
        StorePlace {
            endpoint: "https://store.example.com".to_owned(),
            region: "eu-central-1".to_owned(),
        }
    }

    #[test]
    fn a_304_never_leaves_a_key_under_two_minutes_and_never_misses_a_fresh_one() {
        for now in (0..3_600).map(|s| 1_700_000_000 + s) {
            let live: Vec<i64> = live_buckets(at(now)).collect();
            for bucket in &live {
                assert!(*bucket - now >= LEFT_SECS, "{now} {bucket}");
            }
            // A key cut now ends in one of them, so the next load can be a 304.
            assert!(live.contains(&bucket_of(now + LONGEST_SECS)), "{now}");
        }
    }

    #[test]
    fn the_config_has_the_names_the_clients_read_and_debug_has_no_secret() {
        let key = TableKey::new(
            "s3://b/t/1",
            place(),
            key(Some("canary-token"), Some(1_700)),
        )
        .expect("a key");
        assert_eq!(key.prefix, "s3://b/t/1/");
        assert_eq!(key.bucket(), 1_200);
        let config = key.config();
        assert_eq!(config["s3.endpoint"], "https://store.example.com");
        assert_eq!(config["client.region"], "eu-central-1");
        assert_eq!(config["s3.path-style-access"], "true");
        assert_eq!(config["s3.access-key-id"], "canary-id");
        assert_eq!(config["s3.secret-access-key"], "canary-secret");
        assert_eq!(config["s3.session-token"], "canary-token");
        assert_eq!(config["s3.session-token-expires-at-ms"], "1700000");
        assert!(!format!("{key:?}").contains("canary"));
        assert!(!format!("{:?}", key.credential()).contains("canary"));
    }

    #[test]
    fn a_key_with_no_end_or_no_session_is_not_handed_out() {
        for key in [key(None, Some(1)), key(Some("t"), None)] {
            let made = TableKey::new("s3://b/t", place(), key);
            assert!(matches!(made, Err(KeyError::Unavailable(_))));
        }
    }

    #[test]
    fn a_failed_cut_is_a_refusal_an_outage_or_no_keys() {
        let refused = |status| {
            granted(Err(StorageError::Refused {
                operation: "AssumeRole",
                key: "k".to_owned(),
                status,
                code: "c".to_owned(),
            }))
        };
        for status in [400, 403] {
            assert!(matches!(refused(status), Err(KeyError::Refused)));
        }
        for status in [408, 429, 500, 503] {
            assert!(matches!(refused(status), Err(KeyError::Unavailable(_))));
        }
        assert!(matches!(granted(Ok(KeyGrant::None)), Ok(None)));
        assert!(matches!(
            granted(Err(StorageError::ModeNotAvailable {
                mode: AccessMode::Read,
                key_mode: KeyMode::Static,
            })),
            Ok(None)
        ));
        assert!(matches!(
            granted(Err(StorageError::ModeRefused {
                mode: AccessMode::Write,
                caller: KeyCaller::Client,
            })),
            Err(KeyError::Refused)
        ));
        assert!(matches!(
            granted(Err(StorageError::NotProbed)),
            Err(KeyError::Unavailable(_))
        ));
        assert!(matches!(
            granted(Err(StorageError::TooManyCuts {
                retry_after: Duration::from_secs(3)
            })),
            Err(KeyError::TooMany { .. })
        ));
    }

    #[test]
    fn the_headers_ask_for_keys_and_for_an_access() {
        let with = |name: &'static str, value: &'static str| {
            HeaderMap::from_iter([(
                axum::http::HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )])
        };
        assert!(asks_for_keys(&with(DELEGATION, "vended-credentials")));
        assert!(asks_for_keys(&with(
            DELEGATION,
            "remote-signing, Vended-Credentials"
        )));
        assert!(!asks_for_keys(&with(DELEGATION, "remote-signing")));
        assert!(!asks_for_keys(&HeaderMap::new()));
        assert_eq!(asked_access(&HeaderMap::new()).ok(), Some(Access::Read));
        assert_eq!(asked_access(&with(ACCESS, "read")).ok(), Some(Access::Read));
        assert_eq!(
            asked_access(&with(ACCESS, "write")).ok(),
            Some(Access::ReadWrite)
        );
        assert!(asked_access(&with(ACCESS, "commit")).is_err());
    }
}
