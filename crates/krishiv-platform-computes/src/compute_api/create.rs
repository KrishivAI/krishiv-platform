// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /computes` (CM-T11 slice 1c): creates a compute, or registers an existing server with `backend:
//! registered`. `201` with the [`Compute`] and its `Location`; the row, its claim row and the request's
//! idempotency answer are committed in one transaction of the workspace.
//!
//! **Checks, in this order** (each refusal is `400` naming the field and writes nothing, except the name's two
//! `409`s): the body's fields ([`ComputeCreate`], unknown fields refused); the name (a DNS label of 1 to 63
//! characters *(mine: the console form's rule)*, never `default`: `KRISHIV_COMPUTE_NAME_RESERVED`); `kind`
//! (`shared`, the default, or `job`; `pipeline` waits for phase 3 *(mine)*; a `registered` compute is `shared`);
//! `profile` (default by kind: `sql` for `shared`, `batch` for `job` *(mine)*; `pipeline` waits for phase 3);
//! `backend` (one the install offers, [`ComputeRules::backends`], the first the default; else
//! `KRISHIV_COMPUTE_BACKEND_UNAVAILABLE`); the size ([`SizeList::for_new`]); `engine_setting`
//! (`KRISHIV_COMPUTE_ENGINE_SETTING_INVALID`, then the admin's list:
//! `KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED`); `idle_timeout` (absent: the workspace default of the profile;
//! `null`: always on; a `batch` or `registered` compute takes none,
//! `KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE`, and a `registered` one stores none); `limits` (a `registered` compute takes
//! no `max_queued`, [`registered_limits`]); the registered URLs (only and always with `registered`, [`crate::registered_url`]); the workload rule (so a create in the
//! operations workspace is refused). A live compute with the same `name_key` is `409`
//! `KRISHIV_COMPUTE_NAME_TAKEN`.
//!
//! The creator is the owner (`owner_principal`, `created_by`) and holds `USE`, `RUN` and `MANAGE` on it. The
//! compute is created stopped: `:start` starts it.
//!
//! **Not here yet:** the per-person limit of computes; the workspace's own idle defaults are the install's ([`ComputeRules::idle_defaults`]) until
//! a workspace setting stores them.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::install::new_computes_take_line;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, PlatformId, WorkspaceId};
use serde::{Deserialize, Deserializer};
use utoipa::ToSchema;
use uuid::Uuid;

use super::audit::{attempted, record};
use super::read::{Row, wire_new, workspace};
use super::setup::SETUP_COMPUTE;
use super::wire::{Compute, Privilege};
use super::{ComputeApi, ComputeRules, caller, during, internal, invalid, object_body};
use crate::auto::{Auto, Bounds, Knob, Mode};
use crate::claims::ComputeKey;
use crate::engine::{Channel, EngineError, EngineSetting};
use crate::refusal::KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED;
use crate::registered_url::{normalise_connect_url, normalise_flight_sql_url};
use crate::settings::{IdleRule, KRISHIV_COMPUTE_LIMIT_INVALID, Limits, Profile};

/// `KRISHIV_COMPUTE_NAME_TAKEN`: a live compute of the workspace has the name's key.
pub const KRISHIV_COMPUTE_NAME_TAKEN: &str = "KRISHIV_COMPUTE_NAME_TAKEN";
/// `KRISHIV_COMPUTE_NAME_RESERVED`: `default` is setup's.
pub const KRISHIV_COMPUTE_NAME_RESERVED: &str = "KRISHIV_COMPUTE_NAME_RESERVED";
/// `KRISHIV_COMPUTE_ENGINE_SETTING_INVALID`: none of a channel, a minor line or an exact version.
pub const KRISHIV_COMPUTE_ENGINE_SETTING_INVALID: &str = "KRISHIV_COMPUTE_ENGINE_SETTING_INVALID";
/// `KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE`: an idle timeout for a profile that has none.
pub const KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE: &str =
    "KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE";
