// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The token exchange grant of `POST /api/v1/auth/token` (RFC 8693; the token exchange note sections 5 to 9): a
//! CI job's or a pod's signed token is exchanged for a short `kxat_` token of one service principal, under the
//! first of its trust rules ([`crate::trust_rule`]) that the token satisfies.
//!
//! **Order** (section 5). The peer's limit is taken by the route before this. Then the request's shape, with no
//! database call: a subject token of at most 16 KiB of the `jwt` or `id_token` type, no `actor_token`, no other
//! `requested_token_type` than an access token, a `scope` word if any. Then the organization from `audience`
//! (`<origin>/org/<id>`, the install's organization only), the service principal from `client_id`, and its live
//! rules whose issuer is the token's `iss`, read unverified. **No rule: no request leaves the platform.** Each rule,
//! in the order it was made, is tried whole: its own keys (a Kubernetes rule's pasted ones, or the issuer's fetched
//! through [`crate::exchange_keys`], fetched again once for a key the set lacks; both at most once per request,
//! whatever the number of rules), the token's times and audience ([`crate::jose::verify_exchange_token`]; `iat` not
//! before the rule nor the principal's last reactivation), then the rule's claims
//! ([`crate::exchange_claims::matches`]). The first that matches is used.
//!
//! **Answers.** Every refused token is the same `400 invalid_request` with the class [`INVALID_SUBJECT_TOKEN`]:
//! an unknown organization or service principal, a deactivated one, no rule, no match, a malformed token. A scope
//! wider than the rule's is [`INVALID_SCOPE`]. `503` only when a rule's issuer keys could not be fetched and no
//! other rule matched. A missing field is the usual `400` naming it.
//!
//! **Limits** (section 8). The peer's counter keeps refused requests only: an accepted exchange is taken back from
//! it, and counts instead against the service principal, [`crate::throttle::EXCHANGE_PER_PRINCIPAL`].
//!
//! **Audit** (section 9). `token.exchange`, with the service principal, the new token, the rule, the issuer, the
//! matched claims with their values (each cut at 200 characters), the subject token's `jti`, GitHub's `run_id` and
//! GitLab's `pipeline_id` when the token has them, and the peer. A refusal is recorded, denied with the reason and
//! the issuer (cut the same), only when the organization and the service principal exist. The subject token is never
//! logged or stored; replay until it ends is allowed (section 7).

use std::collections::BTreeMap;
use std::str::FromStr as _;
use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::{ApiJson, HttpError};
use krishiv_platform_store::records::audit::{
    Object, Outcome as RecordOutcome, Party, PrincipalKind, write_record,
};
use krishiv_platform_types::{
    ApiError, ErrorCode, OrgId, PlatformId as _, Secret, ServicePrincipalId, TrustRuleId,
};
use serde_json::{Map, Value};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::{self, IssuedToken, TokenRequest};
use crate::common::TokenScope;
use crate::credential::CredentialError;
use crate::device_routes::{field, grant_error, not_ready, public_record};
use crate::exchange_claims;
use crate::jose::{self, ExchangeExpected, JoseError, Jwk};
use crate::own::open;
use crate::routes::{AuthApi, Caller as From, commit, internal, store_failure};
use crate::throttle::PeerTry;
use crate::token;
use crate::trust_rule::{self, TrustProvider};

/// RFC 8693 `invalid_request` for a subject token that is not accepted, whatever the reason.
pub const INVALID_SUBJECT_TOKEN: &str = "KRISHIV_INVALID_SUBJECT_TOKEN";
/// RFC 8693 `invalid_scope`: a scope wider than the trust rule's, or not a scope.
pub const INVALID_SCOPE: &str = "KRISHIV_INVALID_SCOPE";

/// The token type of a JWT subject token.
pub const JWT_TYPE: &str = "urn:ietf:params:oauth:token-type:jwt";
/// The token type of an OpenID Connect ID token as the subject token.
pub const ID_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:id_token";
/// The token type of the token answered.
pub const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";

/// The audit action of an exchange.
pub const ACTION: &str = "token.exchange";

/// The one answer of a refused subject token.
const REFUSED: &str = "The subject token was not accepted: check the audience, the client id and the service \
principal's trust rules.";

/// A live trust rule of the service principal for the token's issuer.
struct Candidate {
    id: Uuid,
    provider: TrustProvider,
    claims: BTreeMap<String, String>,
    /// A Kubernetes rule's pasted key set, as JSON text.
    keys: Option<String>,
    scope: TokenScope,
    /// When it was made, in whole seconds rounded up.
    created_at: i64,
}

