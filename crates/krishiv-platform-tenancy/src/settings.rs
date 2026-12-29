// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's settings (`tenancy.md` sections 5 and 7): `GET` and `PUT /api/v1/w/{ws}/settings/{key}`, one
//! route a key (section 7's per-key routes; `notebooks.md` and `sandboxes.md` sketch a grouped `PATCH`, which
//! this does not serve).
//!
//! **The keys** are a closed list ([`KEYS`]); any other is `404`. A value is stored as JSON text in
//! `workspace_settings` (the workspace's own transaction); a `PUT` of another shape is `400` with the field
//! `value`. A key is on the list only when something reads it, so a setting that is stored is one that holds
//! (`package_hosts` alone is stored ahead of its reader):
//!
//! | Key | Value | Default |
//! |---|---|---|
//! | `run_code` | boolean | `false` (`notebooks.md` section 5.2) |
//! | `kernel_secrets` | boolean | `false` (the same section) |
//! | `kernel_internet` | boolean | `true` (`sandboxes.md` TM7) |
//! | `kernel_internet.hosts` | a list of at most 200 hosts, `name` or `name:port` | empty (`sandboxes.md` TM7) |
//! | `sandbox.min_isolation` | `none`, `process`, `gvisor`, `microvm`, `vm`, or `null` | `null` (`sandboxes.md` 4.3) |
//! | `sandbox.idle_limits` | `{"session": seconds}`, 60 to 86,400 | 3,600 (`sandboxes.md` section 2) |
//! | `compute.default` | a compute id, or `null` | `null` (console section 2.13) |
//! | `schema.personal_quota_bytes` | bytes `>= 0`, or `null` for no limit | 100 GB |
//! | `results.download_max_rows` | rows `>= 1` | 1,000,000 (*mine*) |
//! | `results.sharing_enabled` | `true` or `false`: people may share a result's rows with others here | `true` |
//! | `owner_team.default` | a team's id, or `null` | `null` (`krishiv_platform_store::owner_team`) |
//! | `owner_team.required` | boolean | `false` (the same) |
//! | `package_hosts` | a list of `{name, port}`, at most 100 | `[]` (`sandboxes.md`) |
//!
//! `compute.default` is checked for an id's form only; that the compute exists is the reader's to check (a
//! compute removed later leaves the setting as it was). `owner_team.default` must name a team of the organization
//! (`400` with the field `value` for any other id): the write locks the team's row, and the delete of a team is
//! refused while a workspace names it.
//!
//! What the sandbox keys mean for a sandbox is [`crate::sandbox_settings`]'s. `kernel_internet.hosts` counts only
//! while `kernel_internet` is `false`. `sandbox.min_isolation` can raise the install's own least class; a lower one
//! is stored and changes nothing.
//!
//! `package_hosts` are the hosts a task that installs packages may reach. [`AllowedHost::list`] checks the list here
//! and is what its reader uses (no sandbox reads it yet): an exact lower-case host name each, with one port over
//! TLS, or without a port for HTTP on 80 and HTTPS on 443. A host with a port is for that port only. It
//! holds no credentials. The workspace's network still limits the list: an allowlist can narrow it, and a trial
//! network leaves none of it.
//!
//! **An unset key** reads as its default with `version` 0 and `set_at` the workspace's `created_at`; a `PUT` with
//! `If-Match: "0"` (or none) makes the row at version 1. Every later `PUT` raises the version, and the write is
//! guarded by the version read, so a conditional `PUT` that a second writer overtook is `412`; one without
//! `If-Match` reads again and writes once more (the last write wins).
//!
//! **Who.** Reading: whoever sees the workspace (an organization admin, or of a live one a member, itself or through
//! an active team, or a principal with a role bound to it or to such a team), else `404`. Writing: an organization
//! admin, or the workspace's admin (`role_bindings`; `403` for any other member), on a live workspace that is not
//! `creating` (`409 not_ready`).
//! A write appends `workspace_setting.set`, its subject the setting's row id (`workspace_settings.id`), its
//! `seq` the version, its data `{key, value}`.

