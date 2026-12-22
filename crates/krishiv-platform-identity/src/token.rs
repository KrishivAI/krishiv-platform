// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Personal, service, CLI and exchange tokens (the "Personal token, service token" row and rule 5; section 5 `api_tokens`;
//! `tenancy.md` section 4 rule 7): made, found by the `Authorization: Bearer` text on each request, deleted, and
//! the CLI's ended by sign out everywhere.
//!
//! **The text.** [`crate::opaque`]'s form with a prefix per kind: `kpat` (personal), `ksat` (service), `kcli`
//! (CLI), `kxat` (exchange: a service principal's, made from a trust rule). [`parse`] reads the kind and the organization with no database call. Only [`hash`] is stored (SHA-256
//! of a domain tag and the whole text, so the kind is bound into it), and `prefix` keeps the kind's prefix and
//! the first six random characters, so a person can tell tokens apart in a list.
//!
//! **Life.** A token ends at `expires_at`, at most the organization's `token.max_days` (`org_settings`, 1 to 365,
//! default 365) after it was made; a service token may have no end when an admin says so ([`Expiry::Never`]).
//! [`find`] refuses an ended token or one whose principal is not `active`, and moves `last_used_at` and
//! `last_used_client` at most once a minute. The time is the database's (`clock_timestamp()`).
//!
//! **Scope.** A token carries a [`TokenScope`] that caps its holder's grants and never widens them; the decision
//! applies it, not this module.

use krishiv_platform_types::{PlatformId, Secret, TokenId};
use sha2::Digest as _;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::common::{CreatedToken, Token, TokenKind, TokenScope};
use crate::credential::CredentialError;
use crate::opaque;

/// The organization's longest token lifetime when `token.max_days` is not set, in days.
pub const DEFAULT_MAX_DAYS: i32 = 365;

/// How long a used token's `last_used_at` may lag, in seconds, before [`find`] writes it again.
pub const TOUCH_SECONDS: i32 = 60;

/// The longest `last_used_client` kept, in characters.
pub const CLIENT_CHARS: i32 = 200;

/// A CLI token's longest life: 90 days from its making (section 3 "CLI token", *mine*).
pub const CLI_MAX_DAYS: i32 = 90;

/// A CLI token ends after 30 days without a use (section 3 "CLI token", *mine*): [`find`] does not find one whose
/// last use, or its making when it was never used, is older.
pub const CLI_IDLE_DAYS: i32 = 30;

/// The random characters `prefix` keeps.
const SHOWN_CHARS: usize = 6;

/// The domain tag hashed before the text, so a token's hash is never another secret's.
const DOMAIN: &[u8] = b"krishiv.token.v1\0";

/// The text's prefix of a kind.
#[must_use]
pub const fn prefix(kind: TokenKind) -> &'static str {
    match kind {
        TokenKind::Personal => "kpat",
        TokenKind::Service => "ksat",
        TokenKind::Cli => "kcli",
        TokenKind::Exchange => "kxat",
    }
}

const fn kind_str(kind: TokenKind) -> &'static str {
    match kind {
        TokenKind::Personal => "personal",
        TokenKind::Service => "service",
        TokenKind::Cli => "cli",
        TokenKind::Exchange => "exchange",
    }
}

const fn scope_str(scope: TokenScope) -> &'static str {
    match scope {
        TokenScope::Read => "read",
        TokenScope::Run => "run",
        TokenScope::Write => "write",
    }
}

fn parse_kind(text: &str) -> Option<TokenKind> {
    match text {
        "personal" => Some(TokenKind::Personal),
        "service" => Some(TokenKind::Service),
        "cli" => Some(TokenKind::Cli),
        "exchange" => Some(TokenKind::Exchange),
        _ => None,
    }
}

fn parse_scope(text: &str) -> Option<TokenScope> {
    match text {
        "read" => Some(TokenScope::Read),
        "run" => Some(TokenScope::Run),
        "write" => Some(TokenScope::Write),
        _ => None,
    }
}