/// The service principal as the exchange reads it.
struct Principal {
    active: bool,
    /// Its last reactivation, in whole seconds rounded up.
    reactivated_at: Option<i64>,
    /// The same, exact in microseconds, which the token's statement asks again.
    reactivated_us: Option<i64>,
}

/// Why a subject token was refused, for the audit record; never answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    Deactivated,
    NoRule,
    NoMatch,
    KeysUnavailable,
    Scope,
    Changed,
    Limited,
}

impl Why {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Deactivated => "the service principal is deactivated",
            Self::NoRule => "no trust rule for the issuer",
            Self::NoMatch => "no trust rule matches the subject token",
            Self::KeysUnavailable => "the issuer's keys are unavailable",
            Self::Scope => "the scope is wider than the rule's",
            Self::Changed => "the service principal or the rule changed during the exchange",
            Self::Limited => "the service principal's exchange limit is reached",
        }
    }
}

fn refused() -> HttpError {
    grant_error(INVALID_SUBJECT_TOKEN, REFUSED)
}

fn wider_scope() -> HttpError {
    grant_error(
        INVALID_SCOPE,
        "The scope is not read, run or write, or is wider than the trust rule's.",
    )
}

fn unavailable() -> HttpError {
    HttpError(ApiError::new(
        ErrorCode::Unavailable,
        "The subject token's issuer did not answer with its keys. Try again later.",
    ))
}

const fn rank(scope: TokenScope) -> u8 {
    match scope {
        TokenScope::Read => 0,
        TokenScope::Run => 1,
        TokenScope::Write => 2,
    }
}

const fn scope_word(scope: TokenScope) -> &'static str {
    match scope {
        TokenScope::Read => "read",
        TokenScope::Run => "run",
        TokenScope::Write => "write",
    }
}

fn credential_failure(error: CredentialError) -> HttpError {
    match error {
        CredentialError::Store(e) => db_failure(e),
        CredentialError::Random(_) => internal("no random bytes"),
        _ => internal("an exchange token step failed"),
    }
}

fn db_failure(error: sqlx::Error) -> HttpError {
    store_failure(&krishiv_platform_store::StoreError::Database(error))
}

/// The checked shape of an exchange request: the subject token and the requested scope, `None` for the rule's.
struct Shape<'a> {
    subject: &'a str,
    client_id: &'a str,
    audience: &'a str,
    scope: Option<TokenScope>,
}

fn shape(body: &TokenRequest) -> Result<Shape<'_>, HttpError> {
    let Some(subject) = body.subject_token.as_ref().map(Secret::expose) else {
        return Err(field(
            "subject_token",
            "is required with the token exchange grant",
            "The subject token is missing.",
        ));
    };
    match body.subject_token_type.as_deref() {
        Some(JWT_TYPE | ID_TOKEN_TYPE) => {}
        _ => {
            return Err(field(
                "subject_token_type",
                "must be urn:ietf:params:oauth:token-type:jwt or …:id_token",
                "The subject token type is missing or not a JWT.",
            ));
        }
    }
    let Some(client_id) = body.client_id.as_deref() else {
        return Err(field(
            "client_id",
            "is required with the token exchange grant",
            "The client id, the service principal's id, is missing.",
        ));
    };
    let Some(audience) = body.audience.as_deref() else {
        return Err(field(
            "audience",
            "is required with the token exchange grant",
            "The audience is missing.",
        ));
    };
    if body.actor_token.is_some() {
        return Err(field(
            "actor_token",
            "is not accepted",
            "The token exchange makes no delegated token: leave actor_token out.",
        ));
    }
    if body
        .requested_token_type
        .as_deref()
        .is_some_and(|wanted| wanted != ACCESS_TOKEN_TYPE)
    {
        return Err(field(
            "requested_token_type",
            "must be urn:ietf:params:oauth:token-type:access_token",
            "Only an access token is issued.",
        ));
    }
    let scope = match body.scope.as_deref() {
        None => None,
        Some(word) => Some(trust_rule::parse_scope(word).ok_or_else(wider_scope)?),
    };
    if subject.len() > jose::MAX_TOKEN_BYTES {
        return Err(refused());
    }
    Ok(Shape {
        subject,
        client_id,
        audience,
        scope,
    })
}