use axum::Extension;
use axum::extract::{FromRef, Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError};
use krishiv_platform_identity::tenancy::{SETTING, SETTING_PUT};
use krishiv_platform_identity::{Setting, SettingValue};
use krishiv_platform_sandbox_backend::AllowedHost;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::result_shares::{self, EndReason};
use krishiv_platform_store::settings::{
    DEFAULT_DOWNLOAD_MAX_ROWS, DEFAULT_PERSONAL_QUOTA_BYTES, DOWNLOAD_MAX_ROWS_KEY,
    OWNER_TEAM_DEFAULT_KEY, OWNER_TEAM_REQUIRED_KEY, PERSONAL_QUOTA_KEY,
};
use krishiv_platform_store::{Store, TenantTx, owner_team};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PlatformId as _, TeamId, has_id_form,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::{caller, not_found, not_json, out_of_range, sql_error, store_error, time_text};
use crate::sandbox_settings::{hosts_of, isolation_of, session_idle_of};
use crate::workspaces::{Row, standing};

/// What a key's value is (module doc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// `true` or `false`.
    Bool,
    /// A compute id, or `null`.
    ComputeOrNull,
    /// A team's id, or `null`.
    TeamOrNull,
    /// A byte count `>= 0`, or `null`.
    BytesOrNull,
    /// A count `>= 1`.
    Count,
    /// Host names a sandbox may reach.
    KernelHosts,
    /// An isolation class, or `null`.
    IsolationOrNull,
    /// How long each profile may idle.
    IdleLimits,
    /// A list of [`AllowedHost`].
    Hosts,
}

/// A key's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Initial {
    /// A boolean.
    Bool(bool),
    /// A number.
    Int(i64),
    /// `null`.
    Null,
    /// A list with nothing in it.
    EmptyList,
    /// The idle limit of a session, in seconds.
    SessionIdle(i64),
}

/// The settings a workspace has: key, shape and default (module doc).
pub const KEYS: &[(&str, Shape, Initial)] = &[
    ("run_code", Shape::Bool, Initial::Bool(false)),
    ("kernel_secrets", Shape::Bool, Initial::Bool(false)),
    ("kernel_internet", Shape::Bool, Initial::Bool(true)),
    (
        "kernel_internet.hosts",
        Shape::KernelHosts,
        Initial::EmptyList,
    ),
    (
        "sandbox.min_isolation",
        Shape::IsolationOrNull,
        Initial::Null,
    ),
    (
        "sandbox.idle_limits",
        Shape::IdleLimits,
        Initial::SessionIdle(3_600),
    ),
    ("compute.default", Shape::ComputeOrNull, Initial::Null),
    (
        PERSONAL_QUOTA_KEY,
        Shape::BytesOrNull,
        Initial::Int(DEFAULT_PERSONAL_QUOTA_BYTES),
    ),
    (
        DOWNLOAD_MAX_ROWS_KEY,
        Shape::Count,
        Initial::Int(DEFAULT_DOWNLOAD_MAX_ROWS),
    ),
    ("results.sharing_enabled", Shape::Bool, Initial::Bool(true)),
    (OWNER_TEAM_DEFAULT_KEY, Shape::TeamOrNull, Initial::Null),
    (OWNER_TEAM_REQUIRED_KEY, Shape::Bool, Initial::Bool(false)),
    ("package_hosts", Shape::Hosts, Initial::EmptyList),
];

/// Mounts `GET` and `PUT /api/v1/w/{ws}/settings/{key}` on `router`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    router
        .mount(&SETTING, get)
        .and_then(|r| r.mount(&SETTING_PUT, put))
}

fn key_of(key: &str) -> Option<(Shape, Initial)> {
    KEYS.iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, shape, default)| (*shape, *default))
}

/// The default of `key`, `None` for a key not on the list.
#[must_use]
pub fn default_of(key: &str) -> Option<Value> {
    key_of(key).map(|(_, default)| match default {
        Initial::Bool(b) => Value::Bool(b),
        Initial::Int(n) => Value::from(n),
        Initial::Null => Value::Null,
        Initial::EmptyList => json!([]),
        Initial::SessionIdle(seconds) => json!({ "session": seconds }),
    })
}

/// Checks `value` against `shape`.
fn check_value(shape: Shape, value: &Value) -> Result<(), HttpError> {
    let count_from = |least: i64| value.as_i64().is_some_and(|n| n >= least);
    let hosts;
    let (ok, problem) = match shape {
        Shape::Bool => (value.is_boolean(), "true or false"),
        Shape::ComputeOrNull => (
            value.is_null() || value.as_str().is_some_and(has_id_form),
            "a compute id or null",
        ),
        Shape::TeamOrNull => (
            value.is_null() || team_of(value).is_some(),
            "a team's id or null",
        ),
        Shape::BytesOrNull => (
            value.is_null() || count_from(0),
            "a whole number of bytes, 0 or more, or null",
        ),
        Shape::Count => (count_from(1), "a whole number, 1 or more"),
        Shape::KernelHosts => (
            hosts_of(value).is_some(),
            "a list of at most 200 host names in lower case, each with an optional :port",
        ),
        Shape::IsolationOrNull => (
            value.is_null() || isolation_of(value).is_some(),
            "none, process, gvisor, microvm, vm or null",
        ),
        Shape::IdleLimits => (
            session_idle_of(value).is_some(),
            "an object with \"session\", a whole number of seconds from 60 to 86400",
        ),
        Shape::Hosts => {
            hosts = AllowedHost::list(value).err().map(|p| p.to_string());
            (hosts.is_none(), hosts.as_deref().unwrap_or_default())
        }
    };
    if ok {
        return Ok(());
    }
    Err(bad_value(
        "The setting's value has the wrong shape.",
        problem,
    ))
}

