// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Console sessions (the "Console session" row; `tenancy.md` section 4 rule 7): opened by a sign-in or the
//! setup link, found by the cookie on each request, ended by sign-out, sign out everywhere or deactivation.
//!
//! **The text.** `kses_<the organization id's 26 characters>_<52 characters>`, [`crate::opaque`]'s form.
//! [`org_of`] reads the organization from the text with no database call; text that is not of this form is no
//! session. Only [`hash`] is stored: SHA-256 of a domain tag and the whole text.
//!
//! **Life.** idle for the organization's `session.idle_minutes` ([`IDLE_MINUTES`] when it is not set), 7 days at most (`expires_at`, set at the open); an `enrol` session
//! [`ENROL_MINUTES`] (section 6a rule 1). [`find`] refuses a session past
//! either, or one whose person is not `active`, and moves `last_seen_at` at most once a minute, so a page's
//! many requests do not each write the row. The time is the database's (`clock_timestamp()`), as in
//! [`crate::setup`]. Rows past their end are left for the housekeeping sweep; [`find`] never answers them.
//!
//! **Stage.** An `enrol` session (a person inside the enrolment window with no second step, section 6a rule 1)
//! reaches only the routes marked `enrol`; the route table decides, not this module.

use krishiv_platform_types::{PlatformId, Secret, SessionId};
use sha2::Digest as _;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::credential::CredentialError;
use crate::opaque;
pub use crate::opaque::SECRET_CHARS;

/// The cookie's name.
pub const COOKIE: &str = "krishiv_session";

/// The text's prefix.
pub const PREFIX: &str = "kses";

/// How long a session lives without a request, in minutes, when the organization sets no `session.idle_minutes`
/// (12 hours).
pub const IDLE_MINUTES: i32 = 720;

/// How long a session lives at most, in days.
pub const MAX_DAYS: i32 = 7;

/// How long a restricted (`enrol`) session lives, in minutes (section 6a rule 1).
pub const ENROL_MINUTES: i32 = 15;

/// How long a used session's `last_seen_at` may lag, in seconds, before [`find`] writes it again.
pub const TOUCH_SECONDS: i32 = 60;

/// The domain tag hashed before the text, so a session's hash is never another secret's.
const DOMAIN: &[u8] = b"krishiv.session.v1\0";

/// What a session may reach (`sessions.stage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Only the `enrol` routes: the person must add a second step first.
    Enrol,
    /// Every route the person's grants allow.
    Full,
}

impl Stage {
    /// The column's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enrol => "enrol",
            Self::Full => "full",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "enrol" => Some(Self::Enrol),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Where a session was opened from, as the security page lists it.
#[derive(Debug, Clone, Default)]
pub struct Origin<'a> {
    /// The client, from its `User-Agent`.
    pub client: Option<&'a str>,
    /// The address the request came from.
    pub address: Option<&'a str>,
}

/// A session just opened: its text goes to the cookie once and is never stored.
#[derive(Debug)]
pub struct Opened {
    /// Its id.
    pub id: SessionId,
    /// The cookie's value.
    pub text: Secret,
    /// What it may reach.
    pub stage: Stage,
}

/// A live session that a request presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    /// Its organization.
    pub org_id: Uuid,
    /// Its id.
    pub id: SessionId,
    /// The person it belongs to.
    pub principal_id: Uuid,
    /// What it may reach.
    pub stage: Stage,
}

/// The organization a session's text names, read with no database call; `None` when the text is not a session's
/// form (a wrong prefix, a malformed organization id, a random part of another length or alphabet).
#[must_use]
pub fn org_of(text: &str) -> Option<Uuid> {
    opaque::split(PREFIX, text).map(|(org, _)| org)
}

/// The stored value of a session's text.
#[must_use]
pub fn hash(text: &str) -> [u8; 32] {
    let mut digest = sha2::Sha256::new();
    digest.update(DOMAIN);
    digest.update(text.as_bytes());
    digest.finalize().into()
}

/// A fresh session text for the organization.
///
/// # Errors
/// [`CredentialError::Random`] when the operating system has no random bytes.
pub fn generate(org_id: Uuid) -> Result<Secret, CredentialError> {
    opaque::generate(PREFIX, org_id)
}

