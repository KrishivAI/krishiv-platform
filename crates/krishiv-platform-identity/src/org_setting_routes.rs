// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's settings (section 6, ID1-m): `GET` and `PUT /api/v1/org/settings/{key}` ([`org::SETTING`],
//! [`org::SETTING_PUT`]), one route a key, over the table `org_settings` (the organization's own transaction).
//!
//! **The keys** are a closed list ([`KEYS`]); any other is `404`. A value is stored as its JSON text, which
//! `common::org_setting_text` reads back for every reader; a `PUT` of another shape or outside the range
//! is `400` with the field `value`.
//!
//! | Key | Value | Default | Read by |
//! |---|---|---|---|
//! | `sign_in.methods` | `password_and_second_step`, `passkey_only` or `oidc_only` | `password_and_second_step` | sign-in, invitations, people (section 6a rule 3) |
//! | `session.idle_minutes` | minutes, 15 to 43,200 (30 days) | 720 (12 hours) | [`crate::session`] |
//! | `token.max_days` | days, 1 to 365 | 365 | tokens (section 3), `GET /api/v1/me` |
//! | `analytics.events` | `off` or `on` | `off` | [`krishiv_platform_api::analytics_switch`] (product analytics) |
//! | `analytics.retention_days` | days, 7 to 395 | 90 | the event retention job (0.2.1); no reader yet |
//! | `sign_in.second_steps` | a list of `passkey`, `totp` and `recovery`, each once, with `passkey` or `totp` | all three | sign-in, enrolment, people; applies only under `password_and_second_step` |
//!
//! **A second step is never off.** The list names which methods count, so it cannot be empty, and recovery codes
//! alone are refused. A credential of a method that is left out stays stored; it is not offered, accepted or
//! enrolled until the method is allowed again.
//!
//! **Turning `analytics.events` off** stops new events within [`krishiv_platform_api::analytics_switch::ANALYTICS_SWITCH_TTL`];
//! events already queued are still written. Staged event files are kept until the retention job exists.
//!
//! **A session's longest life** is [`crate::session::MAX_DAYS`] (7 days) whatever `session.idle_minutes` is, so a
//! value over 10,080 minutes acts as 7 days.
//!
//! **An unset key** reads as its default with `version` 0 and `set_at` the organization's `created_at`; a `PUT`
//! with `If-Match: "0"` (or none) makes the row at version 1. Every later `PUT` raises the version, and the write
//! is guarded by the version read, so a conditional `PUT` that a second writer overtook is `412`; one without
//! `If-Match` reads again and writes once more (the last write wins).
//!
//! **An admin keeps a way in (section 6a rules 1a and 3).** A `PUT` of `sign_in.methods` first takes the locks of
//! [`krishiv_platform_store::ways_in::lock_admins`]: the organization's advisory lock, which a new `org_admin`
//! binding takes too, its OIDC provider rows (the contract [`crate::oidc_provider`] states), then the credential
//! rows of its admins, in id order. [`crate::credential::delete`] locks the person's rows before it reads the
//! setting, so whichever of the two waits sees the other's commit in its next statement, and they cannot both go
//! through on stale reads. It then refuses with `409` [`ADMINS_WOULD_LOSE_ACCESS`] when an
//! active organization admin has no credential the new value accepts: a passkey, or a password with a one-time
//! code, or a password inside the enrolment window (`password_and_second_step`); a passkey (`passkey_only`); a
//! subject of an enabled provider (`oidc_only`). `details.admins` names each (`{id, name}`); nothing changes. A `PUT`
//! of `sign_in.second_steps` takes the same locks and is refused the same way under `password_and_second_step`.
//!
//! **A new sign-in method starts enrolments again.** A `PUT` that changes `sign_in.methods` ends the `enrol` sessions
//! of the whole organization in its transaction, under the lock above: each was opened for the earlier method. The
//! same value again ends none, and full sessions stay. A sign-in, an accepted link and the end of an enrolment hold
//! the lock shared ([`krishiv_platform_store::ways_in::hold_methods`]), so none of them acts on the earlier method
//! after the change.
//!
//! **Who.** An organization admin (each entry asks the role; the router's access check decides it). A change by a
//! token needs scope `write`. A change writes `org_setting.set` (object `org_setting`, its id and name the key;
//! details the value and the new version) in the transaction of the row.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::HeaderMap;
use axum::http::header::IF_MATCH;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::analytics_switch::ANALYTICS_EVENTS;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, ApiRouter, ETag, HttpError, IfMatch, MountError, RouteEntry};
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_store::{StoreError, ways_in};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, PersonId, PlatformId as _};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::authn::Signed;
use crate::oidc_provider::AdminRef;
use crate::own::{Context, may_change, open, signed};
use crate::routes::{AuthApi, commit, internal, store_failure};
use crate::{Setting, SettingValue, org};