/// The kind and organization a token's text names, read with no database call; `None` for text of any other
/// form.
#[must_use]
pub fn parse(text: &str) -> Option<(TokenKind, Uuid)> {
    TokenKind::ALL
        .into_iter()
        .find_map(|kind| opaque::split(prefix(kind), text).map(|(org, _)| (kind, org)))
}

/// The stored value of a token's text.
#[must_use]
pub fn hash(text: &str) -> [u8; 32] {
    let mut digest = sha2::Sha256::new();
    digest.update(DOMAIN);
    digest.update(text.as_bytes());
    digest.finalize().into()
}

/// When a new token ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry<'a> {
    /// The organization's longest lifetime from now.
    Longest,
    /// At this time (RFC 3339), which must be in the future and within the longest lifetime.
    At(&'a str),
    /// Never: a service token an admin made without end.
    Never,
}

/// A token to make.
#[derive(Debug, Clone)]
pub struct NewRow<'a> {
    /// Its kind.
    pub kind: TokenKind,
    /// The principal it acts as.
    pub principal_id: Uuid,
    /// Its name.
    pub name: &'a str,
    /// What it may do.
    pub scope: TokenScope,
    /// When it ends.
    pub expiry: Expiry<'a>,
    /// The workspaces it is limited to; empty for every workspace of the principal.
    pub workspaces: &'a [Uuid],
}

/// A token just made: its text is answered once and never stored.
#[derive(Debug)]
pub struct Made {
    /// Its id.
    pub id: TokenId,
    /// The text, shown once.
    pub text: Secret,
}

/// Why a token was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The end is not in the future.
    EndsInThePast,
    /// The end is past the organization's longest lifetime.
    PastLongest {
        /// The organization's `token.max_days`.
        max_days: i32,
    },
    /// Only a service token may have no end.
    NoEndForThisKind,
    /// The end is not an RFC 3339 time with an offset (`400 expires_at`, `epoch` or a zone-less time).
    NotATime,
    /// The name is empty, longer than 255 characters or holds a control character (`400 name`).
    Name,
    /// A workspace the token is limited to is not one of the organization's live workspaces (`400 workspaces`).
    UnknownWorkspace {
        /// The first such workspace.
        id: Uuid,
    },
    /// The request presented a token, not a console session (`403 session_required`; [`crate::Presented`]).
    SessionRequired,
}

/// Makes a token in the caller's transaction, under the token's organization.
///
/// # Errors
/// [`CredentialError::Random`]; a database refusal as [`CredentialError::Store`] (an unknown principal is a
/// foreign-key refusal).
pub async fn create(
    conn: &mut PgConnection,
    org_id: Uuid,
    row: &NewRow<'_>,
) -> Result<Result<Made, Refused>, CredentialError> {
    let never = matches!(row.expiry, Expiry::Never);
    if never && row.kind != TokenKind::Service {
        return Ok(Err(Refused::NoEndForThisKind));
    }
    let at = match row.expiry {
        Expiry::At(at) => match at.parse::<jiff::Timestamp>() {
            Ok(at) => Some(at.to_string()),
            Err(_) => return Ok(Err(Refused::NotATime)),
        },
        Expiry::Longest | Expiry::Never => None,
    };
    let text = opaque::generate(prefix(row.kind), org_id)?;
    let shown = opaque::split(prefix(row.kind), text.expose())
        .map(|(_, secret)| format!("{}_{}", prefix(row.kind), &secret[..SHOWN_CHARS]))
        .unwrap_or_default();
    let id = Uuid::new_v4();
    let workspaces = (!row.workspaces.is_empty()).then_some(row.workspaces);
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
             INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, scope, expires_at, \
                                     workspace_ids, created_at) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, expires_at, $11, now FROM wanted \
             WHERE NOT past AND NOT too_late \
         ) \
         SELECT past, too_late, max_days FROM wanted"
    ))
    .bind(org_id)
    .bind(id)
    .bind(hash(text.expose()).as_slice())
    .bind(shown)
    .bind(kind_str(row.kind))
    .bind(row.principal_id)
    .bind(row.name)
    .bind(scope_str(row.scope))
    .bind(at)
    .bind(never)
    .bind(workspaces)
    .bind(DEFAULT_MAX_DAYS)
    .fetch_one(&mut *conn)
    .await?;
    if past {
        return Ok(Err(Refused::EndsInThePast));
    }
    if too_late {
        return Ok(Err(Refused::PastLongest { max_days }));
    }
    Ok(Ok(Made {
        id: TokenId::from_uuid(id),
        text,
    }))
}

