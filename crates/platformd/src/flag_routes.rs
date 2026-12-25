// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The feature flag routes (FA-1): the organization's flags and their rules under `/api/v1/org/flags`, for an
//! organization admin, and a workspace's values under `/api/v1/w/{ws}/flags`, for its members.
//!
//! One `ETag` covers a flag and its rules: it is the flag's version, which a rule's change raises too. A flag
//! nobody changed is at version 0. A flag removed and declared again starts from 0 once more, so an `ETag` read
//! before the removal can match again.

use std::collections::BTreeMap;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::workspace_of;
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method, MountError,
    RouteEntry, VersionField, store_error,
};
use krishiv_platform_store::flags::{self, FlagChange, Rule, StoredFlag};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::flags::{Flag, FlagKind, FlagValue};
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, OrgId, PlatformId, WorkspaceId};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// The longest description, as the table takes it.
const MAX_DESCRIPTION: usize = 500;

/// What the flag routes share.
#[derive(Debug, Clone)]
pub struct Flags {
    store: Store,
    registry: &'static [Flag],
}

impl Flags {
    /// Over `store`, for the flags `registry` declares.
    #[must_use]
    pub fn new(store: Store, registry: &'static [Flag]) -> Self {
        Self { store, registry }
    }

    fn declared(&self, key: &str) -> Option<&'static Flag> {
        self.registry.iter().find(|flag| flag.key == key)
    }
}

/// A value given to the organization or to a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FlagRule {
    /// `org` or `workspace`.
    pub scope: String,
    /// `org_...` or `ws_...`.
    pub scope_id: String,
    /// The value.
    pub value: FlagValue,
    /// From when it no longer applies.
    pub expires_at: Option<String>,
}

/// A flag, with what the organization changed about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FlagView {
    /// Its key.
    pub key: String,
    /// The organization's description, else the declared one.
    pub description: Option<String>,
    /// Whether this server's code declares it. One it does not declare can only be removed.
    pub declared: bool,
    /// The values of a variant flag; none for an on/off flag.
    pub variants: Option<Vec<String>>,
    /// The declared default.
    pub declared_default: Option<FlagValue>,
    /// The organization's default, over the declared one.
    pub default: Option<FlagValue>,
    /// Sent to the console.
    pub client_visible: bool,
    /// `active` or `archived`. An archived flag is at its declared default.
    pub state: String,
    /// The version, also the `ETag`.
    pub version: i64,
    /// The rules, the organization's first.
    pub rules: Vec<FlagRule>,
}

/// The organization's flags, by key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FlagList {
    /// Every declared flag, and every changed flag that is no longer declared.
    pub items: Vec<FlagView>,
}

/// The flags' values in a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct WorkspaceFlags {
    /// The value of each flag the console may see, by key.
    pub flags: BTreeMap<String, FlagValue>,
}

fn given<'de, D, T>(from: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(from).map(Some)
}

/// The body of a change; a field left out is kept, and `null` takes the organization's own back.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FlagUpdate {
    /// At most 500 characters.
    #[serde(default, deserialize_with = "given")]
    #[schema(value_type = Option<String>)]
    pub description: Option<Option<String>>,
    /// The organization's default.
    #[serde(default, deserialize_with = "given")]
    #[schema(value_type = Option<FlagValue>)]
    pub default: Option<Option<FlagValue>>,
    /// `active` or `archived`.
    pub state: Option<String>,
}

/// The body of a rule.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewFlagRule {
    /// The value.
    pub value: FlagValue,
    /// An RFC 3339 time from which the rule no longer applies.
    pub expires_at: Option<String>,
}

const ORG_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};
const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `GET /api/v1/org/flags`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/flags",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "list_flags",
    summary: "The feature flags, by key, with their rules.",
    request: None,
    answers: &[Answer::json(200, "The flags.", schema::<FlagList>)],
});

/// `GET /api/v1/org/flags/{flag}`.
pub static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/flags/{flag}",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_flag",
    summary: "One feature flag, with its rules.",
    request: None,
    answers: &[Answer::json(200, "The flag.", schema::<FlagView>)],
});

/// `PATCH /api/v1/org/flags/{flag}`.
pub static UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/org/flags/{flag}",
    ORG_ADMIN,
    Audit::Action("flag.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_flag",
    summary: "Changes the organization's default or description of a flag, or archives it.",
    request: Some(schema::<FlagUpdate>),
    answers: &[Answer::json(200, "The flag.", schema::<FlagView>)],
});

