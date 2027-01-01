// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `PATCH /computes/{compute}` and `DELETE /computes/{compute}` (CM-T11 slice 1c), both `MANAGE`, both with
//! `If-Match` = the `generation` (stale: `412`; absent or `*`: the last write wins). Both lock the claim row, then
//! the compute row ([`crate::claims`]' lock order), so a start or a pass in between waits.
//!
//! **`PATCH`** is a JSON merge patch (RFC 7396) of the editable fields: `idle_timeout`, `engine_setting`,
//! `profile`, `limits` (merged by key, `null` removes one; the result is checked whole; a named limit is also
//! confirmed, `limits_confirmed`, which one stored by 0.1 is not; `max_queued` is refused for a `registered` one)
//! and, for a `registered` compute, `url`, `flight_sql_url` (checked as at register; `flight_sql_url` `null` removes
//! it) and `trusts_install_root`. A new `url` resets the health check (`not_checked` until the new address answers).
//! `limits: null` removes every limit; an empty patch `{}` writes nothing. A `null` that cannot remove anything
//! (`url`, `profile`, `engine_setting`, `trusts_install_root`) is `400` naming the field; `idle_timeout: null` is
//! always on (a `registered` compute takes no idle timeout). Every other field (`name`, `kind`, `backend`, `size`:
//! `:resize`) is refused naming it. A profile change without `idle_timeout` takes the new profile's rule when the
//! old one does not fit it (a `batch` compute has none; one leaving `batch` gets the default) *(mine)*. The values
//! apply to the next member: a running member keeps its engine and limits until it is replaced. `200` with the
//! compute as `GET` answers it. The body is checked before the caller's rights, so a malformed body or a refused
//! `null` is `400` even for a caller who would get `404`; neither answer says whether the compute exists (Opus
//! 476ad1c18, nit 3).
//!
//! **`DELETE`** answers `204`: the compute is absent from that moment, stopped with `stop_reason` `Delete` and
//! the start refusal `deleted`; the pass drains its members (due at once). An operation in flight on it ends
//! `cancelled`. A workspace whose MCP compute it is (`workspace_agent_settings.default_mcp_compute_id`) names
//! none after it.
//!
//! Each writes its audit record in the change's transaction; a `PATCH`'s names the fields whose value changed.
//!
//! **Not here yet:** refusal of a delete while a job, pipeline or notebook default names the compute
//! (`KRISHIV_COMPUTE_IN_USE` with the names): none of the three is stored on main yet, so nothing names a compute.
//! Each check comes with its table.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::operation::Outcome;
use krishiv_platform_api::{Caller, HttpError, IfMatch};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Change;
use krishiv_platform_types::{ApiError, ComputeId, PlatformId};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::act::find;
use super::audit::{attempted, record};
use super::create::{
    bad_field, bounds, engine_setting, idle_timeout, limits, mode, present, refused_field,
    registered_idle, registered_limits,
};
use super::read::{one, workspace};
use super::wire::Privilege;
use super::{ComputeApi, caller, during, internal, invalid, object_body};
use crate::auto::{Auto, BOUNDS_FIELDS, Knob, Mode, VALUES_FIELDS};
use crate::claims::ComputeKey;
use crate::operations;
use crate::registered_url::{normalise_connect_url, normalise_flight_sql_url};
use crate::settings::{IdleRule, Profile};
use crate::{router_table, start};

/// A `PATCH` body: the editable fields; any other is refused.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    #[serde(default, deserialize_with = "present")]
    idle_timeout: Option<Option<u32>>,
    #[serde(default, deserialize_with = "present")]
    engine_setting: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    profile: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    limits: Option<Option<Map<String, Value>>>,
    #[serde(default, deserialize_with = "present")]
    mode: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    auto: Option<Option<Map<String, Value>>>,
    #[serde(default, deserialize_with = "present")]
    pinned: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "present")]
    url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    flight_sql_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    trusts_install_root: Option<Option<bool>>,
}

impl Patch {
    /// `{}`: nothing to change, so nothing is written (the generation stays).
    const fn is_empty(&self) -> bool {
        self.idle_timeout.is_none()
            && self.engine_setting.is_none()
            && self.profile.is_none()
            && self.limits.is_none()
            && self.mode.is_none()
            && self.auto.is_none()
            && self.pinned.is_none()
            && self.url.is_none()
            && self.flight_sql_url.is_none()
            && self.trusts_install_root.is_none()
    }