/// An exchange token just made ([`create_exchange`]).
#[derive(Debug)]
pub struct Exchanged {
    /// The token.
    pub made: Made,
    /// Its life in seconds: the rule's `token_minutes`, cut at the rule's end.
    pub expires_in: i64,
}

/// Makes the exchange token of one rule (the token exchange note sections 5 step 5 and 6) in the caller's
/// transaction, in one statement that also asks whether the service principal is still `active` and the rule still
/// exists and has not ended, holding both rows until the transaction ends so a deactivation or a delete waits for
/// it. `reactivated_us` is the principal's `reactivated_at` as read before the subject token was checked (whole
/// microseconds since the epoch, `None` for never): a reactivation since then moves the token's earliest `iat`, so it
/// refuses too. The token has the rule's scope or the narrower `scope`, the rule's workspaces, and ends `token_minutes` on,
/// no later than the rule; the rule's `last_used_at` is set.
///
/// # Errors
/// [`CredentialError::Random`]; a database refusal as [`CredentialError::Store`]. `Ok(None)`: the principal or the
/// rule changed since it was read, and nothing was written.
pub async fn create_exchange(
    conn: &mut PgConnection,
    org_id: Uuid,
    rule_id: Uuid,
    principal_id: Uuid,
    scope: TokenScope,
    reactivated_us: Option<i64>,
) -> Result<Option<Exchanged>, CredentialError> {
    let kind = TokenKind::Exchange;
    let text = opaque::generate(prefix(kind), org_id)?;
    let shown = opaque::split(prefix(kind), text.expose())
        .map(|(_, secret)| format!("{}_{}", prefix(kind), &secret[..SHOWN_CHARS]))
        .unwrap_or_default();
    let id = Uuid::new_v4();
    let expires_in: Option<i64> = sqlx::query_scalar(
        "WITH rule AS ( \
             SELECT r.token_minutes, r.expires_at, r.workspace_ids, clock_timestamp() AS now \
             FROM trust_rules r \
             JOIN principals p ON p.org_id = r.org_id AND p.id = r.principal_id \
             WHERE r.org_id = $1 AND r.id = $2 AND r.principal_id = $3 \
               AND p.kind = 'service' AND p.state = 'active' \
               AND (extract(epoch FROM p.reactivated_at) * 1000000)::bigint IS NOT DISTINCT FROM $9::bigint \
               AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp()) \
             FOR NO KEY UPDATE OF r FOR SHARE OF p \
         ), made AS ( \
             INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, scope, expires_at, \
                                     workspace_ids, created_at, rule_id) \
             SELECT $1, $4, $5, $6, $7, $3, $7, $8, \
                    least(now + make_interval(mins => token_minutes), expires_at), workspace_ids, now, $2 \
             FROM rule \
             RETURNING expires_at, created_at \
         ), used AS ( \
             UPDATE trust_rules SET last_used_at = (SELECT now FROM rule) \
             WHERE org_id = $1 AND id = $2 AND EXISTS (SELECT 1 FROM made) \
         ) \
         SELECT floor(extract(epoch FROM expires_at - created_at))::bigint FROM made",
    )
    .bind(org_id)
    .bind(rule_id)
    .bind(principal_id)
    .bind(id)
    .bind(hash(text.expose()).as_slice())
    .bind(shown)
    .bind(kind_str(kind))
    .bind(scope_str(scope))
    .bind(reactivated_us)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(expires_in.map(|expires_in| Exchanged {
        made: Made {
            id: TokenId::from_uuid(id),
            text,
        },
        expires_in,
    }))
}

/// The columns [`decode`] reads, in its order (a macro, so the queries stay `&'static str`).
macro_rules! token_columns {
    () => {
        "id, name, kind, prefix, scope, workspace_ids, \
    to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    to_char(last_used_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
    last_used_client"
    };
}

