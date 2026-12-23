// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Trust rules (ID2-1, the token exchange design section 2): what a token from GitHub Actions, GitLab CI or a
//! Kubernetes cluster must show to be exchanged for a token of one service principal. A rule is made and deleted,
//! never edited.
//!
//! **The check** ([`check`]) is pure and runs before any database call. It applies section 2's rules: the claims a
//! provider must, may and may not name (ids, never names, and never `sub` for GitHub and GitLab), a rule with only
//! the two ids refused, the closed lists of GitHub's `event_name` and GitLab's `pipeline_source`, GitLab's
//! `ref_protected` and `environment_protected` added as `true` when a rule names `ref` or `environment` and not
//! them, and `job_workflow_ref` only beside `ref` or `environment`. A GitHub rule on `environment` is made with a
//! warning: the environment needs deployment branch rules, which the platform cannot see.
//!
//! **Who** ([`Checked::needs_admin`]): an issuer other than github.com's or gitlab.com's, every Kubernetes rule and
//! a rule without an end need an organization admin; the routes decide it.
//!
//! **The rows** ([`create`], [`list`], [`delete`]): `trust_rules`, at most [`MAX_RULES`] per service principal
//! ([`count`]; the caller holds the service principal's row, so two makes cannot pass the count together). The
//! end is a service token's: at most the organization's `token.max_days` away, that when absent. Deleting a rule
//! deletes the tokens it issued (the foreign key's cascade), in the same transaction.
//!
//! **Pasted keys** (`keys`, Kubernetes only, the design's section 4): a JWK set of public RS256 or ES256 keys, at
//! most 16 KiB and 10 keys, checked whole by [`crate::jose::parse_pasted_jwks`]; one private or unusable key
//! refuses the set. The keys verify only their own rule's tokens; a rule without them uses the issuer's discovery.

use std::collections::BTreeMap;

use krishiv_platform_types::{
    PersonId, PlatformId as _, PrincipalKind, PrincipalRef, TrustRuleId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::common::TokenScope;
use crate::token::DEFAULT_MAX_DAYS;

/// GitHub Actions' issuer, the only one a `github` rule may have.
pub const GITHUB_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// GitLab.com's issuer, a `gitlab` rule's when it names none.
pub const GITLAB_ISSUER: &str = "https://gitlab.com";

/// The most rules one service principal has.
pub const MAX_RULES: i64 = 20;

/// An issued token's life in minutes when the rule names none.
pub const DEFAULT_TOKEN_MINUTES: i32 = 15;

/// The shortest and the longest life of an issued token, in minutes.
pub const TOKEN_MINUTES: std::ops::RangeInclusive<i32> = 5..=60;

/// The longest issuer, in characters (the column's check).
pub const ISSUER_CHARS: usize = 500;

/// The longest claim value, in characters.
pub const VALUE_CHARS: usize = 500;

/// The warning of a GitHub rule on `environment` (section 2 rule 6).
pub const ENVIRONMENT_WARNING: &str = "GitHub does not say whether an environment is protected: give the \
environment deployment branch rules, or anyone who can push a branch can write a workflow that names it. The \
platform cannot see whether it has them.";

/// Who issues the outside token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrustProvider {
    /// GitHub Actions.
    Github,
    /// GitLab CI, on gitlab.com or a self-managed instance.
    Gitlab,
    /// A Kubernetes cluster's service account tokens.
    Kubernetes,
}

impl TrustProvider {
    /// The stored word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Kubernetes => "kubernetes",
        }
    }

    pub(crate) fn parse(word: &str) -> Option<Self> {
        match word {
            "github" => Some(Self::Github),
            "gitlab" => Some(Self::Gitlab),
            "kubernetes" => Some(Self::Kubernetes),
            _ => None,
        }
    }
}

/// The body that makes a trust rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewTrustRule {
    /// Who issues the outside token.
    pub provider: TrustProvider,
    /// The outside token's `iss`: GitHub's always; `https://gitlab.com` for `gitlab` when absent; required for
    /// `kubernetes`. An issuer other than github.com's or gitlab.com's needs an organization admin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_length = 500)]
    pub issuer: Option<String>,
    /// The claims the outside token must show, all of them, as exact strings.
    pub claims: BTreeMap<String, String>,
    /// The most an issued token may do; `read` when absent.
    #[serde(default)]
    pub scope: TokenScope,
    /// The workspaces an issued token is limited to; empty or absent for every workspace the service principal may
    /// use.
    #[serde(default)]
    pub workspaces: Vec<WorkspaceId>,
    /// An issued token's life in minutes, 5 to 60; 15 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 5, maximum = 60)]
    pub token_minutes: Option<i32>,
    /// When the rule ends (RFC 3339), at most the organization's `token.max_days` on; that longest lifetime when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub expires_at: Option<String>,
    /// The rule has no end; an organization admin only, and not with `expires_at`.
    #[serde(default)]
    pub never_expires: bool,
    /// `kubernetes` only: the issuer's public keys as a JWK set (`{"keys": [...]}`), for a cluster whose discovery
    /// the platform cannot reach. At most 16 KiB and 10 keys, RS256 (2048 to 8192 bits) or ES256, no private
    /// member. They verify this rule's tokens only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<std::collections::HashMap<String, serde_json::Value>>, nullable = false)]
    pub keys: Option<serde_json::Value>,
}

