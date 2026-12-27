// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alert rule routes under `/api/v1/w/{ws}/alert-rules` (OP-1 piece 5): list, create, read, change and delete.
//! Reading asks for `use` on the workspace, writing for `manage`; the rules themselves are [`crate::alerts`]'.
//!
//! **The answer** adds what the evaluator wrote: `state` (`firing` while the rule has an open event, `ok`, or
//! `disabled`) and `last_fired_at`.
//!
//! **A compute in `params`** is shown only to a caller who manages that compute: for anyone else the answer leaves
//! `params.compute` out and names it in `params_hidden`. A change keeps the hidden value, whether it sends no
//! `params` or `params` without `compute`.
//!
//! **Each handler asks which computes the caller manages before it begins its transaction**, so a request never holds
//! one pool connection while it waits for a second.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, store_error, time_text,
};
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId, PlatformId,
    ServicePrincipalId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::alerts::{self, Rule, RuleChange, RuleError, RuleInput, Standing};
use crate::queries::ManagedComputes;

const USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

const MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// An alert rule as the API answers it.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AlertRule {
    /// `alr_...`.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What it watches: `query_long`, `query_failures`, `queue_wait`, `compute_stopped`, `access_refused`,
    /// `run_failed` or `run_long`.
    pub kind: String,
    /// The kind's parameters.
    #[schema(value_type = Object)]
    pub params: Map<String, Value>,
    /// The parameters left out of `params` because the caller may not see them (`compute`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub params_hidden: Vec<String>,
    /// How long a window's condition holds before an event opens.
    pub for_seconds: i64,
    /// Whether the rule is evaluated.
    pub enabled: bool,
    /// Where events are sent (empty until notification channels exist).
    #[schema(value_type = Vec<Object>)]
    pub destinations: Vec<Value>,
    /// Who created it: `usr_...` or `sp_...`.
    pub created_by: String,
    /// `firing`, `ok` or `disabled`.
    pub state: String,
    /// When it last fired.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_fired_at: Option<String>,
    /// The version, also the `ETag`.
    pub version: u64,
}

/// The body of a create.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewAlertRule {
    /// 1 to 200 characters.
    pub name: String,
    /// What it watches.
    pub kind: String,
    /// The kind's parameters.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub params: Map<String, Value>,
    /// 0 to 86400 for `query_failures` and `queue_wait`, 0 for the others.
    #[serde(default)]
    pub for_seconds: i64,
    /// Whether the rule is evaluated; `true` when left out.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Must be empty until notification channels exist.
    #[serde(default)]
    #[schema(value_type = Vec<Object>)]
    pub destinations: Vec<Value>,
}

const fn yes() -> bool {
    true
}

/// The body of a change; a field left out is kept. The kind cannot change.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertRuleChange {
    /// A new name.
    pub name: Option<String>,
    /// All of the kind's parameters, replacing the old ones.
    #[schema(value_type = Option<Object>)]
    pub params: Option<Map<String, Value>>,
    /// A new hold.
    pub for_seconds: Option<i64>,
    /// `false` stops evaluating and closes the rule's open events; `true` starts again from now.
    pub enabled: Option<bool>,
    /// New destinations.
    #[schema(value_type = Option<Vec<Object>>)]
    pub destinations: Option<Vec<Value>>,
}

/// `GET /api/v1/w/{ws}/alert-rules`.
pub static LIST_ALERT_RULES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alert-rules",
    USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["id"])
.doc(Doc {
    operation_id: "list_alert_rules",
    summary: "The alert rules of the workspace, by id.",
    request: None,
    answers: &[Answer::json(200, "The rules.", page_of::<AlertRule>)],
});

/// `POST /api/v1/w/{ws}/alert-rules`.
pub static CREATE_ALERT_RULE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/alert-rules",
    MANAGE,
    Audit::Action("alert_rule.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_alert_rule",
    summary: "Adds an alert rule; a workspace holds at most 100.",
    request: Some(schema::<NewAlertRule>),
    answers: &[Answer::json(201, "The rule.", schema::<AlertRule>)],
});