/// `POST /api/v1/me/tokens`: a personal token of the caller, made in the caller's transaction. The name is trimmed
/// and in NFC (setup's rule); the workspaces, deduplicated in their order, must be live workspaces of the
/// organization (whether the holder may use them is the decision's, which the token's scope only caps); `expires_at`
/// absent is the organization's longest lifetime. Answers the token as `GET /me/tokens` lists it, and its text once.
/// Only a console session makes one: a token is [`Refused::SessionRequired`], so no token mints a wider one.
///
/// # Errors
/// As [`create`]. A refused body is `Ok(Err(_))` and writes nothing.
pub async fn create_mine(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    presented: crate::Presented,
    new: &crate::common::NewToken,
) -> Result<Result<CreatedToken, Refused>, CredentialError> {
    create_of_kind(
        conn,
        org_id,
        principal_id,
        TokenKind::Personal,
        presented,
        new,
    )
    .await
}

/// [`create_mine`] for a token of `kind` acting as `principal_id`: a service principal's token
/// (`POST /api/v1/org/service-principals/{sp}/tokens`) is [`TokenKind::Service`], made by an admin or a holder of
/// `MANAGE` on it, from a console session as every credential. The caller checks that `principal_id` is a principal
/// the token may act as, and holds its row so it cannot be deactivated before the commit.
///
/// # Errors
/// As [`create`]. A refused body is `Ok(Err(_))` and writes nothing.
pub async fn create_of_kind(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    kind: TokenKind,
    presented: crate::Presented,
    new: &crate::common::NewToken,
) -> Result<Result<CreatedToken, Refused>, CredentialError> {
    if let crate::Presented::Token(_) = presented {
        return Ok(Err(Refused::SessionRequired));
    }
    let Ok(name) = crate::setup::valid_name("name", &new.name) else {
        return Ok(Err(Refused::Name));
    };
    let mut workspaces: Vec<Uuid> = Vec::with_capacity(new.workspaces.len());
    for id in new.workspaces.iter().map(PlatformId::as_uuid) {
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
            return Ok(Err(Refused::UnknownWorkspace { id }));
        }
    }
    let row = NewRow {
        kind,
        principal_id,
        name: &name,
        scope: new.scope,
        expiry: new
            .expires_at
            .as_deref()
            .map_or(Expiry::Longest, Expiry::At),
        workspaces: &workspaces,
    };
    let made = match create(conn, org_id, &row).await? {
        Ok(made) => made,
        Err(refused) => return Ok(Err(refused)),
    };
    let token = get(conn, org_id, made.id)
        .await?
        .ok_or_else(|| CredentialError::Store(sqlx::Error::RowNotFound))?;
    Ok(Ok(CreatedToken {
        token,
        secret: made.text,
    }))
}

/// One token as the lists show it, ended or not; `None` when there is no such token in the organization.
///
/// # Errors
/// As [`list`].
pub async fn get(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: TokenId,
) -> Result<Option<Token>, CredentialError> {
    let row: Option<TokenRow> = sqlx::query_as(concat!(
        "SELECT ",
        token_columns!(),
        " FROM api_tokens WHERE org_id = $1 AND id = $2"
    ))
    .bind(org_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    row.map(decode).transpose()
}

/// An `api_tokens` row as [`token_columns`] reads it.
type TokenRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Option<Vec<Uuid>>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn decode(row: TokenRow) -> Result<Token, CredentialError> {
    let (id, name, kind, prefix, scope, workspaces, created_at, expires_at, last_used_at, client) =
        row;
    let (Some(kind), Some(scope)) = (parse_kind(&kind), parse_scope(&scope)) else {
        return Err(CredentialError::Store(sqlx::Error::Decode(
            format!("api_tokens kind `{kind}` or scope `{scope}`").into(),
        )));
    };
    Ok(Token {
        id: TokenId::from_uuid(id),
        name,
        kind,
        prefix,
        scope,
        workspaces: workspaces
            .unwrap_or_default()
            .into_iter()
            .map(krishiv_platform_types::WorkspaceId::from_uuid)
            .collect(),
        created_at,
        expires_at,
        last_used_at,
        last_used_client: client,
    })
}

/// A live token that a request presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    /// Its organization.
    pub org_id: Uuid,
    /// Its id.
    pub id: TokenId,
    /// Its kind.
    pub kind: TokenKind,
    /// The principal it acts as.
    pub principal_id: Uuid,
    /// What it may do.
    pub scope: TokenScope,
    /// The workspaces it is limited to; empty for every workspace of the principal.
    pub workspaces: Vec<Uuid>,
    /// When it ends, to the second below; `None` for a service token without end. A signed token made with it
    /// ends no later (token exchange note [R 6]).
    pub expires_at: Option<jiff::Timestamp>,
}