/// `400` on the field `value`.
fn bad_value(message: &str, problem: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: "value".to_owned(),
            problem: problem.to_owned(),
        }],
    ))
}

/// The team that a value names, when it has the form of a team's id.
fn team_of(value: &Value) -> Option<Uuid> {
    let id: TeamId = value.as_str()?.parse().ok()?;
    Some(id.as_uuid())
}

/// A `workspace_settings` row as the API reads it.
struct Stored {
    value: String,
    version: i64,
    set_at: i64,
}

fn answer(key: &str, value: Value, version: i64, set_at: i64) -> Result<Response, HttpError> {
    let tag = u64::try_from(version).map_err(out_of_range)?;
    let body = Setting {
        key: key.to_owned(),
        value,
        version,
        set_at: time_text(set_at)?,
    };
    Ok((ETag(tag), ApiJson(body)).into_response())
}

fn parse(text: &str) -> Result<Value, HttpError> {
    serde_json::from_str(text).map_err(not_json)
}

async fn stored(
    store: &Store,
    org_id: Uuid,
    workspace: Uuid,
    key: &str,
) -> Result<Option<Stored>, HttpError> {
    let mut tx = store
        .workspace(org_id, workspace)
        .await
        .map_err(store_error)?;
    let row = sqlx::query_as!(
        Stored,
        "SELECT value, version, (extract(epoch FROM set_at) * 1000000)::bigint AS \"set_at!\" \
         FROM workspace_settings WHERE key = $1",
        key,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.rollback().await.map_err(store_error)?;
    Ok(row)
}

/// The live workspace `{ws}` names for `caller`: `404` when it does not see it; for a `change`, `403` for a
/// caller that is neither an organization admin nor the workspace's admin.
/// No transaction is held when this returns ([`standing`]).
pub(crate) async fn workspace_for(
    store: &Store,
    caller: Caller,
    ws: &str,
    change: bool,
) -> Result<Row, HttpError> {
    let standing = standing(store, caller, ws)
        .await?
        .filter(|s| s.row.live())
        .ok_or_else(not_found)?;
    if change && !standing.manages() {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "Only an organization admin or the workspace's admin can change its settings.",
            )
            .with_hint("Ask an admin of the workspace."),
        ));
    }
    Ok(standing.row)
}

/// `GET /api/v1/w/{ws}/settings/{key}`.
async fn get(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    Path((ws, key)): Path<(String, String)>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let default = default_of(&key).ok_or_else(not_found)?;
    let row = workspace_for(&store, caller, &ws, false).await?;
    match stored(&store, caller.org_id, row.id, &key).await? {
        Some(s) => answer(&key, parse(&s.value)?, s.version, s.set_at),
        None => answer(&key, default, 0, row.created_at),
    }
}

/// The row a `PUT` wrote, with the event's subject.
struct Written {
    value: String,
    version: i64,
    set_at: i64,
    subject: Uuid,
}

/// Writes `key` over version `current` (`0`: no row yet). No row is answered when the row moved on, or when the
/// workspace has left `active` (a delete since the caller's check): nothing is written then.
async fn upsert(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    key: &str,
    value: &str,
    current: i64,
) -> Result<Option<Written>, HttpError> {
    sqlx::query_as!(
        Written,
        "INSERT INTO workspace_settings (org_id, workspace_id, key, value, version, set_by) \
         SELECT $1, $2, $3, $4, 1, $5 \
         WHERE EXISTS (SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 AND state = 'active') \
         ON CONFLICT (org_id, workspace_id, key) DO UPDATE SET value = EXCLUDED.value, \
         version = workspace_settings.version + 1, set_by = EXCLUDED.set_by, set_at = now() \
         WHERE workspace_settings.version = $6 \
         RETURNING value, version, (extract(epoch FROM set_at) * 1000000)::bigint AS \"set_at!\", \
         id AS subject",
        caller.org_id,
        workspace,
        key,
        value,
        caller.principal_id,
        current,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)
}