/// A trust rule as a list shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TrustRule {
    /// Its id.
    pub id: TrustRuleId,
    /// Who issues the outside token.
    pub provider: TrustProvider,
    /// The outside token's `iss`.
    pub issuer: String,
    /// The claims the outside token must show, as exact strings; GitLab's protected claims included where the
    /// rule had them added.
    pub claims: BTreeMap<String, String>,
    /// The most an issued token may do.
    pub scope: TokenScope,
    /// The workspaces an issued token is limited to; empty for every workspace.
    pub workspaces: Vec<WorkspaceId>,
    /// An issued token's life in minutes.
    pub token_minutes: i32,
    /// When it ends (RFC 3339); absent for a rule without an end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub expires_at: Option<String>,
    /// The person who made it; no name once that person is gone.
    pub created_by: PrincipalRef,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When an exchange last used it (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub last_used_at: Option<String>,
    /// The rule carries its own pasted keys (never shown back).
    pub keys_pasted: bool,
}

/// A trust rule just made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CreatedTrustRule {
    /// The rule.
    pub rule: TrustRule,
    /// What the maker should know: for a GitHub rule on `environment`, that the environment needs deployment
    /// branch rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub warning: Option<String>,
}

/// A body [`check`] accepted, as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The issuer.
    pub issuer: String,
    /// The claims, GitLab's protected claims added.
    pub claims: BTreeMap<String, String>,
    /// An issued token's life in minutes.
    pub token_minutes: i32,
    /// Only an organization admin may make it: another issuer, a Kubernetes rule or no end.
    pub needs_admin: bool,
    /// The warning of the `201`.
    pub warning: Option<&'static str>,
    /// The pasted key set as stored, when given.
    pub keys: Option<String>,
}

/// Why a rule was not made: a field and its problem (`400`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The body's field.
    pub field: &'static str,
    /// What is wrong with it.
    pub problem: String,
}

fn refuse(field: &'static str, problem: impl Into<String>) -> Refused {
    Refused {
        field,
        problem: problem.into(),
    }
}

/// The claims a provider must name, may name in a group of which one is needed, and may also name.
struct Claims {
    required: &'static [&'static str],
    one_of: &'static [&'static str],
    also: &'static [&'static str],
    ids: &'static [&'static str],
}

/// The claims of `provider` that are numeric ids.
pub(crate) fn id_claims(provider: TrustProvider) -> &'static [&'static str] {
    claims_of(provider).ids
}

fn claims_of(provider: TrustProvider) -> Claims {
    match provider {
        TrustProvider::Github => Claims {
            required: &["repository_id", "repository_owner_id"],
            one_of: &["ref", "environment"],
            also: &["job_workflow_ref", "event_name"],
            ids: &["repository_id", "repository_owner_id"],
        },
        TrustProvider::Gitlab => Claims {
            required: &["project_id", "namespace_id"],
            one_of: &["ref", "environment"],
            also: &[
                "ref_type",
                "ref_protected",
                "environment_protected",
                "pipeline_source",
            ],
            ids: &["project_id", "namespace_id"],
        },
        TrustProvider::Kubernetes => Claims {
            required: &["sub"],
            one_of: &[],
            also: &["uid"],
            ids: &[],
        },
    }
}

/// GitHub's `event_name` values a rule may name (section 2 rule 3); `repository_dispatch` only when named.
const GITHUB_EVENTS: &[&str] = &[
    "push",
    "workflow_dispatch",
    "schedule",
    "release",
    "repository_dispatch",
];

/// GitLab's `pipeline_source` values a rule may name (section 2 rule 4); `trigger` and `api` only when named,
/// `merge_request_event` and `parent_pipeline` never.
const GITLAB_SOURCES: &[&str] = &["push", "web", "schedule", "trigger", "api"];