pub use crate::oidc_provider_routes::ADMINS_WOULD_LOSE_ACCESS;

/// The key of how people sign in (section 6a rule 3).
pub const SIGN_IN_METHODS: &str = "sign_in.methods";
/// The key of the minutes a session may stay idle.
pub const SESSION_IDLE_MINUTES: &str = "session.idle_minutes";
/// The key of the longest token lifetime, in days.
pub const TOKEN_MAX_DAYS: &str = "token.max_days";
/// The key of the days product events are kept.
pub const ANALYTICS_RETENTION_DAYS: &str = "analytics.retention_days";

/// The keys served, in the order of the module doc.
pub const KEYS: [&str; 6] = [
    SIGN_IN_METHODS,
    SESSION_IDLE_MINUTES,
    TOKEN_MAX_DAYS,
    ANALYTICS_EVENTS,
    ANALYTICS_RETENTION_DAYS,
    ways_in::SECOND_STEPS_KEY,
];

/// The values of `sign_in.methods`; the first is the default.
pub const METHODS: [&str; 3] = ["password_and_second_step", "passkey_only", "oidc_only"];

/// The values of `analytics.events`; the first is the default.
pub const SWITCH: [&str; 2] = ["off", "on"];

/// The idle minutes when the setting is not set (12 hours).
pub const DEFAULT_IDLE_MINUTES: i64 = 720;

/// The range of `session.idle_minutes`: 15 minutes to 30 days.
pub const IDLE_MINUTES: (i64, i64) = (15, 43_200);

/// The range of `token.max_days`; the default is its top.
pub const TOKEN_DAYS: (i64, i64) = (1, 365);

/// The days product events are kept when `analytics.retention_days` is not set.
pub const DEFAULT_RETENTION_DAYS: i64 = 90;

/// The range of `analytics.retention_days`.
pub const RETENTION_DAYS: (i64, i64) = (7, 395);

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&org::SETTING, &org::SETTING_PUT]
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
        .mount(&org::SETTING, get)?
        .mount(&org::SETTING_PUT, put)
}

/// The value of `key` when it is not set.
fn default_of(key: &str) -> Value {
    match key {
        SESSION_IDLE_MINUTES => json!(DEFAULT_IDLE_MINUTES),
        TOKEN_MAX_DAYS => json!(TOKEN_DAYS.1),
        ANALYTICS_EVENTS => json!(SWITCH[0]),
        ANALYTICS_RETENTION_DAYS => json!(DEFAULT_RETENTION_DAYS),
        ways_in::SECOND_STEPS_KEY => json!(ways_in::SECOND_STEPS),
        _ => json!(METHODS[0]),
    }
}

/// The key of the path, one of [`KEYS`]; `404` for any other.
fn key_of(path: Result<Path<String>, PathRejection>) -> Result<&'static str, HttpError> {
    path.ok()
        .and_then(|Path(text)| KEYS.into_iter().find(|k| *k == text))
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// What is wrong with `value` as the value of `key`, if anything.
fn problem(key: &str, value: &Value) -> Option<String> {
    let one_of = |allowed: &[&str]| match value.as_str() {
        Some(v) if allowed.contains(&v) => None,
        _ => Some(format!("must be one of {}", allowed.join(", "))),
    };
    let range = match key {
        ways_in::SECOND_STEPS_KEY => return steps_problem(value),
        SIGN_IN_METHODS => return one_of(&METHODS),
        ANALYTICS_EVENTS => return one_of(&SWITCH),
        SESSION_IDLE_MINUTES => IDLE_MINUTES,
        ANALYTICS_RETENTION_DAYS => RETENTION_DAYS,
        _ => TOKEN_DAYS,
    };
    match value.as_i64() {
        Some(n) if (range.0..=range.1).contains(&n) => None,
        _ => Some(format!(
            "must be a whole number from {} to {}",
            range.0, range.1
        )),
    }
}

/// What is wrong with `value` as the second steps to allow: a list of [`ways_in::SECOND_STEPS`], each once, with
/// a passkey or the authenticator app among them. Recovery codes only replace a lost step, so alone they would turn
/// the second step off.
fn steps_problem(value: &Value) -> Option<String> {
    let listed: Option<Vec<&str>> = value
        .as_array()
        .and_then(|items| items.iter().map(Value::as_str).collect());
    let valid = listed.is_some_and(|names| {
        let known = names.iter().all(|n| ways_in::SECOND_STEPS.contains(n));
        let once = names
            .iter()
            .enumerate()
            .all(|(i, n)| !names.iter().skip(i + 1).any(|other| other == n));
        known && once && (names.contains(&"passkey") || names.contains(&"totp"))
    });
    (!valid).then(|| {
        format!(
            "must be a list of {}, each once, with passkey or totp",
            ways_in::SECOND_STEPS.join(", ")
        )
    })
}