    /// The first field set to `null` that cannot be removed: a merge patch's `null` means remove, so it is
    /// refused naming the field rather than read as "no change" (Fable b3a6c1fb3, nit 5). `idle_timeout: null`
    /// and `flight_sql_url: null` do remove (no idle stop; no Flight SQL address); `limits` entries are merged.
    fn kept_null(&self) -> Option<&'static str> {
        [
            ("engine_setting", matches!(self.engine_setting, Some(None))),
            ("profile", matches!(self.profile, Some(None))),
            ("mode", matches!(self.mode, Some(None))),
            ("pinned", matches!(self.pinned, Some(None))),
            ("url", matches!(self.url, Some(None))),
            (
                "trusts_install_root",
                matches!(self.trusts_install_root, Some(None)),
            ),
        ]
        .into_iter()
        .find_map(|(field, null)| null.then_some(field))
    }
}

/// What a `PATCH` names of Auto's columns.
#[derive(Debug, Clone, Copy)]
struct Names {
    /// `mode`: written; otherwise the stored word stays, also one a later release wrote.
    mode: bool,
    /// `auto: null`: every bound goes, a later release's too.
    no_bounds: bool,
    /// `idle_timeout`, `limits`, `auto`, `mode` or `pinned`: Auto's evidence starts again (`auto_since`), so no step
    /// rests on signals of the setting before.
    reset: bool,
}

impl Names {
    const fn of(patch: &Patch) -> Self {
        Self {
            mode: patch.mode.is_some(),
            no_bounds: matches!(patch.auto, Some(None)),
            reset: patch.idle_timeout.is_some()
                || patch.limits.is_some()
                || patch.auto.is_some()
                || patch.mode.is_some()
                || patch.pinned.is_some(),
        }
    }
}

/// The locked row's editable columns.
pub(super) struct Current {
    generation: i64,
    pub(super) backend: String,
    profile: String,
    idle_timeout: Option<i32>,
    engine_setting: String,
    limits: Value,
    limits_confirmed: Value,
    auto: Auto,
    url: Option<String>,
    flight_sql_url: Option<String>,
    trusts_install_root: bool,
}