/// Checks a body against section 2, with no database call: the issuer, the claims and the token's life. The
/// scope, the workspaces and the end are [`create`]'s.
///
/// # Errors
/// The first field refused.
pub fn check(new: &NewTrustRule) -> Result<Checked, Refused> {
    let issuer = issuer(new.provider, new.issuer.as_deref())?;
    let claims = claims(new.provider, &new.claims)?;
    let token_minutes = new.token_minutes.unwrap_or(DEFAULT_TOKEN_MINUTES);
    if !TOKEN_MINUTES.contains(&token_minutes) {
        return Err(refuse("token_minutes", "must be 5 to 60"));
    }
    if new.never_expires && new.expires_at.is_some() {
        return Err(refuse(
            "never_expires",
            "cannot be true with an `expires_at`",
        ));
    }
    let keys = pasted_keys(new)?;
    let own_issuer = issuer == GITHUB_ISSUER || issuer == GITLAB_ISSUER;
    let needs_admin = !own_issuer || new.provider == TrustProvider::Kubernetes || new.never_expires;
    let warning = (new.provider == TrustProvider::Github && claims.contains_key("environment"))
        .then_some(ENVIRONMENT_WARNING);
    Ok(Checked {
        issuer,
        claims,
        token_minutes,
        needs_admin,
        warning,
        keys,
    })
}

/// The pasted key set as stored: a `kubernetes` rule's only, public signing keys only.
fn pasted_keys(new: &NewTrustRule) -> Result<Option<String>, Refused> {
    let Some(keys) = &new.keys else {
        return Ok(None);
    };
    if new.provider != TrustProvider::Kubernetes {
        return Err(refuse("keys", "only a `kubernetes` rule takes pasted keys"));
    }
    let text = serde_json::to_string(keys).map_err(|e| refuse("keys", e.to_string()))?;
    crate::jose::parse_pasted_jwks(text.as_bytes()).map_err(|e| refuse("keys", e.to_string()))?;
    Ok(Some(text))
}

fn issuer(provider: TrustProvider, asked: Option<&str>) -> Result<String, Refused> {
    let issuer = match (provider, asked) {
        (TrustProvider::Github, None) => return Ok(GITHUB_ISSUER.to_owned()),
        (TrustProvider::Github, Some(asked)) if asked == GITHUB_ISSUER => {
            return Ok(GITHUB_ISSUER.to_owned());
        }
        (TrustProvider::Github, Some(_)) => {
            return Err(refuse(
                "issuer",
                format!("must be {GITHUB_ISSUER} for github"),
            ));
        }
        (TrustProvider::Gitlab, None) => return Ok(GITLAB_ISSUER.to_owned()),
        (TrustProvider::Kubernetes, None) => {
            return Err(refuse("issuer", "is required for kubernetes"));
        }
        (_, Some(asked)) => asked,
    };
    if issuer.chars().count() > ISSUER_CHARS {
        return Err(refuse("issuer", "is longer than 500 characters"));
    }
    let problem = "must be an https address with a host and no query, fragment or user";
    let Ok(url) = url::Url::parse(issuer) else {
        return Err(refuse("issuer", problem));
    };
    // The token's `iss` is compared as the text, so the text must be the address as written: a parser that
    // changed it (case, a default port, a dot segment) would make a rule that never matches.
    let written = url.as_str() == issuer || url.as_str().strip_suffix('/') == Some(issuer);
    if url.scheme() != "https"
        || url.host_str().is_none_or(str::is_empty)
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !written
    {
        return Err(refuse("issuer", problem));
    }
    Ok(issuer.to_owned())
}

fn claims(
    provider: TrustProvider,
    asked: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, Refused> {
    let rule = claims_of(provider);
    for (name, value) in asked {
        let known = rule.required.contains(&name.as_str())
            || rule.one_of.contains(&name.as_str())
            || rule.also.contains(&name.as_str());
        if !known {
            return Err(refuse(
                "claims",
                format!(
                    "names `{name}`, which a {} rule may not name",
                    provider.as_str()
                ),
            ));
        }
        if value.is_empty()
            || value.chars().count() > VALUE_CHARS
            || value.chars().any(char::is_control)
        {
            return Err(refuse(
                "claims",
                format!("`{name}` must be 1 to 500 characters with no control character"),
            ));
        }
        if rule.ids.contains(&name.as_str()) && !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refuse(
                "claims",
                format!("`{name}` must be the numeric id, not a name"),
            ));
        }
    }
    if let Some(missing) = rule.required.iter().find(|c| !asked.contains_key(**c)) {
        return Err(refuse("claims", format!("must name `{missing}`")));
    }
    if !rule.one_of.is_empty() && !rule.one_of.iter().any(|c| asked.contains_key(*c)) {
        return Err(refuse(
            "claims",
            format!(
                "must name {}: a rule cannot trust every run of a whole project",
                rule.one_of
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
        ));
    }
    let mut claims = asked.clone();
    match provider {
        TrustProvider::Github => github(&claims)?,
        TrustProvider::Gitlab => gitlab(&mut claims)?,
        TrustProvider::Kubernetes => kubernetes(&claims)?,
    }
    Ok(claims)
}

fn github(claims: &BTreeMap<String, String>) -> Result<(), Refused> {
    if let Some(event) = claims.get("event_name")
        && !GITHUB_EVENTS.contains(&event.as_str())
    {
        return Err(refuse(
            "claims",
            format!(
                "`event_name` `{event}` is not accepted; one of {}",
                GITHUB_EVENTS.join(", ")
            ),
        ));
    }
    Ok(())
}