/// The service principal, `None` when there is no service principal of that id.
async fn principal(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Option<Principal>, sqlx::Error> {
    let row: Option<(bool, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT state = 'active', ceil(extract(epoch FROM reactivated_at))::bigint, \
                (extract(epoch FROM reactivated_at) * 1000000)::bigint \
         FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'service'",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(
        row.map(|(active, reactivated_at, reactivated_us)| Principal {
            active,
            reactivated_at,
            reactivated_us,
        }),
    )
}

/// The principal's live rules for `issuer`, in the order they were made.
async fn candidates(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    issuer: &str,
) -> Result<Vec<Candidate>, sqlx::Error> {
    let rows: Vec<(Uuid, String, String, Option<String>, String, i64)> = sqlx::query_as(
        "SELECT id, provider, claims::text, keys::text, scope, ceil(extract(epoch FROM created_at))::bigint \
         FROM trust_rules \
         WHERE org_id = $1 AND principal_id = $2 AND issuer = $3 \
           AND (expires_at IS NULL OR expires_at > clock_timestamp()) \
         ORDER BY created_at, id",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(issuer)
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|(id, provider, claims, keys, scope, created_at)| {
            let bad = |what: &str| sqlx::Error::Decode(format!("trust_rules.{what}").into());
            Ok(Candidate {
                id,
                provider: TrustProvider::parse(&provider).ok_or_else(|| bad("provider"))?,
                claims: serde_json::from_str(&claims).map_err(|_| bad("claims"))?,
                keys,
                scope: trust_rule::parse_scope(&scope).ok_or_else(|| bad("scope"))?,
                created_at,
            })
        })
        .collect()
}

/// What trying one rule found.
enum Tried {
    Matched(Map<String, Value>),
    Refused,
    KeysUnavailable,
}

/// The checks of one rule's token, with the clock read when they run: a key fetch may have taken seconds.
struct Expect<'a> {
    issuer: &'a str,
    audience: &'a str,
    not_before: Timestamp,
}

impl Expect<'_> {
    fn now(&self, api: &AuthApi) -> ExchangeExpected<'_> {
        ExchangeExpected {
            issuer: self.issuer,
            audience: self.audience,
            now: api.now(),
            not_before: self.not_before,
        }
    }
}

/// The issuer's fetched keys during one request: asked for by the first rule without pasted keys, then shared, so
/// that a principal's many rules make one fetch (and one refetch) of a slow or down issuer.
#[derive(Default)]
struct IssuerKeys {
    kept: Option<Arc<[Jwk]>>,
    unavailable: bool,
    refetched: bool,
}

impl IssuerKeys {
    /// The issuer's keys, `None` when they are unavailable.
    async fn get(&mut self, api: &AuthApi, issuer: &str) -> Option<Arc<[Jwk]>> {
        if self.unavailable {
            return None;
        }
        if self.kept.is_none() {
            match api.exchange_keys().keys(issuer).await {
                Ok(keys) => self.kept = Some(keys),
                Err(_) => self.unavailable = true,
            }
        }
        self.kept.clone()
    }

    /// Asks once for a newer set than `lacking`: whether there is one, `None` when the issuer did not answer.
    async fn newer(
        &mut self,
        api: &AuthApi,
        issuer: &str,
        lacking: &Arc<[Jwk]>,
    ) -> Option<Option<Arc<[Jwk]>>> {
        if self.refetched {
            return Some(None);
        }
        self.refetched = true;
        match api.exchange_keys().refetch(issuer, lacking).await {
            Ok(fresh) => {
                if fresh.is_some() {
                    self.kept.clone_from(&fresh);
                }
                Some(fresh)
            }
            Err(_) => {
                self.unavailable = true;
                None
            }
        }
    }
}

/// Tries one rule whole: its keys, the token's checks, its claims.
async fn try_rule(
    api: &AuthApi,
    rule: &Candidate,
    subject: &str,
    expect: &Expect<'_>,
    issuer_keys: &mut IssuerKeys,
) -> Tried {
    let verified = if let Some(pasted) = &rule.keys {
        let Ok(keys) = jose::parse_pasted_jwks(pasted.as_bytes()) else {
            return Tried::Refused;
        };
        verify_with(subject, &keys, &expect.now(api))
    } else {
        let Some(keys) = issuer_keys.get(api, expect.issuer).await else {
            return Tried::KeysUnavailable;
        };
        match verify_with(subject, &keys, &expect.now(api)) {
            Err(JoseError::NoKey) => match issuer_keys.newer(api, expect.issuer, &keys).await {
                Some(Some(fresh)) => verify_with(subject, &fresh, &expect.now(api)),
                Some(None) => Err(JoseError::NoKey),
                None => return Tried::KeysUnavailable,
            },
            other => other,
        }
    };
    let Ok(claims) = verified else {
        return Tried::Refused;
    };
    if exchange_claims::matches(rule.provider, &rule.claims, &claims).is_err() {
        return Tried::Refused;
    }
    Tried::Matched(claims)
}