/// `GET /api/v1/w/{ws}/alert-rules/{rule}`.
pub static GET_ALERT_RULE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alert-rules/{rule}",
    USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_alert_rule",
    summary: "One alert rule.",
    request: None,
    answers: &[Answer::json(200, "The rule.", schema::<AlertRule>)],
});

/// `PATCH /api/v1/w/{ws}/alert-rules/{rule}`.
pub static UPDATE_ALERT_RULE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/alert-rules/{rule}",
    MANAGE,
    Audit::Action("alert_rule.update"),
)
.phase(2)
.doc(Doc {
    operation_id: "update_alert_rule",
    summary: "Changes an alert rule: its name, parameters, hold or destinations, or disables and enables it.",
    request: Some(schema::<AlertRuleChange>),
    answers: &[Answer::json(200, "The rule.", schema::<AlertRule>)],
});

/// `DELETE /api/v1/w/{ws}/alert-rules/{rule}`.
pub static DELETE_ALERT_RULE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/alert-rules/{rule}",
    MANAGE,
    Audit::Action("alert_rule.delete"),
)
.phase(2)
.doc(Doc {
    operation_id: "delete_alert_rule",
    summary: "Removes an alert rule and its events.",
    request: None,
    answers: &[Answer::empty(204, "The rule is removed.")],
});

/// The entries of this module.
#[must_use]
pub fn alert_rule_entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_ALERT_RULES,
        &CREATE_ALERT_RULE,
        &GET_ALERT_RULE,
        &UPDATE_ALERT_RULE,
        &DELETE_ALERT_RULE,
    ]
}

/// What the alert rule routes share. Cheap to clone.
#[derive(Clone)]
pub struct AlertRules {
    store: Store,
    managed: Arc<dyn ManagedComputes>,
}

impl std::fmt::Debug for AlertRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlertRules").finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The workspace and a rule's id of a path; `404` for an id that is not a rule's.
fn rule_path(ws: &str, rule: &str) -> Result<(Uuid, String), ApiError> {
    let ws = workspace_of(ws)?;
    if !rule.starts_with("alr_") || rule.len() != 30 {
        return Err(ApiError::not_found().with_cause(Cause::new("the path names no alert rule id")));
    }
    Ok((ws, rule.to_owned()))
}

fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    krishiv_platform_api::operation_routes::workspace_of(text)
}

fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

/// What to answer for a rule that cannot be written.
fn refused(error: RuleError) -> ApiError {
    let error = match error {
        RuleError::Db(e) => return db(e),
        other => other,
    };
    let field = match &error {
        RuleError::Name => "name".to_owned(),
        RuleError::Kind(_) | RuleError::NotYet(_) => "kind".to_owned(),
        RuleError::Param { name, .. } => format!("params.{name}"),
        RuleError::ForSeconds(_) => "for_seconds".to_owned(),
        RuleError::Destinations => "destinations".to_owned(),
        RuleError::Full => {
            return ApiError::new(ErrorCode::Conflict, format!("{error}."))
                .with_hint("Delete a rule first.");
        }
        RuleError::Stale => return ApiError::stale_version(),
        RuleError::Stored(_) => {
            return ApiError::new(ErrorCode::Internal, "The server failed.")
                .with_cause(Cause::new("a stored alert rule does not read"));
        }
        RuleError::Db(_) => return ApiError::new(ErrorCode::Internal, "The server failed."),
    };
    bad_field(&field, &error.to_string())
}

fn db(error: sqlx::Error) -> ApiError {
    store_error(StoreError::Database(error))
}

fn failure(error: StoreError) -> HttpError {
    HttpError(store_error(error))
}