fn gitlab(claims: &mut BTreeMap<String, String>) -> Result<(), Refused> {
    if let Some(source) = claims.get("pipeline_source")
        && !GITLAB_SOURCES.contains(&source.as_str())
    {
        return Err(refuse(
            "claims",
            format!(
                "`pipeline_source` `{source}` is not accepted; one of {}",
                GITLAB_SOURCES.join(", ")
            ),
        ));
    }
    match (claims.get("ref"), claims.get("ref_type")) {
        (Some(_), None) => return Err(refuse("claims", "`ref` needs `ref_type`")),
        (None, Some(_)) => return Err(refuse("claims", "`ref_type` is named only beside `ref`")),
        (Some(_), Some(kind)) if kind != "branch" && kind != "tag" => {
            return Err(refuse("claims", "`ref_type` must be `branch` or `tag`"));
        }
        _ => {}
    }
    for (claim, protected) in [
        ("ref", "ref_protected"),
        ("environment", "environment_protected"),
    ] {
        match claims.get(protected).map(String::as_str) {
            Some("true" | "false") if !claims.contains_key(claim) => {
                return Err(refuse(
                    "claims",
                    format!("`{protected}` is named only beside `{claim}`"),
                ));
            }
            Some("true" | "false") => {}
            Some(_) => {
                return Err(refuse(
                    "claims",
                    format!("`{protected}` must be `true` or `false`"),
                ));
            }
            None if claims.contains_key(claim) => {
                claims.insert(protected.to_owned(), "true".to_owned());
            }
            None => {}
        }
    }
    Ok(())
}

fn kubernetes(claims: &BTreeMap<String, String>) -> Result<(), Refused> {
    let sub = claims.get("sub").map_or("", String::as_str);
    let well_formed = sub
        .strip_prefix("system:serviceaccount:")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(namespace, name)| {
            !namespace.is_empty() && !name.is_empty() && !name.contains(':')
        });
    if !well_formed {
        return Err(refuse(
            "claims",
            "`sub` must be `system:serviceaccount:<namespace>:<name>`",
        ));
    }
    Ok(())
}

/// How many rules the service principal has.
///
/// # Errors
/// The database.
pub async fn count(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM trust_rules WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(principal_id)
        .fetch_one(&mut *conn)
        .await
}

/// Why [`create`] made no rule, past [`check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotMade {
    /// The end is not an RFC 3339 time with an offset.
    NotATime,
    /// The end is not in the future.
    EndsInThePast,
    /// The end is past the organization's longest lifetime.
    PastLongest {
        /// The organization's `token.max_days`.
        max_days: i32,
    },
    /// A workspace is not one of the organization's live workspaces.
    UnknownWorkspace {
        /// The first such workspace.
        id: Uuid,
    },
}

/// What [`create`] writes.
#[derive(Debug, Clone, Copy)]
pub struct NewRow<'a> {
    /// The service principal.
    pub principal_id: Uuid,
    /// The person making it.
    pub created_by: Uuid,
    /// The body.
    pub new: &'a NewTrustRule,
    /// The body as [`check`] accepted it.
    pub checked: &'a Checked,
}