/// The editable columns as a record writes them, in the registry's order.
type Shown = [(&'static str, Option<String>); 10];

impl Current {
    fn shown(&self) -> Shown {
        [
            ("idle_timeout", self.idle_timeout.map(|s| s.to_string())),
            ("engine_setting", Some(self.engine_setting.clone())),
            ("profile", Some(self.profile.clone())),
            ("limits", Some(self.limits.to_string())),
            ("mode", Some(self.auto.mode.as_str().to_owned())),
            (
                "auto",
                serde_json::to_value(self.auto.bounds)
                    .ok()
                    .map(|b| b.to_string()),
            ),
            ("pinned", Some(self.auto.pinned_words().join(","))),
            ("url", self.url.clone()),
            ("flight_sql_url", self.flight_sql_url.clone()),
            (
                "trusts_install_root",
                Some(self.trusts_install_root.to_string()),
            ),
        ]
    }
}

/// The caller's access to the named compute: its id with `MANAGE`; `404` when absent or hidden, `403` without
/// `MANAGE`.
pub(super) async fn managed(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
) -> Result<Uuid, HttpError> {
    let compute_id = find(api, caller, workspace_id, name).await?;
    let rights = api
        .access
        .privileges(caller, workspace_id, compute_id)
        .await
        .map_err(HttpError)?;
    if !rights.contains(&Privilege::Use) {
        return Err(HttpError(ApiError::hidden()));
    }
    if !rights.contains(&Privilege::Manage) {
        return Err(HttpError(ApiError::permission_denied(
            "You need MANAGE on this compute.",
            serde_json::json!([]),
        )));
    }
    Ok(compute_id)
}

/// Locks the claim row, then the live compute row; `404` when it was deleted since.
pub(super) async fn lock(tx: &mut TenantTx, key: &ComputeKey) -> Result<Current, HttpError> {
    sqlx::query_scalar!(
        "SELECT 1 AS \"one!\" FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let row = sqlx::query!(
        "SELECT generation, backend, profile, idle_timeout, engine_setting, limits, limits_confirmed, \
                mode, auto_bounds, pinned, auto_values, url, flight_sql_url, trusts_install_root \
         FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL FOR UPDATE",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?
    .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let auto = Auto::from_columns(&row.mode, &row.auto_bounds, &row.pinned, &row.auto_values)
        .map_err(internal)?;
    Ok(Current {
        generation: row.generation,
        backend: row.backend,
        profile: row.profile,
        idle_timeout: row.idle_timeout,
        engine_setting: row.engine_setting,
        limits: row.limits,
        limits_confirmed: row.limits_confirmed,
        auto,
        url: row.url,
        flight_sql_url: row.flight_sql_url,
        trusts_install_root: row.trusts_install_root,
    })
}

fn generation(current: &Current) -> Result<u64, HttpError> {
    u64::try_from(current.generation).map_err(internal)
}

/// `stored` with the merge patch `changes`: `null` removes an entry.
fn merged(stored: Value, changes: &Map<String, Value>) -> Value {
    let mut merged = match stored {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for (k, v) in changes {
        if v.is_null() {
            merged.remove(k);
        } else {
            merged.insert(k.clone(), v.clone());
        }
    }
    Value::Object(merged)
}

/// The new idle column: as given, or kept when it still fits the profile, or the profile's rule.
fn new_idle(
    api: &ComputeApi,
    before: Profile,
    after: Profile,
    stored: Option<i32>,
    given: Option<Option<u32>>,
) -> Result<Option<i32>, HttpError> {
    if given.is_some() {
        return idle_timeout(&api.rules, after, given);
    }
    let timed = |p: Profile| matches!(p.shipped_idle(), Some(IdleRule::After(_)));
    if timed(before) == timed(after) {
        Ok(stored)
    } else {
        idle_timeout(&api.rules, after, None)
    }
}

/// What the change leaves of the mode, the bounds, the pins and Auto's values. A field that the change names is the
/// person's from now on, also where `pinned` leaves it out.
fn new_auto(api: &ComputeApi, current: &Current, patch: &Patch) -> Result<Auto, HttpError> {
    let mut auto = current.auto.clone();
    let registered = current.backend == "registered";
    if let Some(Some(word)) = &patch.mode {
        auto.set_mode(mode(word, registered)?);
    }
    auto.bounds = match &patch.auto {
        None => auto.bounds,
        Some(None) => bounds(&api.rules, &Value::Object(Map::new()), registered)?,
        Some(Some(changes)) => {
            let stored = serde_json::to_value(auto.bounds).map_err(internal)?;
            bounds(&api.rules, &merged(stored, changes), registered)?
        }
    };
    if let Some(Some(words)) = &patch.pinned {
        auto.pinned = words
            .iter()
            .map(|w| Knob::parse(w))
            .collect::<Result<_, _>>()
            .map_err(|e| bad_field("pinned", format!("The pinned fields are not valid: {e}.")))?;
        for knob in Knob::ALL {
            if auto.pinned.contains(&knob) {
                auto.forget(knob);
            }
        }
    }
    if patch.idle_timeout.is_some() {
        auto.pin(Knob::IdleTimeout);
    }
    let names_concurrency =
        |l: &Option<Map<String, Value>>| l.as_ref().is_none_or(|l| l.contains_key("concurrency"));
    if patch.limits.as_ref().is_some_and(names_concurrency) {
        auto.pin(Knob::Concurrency);
    }
    Ok(auto)
}

/// `PATCH /api/v1/w/{ws}/computes/{compute}`.
pub(super) async fn patch(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let patch: Patch = object_body(
        &body,
        "a compute change (`idle_timeout`, `engine_setting`, `profile`, `limits`, `mode`, `auto`, `pinned`, \
         `url`, `flight_sql_url`, `trusts_install_root`)",
    )?;
    if let Some(field) = patch.kept_null() {
        return Err(bad_field(
            field,
            format!("`{field}` cannot be removed: give a value, or leave it out to keep it."),
        ));
    }
    let compute_id = managed(&api, &caller, workspace_id, &name).await?;
    let key = ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id,
    };
    let task_api = api.clone();
    tokio::spawn(async move { write_patch(&task_api, &recorder, &key, &if_match, patch).await })
        .await
        .map_err(|e| internal(during("the change's handler: ", &e)))??;
    one(&api, &caller, workspace_id, &name, Some(compute_id)).await
}

async fn write_patch(
    api: &ComputeApi,
    recorder: &Recorder,
    key: &ComputeKey,
    if_match: &IfMatch,
    patch: Patch,
) -> Result<(), HttpError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = write_patch_in(attempt.tx(), api, recorder, key, if_match, patch).await;
    attempt
        .end(recorder, &super::PATCH, &attempted(Some(&id), None), made)
        .await
}

/// The change, in its transaction.
async fn write_patch_in(
    tx: &mut TenantTx,
    api: &ComputeApi,
    recorder: &Recorder,
    key: &ComputeKey,
    if_match: &IfMatch,
    patch: Patch,
) -> Result<(), HttpError> {
    let current = lock(tx, key).await?;
    if_match.check(generation(&current)?)?;
    if patch.is_empty() {
        return Ok(());
    }
    let auto = new_auto(api, &current, &patch)?;
    let patch_names = Names::of(&patch);
    let shown = current.shown();
    let before = Profile::parse(&current.profile).map_err(internal)?;
    let after = match patch.profile.flatten().as_deref() {
        None => before,
        Some(word) => Profile::parse(word)
            .ok()
            .filter(|p| *p != Profile::Pipeline)
            .ok_or_else(|| {
                bad_field(
                    "profile",
                    format!("Profile {word:?} is not one a compute takes: sql, notebook, batch or agent."),
                )
            })?,
    };
    let registered = current.backend == "registered";
    let idle = if registered {
        registered_idle(patch.idle_timeout)?
    } else {
        new_idle(api, before, after, current.idle_timeout, patch.idle_timeout)?
    };
    if !registered && (after != before || patch.idle_timeout.is_some()) {
        super::enforce::check_existing(tx, api, key, (after, idle)).await?;
    }
    let engine = match patch.engine_setting.flatten().as_deref() {
        Some(text) => engine_setting(&api.rules, text)?,
        None => current.engine_setting,
    };
    let (limits_after, confirmed_after) = match patch.limits {
        None => (current.limits, current.limits_confirmed),
        // The merge patch's `null` for the whole object: every limit off.
        Some(None) => {
            let none = limits(&Value::Object(Map::new()))?;
            (none.clone(), none)
        }
        // A named limit is confirmed, also with the value it has; the others stay as they are.
        Some(Some(changes)) => {
            let both = (
                limits(&merged(current.limits, &changes))?,
                limits(&merged(current.limits_confirmed, &changes))?,
            );
            if registered {
                registered_limits(&Value::Object(changes))?;
            }
            both
        }
    };
    let only_registered = [
        ("url", patch.url.is_some()),
        ("flight_sql_url", patch.flight_sql_url.is_some()),
        ("trusts_install_root", patch.trusts_install_root.is_some()),
    ];
    if let Some((field, _)) = only_registered.iter().find(|(_, given)| *given)
        && !registered
    {
        return Err(bad_field(
            field,
            format!("`{field}` is for a registered compute only."),
        ));
    }
    let url = match patch.url.flatten().as_deref() {
        Some(u) => Some(
            normalise_connect_url(u)
                .map_err(|e| refused_field(e.error_class(), e.field.as_str(), format!("{e}.")))?,
        ),
        None => current.url.clone(),
    };
    // A new address has not answered yet: the old server's check says nothing of it (Fable a0f785a75, finding 4).
    let new_address = url != current.url;
    let flight_sql_url = match patch.flight_sql_url {
        Some(Some(u)) => Some(
            normalise_flight_sql_url(&u)
                .map_err(|e| refused_field(e.error_class(), e.field.as_str(), format!("{e}.")))?,
        ),
        Some(None) => None,
        None => current.flight_sql_url,
    };
    let written = Current {
        generation: current.generation,
        backend: current.backend,
        profile: after.as_str().to_owned(),
        idle_timeout: idle,
        engine_setting: engine,
        limits: limits_after,
        limits_confirmed: confirmed_after,
        auto,
        url,
        flight_sql_url,
        trusts_install_root: patch
            .trusts_install_root
            .flatten()
            .unwrap_or(current.trusts_install_root),
    };
    // An older process keeps what a later release wrote: the mode is written only
    // when the body names it, and the bounds and Auto's values replace only the keys this version knows, unless the body
    // removes every bound (`auto: null`) or the mode becomes `fixed` (no values then).
    let known_bounds: Vec<String> = BOUNDS_FIELDS.iter().map(|f| (*f).to_owned()).collect();
    let known_values: Vec<String> = VALUES_FIELDS.iter().map(|f| (*f).to_owned()).collect();
    let new_mode = patch_names.mode.then(|| written.auto.mode.as_str());
    let to_fixed = patch_names.mode && written.auto.mode == Mode::Fixed;
    sqlx::query!(
        "UPDATE computes SET profile = $4, idle_timeout = $5, engine_setting = $6, limits = $7, url = $8, \
                flight_sql_url = $9, trusts_install_root = $10, \
                limits_confirmed = $12, mode = coalesce($13, mode), pinned = $15, \
                auto_bounds = CASE WHEN $17 THEN $14 ELSE (auto_bounds - $18::text[]) || $14 END, \
                auto_values = CASE WHEN $19 THEN '{}'::jsonb ELSE (auto_values - $20::text[]) || $16 END, \
                auto_since = CASE WHEN $21 THEN now() ELSE auto_since END, \
                health_ok = health_ok AND NOT $11, \
                health_checked_at = CASE WHEN $11 THEN NULL ELSE health_checked_at END, \
                health_reason = CASE WHEN $11 THEN NULL ELSE health_reason END, \
                generation = generation + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        written.profile,
        written.idle_timeout,
        written.engine_setting,
        written.limits,
        written.url,
        written.flight_sql_url,
        written.trusts_install_root,
        new_address,
        written.limits_confirmed,
        new_mode,
        serde_json::to_value(written.auto.bounds).map_err(internal)?,
        &written.auto.pinned_words(),
        serde_json::to_value(&written.auto.values).map_err(internal)?,
        patch_names.no_bounds,
        &known_bounds,
        to_fixed,
        &known_values,
        patch_names.reset,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    let now = written.shown();
    let changes: Vec<Change<'_>> = shown
        .iter()
        .zip(&now)
        .filter(|((_, before), (_, after))| before != after)
        .map(|((field, before), (_, after))| Change {
            field,
            before: before.as_deref(),
            after: after.as_deref(),
            secret: false,
        })
        .collect();
    record(recorder, tx, &super::PATCH, key, &changes, &[]).await?;
    Ok(())
}

/// `DELETE /api/v1/w/{ws}/computes/{compute}`.
pub(super) async fn delete(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let compute_id = managed(&api, &caller, workspace_id, &name).await?;
    let key = ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id,
    };
    tokio::spawn(async move { write_delete(&api, &recorder, &key, &if_match).await })
        .await
        .map_err(|e| internal(during("the delete's handler: ", &e)))??;
    Ok(StatusCode::NO_CONTENT)
}

async fn write_delete(
    api: &ComputeApi,
    recorder: &Recorder,
    key: &ComputeKey,
    if_match: &IfMatch,
) -> Result<(), HttpError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = write_delete_in(api, attempt.tx(), recorder, key, if_match).await;
    attempt
        .end(recorder, &super::DELETE, &attempted(Some(&id), None), made)
        .await
}

/// The delete, in its transaction.
async fn write_delete_in(
    api: &ComputeApi,
    tx: &mut TenantTx,
    recorder: &Recorder,
    key: &ComputeKey,
    if_match: &IfMatch,
) -> Result<(), HttpError> {
    let current = lock(tx, key).await?;
    if_match.check(generation(&current)?)?;
    remove_in(tx, key).await?;
    api.access
        .forget(tx, key.org_id, key.workspace_id, key.compute_id)
        .await?;
    record(recorder, tx, &super::DELETE, key, &[], &[]).await?;
    Ok(())
}

/// The removal of a live compute whose row the caller's transaction holds: the compute is absent from this
/// commit on and its members drain. The caller writes the audit record.
pub(super) async fn remove_in(tx: &mut TenantTx, key: &ComputeKey) -> Result<(), HttpError> {
    let held = sqlx::query_scalar!(
        "SELECT operation_id FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?
    .flatten();
    if let Some(op) = held {
        operations::finish_open(tx, key, op, &Outcome::Cancelled)
            .await
            .map_err(internal)?;
        operations::clear(tx, key).await.map_err(internal)?;
    }
    crate::start::stop_event(
        tx,
        key,
        crate::compute_state::StopReason::Delete,
        "the compute was deleted",
    )
    .await
    .map_err(internal)?;
    sqlx::query!(
        "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', stop_reason = 'Delete', \
                start_refusal = 'deleted', generation = generation + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    sqlx::query!(
        "UPDATE compute_claims SET start_cause = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    // The workspace's MCP compute no longer names it.
    sqlx::query!(
        "UPDATE workspace_agent_settings SET default_mcp_compute_id = NULL, version = version + 1, set_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND default_mcp_compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    // Nor does an agent's own default: a call of it that names no compute uses the workspace's again.
    sqlx::query!(
        "UPDATE agent_workspace_limits SET default_compute_id = NULL, version = version + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND default_compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    // Its own deliveries end here: a request in flight finds its token gone.
    sqlx::query!(
        "DELETE FROM compute_report_tokens WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    sqlx::query!(
        "DELETE FROM compute_report_positions WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    sqlx::query!(
        "DELETE FROM compute_report_state WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    // Due at once, past a pass in flight, with the loops woken; the router's rows say `deleted` at this commit
    // (absent from that moment).
    start::wake(tx, key)
        .await
        .map_err(|e| internal(during("the delete's wake: ", &e)))?;
    router_table::publish(tx, key).await.map_err(internal)?;
    Ok(())
}