/// The `Set-Cookie` value that hands the session to the browser: `HttpOnly`, `Secure`, `SameSite=Lax`,
/// `Path=/api/`, and the longest life of a session of that stage ([`MAX_DAYS`], or [`ENROL_MINUTES`] for an `enrol`
/// one), so the browser drops it no later than the server does.
#[must_use]
pub fn set_cookie(text: &Secret, stage: Stage) -> String {
    let max_age = match stage {
        Stage::Full => i64::from(MAX_DAYS) * 24 * 3600,
        Stage::Enrol => i64::from(ENROL_MINUTES) * 60,
    };
    format!(
        "{COOKIE}={}; Path=/api/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age}",
        text.expose()
    )
}

/// The `Set-Cookie` value that removes the cookie (sign-out).
#[must_use]
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/api/; HttpOnly; Secure; SameSite=Lax; Max-Age=0")
}

/// Opens a session for the person in the caller's transaction (the setup link's, a sign-in's), so a rollback
/// leaves none. A `full` session lives [`MAX_DAYS`] and moves the person's `last_sign_in_at`
/// (`Person.last_sign_in_at`, section 6a) in the same statement; an `enrol` session lives [`ENROL_MINUTES`] and
/// moves nothing.
///
/// # Errors
/// [`CredentialError::Random`]; a database refusal as [`CredentialError::Store`] (an unknown person is a
/// foreign-key refusal).
pub async fn open(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    stage: Stage,
    origin: &Origin<'_>,
) -> Result<Opened, CredentialError> {
    let text = generate(org_id)?;
    let id = Uuid::new_v4();
    sqlx::query(
        "WITH signed_in AS ( \
             UPDATE principals SET last_sign_in_at = clock_timestamp() \
             WHERE org_id = $1 AND id = $4 AND $5 = 'full') \
         INSERT INTO sessions (org_id, id, hash, principal_id, stage, created_at, last_seen_at, expires_at, \
         client, address) \
         VALUES ($1, $2, $3, $4, $5, clock_timestamp(), clock_timestamp(), \
                 clock_timestamp() + make_interval(mins => $6), $7, $8)",
    )
    .bind(org_id)
    .bind(id)
    .bind(hash(text.expose()).as_slice())
    .bind(principal_id)
    .bind(stage.as_str())
    .bind(match stage {
        Stage::Enrol => ENROL_MINUTES,
        Stage::Full => MAX_DAYS * 24 * 60,
    })
    .bind(origin.client)
    .bind(origin.address)
    .execute(&mut *conn)
    .await?;
    Ok(Opened {
        id: SessionId::from_uuid(id),
        text,
        stage,
    })
}

/// The live session a request's cookie names, in a transaction already under the organization of
/// [`org_of`]`(text)`; `None` for text of another form, an unknown or ended session, one idle for
/// the organization's `session.idle_minutes` ([`IDLE_MINUTES`] unset), one past its [`MAX_DAYS`], one of another organization (its hash is not under this one), or
/// one whose person is not `active`. Moves `last_seen_at` when it lags by more than [`TOUCH_SECONDS`].
///
/// One `pending` person has a session: under `passkey_only` an accepted invitation opens an `enrol` session and
/// leaves the person `pending` until their passkey is registered ([`crate::accept`]). That session lives only while
/// a live invitation of the person does, so a code that expires or is voided ends it. A new code would bring it back,
/// so issuing one deletes the person's sessions ([`crate::invitation`]).
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn find(conn: &mut PgConnection, text: &str) -> Result<Option<Live>, CredentialError> {
    let Some(org_id) = org_of(text) else {
        return Ok(None);
    };
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(concat!(
        "WITH live AS ( \
             SELECT s.id, s.principal_id, s.stage, s.last_seen_at FROM sessions s \
             JOIN principals p ON p.org_id = s.org_id AND p.id = s.principal_id \
             WHERE s.org_id = $1 AND s.hash = $2 \
               AND (p.state = 'active' OR (s.stage = 'enrol' AND p.state = 'pending' AND EXISTS ( \
                   SELECT 1 FROM invitations i \
                   WHERE i.org_id = s.org_id AND i.principal_id = p.id AND i.kind = 'invite' \
                     AND i.used_at IS NULL AND i.expires_at > clock_timestamp()))) \
               AND s.expires_at > clock_timestamp() \
               AND s.last_seen_at > clock_timestamp() - make_interval(mins => coalesce(",
        crate::common::org_setting_text!("session.idle_minutes"),
        "::int, $3)) \
         ), touched AS ( \
             UPDATE sessions SET last_seen_at = clock_timestamp() FROM live \
             WHERE sessions.org_id = $1 AND sessions.id = live.id \
               AND live.last_seen_at < clock_timestamp() - make_interval(secs => $4) \
         ) \
         SELECT id, principal_id, stage FROM live",
    ))
    .bind(org_id)
    .bind(hash(text).as_slice())
    .bind(IDLE_MINUTES)
    .bind(f64::from(TOUCH_SECONDS))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.and_then(|(id, principal_id, stage)| {
        Some(Live {
            org_id,
            id: SessionId::from_uuid(id),
            principal_id,
            stage: Stage::parse(&stage)?,
        })
    }))
}