/// Makes a rule in the caller's transaction; the caller has checked who may and holds the service principal's
/// row. The workspaces, deduplicated in their order, must be live workspaces of the organization; the end is a
/// service token's.
///
/// # Errors
/// The database (an unknown service principal is a foreign-key refusal). A refused body is `Ok(Err(_))` and
/// writes nothing.
pub async fn create(
    conn: &mut PgConnection,
    org_id: Uuid,
    row: &NewRow<'_>,
) -> Result<Result<TrustRule, NotMade>, sqlx::Error> {
    let at = match row.new.expires_at.as_deref() {
        Some(at) => match at.parse::<jiff::Timestamp>() {
            Ok(at) => Some(at.to_string()),
            Err(_) => return Ok(Err(NotMade::NotATime)),
        },
        None => None,
    };
    let mut workspaces: Vec<Uuid> = Vec::with_capacity(row.new.workspaces.len());
    for id in row.new.workspaces.iter().map(WorkspaceId::as_uuid) {
        if !workspaces.contains(&id) {
            workspaces.push(id);
        }
    }
    if !workspaces.is_empty() {
        let unknown: Option<Uuid> = sqlx::query_scalar(
            "SELECT w.id FROM unnest($2::uuid[]) WITH ORDINALITY AS w(id, n) \
             WHERE NOT EXISTS (SELECT 1 FROM workspaces s WHERE s.org_id = $1 AND s.id = w.id \
                               AND s.state <> 'deleting' AND s.deleted_at IS NULL) \
             ORDER BY w.n LIMIT 1",
        )
        .bind(org_id)
        .bind(&workspaces)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = unknown {
            return Ok(Err(NotMade::UnknownWorkspace { id }));
        }
    }
    let claims =
        serde_json::to_string(&row.checked.claims).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    let id = Uuid::new_v4();
    let (past, too_late, max_days): (bool, bool, i32) = sqlx::query_as(concat!(
        "WITH limits AS ( \
             SELECT clock_timestamp() AS now, coalesce(",
        crate::common::org_setting_text!("token.max_days"),
        "::int, $12) AS max_days \
         ), wanted AS ( \
             SELECT CASE WHEN $10 THEN NULL \
                         ELSE coalesce($9::timestamptz, now + make_interval(days => max_days)) END AS expires_at, \
                    coalesce($9::timestamptz <= now, false) AS past, \
                    coalesce($9::timestamptz > now + make_interval(days => max_days), false) AS too_late, \
                    max_days, now \
             FROM limits \
         ), made AS ( \
             INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, scope, workspace_ids, \
                                      token_minutes, expires_at, created_by, created_at, keys) \
             SELECT $1, $2, $3, $4, $5, $6::text::jsonb, $7, $11, $8, expires_at, $13, now, $14::text::jsonb \
             FROM wanted \
             WHERE NOT past AND NOT too_late \
         ) \
         SELECT past, too_late, max_days FROM wanted"
    ))
    .bind(org_id)
    .bind(id)
    .bind(row.principal_id)
    .bind(row.new.provider.as_str())
    .bind(&row.checked.issuer)
    .bind(claims)
    .bind(scope_str(row.new.scope))
    .bind(row.checked.token_minutes)
    .bind(at)
    .bind(row.new.never_expires)
    .bind((!workspaces.is_empty()).then_some(&workspaces))
    .bind(DEFAULT_MAX_DAYS)
    .bind(row.created_by)
    .bind(row.checked.keys.as_deref())
    .fetch_one(&mut *conn)
    .await?;
    if past {
        return Ok(Err(NotMade::EndsInThePast));
    }
    if too_late {
        return Ok(Err(NotMade::PastLongest { max_days }));
    }
    let rule = get(conn, org_id, row.principal_id, TrustRuleId::from_uuid(id))
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    Ok(Ok(rule))
}

fn scope_str(scope: TokenScope) -> &'static str {
    match scope {
        TokenScope::Read => "read",
        TokenScope::Run => "run",
        TokenScope::Write => "write",
    }
}

pub(crate) fn parse_scope(word: &str) -> Option<TokenScope> {
    match word {
        "read" => Some(TokenScope::Read),
        "run" => Some(TokenScope::Run),
        "write" => Some(TokenScope::Write),
        _ => None,
    }
}

/// The columns [`decode`] reads, in its order.
macro_rules! rule_columns {
    () => {
        "r.id, r.provider, r.issuer, r.claims::text, r.scope, r.workspace_ids, r.token_minutes, \
    to_char(r.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    r.created_by, p.name, \
    to_char(r.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    to_char(r.last_used_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    r.keys IS NOT NULL"
    };
}

/// The join [`rule_columns`] reads from: the maker's name, none once the maker is gone.
macro_rules! rule_from {
    () => {
        " FROM trust_rules r \
          LEFT JOIN principals p ON p.org_id = r.org_id AND p.id = r.created_by"
    };
}

/// A `trust_rules` row as [`rule_columns`] reads it.
type RuleRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Option<Vec<Uuid>>,
    i32,
    Option<String>,
    Uuid,
    Option<String>,
    String,
    Option<String>,
    bool,
);

fn decode(row: RuleRow) -> Result<TrustRule, sqlx::Error> {
    let (
        id,
        provider,
        issuer,
        claims,
        scope,
        workspaces,
        token_minutes,
        expires_at,
        created_by,
        maker,
        created_at,
        last_used_at,
        keys_pasted,
    ) = row;
    let (Some(provider), Some(scope)) = (TrustProvider::parse(&provider), parse_scope(&scope))
    else {
        return Err(sqlx::Error::Decode(
            format!("trust_rules provider `{provider}` or scope `{scope}`").into(),
        ));
    };
    let claims: BTreeMap<String, String> =
        serde_json::from_str(&claims).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    Ok(TrustRule {
        id: TrustRuleId::from_uuid(id),
        provider,
        issuer,
        claims,
        scope,
        workspaces: workspaces
            .unwrap_or_default()
            .into_iter()
            .map(WorkspaceId::from_uuid)
            .collect(),
        token_minutes,
        expires_at,
        created_by: PrincipalRef {
            kind: PrincipalKind::Person,
            id: PersonId::from_uuid(created_by).to_string(),
            name: maker,
        },
        created_at,
        last_used_at,
        keys_pasted,
    })
}