/// `find`'s row: id, principal, scope, workspaces, end in seconds.
type LiveRow = (Uuid, Uuid, String, Option<Vec<Uuid>>, Option<i64>);

/// The live token a request's text names, in a transaction already under the organization of [`parse`]`(text)`;
/// `None` for text of another form, an unknown, deleted or ended token, one of another organization (its hash is
/// not under this one), a CLI token idle [`CLI_IDLE_DAYS`] days, or one whose principal is not `active`. Moves `last_used_at` and `last_used_client` (the
/// request's `User-Agent`, cut to [`CLIENT_CHARS`]) when the last use lags by more than [`TOUCH_SECONDS`].
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn find(
    conn: &mut PgConnection,
    text: &str,
    client: Option<&str>,
) -> Result<Option<Live>, CredentialError> {
    let Some((kind, org_id)) = parse(text) else {
        return Ok(None);
    };
    let row: Option<LiveRow> = sqlx::query_as(
        "WITH live AS ( \
             SELECT t.id, t.principal_id, t.scope, t.workspace_ids, t.last_used_at, \
                    floor(extract(epoch FROM t.expires_at))::int8 AS ends \
             FROM api_tokens t \
             JOIN principals p ON p.org_id = t.org_id AND p.id = t.principal_id \
             WHERE t.org_id = $1 AND t.hash = $2 AND t.kind = $3 AND p.state = 'active' \
               AND (t.expires_at IS NULL OR t.expires_at > clock_timestamp()) \
               AND (t.kind <> 'cli' \
                    OR coalesce(t.last_used_at, t.created_at) > clock_timestamp() - make_interval(days => $7)) \
         ), touched AS ( \
             UPDATE api_tokens SET last_used_at = clock_timestamp(), last_used_client = left($4, $5) \
             FROM live \
             WHERE api_tokens.org_id = $1 AND api_tokens.id = live.id \
               AND (live.last_used_at IS NULL \
                    OR live.last_used_at < clock_timestamp() - make_interval(secs => $6)) \
         ) \
         SELECT id, principal_id, scope, workspace_ids, ends FROM live",
    )
    .bind(org_id)
    .bind(hash(text).as_slice())
    .bind(kind_str(kind))
    .bind(client)
    .bind(CLIENT_CHARS)
    .bind(f64::from(TOUCH_SECONDS))
    .bind(CLI_IDLE_DAYS)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.and_then(|(id, principal_id, scope, workspaces, ends)| {
        let expires_at = match ends {
            Some(second) => Some(jiff::Timestamp::from_second(second).ok()?),
            None => None,
        };
        Some(Live {
            org_id,
            id: TokenId::from_uuid(id),
            kind,
            principal_id,
            scope: parse_scope(&scope)?,
            workspaces: workspaces.unwrap_or_default(),
            expires_at,
        })
    }))
}