/// `PUT /api/v1/w/{ws}/settings/{key}`.
async fn put(
    State(store): State<Store>,
    who: Option<Extension<Caller>>,
    Path((ws, key)): Path<(String, String)>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<SettingValue>,
) -> Result<Response, HttpError> {
    let caller = caller(who)?;
    let (shape, _) = key_of(&key).ok_or_else(not_found)?;
    check_value(shape, &body.value)?;
    let row = workspace_for(&store, caller, &ws, true).await?;
    let value = body.value.to_string();
    let tx = store
        .workspace(caller.org_id, row.id)
        .await
        .map_err(store_error)?;
    let mut attempt = Attempt::begin(tx).await?;
    let made = if row.state == "creating" {
        Err(HttpError(ApiError::new(
            ErrorCode::NotReady,
            "The workspace is still being made.",
        )))
    } else {
        put_in(
            attempt.tx(),
            caller,
            row.id,
            (&key, &value),
            &if_match,
            &recorder,
        )
        .await
    };
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "workspace_setting",
            id: Some(&key),
            name: Some(&key),
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    let written = attempt.end(&recorder, &SETTING_PUT, &on, made).await?;
    answer(
        &key,
        parse(&written.value)?,
        written.version,
        written.set_at,
    )
}

/// The write of the setting `key` in its transaction, with its event and its record.
async fn put_in(
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
    (key, value): (&str, &str),
    if_match: &IfMatch,
    recorder: &Recorder,
) -> Result<Written, HttpError> {
    // Turning sharing off ends the shares there are, under the workspace's row, which comes before the setting's
    // (`krishiv_platform_store::result_shares`). Turning it on again brings none back.
    let ends_shares = key == result_shares::SHARING_KEY && parse(value)? == Value::Bool(false);
    if ends_shares {
        result_shares::hold_workspace(tx, caller.org_id, workspace)
            .await
            .map_err(sql_error)?;
    }
    if key == OWNER_TEAM_DEFAULT_KEY
        && let Some(team) = team_of(&parse(value)?)
        && !owner_team::lock_team(tx, caller.org_id, team)
            .await
            .map_err(sql_error)?
    {
        return Err(bad_value(
            "The default owner team is not a team of your organization.",
            "no team of your organization has this id",
        ));
    }
    // A first write of a key that another writer is making locks nothing on the read and then finds the other's
    // row: a conditional `PUT` is `412` then, one without `If-Match` reads again (the row is there now, and
    // `FOR UPDATE` holds it) and writes once more.
    let mut tries = if if_match.is_present() { 1 } else { 2 };
    let written = loop {
        tries -= 1;
        let current = sqlx::query_scalar!(
            "SELECT version FROM workspace_settings WHERE key = $1 FOR UPDATE",
            key,
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .unwrap_or(0);
        if_match.check(u64::try_from(current).map_err(out_of_range)?)?;
        let written = upsert(tx, caller, workspace, key, value, current).await?;
        if let Some(written) = written {
            break written;
        }
        let active = sqlx::query_scalar!(
            "SELECT EXISTS (SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 AND state = 'active') \
             AS \"active!\"",
            caller.org_id,
            workspace,
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if !active {
            return Err(not_found());
        }
        if tries == 0 {
            // The row appeared, or moved on, between the read and the write.
            return Err(HttpError(ApiError::stale_version()));
        }
    };
    if ends_shares {
        result_shares::end_live(tx, (caller.org_id, workspace), None, EndReason::SwitchedOff)
            .await
            .map_err(sql_error)?;
    }
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::now_v7(),
            kind: "workspace_setting.set".to_owned(),
            workspace_id: Some(workspace),
            subject_type: "workspace_setting".to_owned(),
            subject_id: written.subject,
            seq: written.version,
            actor: json!({ "principal": caller.principal_id.to_string() }).to_string(),
            data: json!({ "key": key, "value": parse(value)? }).to_string(),
            schema: 1,
        },
    )
    .await
    .map_err(store_error)?;
    recorder
        .record(
            tx,
            &SETTING_PUT,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "workspace_setting",
                    id: Some(key),
                    name: Some(key),
                },
                changes: &[],
                details: &[("value", value), ("version", &written.version.to_string())],
                compute_id: None,
            },
        )
        .await?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_closed_and_every_key_has_a_default_of_its_shape() {
        assert_eq!(default_of("run_code"), Some(Value::Bool(false)));
        assert_eq!(default_of("kernel_internet"), Some(Value::Bool(true)));
        assert_eq!(default_of("compute.default"), Some(Value::Null));
        assert_eq!(
            default_of(PERSONAL_QUOTA_KEY),
            Some(json!(100_000_000_000_i64))
        );
        assert_eq!(
            default_of(DOWNLOAD_MAX_ROWS_KEY),
            Some(json!(DEFAULT_DOWNLOAD_MAX_ROWS))
        );
        assert_eq!(default_of("COMPUTE.DEFAULT"), None);
        assert_eq!(default_of("owner_team.default"), Some(Value::Null));
        assert_eq!(default_of("owner_team.required"), Some(Value::Bool(false)));
        assert_eq!(default_of("RUN_CODE"), None);
        for (key, shape, _) in KEYS {
            let default = default_of(key).unwrap_or_default();
            assert!(check_value(*shape, &default).is_ok(), "{key}");
        }
    }

    #[test]
    fn values_are_checked_against_the_key_shape() {
        assert!(check_value(Shape::Bool, &json!(true)).is_ok());
        assert!(check_value(Shape::Bool, &json!("true")).is_err());
        assert!(
            check_value(
                Shape::ComputeOrNull,
                &json!("cmp_0123456789abcdefghjkmnpqrs")
            )
            .is_ok()
        );
        assert!(check_value(Shape::ComputeOrNull, &json!("not an id")).is_err());
        assert!(check_value(Shape::ComputeOrNull, &json!(7)).is_err());
        let team = TeamId::from_uuid(Uuid::now_v7()).to_string();
        assert!(check_value(Shape::TeamOrNull, &json!(team)).is_ok());
        assert!(check_value(Shape::TeamOrNull, &Value::Null).is_ok());
        let compute = json!("cmp_0123456789abcdefghjkmnpqrs");
        assert!(check_value(Shape::TeamOrNull, &compute).is_err());
        assert!(check_value(Shape::TeamOrNull, &json!(true)).is_err());
        assert!(check_value(Shape::BytesOrNull, &Value::Null).is_ok());
        assert!(check_value(Shape::BytesOrNull, &json!(-1)).is_err());
        assert!(check_value(Shape::BytesOrNull, &json!(0)).is_ok());
        assert!(check_value(Shape::BytesOrNull, &json!(1.5)).is_err());
        assert!(check_value(Shape::BytesOrNull, &json!(true)).is_err());
        assert!(check_value(Shape::Count, &json!(0)).is_err());
        assert!(check_value(Shape::Count, &json!(1)).is_ok());
        assert!(check_value(Shape::KernelHosts, &json!(["pypi.org", "db.example:5432"])).is_ok());
        assert!(check_value(Shape::KernelHosts, &json!(["*.pypi.org"])).is_err());
        assert!(check_value(Shape::KernelHosts, &Value::Null).is_err());
        assert!(check_value(Shape::IsolationOrNull, &Value::Null).is_ok());
        assert!(check_value(Shape::IsolationOrNull, &json!("microvm")).is_ok());
        assert!(check_value(Shape::IsolationOrNull, &json!("docker")).is_err());
        assert!(check_value(Shape::IdleLimits, &json!({"session": 600})).is_ok());
        assert!(check_value(Shape::IdleLimits, &json!({"session": 59})).is_err());
        assert!(check_value(Shape::Hosts, &json!([{"name": "pypi.org"}])).is_ok());
        assert!(check_value(Shape::Hosts, &json!(["pypi.org"])).is_err());
        assert!(check_value(Shape::Hosts, &Value::Null).is_err());
    }

    /// Nit 2 of Fable 8254378: the write itself refuses a workspace that is no longer `active`.
    #[tokio::test]
    async fn the_upsert_writes_nothing_on_a_deleting_workspace()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let caller = Caller {
            org_id: Uuid::new_v4(),
            principal_id: Uuid::new_v4(),
        };
        let ws = Uuid::new_v4();
        let mut tx = db.store.organization(caller.org_id).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(caller.org_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(ws.simple().to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state, deleted_at, \
             purge_after) VALUES ($1, $2, 'w', 'w', $3, 'local', 'deleting', now(), now())",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(ws.simple().to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(caller.org_id, ws).await?;
        let written = upsert(&mut tx, caller, ws, PERSONAL_QUOTA_KEY, "1000", 0)
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert!(written.is_none());
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM workspace_settings")
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(rows, 0);
        Ok(())
    }
}
