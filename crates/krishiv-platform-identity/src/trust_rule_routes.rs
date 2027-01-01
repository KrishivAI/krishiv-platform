// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of a service principal's trust rules (ID2-1, the token exchange design section 3): `GET`/`POST
//! /api/v1/org/service-principals/{service_principal}/trust-rules` ([`org::TRUST_RULES`],
//! [`org::TRUST_RULE_CREATE`]) and `DELETE .../trust-rules/{rule}` ([`org::TRUST_RULE_DELETE`]), over
//! [`crate::trust_rule`]. [`crate::service_principal_routes::mount`] mounts them.
//!
//! **Who.** An organization admin or a holder of `MANAGE` on the service principal (the entries' holder, which the
//! access check decides). A rule is made only from a console session (`403 session_required` for any token); a
//! rule with another issuer than github.com's or gitlab.com's, a Kubernetes rule and a rule without an end need an
//! organization admin (`403 permission_denied` for a `MANAGE` holder). A delete also takes a token of scope
//! `write`.
//!
//! **A make** checks the body first ([`trust_rule::check`], `400` with the field), then, in one organization
//! transaction under the service principal's row lock: the service principal (unknown `404`, deactivated `409`
//! [`PRINCIPAL_DEACTIVATED`]), the count (`403 quota_exceeded` at [`trust_rule::MAX_RULES`]), the workspaces and
//! the end (`400`), the row and its record `trust_rule.create` (details `issuer`, `claims` as JSON text, `scope`,
//! `workspaces` and `service_principal`). The `201` carries the rule and, for a GitHub rule on `environment`, a
//! warning. A make honours `Idempotency-Key`: a retry with the same key and body gets the stored `201`.
//!
//! **A delete** deletes the rule and the tokens it issued in one transaction, with its record `trust_rule.delete`
//! (the same details); `204`. Another service principal's rule answers like no rule (`404`).

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::{ApiJson, ApiQuery, HttpError};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PlatformId as _, ServicePrincipalId, TrustRuleId,
};

use crate::agent::is_org_admin;
use crate::authn::Signed;
use crate::common::{Presented, TokenScope};
use crate::org;
use crate::own::{
    Context, ListQuery, Paging, may_change, next_token, open, paging, session_required, signed,
};
use crate::routes::{commit, internal, store_failure};
use crate::service_principal;
use crate::service_principal_routes::PRINCIPAL_DEACTIVATED;
use crate::trust_rule::{
    self, Checked, CreatedTrustRule, MAX_RULES, NewRow, NewTrustRule, NotMade, TrustRule,
};

use crate::routes::AuthApi;

/// The service principal of the path; `404` for one that is not a service principal id.
fn principal_id(
    path: Result<Path<String>, PathRejection>,
) -> Result<ServicePrincipalId, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse::<ServicePrincipalId>().ok())
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The service principal and the rule of a `.../trust-rules/{rule}` path; `404` for either malformed.
fn rule_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(ServicePrincipalId, TrustRuleId), HttpError> {
    path.ok()
        .and_then(|Path((sp, rule))| Some((sp.parse().ok()?, rule.parse().ok()?)))
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// A database refusal as its answer.
fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// A `400` naming one field of the body.
fn field(name: &str, problem: &str, message: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: name.to_owned(),
            problem: problem.to_owned(),
        }],
    ))
}

fn not_made(refused: NotMade) -> HttpError {
    match refused {
        NotMade::NotATime => field(
            "expires_at",
            "is not an RFC 3339 time with an offset",
            "The rule's end is not a time.",
        ),
        NotMade::EndsInThePast => field(
            "expires_at",
            "is not in the future",
            "The rule's end is not in the future.",
        ),
        NotMade::PastLongest { max_days } => field(
            "expires_at",
            &format!("is more than {max_days} days away"),
            &format!("A trust rule lives at most {max_days} days in this organization."),
        ),
        NotMade::UnknownWorkspace { id } => field(
            "workspaces",
            &format!(
                "names {}, which is not a workspace of this organization",
                krishiv_platform_types::WorkspaceId::from_uuid(id)
            ),
            "A workspace the rule is limited to does not exist.",
        ),
    }
}

fn scope_word(scope: TokenScope) -> &'static str {
    match scope {
        TokenScope::Read => "read",
        TokenScope::Run => "run",
        TokenScope::Write => "write",
    }
}

/// The record's details of a rule: what it trusts and what it gives.
struct Details {
    issuer: String,
    claims: String,
    scope: &'static str,
    workspaces: String,
    service_principal: String,
}

impl Details {
    fn of(rule: &TrustRule, service_principal: &ServicePrincipalId) -> Self {
        Self {
            issuer: rule.issuer.clone(),
            claims: serde_json::to_string(&rule.claims).unwrap_or_default(),
            scope: scope_word(rule.scope),
            workspaces: rule
                .workspaces
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
            service_principal: service_principal.to_string(),
        }
    }

    fn pairs(&self) -> [(&str, &str); 5] {
        [
            ("issuer", self.issuer.as_str()),
            ("claims", self.claims.as_str()),
            ("scope", self.scope),
            ("workspaces", self.workspaces.as_str()),
            ("service_principal", self.service_principal.as_str()),
        ]
    }
}