/// `caller`'s principal as a record names it: `sp_...` for a service principal or agent, else `usr_...`.
async fn principal_text(tx: &mut TenantTx, caller: &Caller) -> Result<String, ApiError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(caller.principal_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
    Ok(match kind.as_deref() {
        Some("service" | "agent") => ServicePrincipalId::from_uuid(caller.principal_id).to_string(),
        _ => PersonId::from_uuid(caller.principal_id).to_string(),
    })
}

/// The answer of `rule`, with what the evaluator wrote and only the computes the caller manages.
fn answer(rule: Rule, standing: Standing, managed: &[String]) -> Result<AlertRule, ApiError> {
    let mut params = rule.params;
    let mut params_hidden = Vec::new();
    if let Some(compute) = params.get("compute").and_then(Value::as_str)
        && !alerts::sees_compute(managed, compute)
    {
        params.remove("compute");
        params_hidden.push("compute".to_owned());
    }
    let state = if !rule.enabled {
        "disabled"
    } else if standing.firing {
        "firing"
    } else {
        "ok"
    };
    Ok(AlertRule {
        id: rule.id,
        name: rule.name,
        kind: rule.kind.word().to_owned(),
        params,
        params_hidden,
        for_seconds: rule.for_seconds,
        enabled: rule.enabled,
        destinations: rule.destinations,
        created_by: rule.created_by,
        state: state.to_owned(),
        last_fired_at: standing.last_fired_at.map(time_text).transpose()?,
        version: rule.version,
    })
}

/// The fields of `rule` as a record writes them.
fn fields(rule: &Rule) -> [(&'static str, String); 6] {
    [
        ("name", rule.name.clone()),
        ("kind", rule.kind.word().to_owned()),
        ("params", Value::Object(rule.params.clone()).to_string()),
        ("for_seconds", rule.for_seconds.to_string()),
        ("enabled", rule.enabled.to_string()),
        (
            "destinations",
            Value::Array(rule.destinations.clone()).to_string(),
        ),
    ]
}

fn changed<'a>(id: &'a str, name: Option<&'a str>, changes: &'a [Change<'a>]) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "alert_rule",
            id: Some(id),
            name,
        },
        changes,
        details: &[],
        compute_id: None,
    }
}

const fn change<'a>(field: &'a str, before: Option<&'a str>, after: Option<&'a str>) -> Change<'a> {
    Change {
        field,
        before,
        after,
        secret: false,
    }
}

impl AlertRules {
    /// Over `store`, with `managed` answering which computes a caller manages.
    #[must_use]
    pub fn new(store: Store, managed: Arc<dyn ManagedComputes>) -> Self {
        Self { store, managed }
    }

    async fn workspace(&self, caller: &Caller, ws: Uuid) -> Result<TenantTx, HttpError> {
        self.store
            .workspace(caller.org_id, ws)
            .await
            .map_err(failure)
    }

    /// The computes in `ws` that `caller` manages. Asked before a handler begins its transaction: the answer may open
    /// its own.
    async fn managed(&self, caller: &Caller, ws: Uuid) -> Result<Vec<String>, HttpError> {
        self.managed.managed(caller, ws).await.map_err(HttpError)
    }

    /// The answers of `rules`, read in `tx`, showing only the computes in `managed`.
    async fn answers(
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        managed: &[String],
        rules: Vec<Rule>,
    ) -> Result<Vec<AlertRule>, ApiError> {
        let ids: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
        let standing: HashMap<String, Standing> = alerts::standing(tx, (caller.org_id, ws), &ids)
            .await
            .map_err(refused)?;
        rules
            .into_iter()
            .map(|rule| {
                let standing = standing.get(&rule.id).copied().unwrap_or_default();
                answer(rule, standing, managed)
            })
            .collect()
    }