/// A database refusal as its answer.
fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// A stored value's JSON; text that is not JSON is a broken row, answered `500` rather than hidden.
fn parsed(key: &str, text: &str) -> Result<Value, HttpError> {
    serde_json::from_str(text).map_err(|_| {
        internal(
            Cause::new("org setting ")
                .plain(key)
                .words(" holds text that is not JSON"),
        )
    })
}

/// A setting with its `ETag`; a negative version is a broken row, answered `500`.
fn answer(setting: Setting) -> Result<Response, HttpError> {
    let tag = u64::try_from(setting.version).map(ETag).map_err(|_| {
        internal(
            Cause::new("org setting ")
                .plain(&setting.key)
                .words(" has version ")
                .plain(&setting.version.to_string()),
        )
    })?;
    Ok((tag, ApiJson(setting)).into_response())
}

/// The setting `key` as stored: value, version and when it was set; the default at version 0 and the
/// organization's `created_at` when it is not set.
async fn read(conn: &mut PgConnection, org_id: Uuid, key: &str) -> Result<Setting, HttpError> {
    let row: Option<(Option<String>, Option<i64>, String)> = sqlx::query_as(
        "SELECT s.value, s.version, \
                to_char(coalesce(s.set_at, o.created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
         FROM organizations o LEFT JOIN org_settings s ON s.org_id = o.id AND s.key = $2 \
         WHERE o.id = $1",
    )
    .bind(org_id)
    .bind(key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    let (value, version, set_at) = row.ok_or_else(|| HttpError(ApiError::not_found()))?;
    let value = match value {
        Some(text) => parsed(key, &text)?,
        None => default_of(key),
    };
    Ok(Setting {
        key: key.to_owned(),
        value,
        version: version.unwrap_or(0),
        set_at,
    })
}

/// `GET /api/v1/org/settings/{key}`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let key = key_of(path)?;
    let mut tx = open(&api, signed.org_id).await?;
    let setting = read(&mut tx, signed.org_id, key).await?;
    commit(tx).await?;
    answer(setting)
}

/// The `409` naming `admins`.
fn lose_access(admins: &[AdminRef]) -> HttpError {
    let message = ways_in::locked_out(admins.iter().map(|a| a.name.as_str()));
    let list = admins
        .iter()
        .map(|a| json!({"id": a.id.to_string(), "name": a.name}))
        .collect::<Vec<_>>();
    let mut facts = Map::new();
    facts.insert("admins".to_owned(), Value::Array(list));
    HttpError(
        ApiError::new(ErrorCode::Conflict, message)
            .with_class(ADMINS_WOULD_LOSE_ACCESS, None)
            .with_hint("Ask them to add a way to sign in that the new setting accepts first.")
            .with_facts(facts),
    )
}

/// Writes `value` (its JSON text) over version `current` (0: no row); `None` when another writer got there first.
async fn upsert(
    conn: &mut PgConnection,
    org_id: Uuid,
    key: &str,
    value: &str,
    by: Uuid,
    current: i64,
) -> Result<Option<(i64, String)>, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO org_settings (org_id, key, value, version, set_by, set_at) \
         VALUES ($1, $2, $3, 1, $4, now()) \
         ON CONFLICT (org_id, key) DO UPDATE \
             SET value = EXCLUDED.value, version = org_settings.version + 1, \
                 set_by = EXCLUDED.set_by, set_at = now() \
             WHERE org_settings.version = $5 \
         RETURNING version, \
                   to_char(set_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(key)
    .bind(value)
    .bind(by)
    .bind(current)
    .fetch_optional(&mut *conn)
    .await
}