/// `DELETE /api/v1/org/flags/{flag}`.
pub static DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/org/flags/{flag}",
    ORG_ADMIN,
    Audit::Action("flag.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_flag",
    summary: "Removes what is stored of a flag the server no longer declares. A declared flag answers `409`. In a \
              rolling update, a server not yet updated can remove a flag that a newer one declares.",
    request: None,
    answers: &[Answer::empty(204, "The flag is removed.")],
});

/// `PUT /api/v1/org/flags/{flag}/rules/{scope}/{scope_id}`.
pub static SET_RULE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/flags/{flag}/rules/{scope}/{scope_id}",
    ORG_ADMIN,
    Audit::Action("flag_rule.set"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "set_flag_rule",
    summary: "Gives the organization (`org`) or a workspace (`workspace`) a value of a flag.",
    request: Some(schema::<NewFlagRule>),
    answers: &[Answer::json(200, "The flag.", schema::<FlagView>)],
});

/// `DELETE /api/v1/org/flags/{flag}/rules/{scope}/{scope_id}`.
pub static DELETE_RULE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/org/flags/{flag}/rules/{scope}/{scope_id}",
    ORG_ADMIN,
    Audit::Action("flag_rule.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_flag_rule",
    summary: "Takes a rule of a flag away.",
    request: None,
    answers: &[Answer::empty(204, "The rule is removed.")],
});

/// `GET /api/v1/w/{ws}/flags`.
pub static VALUES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/flags",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_workspace_flags",
    summary: "The values of the flags the console may see, in this workspace.",
    request: None,
    answers: &[Answer::json(200, "The values.", schema::<WorkspaceFlags>)],
});

/// The entries of this module.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST,
        &GET,
        &UPDATE,
        &DELETE,
        &SET_RULE,
        &DELETE_RULE,
        &VALUES,
    ]
}

/// Mounts the routes.
///
/// # Errors
/// As [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Flags: FromRef<S>,
{
    router
        .mount(&LIST, list)?
        .mount(&GET, get)?
        .mount(&UPDATE, update)?
        .mount(&DELETE, delete)?
        .mount(&SET_RULE, set_rule)?
        .mount(&DELETE_RULE, delete_rule)?
        .mount(&VALUES, values)
}

fn caller_of(caught: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caught.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

fn not_found() -> HttpError {
    HttpError(ApiError::not_found())
}

fn failure(error: StoreError) -> HttpError {
    HttpError(store_error(error))
}

fn stale() -> HttpError {
    HttpError(ApiError::stale_version())
}

fn bad_field(field: &str, problem: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    ))
}

fn flag_path(path: Result<Path<String>, PathRejection>) -> Result<String, HttpError> {
    path.map(|Path(key)| key).map_err(|_| not_found())
}

/// What a rule is for: the organization, or a workspace.
#[derive(Debug, Clone, Copy)]
struct Scope(Option<Uuid>);

impl Scope {
    fn word(self) -> &'static str {
        if self.0.is_some() { "workspace" } else { "org" }
    }

    fn id(self, org: Uuid) -> String {
        match self.0 {
            Some(ws) => WorkspaceId::from_uuid(ws).to_string(),
            None => OrgId::from_uuid(org).to_string(),
        }
    }

    /// The scope a path names; `404` for a malformed one, or for another organization.
    fn of(scope: &str, id: &str, org: Uuid) -> Result<Self, HttpError> {
        match scope {
            "org" if id == OrgId::from_uuid(org).to_string() => Ok(Self(None)),
            "workspace" => Ok(Self(Some(workspace_of(id).map_err(HttpError)?))),
            _ => Err(not_found()),
        }
    }
}

fn view(
    org: Uuid,
    key: &str,
    declared: Option<&Flag>,
    stored: Option<&StoredFlag>,
    rules: &[Rule],
) -> FlagView {
    let variants = declared.and_then(|flag| match flag.kind {
        FlagKind::Variant { variants, .. } => {
            Some(variants.iter().map(|v| (*v).to_owned()).collect())
        }
        FlagKind::Bool { .. } => None,
    });
    FlagView {
        key: key.to_owned(),
        description: stored
            .and_then(|s| s.description.clone())
            .or_else(|| declared.map(|f| f.description.to_owned())),
        declared: declared.is_some(),
        variants,
        declared_default: declared.map(Flag::default_value),
        default: stored.and_then(|s| s.default_value.clone()),
        client_visible: declared.is_some_and(|f| f.client_visible),
        state: if stored.is_some_and(|s| s.archived) {
            "archived".to_owned()
        } else {
            "active".to_owned()
        },
        version: stored.map_or(0, |s| s.version),
        rules: rules
            .iter()
            .filter(|r| r.flag_key == key)
            .map(|r| {
                let scope = Scope(r.workspace_id);
                FlagRule {
                    scope: scope.word().to_owned(),
                    scope_id: scope.id(org),
                    value: r.value.clone(),
                    expires_at: r.expires_at.map(|t| t.to_string()),
                }
            })
            .collect(),
    }
}