/// Whether the session `id` of the person is still there and not past its end, held so until the transaction ends: a
/// sign-out that committed first is seen, and one that comes later waits.
///
/// # Errors
/// The database.
pub(crate) async fn held(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: SessionId,
) -> Result<bool, sqlx::Error> {
    // `KEY SHARE` holds off the delete and not the update of `last_seen_at` by the session's other requests.
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM sessions WHERE org_id = $1 AND principal_id = $2 AND id = $3 \
           AND expires_at > clock_timestamp() FOR KEY SHARE",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .fetch_optional(conn)
    .await?;
    Ok(found.is_some())
}

/// Whether the session `id` of the person still serves: it is there, not past its end and not idle too long, as [`find`]
/// asks of a request. It is only read: work that outlives its request does not keep a session alive.
///
/// # Errors
/// The database.
pub async fn is_live(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: SessionId,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE org_id = $1 AND principal_id = $2 AND id = $3 \
           AND expires_at > clock_timestamp() \
           AND last_seen_at > clock_timestamp() - make_interval(mins => coalesce(",
        crate::common::org_setting_text!("session.idle_minutes"),
        "::int, $4)))",
    ))
    .bind(org_id)
    .bind(principal_id)
    .bind(id.as_uuid())
    .bind(IDLE_MINUTES)
    .fetch_one(conn)
    .await
}

/// Where a page of [`list`] starts: after the session opened at `created_at` (RFC 3339 with microseconds, as
/// [`crate::me::Session::created_at`] reads) with this id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    /// The last session's `created_at`.
    pub created_at: String,
    /// The last session's id.
    pub id: Uuid,
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionPage {
    /// The sessions, oldest first.
    pub sessions: Vec<crate::me::Session>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<After>,
}