/// `PUT /api/v1/org/settings/{key}`.
async fn put(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<SettingValue>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let key = key_of(path)?;
    if let Some(problem) = problem(key, &body.value) {
        return Err(HttpError(ApiError::invalid_fields(
            format!("The value of {key} is not accepted."),
            vec![FieldProblem {
                field: "value".to_owned(),
                problem,
            }],
        )));
    }
    let text = body.value.to_string();
    let org_id = context.signed.org_id;
    let by = context.signed.principal_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let mut new_method = false;
        if key == SIGN_IN_METHODS {
            ways_in::lock_admins(tx, org_id).await.map_err(db)?;
            let methods = body.value.as_str().unwrap_or(METHODS[0]);
            new_method = ways_in::methods(tx, org_id).await.map_err(db)? != methods;
            let admins: Vec<AdminRef> = ways_in::without(tx, org_id, methods, None)
                .await
                .map_err(db)?
                .into_iter()
                .map(|(id, name)| AdminRef {
                    id: PersonId::from_uuid(id),
                    name,
                })
                .collect();
            if !admins.is_empty() {
                return Err(lose_access(&admins));
            }
        }
        if key == ways_in::SECOND_STEPS_KEY {
            ways_in::lock_admins(tx, org_id).await.map_err(db)?;
            let admins: Vec<AdminRef> = ways_in::admins_without_allowing(tx, org_id, &text)
                .await
                .map_err(db)?
                .into_iter()
                .map(|(id, name)| AdminRef {
                    id: PersonId::from_uuid(id),
                    name,
                })
                .collect();
            // The list means nothing under another method, so it cannot lock anyone out there.
            let used = ways_in::methods(tx, org_id).await.map_err(db)? == ways_in::DEFAULT_METHODS;
            if used && !admins.is_empty() {
                return Err(lose_access(&admins));
            }
        }
        let tries = if if_match.is_present() { 1 } else { 2 };
        let mut written = None;
        for _ in 0..tries {
            let current: i64 = sqlx::query_scalar(
                "SELECT version FROM org_settings WHERE org_id = $1 AND key = $2 FOR UPDATE",
            )
            .bind(org_id)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .unwrap_or(0);
            if if_match
                .check(u64::try_from(current).unwrap_or_default())
                .is_err()
            {
                return Err(HttpError(ApiError::stale_version()));
            }
            written = upsert(tx, org_id, key, &text, by, current)
                .await
                .map_err(db)?;
            if written.is_some() {
                break;
            }
        }
        let (version, set_at) = written.ok_or_else(|| HttpError(ApiError::stale_version()))?;
        if key == SIGN_IN_METHODS && body.value.as_str() != Some(ways_in::DEFAULT_METHODS) {
            crate::invitation::void_second_step(tx, org_id)
                .await
                .map_err(db)?;
        }
        if new_method {
            crate::session::end_every_enrol(tx, org_id)
                .await
                .map_err(db)?;
        }
        let version_text = version.to_string();
        context
            .record(
                tx,
                &org::SETTING_PUT,
                Object {
                    kind: "org_setting",
                    id: Some(key),
                    name: Some(key),
                },
                &[("value", text.as_str()), ("version", version_text.as_str())],
            )
            .await?;
        Ok(Setting {
            key: key.to_owned(),
            value: body.value.clone(),
            version,
            set_at,
        })
    }
    .await;
    let object = Object {
        kind: "org_setting",
        id: Some(key),
        name: Some(key),
    };
    let setting = context
        .end(attempt, &org::SETTING_PUT, object, &[], made)
        .await?;
    answer(setting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_checks_its_shape_and_range() {
        assert!(problem(SIGN_IN_METHODS, &json!("passkey_only")).is_none());
        assert!(problem(SIGN_IN_METHODS, &json!("passkeys")).is_some());
        let steps = ways_in::SECOND_STEPS_KEY;
        assert!(problem(steps, &json!(["totp", "recovery"])).is_none());
        for wrong in [
            json!([]),
            json!(["recovery"]),
            json!(["totp", "totp"]),
            json!(["totp", "sms"]),
            json!("totp"),
        ] {
            assert!(problem(steps, &wrong).is_some());
        }
        assert!(problem(SIGN_IN_METHODS, &json!(1)).is_some());
        assert!(problem(SESSION_IDLE_MINUTES, &json!(15)).is_none());
        assert!(problem(SESSION_IDLE_MINUTES, &json!(43_200)).is_none());
        assert!(problem(SESSION_IDLE_MINUTES, &json!(14)).is_some());
        assert!(problem(SESSION_IDLE_MINUTES, &json!(43_201)).is_some());
        assert!(problem(SESSION_IDLE_MINUTES, &json!(30.5)).is_some());
        assert!(problem(TOKEN_MAX_DAYS, &json!(1)).is_none());
        assert!(problem(TOKEN_MAX_DAYS, &json!(365)).is_none());
        assert!(problem(TOKEN_MAX_DAYS, &json!(0)).is_some());
        assert!(problem(TOKEN_MAX_DAYS, &json!(366)).is_some());
        assert!(problem(TOKEN_MAX_DAYS, &json!("30")).is_some());
    }

    #[test]
    fn the_analytics_switch_is_off_unless_set_and_takes_on() {
        assert_eq!(default_of(ANALYTICS_EVENTS), json!("off"));
        assert!(problem(ANALYTICS_EVENTS, &json!("on")).is_none());
        assert!(problem(ANALYTICS_EVENTS, &json!("off")).is_none());
        assert!(problem(ANALYTICS_EVENTS, &json!("yes")).is_some());
        assert!(problem(ANALYTICS_EVENTS, &json!(true)).is_some());
    }

    #[test]
    fn the_defaults_pass_their_own_checks() {
        for key in KEYS {
            assert!(problem(key, &default_of(key)).is_none(), "{key}");
        }
    }
}