/// One flag, declared or stored; `404` for neither.
async fn read(api: &Flags, tx: &mut TenantTx, org: Uuid, key: &str) -> Result<FlagView, HttpError> {
    let stored = flags::stored(tx).await.map_err(failure)?;
    let stored = stored.iter().find(|s| s.key == key);
    let declared = api.declared(key);
    if declared.is_none() && stored.is_none() {
        return Err(not_found());
    }
    let rules = flags::rules(tx, Some(key)).await.map_err(failure)?;
    Ok(view(org, key, declared, stored, &rules))
}

fn tagged(flag: FlagView) -> Response {
    (ETag(flag.version.unsigned_abs()), ApiJson(flag)).into_response()
}

/// `GET /api/v1/org/flags`.
async fn list(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
) -> Result<ApiJson<FlagList>, HttpError> {
    let caller = caller_of(caught)?;
    let mut tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let stored = flags::stored(&mut tx).await.map_err(failure)?;
    let rules = flags::rules(&mut tx, None).await.map_err(failure)?;
    tx.rollback().await.map_err(failure)?;
    let mut keys: BTreeMap<&str, Option<&StoredFlag>> =
        api.registry.iter().map(|f| (f.key, None)).collect();
    keys.extend(stored.iter().map(|s| (s.key.as_str(), Some(s))));
    let items = keys
        .into_iter()
        .map(|(key, stored)| view(caller.org_id, key, api.declared(key), stored, &rules))
        .collect();
    Ok(ApiJson(FlagList { items }))
}

/// `GET /api/v1/org/flags/{flag}`.
async fn get(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let key = flag_path(path)?;
    let mut tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let flag = read(&api, &mut tx, caller.org_id, &key).await?;
    tx.rollback().await.map_err(failure)?;
    Ok(tagged(flag))
}

/// What the record of a change says of the flag.
fn changed<'a>(key: &'a str, changes: &'a [Change<'a>]) -> Changed<'a> {
    Changed {
        table: RecordTable::Organization,
        object: Object {
            kind: "flag",
            id: Some(key),
            name: Some(key),
        },
        changes,
        details: &[],
        compute_id: None,
    }
}

fn change<'a>(field: &'a str, before: Option<&'a str>, after: Option<&'a str>) -> Change<'a> {
    Change {
        field,
        before,
        after,
        secret: false,
    }
}

fn text(value: Option<&FlagValue>) -> Option<String> {
    value.map(|v| match v {
        FlagValue::Bool(on) => on.to_string(),
        FlagValue::Variant(word) => word.clone(),
    })
}

/// `PATCH /api/v1/org/flags/{flag}`.
async fn update(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<FlagUpdate>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let key = flag_path(path)?;
    let flag = api.declared(&key).ok_or_else(not_found)?;
    let tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut attempt = Attempt::begin(tx).await?;
    let old = read(&api, attempt.tx(), caller.org_id, &key).await?;

    // The organization's own, which the view hides behind the declared one.
    let own = flags::stored(attempt.tx())
        .await
        .map_err(failure)?
        .into_iter()
        .find(|s| s.key == key)
        .and_then(|s| s.description);
    let state = body.state.as_deref();
    let description = body.description.clone().filter(|new| *new != own);
    let default = body.default.clone().filter(|new| *new != old.default);
    let state = state.filter(|new| *new != old.state);
    // As a refused description, a refused default or state stays out of the record.
    let (before, after) = (
        text(old.default.as_ref()),
        text(
            default
                .as_ref()
                .and_then(Option::as_ref)
                .filter(|v| flag.accepts(v)),
        ),
    );
    let mut changes = Vec::new();
    // A refused description stays out of the record: it may be long.
    // The database takes no U+0000.
    let fits = |d: &str| d.chars().count() <= MAX_DESCRIPTION && !d.contains('\0');
    if let Some(new) = &description {
        changes.push(change(
            "description",
            own.as_deref(),
            new.as_deref().filter(|d| fits(d)),
        ));
    }
    if default.is_some() {
        changes.push(change("default", before.as_deref(), after.as_deref()));
    }
    if state.is_some() {
        let known = state.filter(|s| matches!(*s, "active" | "archived"));
        changes.push(change("state", Some(&old.state), known));
    }
    let on = changed(&key, &changes);
    let made = async {
        if_match.check(old.version.unsigned_abs())?;
        if body
            .state
            .as_deref()
            .is_some_and(|s| s != "active" && s != "archived")
        {
            return Err(bad_field("state", "takes `active` or `archived`"));
        }
        if description
            .as_ref()
            .and_then(Option::as_deref)
            .is_some_and(|d| !fits(d))
        {
            return Err(bad_field(
                "description",
                "has at most 500 characters and no NUL",
            ));
        }
        if let Some(Some(value)) = &default
            && !flag.accepts(value)
        {
            return Err(bad_field("default", "is not a value of this flag"));
        }
        if description.is_none() && default.is_none() && state.is_none() {
            return Ok(());
        }
        let new = FlagChange {
            description: description.clone(),
            default_value: default.clone(),
            archived: state.map(|s| s == "archived"),
        };
        flags::change(
            attempt.tx(),
            caller.org_id,
            flag,
            &new,
            caller.principal_id,
            old.version,
        )
        .await
        .map_err(failure)?
        .ok_or_else(stale)?;
        recorder.record(attempt.tx(), &UPDATE, &on).await
    }
    .await;
    let made = match made {
        Ok(()) => read(&api, attempt.tx(), caller.org_id, &key).await,
        Err(error) => Err(error),
    };
    let flag = attempt.end(&recorder, &UPDATE, &on, made).await?;
    Ok(tagged(flag))
}