/// `GET /api/v1/me/sessions`: one page of the person's live sessions, `size` at most, after `after`, oldest first
/// (by `created_at`, then the id). `current` is the request's session, marked in the answer. A session past its
/// idle limit or its end is not listed, as [`find`] does not answer it. A client or address the open did not
/// know reads as empty text.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn list(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    current: SessionId,
    after: Option<&After>,
    size: u32,
) -> Result<SessionPage, CredentialError> {
    let mut rows: Vec<(Uuid, String, String, String, String, String)> = sqlx::query_as(concat!(
        "SELECT id, coalesce(client, ''), coalesce(address, ''), \
                to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
                to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
                to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
         FROM sessions \
         WHERE org_id = $1 AND principal_id = $2 \
           AND expires_at > clock_timestamp() \
           AND last_seen_at > clock_timestamp() - make_interval(mins => coalesce(",
        crate::common::org_setting_text!("session.idle_minutes"),
        "::int, $3)) \
           AND ($4::timestamptz IS NULL OR (created_at, id) > ($4::timestamptz, $5)) \
         ORDER BY created_at, id \
         LIMIT $6",
    ))
    .bind(org_id)
    .bind(principal_id)
    .bind(IDLE_MINUTES)
    .bind(after.map(|a| a.created_at.as_str()))
    .bind(after.map(|a| a.id))
    .bind(i64::from(size) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let sessions: Vec<crate::me::Session> = rows
        .into_iter()
        .map(
            |(id, client, address, created_at, last_seen_at, expires_at)| crate::me::Session {
                id: SessionId::from_uuid(id),
                current: id == current.as_uuid(),
                client,
                address,
                created_at,
                last_seen_at,
                expires_at,
            },
        )
        .collect();
    let next = if more {
        sessions.last().map(|s| After {
            created_at: s.created_at.clone(),
            id: s.id.as_uuid(),
        })
    } else {
        None
    };
    Ok(SessionPage { sessions, next })
}

/// Ends one of the person's sessions (sign-out, or the security page's delete). Answers whether there was one.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn end(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: SessionId,
) -> Result<bool, CredentialError> {
    let ended =
        sqlx::query("DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2 AND id = $3")
            .bind(org_id)
            .bind(principal_id)
            .bind(id.as_uuid())
            .execute(&mut *conn)
            .await?;
    Ok(ended.rows_affected() > 0)
}

/// Ends the person's `enrol` sessions: what they were for is done, or was started again.
///
/// # Errors
/// The database.
pub(crate) async fn end_enrol(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2 AND stage = 'enrol'")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Ends every session and every CLI token of the person (sign out everywhere, section 3 rule 5; deactivation),
/// and any sign-in waiting for its second step ([`crate::sign_in`]); personal and service tokens stay. Answers how
/// many sessions and CLI tokens ended.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn end_all(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<u64, CredentialError> {
    let ended = sqlx::query("DELETE FROM sessions WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM sign_in_steps WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    let cli = crate::token::end_cli(conn, org_id, principal_id).await?;
    Ok(ended.rows_affected() + cli)
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::ID_BODY_LEN;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn text_names_its_organization() -> TestResult {
        let org = Uuid::new_v4();
        let text = generate(org)?;
        let shown = text.expose();
        assert!(shown.starts_with("kses_"), "{shown:.10}");
        assert_eq!(
            shown.len(),
            PREFIX.len() + 1 + ID_BODY_LEN + 1 + SECRET_CHARS
        );
        assert_eq!(org_of(shown), Some(org));
        assert_ne!(generate(org)?.expose(), shown, "fresh random part");
        Ok(())
    }

    #[test]
    fn other_forms_are_no_session() -> TestResult {
        let good = generate(Uuid::new_v4())?.expose().to_owned();
        let body = &good[5..5 + ID_BODY_LEN];
        let secret = &good[good.len() - SECRET_CHARS..];
        for bad in [
            String::new(),
            "kses_".to_owned(),
            good.replacen("kses", "kpat", 1),
            good.to_uppercase(),
            format!("{good}a"),
            good[..good.len() - 1].to_owned(),
            format!("kses_{body}{secret}"),
            format!("kses_{body}_{}", "i".repeat(SECRET_CHARS)),
            format!("kses_{}_{secret}", "z".repeat(ID_BODY_LEN)),
            format!("kses_{}_{secret}", &body[..ID_BODY_LEN - 1]),
        ] {
            assert_eq!(org_of(&bad), None, "{bad}");
        }
        Ok(())
    }

    #[test]
    fn hash_is_tagged_and_binds_the_whole_text() {
        let plain: [u8; 32] = sha2::Sha256::digest(b"kses_x").into();
        assert_ne!(hash("kses_x"), plain);
        assert_ne!(hash("kses_x"), hash("kses_y"));
        assert_eq!(hash("kses_x"), hash("kses_x"));
    }

    #[test]
    fn cookies_carry_the_attributes() {
        let set = set_cookie(&Secret::new("kses_abc"), Stage::Full);
        assert_eq!(
            set,
            "krishiv_session=kses_abc; Path=/api/; HttpOnly; Secure; SameSite=Lax; Max-Age=604800"
        );
        // An `enrol` session's cookie ends with the server's 15 minutes.
        assert!(set_cookie(&Secret::new("kses_abc"), Stage::Enrol).ends_with("Max-Age=900"));
        assert!(clear_cookie().ends_with("Max-Age=0"));
        assert!(clear_cookie().starts_with("krishiv_session=;"));
    }

    #[test]
    fn stage_round_trips() {
        for stage in [Stage::Enrol, Stage::Full] {
            assert_eq!(Stage::parse(stage.as_str()), Some(stage));
        }
        assert_eq!(Stage::parse("half"), None);
    }
}