/// `KRISHIV_COMPUTE_BACKEND_UNAVAILABLE`: a backend the install does not offer.
pub const KRISHIV_COMPUTE_BACKEND_UNAVAILABLE: &str = "KRISHIV_COMPUTE_BACKEND_UNAVAILABLE";

/// The body of `POST /computes` (the console's `ComputeChange`, plus the registered fields).
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputeCreate {
    /// A DNS label of 1 to 63 characters; not `default`.
    pub name: String,
    /// A size name of `GET .../compute-sizes`.
    pub size: String,
    /// `shared` (the default) or `job`.
    #[serde(default)]
    pub kind: Option<String>,
    /// `sql`, `notebook`, `batch` or `agent`; by default `sql` for `shared`, `batch` for `job`.
    #[serde(default)]
    pub profile: Option<String>,
    /// A backend the install offers; by default the install's first.
    #[serde(default)]
    pub backend: Option<String>,
    /// `stable`, `lts`, `preview`, a minor line or an exact version. Absent: the minor line of the engine this release
    /// ships (its exact version when that is a pre-release); `stable` on an install made before 0.2.
    #[serde(default)]
    pub engine_setting: Option<String>,
    /// Seconds, or `null` for always on; absent takes the workspace's default for the profile.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<u32>)]
    pub idle_timeout: Option<Option<u32>>,
    /// `auto` (the default) or `fixed`; a `registered` compute is `fixed`. With `auto`, Auto moves the idle timeout and
    /// `limits.concurrency` except where this body names them: send only the fields that a person set.
    #[serde(default)]
    #[schema(value_type = Option<super::ComputeMode>)]
    pub mode: Option<String>,
    /// The bounds of Auto's values.
    #[serde(default)]
    #[schema(value_type = Option<super::AutoBounds>)]
    pub auto: Option<serde_json::Value>,
    /// The compute's own limits.
    #[serde(default)]
    #[schema(value_type = Option<super::ComputeLimits>)]
    pub limits: Option<serde_json::Value>,
    /// `registered` only, required there: `sc://host[:port]/;use_ssl=true`.
    #[serde(default)]
    pub url: Option<String>,
    /// `registered` only: `grpc+tls://host:port`.
    #[serde(default)]
    pub flight_sql_url: Option<String>,
    /// `registered` only: the server trusts the install's root.
    #[serde(default)]
    pub trusts_install_root: Option<bool>,
}

/// A field that is present (`Some`), with `null` as `Some(None)`; absent is `None` through `#[serde(default)]`.
pub(super) fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// What a create stores, checked.
#[derive(Debug)]
struct Checked {
    name: String,
    name_key: String,
    kind: &'static str,
    profile: Profile,
    backend: String,
    size: String,
    /// `None` takes the install's default ([`default_engine`]).
    engine_setting: Option<String>,
    idle_timeout: Option<i32>,
    limits: serde_json::Value,
    auto: Auto,
    url: Option<String>,
    flight_sql_url: Option<String>,
    trusts_install_root: bool,
}

/// `400` naming one field, with a class.
pub(super) fn refused_field(
    class: &'static str,
    field: &str,
    message: impl Into<String>,
) -> HttpError {
    HttpError(
        ApiError::invalid_fields(
            message,
            vec![FieldProblem {
                field: field.to_owned(),
                problem: class.to_owned(),
            }],
        )
        .with_class(class, None),
    )
}

/// `400` naming one field, with no class of its own.
pub(super) fn bad_field(field: &str, message: impl Into<String>) -> HttpError {
    HttpError(ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: field.to_owned(),
            problem: "invalid".to_owned(),
        }],
    ))
}

/// A name is a DNS label (for Kubernetes object names) that begins with a letter, as every resource's name does:
/// 1 to 63 lowercase ASCII letters, digits and inner hyphens.
fn dns_label(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.last() != Some(&b'-')
}