/// `DELETE /api/v1/org/flags/{flag}`.
async fn delete(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let caller = caller_of(caught)?;
    let key = flag_path(path)?;
    let tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut attempt = Attempt::begin(tx).await?;
    let old = read(&api, attempt.tx(), caller.org_id, &key).await?;
    let on = changed(&key, &[]);
    let made = async {
        if old.declared {
            return Err(HttpError(
                ApiError::new(ErrorCode::Conflict, "This server declares the flag.")
                    .with_hint("Archive it instead."),
            ));
        }
        if_match.check(old.version.unsigned_abs())?;
        let removed =
            flags::remove_flag(attempt.tx(), caller.org_id, api.registry, &key, old.version)
                .await
                .map_err(failure)?;
        if !removed {
            return Err(stale());
        }
        recorder.record(attempt.tx(), &DELETE, &on).await
    }
    .await;
    attempt.end(&recorder, &DELETE, &on, made).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The flag, its scope and the rule it has there now.
struct Target {
    flag: &'static Flag,
    scope: Scope,
    old: FlagView,
    rule: Option<Rule>,
}

async fn target(
    api: &Flags,
    tx: &mut TenantTx,
    org: Uuid,
    path: (String, String, String),
) -> Result<Target, HttpError> {
    let (key, scope, id) = path;
    let flag = api.declared(&key).ok_or_else(not_found)?;
    let scope = Scope::of(&scope, &id, org)?;
    if let Some(ws) = scope.0
        && !flags::workspace_exists(tx, ws).await.map_err(failure)?
    {
        return Err(not_found());
    }
    let old = read(api, tx, org, &key).await?;
    let rule = flags::rules(tx, Some(&key))
        .await
        .map_err(failure)?
        .into_iter()
        .find(|r| r.workspace_id == scope.0);
    Ok(Target {
        flag,
        scope,
        old,
        rule,
    })
}

/// Raises the flag's version, which locks its row against another change of it.
async fn touch(
    tx: &mut TenantTx,
    caller: &Caller,
    flag: &Flag,
    version: i64,
) -> Result<(), HttpError> {
    flags::change(
        tx,
        caller.org_id,
        flag,
        &FlagChange::default(),
        caller.principal_id,
        version,
    )
    .await
    .map_err(failure)?
    .ok_or_else(stale)?;
    Ok(())
}

/// `PUT /api/v1/org/flags/{flag}/rules/{scope}/{scope_id}`.
async fn set_rule(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
    ApiJson(body): ApiJson<NewFlagRule>,
) -> Result<Response, HttpError> {
    let caller = caller_of(caught)?;
    let Path(path) = path.map_err(|_| not_found())?;
    let key = path.0.clone();
    let tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut attempt = Attempt::begin(tx).await?;
    let Target {
        flag,
        scope,
        old,
        rule,
    } = target(&api, attempt.tx(), caller.org_id, path).await?;

    let expires = body
        .expires_at
        .as_deref()
        .map(str::parse::<Timestamp>)
        .transpose()
        // To the microsecond, as it is stored, so that the same request again is the same rule.
        .map(|at| at.and_then(|t| Timestamp::from_microsecond(t.as_microsecond()).ok()));
    let scope_id = scope.id(caller.org_id);
    let before = text(rule.as_ref().map(|r| &r.value));
    let after = text(Some(&body.value).filter(|v| flag.accepts(v)));
    let until_before = rule
        .as_ref()
        .and_then(|r| r.expires_at)
        .map(|t| t.to_string());
    let until_after = expires
        .as_ref()
        .ok()
        .copied()
        .flatten()
        .map(|t| t.to_string());
    let changes = [
        change("scope", None, Some(&scope_id)),
        change("value", before.as_deref(), after.as_deref()),
        change(
            "expires_at",
            until_before.as_deref(),
            until_after.as_deref(),
        ),
    ];
    let on = changed(&key, &changes);
    let made = async {
        if_match.check(old.version.unsigned_abs())?;
        if !flag.accepts(&body.value) {
            return Err(bad_field("value", "is not a value of this flag"));
        }
        let expires = expires.map_err(|_| bad_field("expires_at", "is not an RFC 3339 time"))?;
        let same = rule
            .as_ref()
            .is_some_and(|r| r.value == body.value && r.expires_at == expires);
        if same {
            return Ok(());
        }
        if expires.is_some_and(|at| at <= Timestamp::now()) {
            return Err(bad_field("expires_at", "has passed"));
        }
        touch(attempt.tx(), &caller, flag, old.version).await?;
        flags::set_rule(
            attempt.tx(),
            caller.org_id,
            flag,
            scope.0,
            &body.value,
            expires,
            caller.principal_id,
            rule.as_ref().map(|r| r.revision),
        )
        .await
        .map_err(failure)?
        .ok_or_else(stale)?;
        recorder.record(attempt.tx(), &SET_RULE, &on).await
    }
    .await;
    let made = match made {
        Ok(()) => read(&api, attempt.tx(), caller.org_id, &key).await,
        Err(error) => Err(error),
    };
    let flag = attempt.end(&recorder, &SET_RULE, &on, made).await?;
    Ok(tagged(flag))
}

/// `DELETE /api/v1/org/flags/{flag}/rules/{scope}/{scope_id}`.
async fn delete_rule(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    recorder: Recorder,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let caller = caller_of(caught)?;
    let Path(path) = path.map_err(|_| not_found())?;
    let key = path.0.clone();
    let tx = api
        .store
        .organization(caller.org_id)
        .await
        .map_err(failure)?;
    let mut attempt = Attempt::begin(tx).await?;
    let Target {
        flag,
        scope,
        old,
        rule,
    } = target(&api, attempt.tx(), caller.org_id, path).await?;
    let rule = rule.ok_or_else(not_found)?;
    let scope_id = scope.id(caller.org_id);
    let before = text(Some(&rule.value));
    let changes = [
        change("scope", Some(&scope_id), None),
        change("value", before.as_deref(), None),
    ];
    let on = changed(&key, &changes);
    let made = async {
        if_match.check(old.version.unsigned_abs())?;
        touch(attempt.tx(), &caller, flag, old.version).await?;
        let removed = flags::remove_rule(attempt.tx(), caller.org_id, &key, scope.0, rule.revision)
            .await
            .map_err(failure)?;
        if !removed {
            return Err(stale());
        }
        recorder.record(attempt.tx(), &DELETE_RULE, &on).await
    }
    .await;
    attempt.end(&recorder, &DELETE_RULE, &on, made).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/w/{ws}/flags`.
async fn values(
    State(api): State<Flags>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<ApiJson<WorkspaceFlags>, HttpError> {
    let caller = caller_of(caught)?;
    let Path(ws) = path.map_err(|_| not_found())?;
    let ws = workspace_of(&ws).map_err(HttpError)?;
    let mut tx = api
        .store
        .workspace(caller.org_id, ws)
        .await
        .map_err(failure)?;
    let all = flags::evaluate(&mut tx, api.registry, ws, Timestamp::now())
        .await
        .map_err(failure)?;
    tx.rollback().await.map_err(failure)?;
    let flags = all
        .into_iter()
        .filter(|(key, _)| api.declared(key).is_some_and(|f| f.client_visible))
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    Ok(ApiJson(WorkspaceFlags { flags }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_without_a_caller_is_told_to_sign_in() {
        let refused = caller_of(None).err().map(|HttpError(e)| e);
        assert_eq!(
            refused.as_ref().map(|e| (e.code(), e.message())),
            Some((ErrorCode::Unauthenticated, "Sign in to continue."))
        );
    }
}