/// Deletes one of the principal's tokens. Answers its name, or `None` when the principal has no such token
/// (another principal's answers alike).
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn delete(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: TokenId,
) -> Result<Option<String>, CredentialError> {
    let name = sqlx::query_scalar(
        "DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2 AND id = $3 RETURNING name",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(name)
}

/// Where a page of [`list`] starts: after the token made at `created_at` (RFC 3339 with microseconds, as
/// [`Token::created_at`] reads) with this id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    /// The last token's `created_at`.
    pub created_at: String,
    /// The last token's id.
    pub id: Uuid,
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenPage {
    /// The tokens, oldest first.
    pub tokens: Vec<Token>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<After>,
}

/// `GET /api/v1/me/tokens`: one page of the principal's live tokens, `size` at most, after `after`, oldest
/// first (by `created_at`, then the id: a total order, so a page token resumes exactly). An ended token is not
/// listed (nor a CLI token idle [`CLI_IDLE_DAYS`] days): [`find`] no longer answers it and the housekeeping sweep
/// removes it. Nor is an exchange token: one is made per pipeline run and ends within minutes; the audit trail's
/// `token.exchange` records name each one and its rule.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`]; a stored kind or scope that is not one of ours as a decode
/// refusal.
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    after: Option<&After>,
    size: u32,
) -> Result<TokenPage, CredentialError> {
    let mut rows: Vec<TokenRow> = sqlx::query_as(concat!(
        "SELECT ",
        token_columns!(),
        " FROM api_tokens \
         WHERE org_id = $1 AND principal_id = $2 AND kind <> 'exchange' \
           AND (expires_at IS NULL OR expires_at > clock_timestamp()) \
           AND (kind <> 'cli' \
                OR coalesce(last_used_at, created_at) > clock_timestamp() - make_interval(days => $6)) \
           AND ($3::timestamptz IS NULL OR (created_at, id) > ($3::timestamptz, $4)) \
         ORDER BY created_at, id \
         LIMIT $5"
    ))
    .bind(org_id)
    .bind(principal_id)
    .bind(after.map(|a| a.created_at.as_str()))
    .bind(after.map(|a| a.id))
    .bind(i64::from(size) + 1)
    .bind(CLI_IDLE_DAYS)
    .fetch_all(&mut *conn)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let tokens = rows
        .into_iter()
        .map(decode)
        .collect::<Result<Vec<_>, _>>()?;
    let next = if more {
        tokens.last().map(|t| After {
            created_at: t.created_at.clone(),
            id: t.id.as_uuid(),
        })
    } else {
        None
    };
    Ok(TokenPage { tokens, next })
}

/// Deletes every CLI token of the person (sign out everywhere, section 3 rule 5; personal and service tokens
/// stay). Answers how many. The person's approved device requests not yet redeemed are denied in the caller's
/// transaction, so a device polling after the sign-out gets `access_denied`, not a new CLI token.
/// The person's consents to MCP clients end too, with their tokens ([`crate::mcp_sign_in::end_all`]); they are not
/// counted.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn end_cli(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<u64, CredentialError> {
    sqlx::query(
        "UPDATE device_requests SET state = 'denied', decided_at = clock_timestamp() \
         WHERE org_id = $1 AND principal_id = $2 AND state = 'approved'",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    crate::mcp_sign_in::end_all(conn, org_id, principal_id).await?;
    let ended = sqlx::query(
        "DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2 AND kind = 'cli'",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    Ok(ended.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn each_kind_reads_back_from_its_text() -> TestResult {
        let org = Uuid::new_v4();
        for kind in TokenKind::ALL {
            let text = opaque::generate(prefix(kind), org)?;
            assert_eq!(parse(text.expose()), Some((kind, org)));
        }
        let session = opaque::generate("kses", org)?;
        assert_eq!(parse(session.expose()), None, "a session is no token");
        assert_eq!(parse("kpat_"), None);
        Ok(())
    }

    #[test]
    fn hash_is_tagged_apart_from_sessions() {
        assert_ne!(hash("kpat_x"), crate::session::hash("kpat_x"));
        assert_ne!(hash("kpat_x"), hash("kcli_x"));
    }

    #[test]
    fn names_round_trip() {
        for scope in [TokenScope::Read, TokenScope::Run, TokenScope::Write] {
            assert_eq!(parse_scope(scope_str(scope)), Some(scope));
        }
        assert_eq!(parse_scope("admin"), None);
        for kind in TokenKind::ALL {
            assert_eq!(parse_kind(kind_str(kind)), Some(kind));
        }
        assert_eq!(parse_kind("session"), None);
    }
}