fn verify_with(
    subject: &str,
    keys: &[Jwk],
    expected: &ExchangeExpected<'_>,
) -> Result<Map<String, Value>, JoseError> {
    jose::verify_exchange_token(subject, keys, expected)
}

/// A value cut to the length the audit record keeps.
fn cut(text: &str) -> String {
    text.chars().take(200).collect()
}

/// A claim's value as text for the audit record: a string, or a number as GitLab's ids may be.
fn claim_text(claims: &Map<String, Value>, name: &str) -> Option<String> {
    match claims.get(name)? {
        Value::String(text) => Some(cut(text)),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Writes a refusal's record in its own transaction (the organization and the service principal exist).
async fn record_refusal(
    api: &AuthApi,
    org_id: Uuid,
    from: &From,
    support: Option<&str>,
    principal_id: &str,
    why: Why,
    issuer: Option<&str>,
) -> Result<(), HttpError> {
    let mut record = public_record(&auth::TOKEN, from, support);
    record.action = ACTION;
    record.outcome = RecordOutcome::Denied {
        chain: None,
        reason_class: Some(match why {
            Why::Scope => INVALID_SCOPE,
            Why::Limited => ErrorCode::RateLimited.as_str(),
            _ => INVALID_SUBJECT_TOKEN,
        }),
    };
    record.principal = Some(Party {
        id: principal_id,
        name: None,
        kind: PrincipalKind::Service,
    });
    let mut details = vec![("grant_type", "token_exchange"), ("reason", why.as_str())];
    // Read from a token that may not be verified: as long as its sender likes.
    let issuer = issuer.map(cut);
    if let Some(issuer) = &issuer {
        details.push(("issuer", issuer));
    }
    record.details = &details;
    let mut tx = open(api, org_id).await?;
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await
}

/// The token exchange grant of `POST /api/v1/auth/token`, after the peer's limit: `peer_try` is what that counted, and
/// a token issued takes it back.
///
/// # Errors
/// The section's `400`s, `409 not_ready` before `init`, `503` as the module says, a database failure.
pub(crate) async fn exchange(
    api: &AuthApi,
    support: Option<&str>,
    from: &From,
    peer_try: PeerTry,
    body: &TokenRequest,
) -> Result<Response, HttpError> {
    let shape = shape(body)?;
    let Ok(issuer) = jose::unverified_issuer(shape.subject) else {
        return Err(refused());
    };
    let Some(identity) = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
    else {
        return Err(not_ready());
    };
    let origin = api.origin();
    let org_id = shape
        .audience
        .strip_prefix(origin.as_str())
        .and_then(|rest| rest.strip_prefix("/org/"))
        .and_then(|id| OrgId::from_str(id).ok())
        .map(|id| id.as_uuid());
    if org_id != Some(identity.org_id) {
        return Err(refused());
    }
    let org_id = identity.org_id;
    let Ok(principal_id) = ServicePrincipalId::from_str(shape.client_id) else {
        return Err(refused());
    };
    let principal_text = principal_id.to_string();
    let principal_id = principal_id.as_uuid();

    let mut tx = open(api, org_id).await?;
    let found = principal(&mut tx, org_id, principal_id)
        .await
        .map_err(db_failure)?;
    let Some(found) = found else {
        commit(tx).await?;
        return Err(refused());
    };
    let rules = if found.active {
        candidates(&mut tx, org_id, principal_id, &issuer)
            .await
            .map_err(db_failure)?
    } else {
        Vec::new()
    };
    commit(tx).await?;
    if !found.active {
        record_refusal(
            api,
            org_id,
            from,
            support,
            &principal_text,
            Why::Deactivated,
            Some(&issuer),
        )
        .await?;
        return Err(refused());
    }
    if rules.is_empty() {
        record_refusal(
            api,
            org_id,
            from,
            support,
            &principal_text,
            Why::NoRule,
            Some(&issuer),
        )
        .await?;
        return Err(refused());
    }

    // Each rule whole, in the order made; the first match is used (section 5 step 3).
    let mut keys_unavailable = false;
    let mut matched = None;
    let mut issuer_keys = IssuerKeys::default();
    for rule in &rules {
        let not_before = rule
            .created_at
            .max(found.reactivated_at.unwrap_or(i64::MIN));
        let Ok(not_before) = Timestamp::from_second(not_before) else {
            continue;
        };
        let expect = Expect {
            issuer: &issuer,
            audience: shape.audience,
            not_before,
        };
        match try_rule(api, rule, shape.subject, &expect, &mut issuer_keys).await {
            Tried::Matched(claims) => {
                matched = Some((rule, claims));
                break;
            }
            Tried::Refused => {}
            Tried::KeysUnavailable => keys_unavailable = true,
        }
    }
    let Some((rule, claims)) = matched else {
        if keys_unavailable {
            record_refusal(
                api,
                org_id,
                from,
                support,
                &principal_text,
                Why::KeysUnavailable,
                Some(&issuer),
            )
            .await?;
            return Err(unavailable());
        }
        record_refusal(
            api,
            org_id,
            from,
            support,
            &principal_text,
            Why::NoMatch,
            Some(&issuer),
        )
        .await?;
        return Err(refused());
    };
    let scope = shape.scope.unwrap_or(rule.scope);
    if rank(scope) > rank(rule.scope) {
        record_refusal(
            api,
            org_id,
            from,
            support,
            &principal_text,
            Why::Scope,
            Some(&issuer),
        )
        .await?;
        return Err(wider_scope());
    }
    let counted = match api.exchange_limits().take(principal_id) {
        Ok(counted) => counted,
        Err(limited) => {
            record_refusal(
                api,
                org_id,
                from,
                support,
                &principal_text,
                Why::Limited,
                Some(&issuer),
            )
            .await?;
            return Ok(limited.into_response());
        }
    };

    // From here a return without a token, or a request dropped at an await, gives the try back (`Counted`).
    let mut tx = open(api, org_id).await?;
    let made = token::create_exchange(
        &mut tx,
        org_id,
        rule.id,
        principal_id,
        scope,
        found.reactivated_us,
    )
    .await
    .map_err(credential_failure)?;
    let Some(made) = made else {
        commit(tx).await?;
        record_refusal(
            api,
            org_id,
            from,
            support,
            &principal_text,
            Why::Changed,
            Some(&issuer),
        )
        .await?;
        return Err(refused());
    };
    let token_text = made.made.id.to_string();
    let rule_text = TrustRuleId::from_uuid(rule.id).to_string();
    // The token's claims equal the rule's, so these are the matched values.
    let matched_claims: BTreeMap<&str, String> = rule
        .claims
        .iter()
        .map(|(name, value)| (name.as_str(), cut(value)))
        .collect();
    let matched_claims = serde_json::to_string(&matched_claims)
        .map_err(crate::routes::bad_json("the matched claims are not JSON"))?;
    let kept: Vec<(&str, String)> = ["jti", "run_id", "pipeline_id"]
        .into_iter()
        .filter_map(|name| claim_text(&claims, name).map(|value| (name, value)))
        .collect();
    let mut details = vec![
        ("kind", "exchange"),
        ("grant_type", "token_exchange"),
        ("rule", rule_text.as_str()),
        ("issuer", issuer.as_str()),
        ("claims", matched_claims.as_str()),
        ("scope", scope_word(scope)),
    ];
    details.extend(kept.iter().map(|(name, value)| (*name, value.as_str())));
    let mut record = public_record(&auth::TOKEN, from, support);
    record.action = ACTION;
    record.principal = Some(Party {
        id: &principal_text,
        name: None,
        kind: PrincipalKind::Service,
    });
    record.token_id = Some(&token_text);
    record.object = Some(Object {
        kind: "token",
        id: Some(&token_text),
        name: None,
    });
    record.details = &details;
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    counted.keep();
    api.limits().peer_refund(peer_try);
    Ok(ApiJson(IssuedToken {
        access_token: made.made.text,
        token_type: "Bearer".to_owned(),
        expires_in: u64::try_from(made.expires_in).unwrap_or(0),
        issued_token_type: Some(ACCESS_TOKEN_TYPE.to_owned()),
        scope: Some(scope_word(scope).to_owned()),
    })
    .into_response())
}