    async fn list(
        &self,
        caller: Caller,
        ws: Uuid,
        query: &ListQuery,
        raw: Option<&str>,
    ) -> Result<Page<AlertRule>, HttpError> {
        let size = PageSize::new(query.page_size).map_err(HttpError)?.get() as usize;
        let filters = filters_of(raw);
        let after = query
            .page_token
            .as_ref()
            .map(|token| {
                let key = decode(token, &filters, Timestamp::now())?;
                key.first()
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        bad_field("page_token", "is not one this server wrote for this list")
                    })
            })
            .transpose()
            .map_err(HttpError)?;
        let managed = self.managed(&caller, ws).await?;
        let mut tx = self.workspace(&caller, ws).await?;
        let mut rules = alerts::list(&mut tx, (caller.org_id, ws))
            .await
            .map_err(|e| HttpError(refused(e)))?;
        if let Some(after) = &after {
            rules.retain(|r| r.id.as_str() > after.as_str());
        }
        let more = rules.len() > size;
        rules.truncate(size);
        let next_page_token = rules.last().filter(|_| more).map(|last| {
            encode(
                vec![Value::from(last.id.as_str())],
                &filters,
                Timestamp::now(),
            )
        });
        let items = Self::answers(&mut tx, &caller, ws, &managed, rules)
            .await
            .map_err(HttpError)?;
        tx.rollback().await.map_err(failure)?;
        Ok(Page {
            items,
            next_page_token,
        })
    }

    async fn get(&self, caller: Caller, ws: Uuid, id: &str) -> Result<Response, HttpError> {
        let managed = self.managed(&caller, ws).await?;
        let mut tx = self.workspace(&caller, ws).await?;
        let rule = alerts::get(&mut tx, (caller.org_id, ws), id)
            .await
            .map_err(|e| HttpError(refused(e)))?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        let tag = ETag(rule.version);
        let answer = Self::one(&mut tx, &caller, ws, &managed, rule).await?;
        tx.rollback().await.map_err(failure)?;
        Ok((tag, ApiJson(answer)).into_response())
    }

    async fn one(
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        managed: &[String],
        rule: Rule,
    ) -> Result<AlertRule, HttpError> {
        Self::answers(tx, caller, ws, managed, vec![rule])
            .await
            .map_err(HttpError)?
            .pop()
            .ok_or_else(|| HttpError(ApiError::not_found()))
    }

    async fn create(
        &self,
        caller: Caller,
        ws: Uuid,
        recorder: Recorder,
        body: NewAlertRule,
    ) -> Result<Response, HttpError> {
        let input = RuleInput {
            name: body.name,
            kind: body.kind,
            params: body.params,
            for_seconds: body.for_seconds,
            enabled: body.enabled,
            destinations: body.destinations,
        };
        // A refused rule's fields stay out of the record: they may be long, or hold what the database refuses.
        let checked = alerts::check(&input).is_ok();
        let id = alerts::new_rule_id();
        let texts = [
            ("name", input.name.clone()),
            ("kind", input.kind.clone()),
            ("params", Value::Object(input.params.clone()).to_string()),
            ("for_seconds", input.for_seconds.to_string()),
            ("enabled", input.enabled.to_string()),
            (
                "destinations",
                Value::Array(input.destinations.clone()).to_string(),
            ),
        ];
        let changes: Vec<Change<'_>> = if checked {
            texts
                .iter()
                .map(|(field, after)| change(field, None, Some(after)))
                .collect()
        } else {
            Vec::new()
        };
        let on = changed(&id, checked.then_some(input.name.as_str()), &changes);
        let managed = self.managed(&caller, ws).await?;
        let mut attempt = Attempt::begin(self.workspace(&caller, ws).await?).await?;
        let made = async {
            let created_by = principal_text(attempt.tx(), &caller)
                .await
                .map_err(HttpError)?;
            let rule =
                alerts::create_with_id(attempt.tx(), (caller.org_id, ws), &id, &input, &created_by)
                    .await
                    .map_err(|e| HttpError(refused(e)))?;
            recorder
                .record(attempt.tx(), &CREATE_ALERT_RULE, &on)
                .await?;
            let answer = Self::one(attempt.tx(), &caller, ws, &managed, rule.clone()).await?;
            Ok((rule.version, answer))
        }
        .await;
        let (version, answer) = attempt
            .end(&recorder, &CREATE_ALERT_RULE, &on, made)
            .await?;
        let location = format!(
            "/api/v1/w/{}/alert-rules/{}",
            WorkspaceId::from_uuid(ws),
            answer.id
        );
        Ok((
            StatusCode::CREATED,
            [(header::LOCATION, location)],
            ETag(version),
            ApiJson(answer),
        )
            .into_response())
    }

    async fn update(
        &self,
        caller: Caller,
        ws: Uuid,
        id: &str,
        recorder: Recorder,
        if_match: IfMatch,
        body: AlertRuleChange,
    ) -> Result<Response, HttpError> {
        let key = (caller.org_id, ws);
        let managed = self.managed(&caller, ws).await?;
        let mut attempt = Attempt::begin(self.workspace(&caller, ws).await?).await?;
        let old = alerts::get(attempt.tx(), key, id)
            .await
            .map_err(|e| HttpError(refused(e)))?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        let request = RuleChange {
            name: body.name,
            params: body.params,
            for_seconds: body.for_seconds,
            enabled: body.enabled,
            destinations: body.destinations,
            managed: Some(managed.clone()),
        };
        let made = alerts::update(attempt.tx(), key, id, &if_match, &request)
            .await
            .map_err(|e| HttpError(refused(e)))
            .and_then(|new| new.ok_or_else(|| HttpError(ApiError::not_found())));
        let before = fields(&old);
        let after = made.as_ref().ok().map(fields);
        let changes: Vec<Change<'_>> = after
            .as_ref()
            .map(|after| {
                before
                    .iter()
                    .zip(after.iter())
                    .filter(|((_, b), (_, a))| b != a)
                    .map(|((field, b), (_, a))| change(field, Some(b), Some(a)))
                    .collect()
            })
            .unwrap_or_default();
        let on = changed(id, Some(&old.name), &changes);
        let made = match made {
            // A change that changes nothing keeps the version and leaves no record.
            Ok(new) if new.version == old.version => Ok(new),
            Ok(new) => recorder
                .record(attempt.tx(), &UPDATE_ALERT_RULE, &on)
                .await
                .map(|()| new),
            Err(error) => Err(error),
        };
        let made = match made {
            Ok(rule) => Self::one(attempt.tx(), &caller, ws, &managed, rule).await,
            Err(error) => Err(error),
        };
        let answer = attempt
            .end(&recorder, &UPDATE_ALERT_RULE, &on, made)
            .await?;
        Ok((ETag(answer.version), ApiJson(answer)).into_response())
    }

    async fn delete(
        &self,
        caller: Caller,
        ws: Uuid,
        id: &str,
        recorder: Recorder,
        if_match: IfMatch,
    ) -> Result<StatusCode, HttpError> {
        let key = (caller.org_id, ws);
        let mut attempt = Attempt::begin(self.workspace(&caller, ws).await?).await?;
        let old = alerts::get(attempt.tx(), key, id)
            .await
            .map_err(|e| HttpError(refused(e)))?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        let on = changed(id, Some(&old.name), &[]);
        let made = async {
            if !alerts::delete(attempt.tx(), key, id, &if_match)
                .await
                .map_err(|e| HttpError(refused(e)))?
            {
                return Err(HttpError(ApiError::not_found()));
            }
            recorder.record(attempt.tx(), &DELETE_ALERT_RULE, &on).await
        }
        .await;
        attempt
            .end(&recorder, &DELETE_ALERT_RULE, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }
}