/// One rule of the service principal; `None` when it has no such rule.
///
/// # Errors
/// The database; a stored provider, scope or claims that are not ours as a decode refusal.
pub async fn get(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: TrustRuleId,
) -> Result<Option<TrustRule>, sqlx::Error> {
    let row: Option<RuleRow> = sqlx::query_as(concat!(
        "SELECT ",
        rule_columns!(),
        rule_from!(),
        " WHERE r.org_id = $1 AND r.principal_id = $2 AND r.id = $3"
    ))
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    row.map(decode).transpose()
}

/// Where a page of [`list`] starts: after the rule made at `created_at` with this id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    /// The last rule's `created_at`.
    pub created_at: String,
    /// The last rule's id.
    pub id: Uuid,
}

/// One page of rules.
#[derive(Debug, Clone, PartialEq)]
pub struct RulePage {
    /// The rules, oldest first.
    pub rules: Vec<TrustRule>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<After>,
}

/// The service principal's rules, `size` at most, after `after`, oldest first (by `created_at`, then the id). An
/// ended rule is listed too: it shows why an exchange is refused until somebody deletes it.
///
/// # Errors
/// As [`get`].
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    after: Option<&After>,
    size: u32,
) -> Result<RulePage, sqlx::Error> {
    let mut rows: Vec<RuleRow> = sqlx::query_as(concat!(
        "SELECT ",
        rule_columns!(),
        rule_from!(),
        " WHERE r.org_id = $1 AND r.principal_id = $2 \
           AND ($3::timestamptz IS NULL OR (r.created_at, r.id) > ($3::timestamptz, $4)) \
         ORDER BY r.created_at, r.id \
         LIMIT $5"
    ))
    .bind(org_id)
    .bind(principal_id)
    .bind(after.map(|a| a.created_at.as_str()))
    .bind(after.map(|a| a.id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let rules = rows
        .into_iter()
        .map(decode)
        .collect::<Result<Vec<_>, _>>()?;
    let next = if more {
        rules.last().map(|r| After {
            created_at: r.created_at.clone(),
            id: r.id.as_uuid(),
        })
    } else {
        None
    };
    Ok(RulePage { rules, next })
}

/// Deletes one rule of the service principal, and with it the tokens it issued (the foreign key's cascade).
/// Answers the rule as it was, for the record; `None` when it has no such rule.
///
/// # Errors
/// As [`get`].
pub async fn delete(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: TrustRuleId,
) -> Result<Option<TrustRule>, sqlx::Error> {
    let Some(rule) = get(conn, org_id, principal_id, id).await? else {
        return Ok(None);
    };
    let deleted =
        sqlx::query("DELETE FROM trust_rules WHERE org_id = $1 AND principal_id = $2 AND id = $3")
            .bind(org_id)
            .bind(principal_id)
            .bind(id.as_uuid())
            .execute(&mut *conn)
            .await?
            .rows_affected();
    Ok((deleted > 0).then_some(rule))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        ENVIRONMENT_WARNING, GITHUB_ISSUER, GITLAB_ISSUER, NewTrustRule, Refused, TrustProvider,
        check,
    };
    use crate::common::TokenScope;

    fn rule(provider: TrustProvider, claims: &[(&str, &str)]) -> NewTrustRule {
        NewTrustRule {
            provider,
            issuer: None,
            claims: claims
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            scope: TokenScope::Read,
            workspaces: Vec::new(),
            token_minutes: None,
            expires_at: None,
            never_expires: false,
            keys: None,
        }
    }

    const GITHUB: &[(&str, &str)] = &[
        ("repository_id", "123"),
        ("repository_owner_id", "45"),
        ("ref", "refs/heads/main"),
    ];

    fn problem(new: &NewTrustRule) -> String {
        match check(new) {
            Ok(checked) => format!("accepted {checked:?}"),
            Err(refused) => format!("{}: {}", refused.field, refused.problem),
        }
    }

    #[test]
    fn a_github_rule_on_a_branch_is_accepted_with_github_s_issuer() -> Result<(), Refused> {
        let checked = check(&rule(TrustProvider::Github, GITHUB))?;
        assert_eq!(checked.issuer, GITHUB_ISSUER);
        assert_eq!(checked.token_minutes, 15);
        assert!(!checked.needs_admin);
        assert_eq!(checked.warning, None);
        Ok(())
    }

    #[test]
    fn a_github_rule_names_ids_and_a_ref_or_an_environment() {
        let ids_only = rule(
            TrustProvider::Github,
            &[("repository_id", "123"), ("repository_owner_id", "45")],
        );
        assert!(problem(&ids_only).contains("must name `ref` or `environment`"));
        let by_name = rule(
            TrustProvider::Github,
            &[
                ("repository_id", "octo/repo"),
                ("repository_owner_id", "45"),
                ("ref", "refs/heads/main"),
            ],
        );
        assert!(problem(&by_name).contains("numeric id"));
        let sub = rule(
            TrustProvider::Github,
            &[
                ("repository_id", "123"),
                ("repository_owner_id", "45"),
                ("ref", "refs/heads/main"),
                ("sub", "repo:octo/repo:ref:refs/heads/main"),
            ],
        );
        assert!(problem(&sub).contains("may not name"));
        let missing = rule(
            TrustProvider::Github,
            &[("repository_id", "1"), ("ref", "x")],
        );
        assert!(problem(&missing).contains("must name `repository_owner_id`"));
    }

    #[test]
    fn job_workflow_ref_alone_is_refused() {
        let new = rule(
            TrustProvider::Github,
            &[
                ("repository_id", "123"),
                ("repository_owner_id", "45"),
                (
                    "job_workflow_ref",
                    "o/r/.github/workflows/d.yml@refs/heads/main",
                ),
            ],
        );
        assert!(problem(&new).contains("must name `ref` or `environment`"));
    }

    #[test]
    fn github_s_event_name_is_a_closed_list() {
        for event in [
            "push",
            "workflow_dispatch",
            "schedule",
            "release",
            "repository_dispatch",
        ] {
            let mut new = rule(TrustProvider::Github, GITHUB);
            new.claims.insert("event_name".into(), event.into());
            assert!(check(&new).is_ok(), "{event}");
        }
        for event in [
            "pull_request_target",
            "pull_request",
            "workflow_run",
            "issue_comment",
        ] {
            let mut new = rule(TrustProvider::Github, GITHUB);
            new.claims.insert("event_name".into(), event.into());
            assert!(problem(&new).contains("is not accepted"), "{event}");
        }
    }

    #[test]
    fn a_github_rule_on_an_environment_carries_the_warning() -> Result<(), Refused> {
        let new = rule(
            TrustProvider::Github,
            &[
                ("repository_id", "123"),
                ("repository_owner_id", "45"),
                ("environment", "production"),
            ],
        );
        assert_eq!(check(&new)?.warning, Some(ENVIRONMENT_WARNING));
        Ok(())
    }

    #[test]
    fn github_s_issuer_is_the_only_one() {
        let mut new = rule(TrustProvider::Github, GITHUB);
        new.issuer = Some("https://ghe.example.com/_services/token".into());
        assert!(problem(&new).starts_with("issuer:"));
        new.issuer = Some(GITHUB_ISSUER.into());
        assert!(check(&new).is_ok());
    }

    #[test]
    fn gitlab_adds_the_protected_claims_unless_named_false() -> Result<(), Refused> {
        let new = rule(
            TrustProvider::Gitlab,
            &[
                ("project_id", "7"),
                ("namespace_id", "8"),
                ("ref", "main"),
                ("ref_type", "branch"),
                ("environment", "prod"),
            ],
        );
        let checked = check(&new)?;
        assert_eq!(checked.issuer, GITLAB_ISSUER);
        assert!(!checked.needs_admin);
        assert_eq!(checked.claims["ref_protected"], "true");
        assert_eq!(checked.claims["environment_protected"], "true");
        let mut unprotected = new.clone();
        unprotected
            .claims
            .insert("ref_protected".into(), "false".into());
        let checked = check(&unprotected)?;
        assert_eq!(checked.claims["ref_protected"], "false");
        assert_eq!(checked.claims["environment_protected"], "true");
        Ok(())
    }

    #[test]
    fn gitlab_s_ref_needs_its_type_and_its_protected_claims_their_claim() {
        let base = [("project_id", "7"), ("namespace_id", "8")];
        let no_type = rule(TrustProvider::Gitlab, &[base[0], base[1], ("ref", "main")]);
        assert!(problem(&no_type).contains("`ref` needs `ref_type`"));
        let bad_type = rule(
            TrustProvider::Gitlab,
            &[base[0], base[1], ("ref", "main"), ("ref_type", "any")],
        );
        assert!(problem(&bad_type).contains("`branch` or `tag`"));
        let stray = rule(
            TrustProvider::Gitlab,
            &[
                base[0],
                base[1],
                ("environment", "prod"),
                ("ref_protected", "true"),
            ],
        );
        assert!(problem(&stray).contains("only beside `ref`"));
        let ids_only = rule(TrustProvider::Gitlab, &base);
        assert!(problem(&ids_only).contains("must name `ref` or `environment`"));
    }

    #[test]
    fn gitlab_s_pipeline_source_is_a_closed_list() {
        for source in ["push", "web", "schedule", "trigger", "api"] {
            let new = rule(
                TrustProvider::Gitlab,
                &[
                    ("project_id", "7"),
                    ("namespace_id", "8"),
                    ("environment", "prod"),
                    ("pipeline_source", source),
                ],
            );
            assert!(check(&new).is_ok(), "{source}");
        }
        for source in ["merge_request_event", "parent_pipeline", "chat"] {
            let new = rule(
                TrustProvider::Gitlab,
                &[
                    ("project_id", "7"),
                    ("namespace_id", "8"),
                    ("environment", "prod"),
                    ("pipeline_source", source),
                ],
            );
            assert!(problem(&new).contains("is not accepted"), "{source}");
        }
    }

    #[test]
    fn a_self_managed_gitlab_needs_an_admin_and_a_plain_https_issuer() -> Result<(), Refused> {
        let mut new = rule(
            TrustProvider::Gitlab,
            &[
                ("project_id", "7"),
                ("namespace_id", "8"),
                ("environment", "prod"),
            ],
        );
        new.issuer = Some("https://gitlab.example.com".into());
        assert!(check(&new)?.needs_admin);
        for bad in [
            "http://gitlab.example.com",
            "https://gitlab.example.com?x=1",
            "https://gitlab.example.com#x",
            "https://user@gitlab.example.com",
            "https://GitLab.example.com",
            "gitlab.example.com",
        ] {
            new.issuer = Some(bad.into());
            assert!(problem(&new).starts_with("issuer:"), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn a_kubernetes_rule_needs_an_issuer_an_admin_and_a_service_account_sub() -> Result<(), Refused>
    {
        let mut new = rule(
            TrustProvider::Kubernetes,
            &[
                ("sub", "system:serviceaccount:ci:deployer"),
                ("uid", "0a1b"),
            ],
        );
        assert!(problem(&new).starts_with("issuer:"));
        new.issuer = Some("https://kubernetes.default.svc.cluster.local".into());
        assert!(check(&new)?.needs_admin);
        for sub in [
            "system:serviceaccount:ci",
            "system:serviceaccount::x",
            "ci:deployer",
            "system:serviceaccount:a:b:c",
        ] {
            new.claims.insert("sub".into(), sub.into());
            assert!(problem(&new).contains("`sub` must be"), "{sub}");
        }
        Ok(())
    }

    #[test]
    fn token_minutes_and_the_end_are_checked() -> Result<(), Refused> {
        let mut new = rule(TrustProvider::Github, GITHUB);
        for minutes in [4, 61, 0, -5] {
            new.token_minutes = Some(minutes);
            assert!(problem(&new).starts_with("token_minutes:"), "{minutes}");
        }
        new.token_minutes = Some(60);
        new.never_expires = true;
        assert!(check(&new)?.needs_admin);
        new.expires_at = Some("2027-01-01T00:00:00Z".into());
        assert!(problem(&new).starts_with("never_expires:"));
        Ok(())
    }

    #[test]
    fn a_value_is_a_short_line() {
        let mut new = rule(TrustProvider::Github, GITHUB);
        new.claims.insert("ref".into(), String::new());
        assert!(problem(&new).contains("1 to 500 characters"));
        new.claims.insert("ref".into(), "refs/heads/a\nb".into());
        assert!(problem(&new).contains("1 to 500 characters"));
        new.claims.insert("ref".into(), "r".repeat(501));
        assert!(problem(&new).contains("1 to 500 characters"));
    }

    #[test]
    fn pasted_keys_are_a_kubernetes_rule_s_public_keys_only()
    -> Result<(), Box<dyn std::error::Error>> {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)?;
        let point = pair.public_key().as_ref();
        let key = serde_json::json!({"kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65])});
        let mut new = rule(
            TrustProvider::Kubernetes,
            &[("sub", "system:serviceaccount:a:b")],
        );
        new.issuer = Some("https://k8s.example.com".into());
        new.keys = Some(serde_json::json!({"keys": [key.clone()]}));
        let stored = check(&new)
            .map_err(|r| r.problem)?
            .keys
            .ok_or("stored keys")?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored)?,
            serde_json::json!({"keys": [key]})
        );
        let refused = |new: &NewTrustRule| check(new).err().map(|r| (r.field, r.problem));
        let mut private = key.clone();
        private["d"] = serde_json::json!("AAAA");
        for bad in [
            serde_json::json!({"keys": []}),
            serde_json::json!([key.clone()]),
            serde_json::json!({"keys": [key.clone(), private]}),
            serde_json::json!({"keys": vec![key.clone(); 11]}),
        ] {
            new.keys = Some(bad.clone());
            assert_eq!(refused(&new).map(|r| r.0), Some("keys"), "{bad}");
        }
        let mut github = rule(TrustProvider::Github, GITHUB);
        github.keys = Some(serde_json::json!({"keys": [key]}));
        assert_eq!(
            refused(&github),
            Some((
                "keys",
                "only a `kubernetes` rule takes pasted keys".to_owned()
            ))
        );
        Ok(())
    }

    #[test]
    fn an_unknown_body_field_is_refused() {
        let body = serde_json::json!({
            "provider": "kubernetes",
            "issuer": "https://k8s.example.com",
            "claims": {"sub": "system:serviceaccount:a:b"},
            "key_set": {"keys": []},
        });
        assert!(serde_json::from_value::<NewTrustRule>(body).is_err());
    }
}