/// Checks `engine_setting` against its grammar and the admin's list; the stored word.
pub(super) fn engine_setting(rules: &ComputeRules, text: &str) -> Result<String, HttpError> {
    let setting = EngineSetting::parse(text).map_err(|e| {
        refused_field(
            KRISHIV_COMPUTE_ENGINE_SETTING_INVALID,
            "engine_setting",
            format!("The engine setting is not valid: {e}."),
        )
    })?;
    if let Some(engines) = &rules.engines {
        engines.resolve(&setting, None).map_err(|e: EngineError| {
            refused_field(
                e.error_class(),
                "engine_setting",
                format!(
                    "The engine setting is not allowed: {e}. Allowed here: {}.",
                    engines
                        .allowed()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        })?;
    }
    Ok(setting.to_string())
}

/// The setting of a new compute that names no engine: what stays on the shipped engine
/// ([`EngineSetting::staying_on`]), worked out now and not stored for the install; `stable` on an install made before
/// 0.2 ([`new_computes_take_line`]) or when the install has no engine list.
pub(super) async fn default_engine(
    tx: &mut TenantTx,
    rules: &ComputeRules,
) -> Result<String, HttpError> {
    let installed = rules
        .engines
        .as_ref()
        .and_then(|e| e.channel(Channel::Stable));
    let setting = match installed {
        Some(installed) if new_computes_take_line(tx).await.map_err(internal)? => {
            EngineSetting::staying_on(installed)
        }
        _ => EngineSetting::default(),
    };
    engine_setting(rules, &setting.to_string())
}

/// The `idle_timeout` column for `profile`: `given` absent takes the default, `Some(None)` is always on.
pub(super) fn idle_timeout(
    rules: &ComputeRules,
    profile: Profile,
    given: Option<Option<u32>>,
) -> Result<Option<i32>, HttpError> {
    let seconds = match (profile.shipped_idle(), given) {
        (Some(IdleRule::After(_)), None) => rules
            .idle_defaults
            .idle_for(profile, rules.idle)
            .and_then(IdleRule::idle_timeout),
        (Some(IdleRule::After(_)), Some(set)) => {
            rules.idle.check(set).map_err(|e| {
                refused_field(
                    e.error_class(),
                    "idle_timeout",
                    format!("The idle timeout is out of range: {e}."),
                )
            })?;
            set
        }
        (_, None | Some(None)) => None,
        (_, Some(Some(_))) => {
            return Err(refused_field(
                KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE,
                "idle_timeout",
                format!("A {profile} compute takes no idle timeout: it stops after its run."),
            ));
        }
    };
    seconds
        .map(i32::try_from)
        .transpose()
        .map_err(|_| bad_field("idle_timeout", "The idle timeout is too large."))
}

/// A `registered` compute's `idle_timeout` column: none, since idle stop does not apply to a server we do not
/// start; a timeout given is refused naming the field, `null` is accepted (Fable b3a6c1fb3, nit 7).
pub(super) fn registered_idle(given: Option<Option<u32>>) -> Result<Option<i32>, HttpError> {
    match given {
        Some(Some(_)) => Err(refused_field(
            KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE,
            "idle_timeout",
            "A registered compute takes no idle timeout: the platform does not stop it.",
        )),
        None | Some(None) => Ok(None),
    }
}

/// Refuses the limits that are new since 0.1 on a `registered` compute: the platform cannot put them in force on a
/// server it does not configure. Those 0.1 took stay accepted, and `enforcement` answers `not_applicable` for them;
/// `null` removes any. `given` is what the request names, not what is stored.
pub(super) fn registered_limits(given: &serde_json::Value) -> Result<(), HttpError> {
    if given.get("max_queued").is_some_and(|v| !v.is_null()) {
        return Err(refused_field(
            KRISHIV_COMPUTE_LIMIT_INVALID,
            "limits",
            "A registered compute takes no `max_queued`: the platform does not configure its server.",
        ));
    }
    Ok(())
}

/// Checks a full `limits` object; the stored jsonb.
pub(super) fn limits(value: &serde_json::Value) -> Result<serde_json::Value, HttpError> {
    let limits = Limits::from_json(value).map_err(|e| {
        refused_field(
            e.error_class(),
            "limits",
            format!("The limits are not valid: {e}."),
        )
    })?;
    Ok(limits.to_json())
}

/// Reads a `mode`. Auto's other goals need a compute's size to follow its load, which no release does yet.
pub(super) fn mode(word: &str, registered: bool) -> Result<Mode, HttpError> {
    let refused = |message: &str| refused_field(KRISHIV_COMPUTE_LIMIT_INVALID, "mode", message);
    match word {
        "cost" | "speed" => Err(refused("The mode is not valid: mode: needs sizing (C23).")),
        "auto" if registered => Err(refused(
            "A registered compute is `fixed`: the platform does not configure its server.",
        )),
        word => Mode::parse(word)
            .map_err(|_| refused("The mode is not valid: it is `auto` or `fixed`.")),
    }
}

/// Reads the full `auto` bounds. A registered compute takes none, as it takes no `mode: auto`: nothing would use them.
pub(super) fn bounds(
    rules: &ComputeRules,
    value: &serde_json::Value,
    registered: bool,
) -> Result<Bounds, HttpError> {
    if registered && value.as_object().is_none_or(|bounds| !bounds.is_empty()) {
        return Err(refused_field(
            KRISHIV_COMPUTE_LIMIT_INVALID,
            "auto",
            "A registered compute is `fixed` and takes no `auto` bounds: the platform does not configure its server.",
        ));
    }
    Bounds::from_json(value, rules.idle).map_err(|e| {
        refused_field(
            KRISHIV_COMPUTE_LIMIT_INVALID,
            "auto",
            format!("The bounds are not valid: {e}."),
        )
    })
}

/// A new compute's mode, bounds and pins: what the body names is pinned.
fn new_auto(
    rules: &ComputeRules,
    body: &ComputeCreate,
    registered: bool,
) -> Result<Auto, HttpError> {
    let mut auto = Auto {
        mode: match body.mode.as_deref() {
            Some(word) => mode(word, registered)?,
            None if registered => Mode::Fixed,
            None => Mode::Auto,
        },
        bounds: match &body.auto {
            Some(value) => bounds(rules, value, registered)?,
            None => Bounds::default(),
        },
        ..Auto::default()
    };
    if body.idle_timeout.is_some() {
        auto.pin(Knob::IdleTimeout);
    }
    if body
        .limits
        .as_ref()
        .is_some_and(|l| l.get("concurrency").is_some())
    {
        auto.pin(Knob::Concurrency);
    }
    Ok(auto)
}

fn check(api: &ComputeApi, body: ComputeCreate) -> Result<Checked, HttpError> {
    let rules = &api.rules;
    if !dns_label(&body.name) {
        return Err(bad_field(
            "name",
            "A compute name is 1 to 63 lowercase letters, digits and inner hyphens, beginning with a letter.",
        ));
    }
    let name_key = api.access.name_key(&body.name);
    if name_key == api.access.name_key(SETUP_COMPUTE) {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::Conflict,
                "The name `default` is the setup compute's; choose another.",
            )
            .with_class(KRISHIV_COMPUTE_NAME_RESERVED, None),
        ));
    }
    if let Err(why) = krishiv_platform_types::names::resource_name_key(&body.name) {
        return Err(HttpError(why.into_api_error("compute", "name", &body.name)));
    }
    let kind = match body.kind.as_deref() {
        None | Some("shared") => "shared",
        Some("job") => "job",
        Some(other) => {
            return Err(bad_field(
                "kind",
                format!("Compute kind {other:?} is not one you can create: `shared` or `job`."),
            ));
        }
    };
    let profile = match body.profile.as_deref() {
        None if kind == "job" => Profile::Batch,
        None => Profile::Sql,
        Some(word) => Profile::parse(word)
            .ok()
            .filter(|p| *p != Profile::Pipeline)
            .ok_or_else(|| {
                bad_field(
                    "profile",
                    format!(
                        "Profile {word:?} is not one you can create: sql, notebook, batch or agent."
                    ),
                )
            })?,
    };
    let backend = match &body.backend {
        None => rules.backends.first().cloned().ok_or_else(|| {
            refused_field(
                KRISHIV_COMPUTE_BACKEND_UNAVAILABLE,
                "backend",
                "This install offers no backend for computes.",
            )
        })?,
        Some(b) if rules.backends.contains(b) => b.clone(),
        Some(b) => {
            return Err(refused_field(
                KRISHIV_COMPUTE_BACKEND_UNAVAILABLE,
                "backend",
                format!("This install does not offer the {b:?} backend."),
            ));
        }
    };
    let registered = backend == "registered";
    if registered && kind == "job" {
        // A job's run reaches its member directly and a registered server has none we start.
        return Err(bad_field(
            "kind",
            "A registered compute is `shared`: a job runs on a compute the platform starts.",
        ));
    }
    let size = rules
        .sizes
        .for_new(&body.size)
        .map_err(|e| refused_field(e.error_class(), "size", format!("{e}.")))?
        .name
        .clone();
    let engine_setting = match body.engine_setting.as_deref() {
        Some(text) => Some(engine_setting(rules, text)?),
        // The platform starts no engine for it.
        None if registered => Some(EngineSetting::default().to_string()),
        None => None,
    };
    let idle_timeout = if registered {
        registered_idle(body.idle_timeout)?
    } else {
        idle_timeout(rules, profile, body.idle_timeout)?
    };
    let auto = new_auto(rules, &body, registered)?;
    let limits = body.limits.unwrap_or_else(|| serde_json::json!({}));
    if registered {
        registered_limits(&limits)?;
    }
    let limits = self::limits(&limits)?;
    let (url, flight_sql_url) = if registered {
        let url = body
            .url
            .as_deref()
            .ok_or_else(|| bad_field("url", "A registered compute needs its `url`."))?;
        let url = normalise_connect_url(url)
            .map_err(|e| refused_field(e.error_class(), e.field.as_str(), format!("{e}.")))?;
        let flight = body
            .flight_sql_url
            .as_deref()
            .map(normalise_flight_sql_url)
            .transpose()
            .map_err(|e| refused_field(e.error_class(), e.field.as_str(), format!("{e}.")))?;
        (Some(url), flight)
    } else {
        for (field, set) in [
            ("url", body.url.is_some()),
            ("flight_sql_url", body.flight_sql_url.is_some()),
            ("trusts_install_root", body.trusts_install_root.is_some()),
        ] {
            if set {
                return Err(bad_field(
                    field,
                    format!("`{field}` is for a registered compute only."),
                ));
            }
        }
        (None, None)
    };
    Ok(Checked {
        name: body.name,
        name_key,
        kind,
        profile,
        backend,
        size,
        engine_setting,
        idle_timeout,
        limits,
        auto,
        url,
        flight_sql_url,
        trusts_install_root: registered && body.trusts_install_root.unwrap_or(false),
    })
}