/// Mounts [`alert_rule_entries`] on `router`, answered from `rules`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_alert_rules<S>(
    router: ApiRouter<S>,
    rules: &AlertRules,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (list, create, get, update, delete) = (
        rules.clone(),
        rules.clone(),
        rules.clone(),
        rules.clone(),
        rules.clone(),
    );
    router
        .mount(
            &LIST_ALERT_RULES,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.list(caller, ws, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
            },
        )?
        .mount(
            &CREATE_ALERT_RULE,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  recorder: Recorder,
                  ApiJson(body): ApiJson<NewAlertRule>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                create.create(caller, ws, recorder, body).await
            },
        )?
        .mount(
            &GET_ALERT_RULE,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, rule)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let (ws, id) = rule_path(&ws, &rule).map_err(HttpError)?;
                get.get(caller, ws, &id).await
            },
        )?
        .mount(
            &UPDATE_ALERT_RULE,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, rule)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<AlertRuleChange>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let (ws, id) = rule_path(&ws, &rule).map_err(HttpError)?;
                update
                    .update(caller, ws, &id, recorder, if_match, body)
                    .await
            },
        )?
        .mount(
            &DELETE_ALERT_RULE,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, rule)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let (ws, id) = rule_path(&ws, &rule).map_err(HttpError)?;
                delete
                    .delete(caller, ws, &id, recorder, if_match)
                    .await
                    .map(IntoResponse::into_response)
            },
        )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::alerts::Kind;
    use krishiv_platform_types::ComputeId;

    fn rule(params: Value, enabled: bool) -> Rule {
        Rule {
            id: "alr_01jx0000000000000000000000".to_owned(),
            name: "Slow".to_owned(),
            kind: Kind::QueryLong,
            params: params.as_object().cloned().unwrap_or_default(),
            for_seconds: 0,
            enabled,
            destinations: Vec::new(),
            created_by: "usr_x".to_owned(),
            version: 1,
        }
    }

    #[test]
    fn a_compute_the_caller_does_not_manage_is_hidden() -> Result<(), ApiError> {
        let compute = Uuid::from_u128(7);
        let wire = ComputeId::from_uuid(compute).to_string();
        let params = json!({"seconds": 60, "compute": wire});
        let hidden = answer(rule(params.clone(), true), Standing::default(), &[])?;
        assert_eq!(
            hidden.params,
            *json!({"seconds": 60}).as_object().unwrap_or(&Map::new())
        );
        assert_eq!(hidden.params_hidden, vec!["compute".to_owned()]);
        let shown = answer(
            rule(params, true),
            Standing::default(),
            &[compute.to_string()],
        )?;
        assert_eq!(shown.params.get("compute"), Some(&Value::from(wire)));
        assert!(shown.params_hidden.is_empty());
        Ok(())
    }

    #[test]
    fn the_state_follows_enabled_and_open_events() -> Result<(), ApiError> {
        let firing = Standing {
            firing: true,
            last_fired_at: Some(1_000_000),
        };
        let on = answer(rule(json!({"seconds": 60}), true), firing, &[])?;
        assert_eq!(on.state, "firing");
        assert_eq!(on.last_fired_at.as_deref(), Some("1970-01-01T00:00:01Z"));
        let off = answer(rule(json!({"seconds": 60}), false), firing, &[])?;
        assert_eq!(off.state, "disabled");
        let ok = answer(rule(json!({"seconds": 60}), true), Standing::default(), &[])?;
        assert_eq!(ok.state, "ok");
        assert_eq!(ok.last_fired_at, None);
        Ok(())
    }

    #[test]
    fn refusals_name_their_field() {
        let error = refused(RuleError::Param {
            kind: "query_long",
            name: "seconds".to_owned(),
            why: "a whole number from 10 to 604800".to_owned(),
        });
        assert_eq!(error.status(), 400);
        assert_eq!(refused(RuleError::Full).status(), 409);
        assert_eq!(refused(RuleError::Stale).status(), 412);
    }
}