/// `GET /api/v1/org/service-principals/{service_principal}/trust-rules`: its rules, oldest first.
pub(crate) async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<TrustRule>>, HttpError> {
    let signed = signed(signed_in)?;
    let id = principal_id(path)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.map(|(created_at, id)| trust_rule::After { created_at, id });
    let mut tx = open(&api, signed.org_id).await?;
    if service_principal::get(&mut tx, signed.org_id, id)
        .await
        .map_err(db)?
        .is_none()
    {
        return Err(HttpError(ApiError::not_found()));
    }
    let page = trust_rule::list(&mut tx, signed.org_id, id.as_uuid(), after.as_ref(), size)
        .await
        .map_err(db)?;
    commit(tx).await?;
    Ok(ApiJson(Page {
        items: page.rules,
        next_page_token: next_token(page.next.map(|a| (a.created_at, a.id)), &filters),
    }))
}

/// `POST /api/v1/org/service-principals/{service_principal}/trust-rules`: a trust rule.
#[expect(
    clippy::too_many_arguments,
    reason = "an axum handler takes one argument per extractor: the path and the idempotency key beside the body"
)]
pub(crate) async fn create(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<NewTrustRule>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    if matches!(context.signed.presented, Presented::Token(_)) {
        return Err(session_required());
    }
    let id = principal_id(path)?;
    let checked: Checked = trust_rule::check(&body).map_err(|refused| {
        field(
            refused.field,
            &refused.problem,
            "The trust rule is not accepted.",
        )
    })?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let principal = service_principal::held(tx, org_id, id)
            .await
            .map_err(db)?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        if checked.needs_admin
            && !is_org_admin(tx, org_id, context.signed.principal_id)
                .await
                .map_err(|e| store_failure(&e))?
        {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "Only an organization admin can make a rule for another issuer than github.com or \
                     gitlab.com, a Kubernetes rule or a rule without an end.",
                )
                .with_hint("Ask an organization admin to make it."),
            ));
        }
        if principal.deactivated {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "The service principal is deactivated, so it cannot get a trust rule.",
                )
                .with_class(PRINCIPAL_DEACTIVATED, None)
                .with_hint("Reactivate it first."),
            ));
        }
        if trust_rule::count(tx, org_id, id.as_uuid())
            .await
            .map_err(db)?
            >= MAX_RULES
        {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::QuotaExceeded,
                    format!("A service principal has at most {MAX_RULES} trust rules."),
                )
                .with_hint("Delete a rule it no longer needs first."),
            ));
        }
        let row = NewRow {
            principal_id: id.as_uuid(),
            created_by: context.signed.principal_id,
            new: &body,
            checked: &checked,
        };
        let rule = trust_rule::create(tx, org_id, &row)
            .await
            .map_err(db)?
            .map_err(not_made)?;
        let rule_id = rule.id.to_string();
        let details = Details::of(&rule, &id);
        context
            .record(
                tx,
                &org::TRUST_RULE_CREATE,
                Object {
                    kind: "trust_rule",
                    id: Some(&rule_id),
                    name: None,
                },
                &details.pairs(),
            )
            .await?;
        let created = CreatedTrustRule {
            rule,
            warning: checked.warning.map(str::to_owned),
        };
        let json = serde_json::to_value(&created)
            .map_err(|_| internal("the trust rule cannot be written as JSON"))?;
        let stored = StoredAnswer::new(StatusCode::CREATED, json);
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    let object = Object {
        kind: "trust_rule",
        id: None,
        name: None,
    };
    let stored = context
        .end(
            attempt,
            &org::TRUST_RULE_CREATE,
            object,
            &[
                ("issuer", checked.issuer.as_str()),
                ("service_principal", sp.as_str()),
            ],
            made,
        )
        .await?;
    Ok(stored.into_response())
}

/// `DELETE /api/v1/org/service-principals/{service_principal}/trust-rules/{rule}`: deletes one of its rules and
/// the tokens it issued.
pub(crate) async fn delete(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let (id, rule_id) = rule_path(path)?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let rule_text = rule_id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        if service_principal::get(tx, org_id, id)
            .await
            .map_err(db)?
            .is_none()
        {
            return Err(HttpError(ApiError::not_found()));
        }
        let Some(rule) = trust_rule::delete(tx, org_id, id.as_uuid(), rule_id)
            .await
            .map_err(db)?
        else {
            // Another service principal's rule and no rule answer alike.
            return Err(HttpError(ApiError::not_found()));
        };
        let details = Details::of(&rule, &id);
        context
            .record(
                tx,
                &org::TRUST_RULE_DELETE,
                Object {
                    kind: "trust_rule",
                    id: Some(&rule_text),
                    name: None,
                },
                &details.pairs(),
            )
            .await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "trust_rule",
        id: Some(&rule_text),
        name: None,
    };
    context
        .end(
            attempt,
            &org::TRUST_RULE_DELETE,
            object,
            &[("service_principal", sp.as_str())],
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