/// `POST /api/v1/w/{ws}/computes`.
pub(super) async fn create(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let body: ComputeCreate = object_body(&body, "a compute")?;
    let checked = check(&api, body)?;
    let outside = api.access.outside(&caller).await.map_err(HttpError)?;
    let owner = api
        .access
        .principal(caller.org_id, caller.principal_id)
        .await
        .map_err(HttpError)?;
    // The request's own task, so a dropped request cannot split the insert from its commit.
    tokio::spawn(async move {
        insert(
            &api,
            &caller,
            workspace_id,
            checked,
            (owner, outside.in_operations_workspace),
            (recorder, reservation),
        )
        .await
    })
    .await
    .map_err(|e| internal(during("the create's handler: ", &e)))?
}

async fn insert(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    c: Checked,
    (owner, in_operations_workspace): (super::ComputePrincipal, bool),
    (recorder, reservation): (Recorder, Option<idempotency::Reservation>),
) -> Result<Response, HttpError> {
    let tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    let name = c.name.clone();
    let mut attempt = Attempt::begin(tx).await?;
    let made = if in_operations_workspace {
        Err(HttpError(
            ApiError::new(
                ErrorCode::Conflict,
                "A compute of the operations workspace is made by its module, not by the API.",
            )
            .with_class(KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED, None),
        ))
    } else {
        insert_in(
            attempt.tx(),
            api,
            (caller, workspace_id),
            c,
            owner,
            (&recorder, reservation.as_ref()),
        )
        .await
    };

    let on = attempted(None, Some(&name));
    let answer = attempt.end(&recorder, &super::CREATE, &on, made).await?;
    Ok(answer.into_response())
}

/// The create, in its transaction.
async fn insert_in(
    tx: &mut TenantTx,
    api: &ComputeApi,
    (caller, workspace_id): (&Caller, Uuid),
    c: Checked,
    owner: super::ComputePrincipal,
    (recorder, reservation): (&Recorder, Option<&idempotency::Reservation>),
) -> Result<StoredAnswer, HttpError> {
    let id = Uuid::now_v7();
    let label = (api.rules.label)();
    let idle = if c.backend == "registered" {
        crate::policy::Idle::NotApplicable
    } else {
        super::enforce::idle_of(c.profile, c.idle_timeout)
    };
    super::enforce::check(
        tx,
        api,
        workspace_id,
        caller.principal_id,
        true,
        crate::policy::Facts {
            size: &c.size,
            profile: c.profile,
            idle,
        },
    )
    .await?;
    let engine = match c.engine_setting {
        Some(setting) => setting,
        None => default_engine(tx, &api.rules).await?,
    };
    let row = sqlx::query_as!(
        Row,
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                               backend, engine_setting, spark_version, idle_timeout, limits, owner_principal, \
                               created_by, url, flight_sql_url, trusts_install_root, limits_confirmed, mode, \
                               auto_bounds, pinned) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15, $16, $17, $18, $14, $19, $20, $21) \
         RETURNING id, name, kind, size, profile, backend, workload, engine_setting, spark_version, idle_timeout, \
                   limits::text AS \"limits!\", limits_confirmed::text AS \"limits_confirmed!\", mode, auto_bounds, pinned, auto_values, owner_principal, url, flight_sql_url, health_ok, \
                   trusts_install_root, trust_stale, \
                   false AS \"fresh!\", health_reason, desired_state, stop_reason, start_refusal, generation, \
                   (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\"",
        caller.org_id,
        workspace_id,
        id,
        c.name,
        c.name_key,
        label,
        c.kind,
        c.size,
        c.profile.as_str(),
        c.backend,
        engine,
        api.rules.spark_version,
        c.idle_timeout,
        c.limits,
        caller.principal_id,
        c.url,
        c.flight_sql_url,
        c.trusts_install_root,
        c.auto.mode.as_str(),
        serde_json::to_value(c.auto.bounds).map_err(internal)?,
        &c.auto.pinned_words(),
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| taken(e, &c.name))?;
    sqlx::query!(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
        caller.org_id,
        workspace_id,
        id,
    )
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    let key = ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id: id,
    };
    record(recorder, tx, &super::CREATE, &key, &[], &[]).await?;
    let rights = vec![Privilege::Use, Privilege::Run, Privilege::Manage];
    let compute: Compute = wire_new(&api.rules, row, rights, owner)?;
    let body = serde_json::to_value(&compute).map_err(internal)?;
    let location = format!(
        "/api/v1/w/{}/computes/{}",
        WorkspaceId::from_uuid(workspace_id),
        compute.name
    );
    let answer = StoredAnswer::new(StatusCode::CREATED, body).location(location);
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}

/// The live-name index's refusal is `409` `KRISHIV_COMPUTE_NAME_TAKEN`; any other error is ours.
fn taken(e: sqlx::Error, name: &str) -> HttpError {
    let live_name = e
        .as_database_error()
        .and_then(|d| d.constraint())
        .is_some_and(|c| c == "computes_live_name");
    if live_name {
        HttpError(
            ApiError::new(
                ErrorCode::Conflict,
                format!("A compute named {name:?} exists in this workspace."),
            )
            .with_class(KRISHIV_COMPUTE_NAME_TAKEN, None),
        )
    } else {
        internal(e)
    }
}
