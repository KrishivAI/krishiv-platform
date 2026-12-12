// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The CLI's device sign-in, store side (section 3 "CLI token", section 6a rows `/auth/device`, `/auth/token` and
//! `/me/device-requests/{user_code}`; RFC 8628; queue row ID1-9). The routes are [`crate::device_routes`].
//!
//! [`start`] makes a `device_requests` row with two secrets, kept as their SHA-256 (domain-separated):
//! - the **device code**, the CLI's: an opaque text of identity's form ([`crate::opaque`], prefix [`PREFIX`]), so
//!   `/auth/token` reads the organization from it as every token does;
//! - the **user code**, the person's: [`USER_CODE_CHARS`] characters of [`USER_CODE_ALPHABET`] (RFC 8628 section
//!   6.1's 20 consonants), shown `XXXX-XXXX` and read back case-blind with or without the dash and spaces. It has
//!   about 34 bits, so its lookups are limited ([`crate::throttle::DeviceLimits`]).
//!
//! Both are good [`EXPIRES_SECONDS`] and once. The row is `pending` until a person approves or denies it on the
//! device page ([`decide`]); `approved` until the device's next poll redeems it ([`poll`]), which locks the row,
//! mints the CLI token in the same transaction and marks it `redeemed`, so two polls at once give one token. A poll
//! sooner than [`INTERVAL_SECONDS`] after the last is `slow_down` (RFC 8628 section 3.5) and moves the last poll.
//! The redeem mints only for a person still `active`; otherwise, and after the person signs out everywhere or
//! changes the password ([`crate::token::end_cli`]), the approved request is `denied`. Neither denial writes an
//! audit record of its own: the cause is recorded already (the deactivation, the sign-out everywhere, the password
//! change). The poll's denial (an inactive person) keeps the approval's `decided_at`, and `polled_at` shows when it
//! bit; `end_cli`'s sets `decided_at` to the time of the denial, and the approval's time is in the
//! `token.device_approve` record. An approved request polled
//! after its end is `expired_token` although `token.device_approve` was recorded: the approval is kept as a fact,
//! the code is still spent (meant).
//!
//! Each `POST /auth/device` writes one row and one audit record before anyone signs in, as the other public routes
//! do; the per-peer limit of section 6 bounds them, and that is accepted.
//!
//! **The CLI token** (section 3, *mine*): kind `cli`, scope `write`, every workspace of the approving person, named
//! by the request's client name, ending [`crate::token::CLI_MAX_DAYS`] days after the redeem (the organization's
//! `token.max_days` when that is shorter) and [`crate::token::CLI_IDLE_DAYS`] days after its last use.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_types::{PlatformId as _, Secret};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::common::{TokenKind, TokenScope};
use crate::credential::{CredentialError, random_bytes};
use crate::opaque;
use crate::token::{self, Expiry, Made, NewRow};

/// The device code's prefix.
pub const PREFIX: &str = "kdev";

/// The user code's alphabet: 20 consonants, no vowel, so no word is spelled (RFC 8628 section 6.1).
pub const USER_CODE_ALPHABET: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ";

/// The user code's length.
pub const USER_CODE_CHARS: usize = 8;

/// How long both codes are good.
pub const EXPIRES_SECONDS: u32 = 600;

/// The shortest time between two polls.
pub const INTERVAL_SECONDS: u32 = 5;

/// The longest client name kept.
pub const CLIENT_NAME_CHARS: usize = 200;

/// How long an expired request is kept before [`start`] prunes it (so a late poll still reads `expired_token`).
const KEEP_EXPIRED_SECONDS: f64 = 3_600.0;

/// How many user codes [`start`] draws before it gives up (a clash is one in about 10^9 per kept code).
const DRAWS: usize = 4;

const DEVICE_DOMAIN: &[u8] = b"krishiv.device_code.v1\0";
const USER_DOMAIN: &[u8] = b"krishiv.user_code.v1\0";

/// Why a device step failed (each a `500`; a refusal the caller can act on is an answer, not an error).
#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    /// The random source or a token step failed.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The database refused.
    #[error(transparent)]
    Store(#[from] sqlx::Error),
    /// Every drawn user code met a kept one.
    #[error("no free user code after {DRAWS} draws")]
    NoFreeCode,
    /// The CLI token was refused (no refusal is expected for its fixed row).
    #[error("the CLI token was refused: {0:?}")]
    TokenRefused(token::Refused),
    /// The token's end is out of the time range.
    #[error("the CLI token's end is out of range")]
    Time,
}

/// The SHA-256 of a device code, as stored.
#[must_use]
pub fn device_hash(text: &str) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(DEVICE_DOMAIN);
    digest.update(text.as_bytes());
    digest.finalize().into()
}

/// The SHA-256 of a user code in its plain form ([`plain_user_code`]), as stored.
#[must_use]
pub fn user_hash(plain: &str) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(USER_DOMAIN);
    digest.update(plain.as_bytes());
    digest.finalize().into()
}

/// A typed user code in its plain form: upper case, without `-` and spaces; `None` when what is left is not
/// [`USER_CODE_CHARS`] characters of [`USER_CODE_ALPHABET`].
#[must_use]
pub fn plain_user_code(typed: &str) -> Option<String> {
    let plain: String = typed
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (plain.len() == USER_CODE_CHARS && plain.bytes().all(|b| USER_CODE_ALPHABET.contains(&b)))
        .then_some(plain)
}

/// A fresh user code in its plain form, each character uniform over the alphabet.
fn draw_user_code() -> Result<String, CredentialError> {
    let mut code = String::with_capacity(USER_CODE_CHARS);
    while code.len() < USER_CODE_CHARS {
        for byte in random_bytes::<16>()? {
            // 240 is the largest multiple of 20 not above 256: a byte at or past it is drawn again.
            if byte < 240 && code.len() < USER_CODE_CHARS {
                code.push(char::from(USER_CODE_ALPHABET[usize::from(byte % 20)]));
            }
        }
    }
    Ok(code)
}

/// A user code as shown: `XXXX-XXXX`.
#[must_use]
pub fn shown_user_code(plain: &str) -> String {
    let (head, tail) = plain.split_at(plain.len().min(USER_CODE_CHARS / 2));
    format!("{head}-{tail}")
}

/// The codes of a new request: both secrets, shown once.
#[derive(Debug)]
pub struct Started {
    /// The device code.
    pub device_code: Secret,
    /// The user code, as shown (`XXXX-XXXX`).
    pub user_code: Secret,
}

/// A request's client name as kept: trimmed; `None` when empty, longer than [`CLIENT_NAME_CHARS`] characters or
/// holding a control character.
#[must_use]
pub fn client_name(text: &str) -> Option<&str> {
    let name = text.trim();
    (!name.is_empty()
        && name.chars().count() <= CLIENT_NAME_CHARS
        && !name.chars().any(char::is_control))
    .then_some(name)
}

/// Whether the organization has its row: not before the setup link is redeemed, although `platformd init` has
/// written the install identity. A device start then answers `not_ready`, as it does before `init` (sign-in, too,
/// treats this state as it treats "before `init`"), instead of failing on the audit record's organization.
pub async fn set_up(conn: &mut PgConnection, org_id: Uuid) -> Result<bool, DeviceError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1)")
            .bind(org_id)
            .fetch_one(&mut *conn)
            .await?,
    )
}

/// `POST /auth/device`: makes a pending request of organization `org_id` in the caller's transaction, first
/// pruning the organization's requests that ended more than an hour ago. `name` is a [`client_name`].
///
/// # Errors
/// [`DeviceError`]: no random bytes, a database refusal, or [`DeviceError::NoFreeCode`].
pub async fn start(
    conn: &mut PgConnection,
    org_id: Uuid,
    name: &str,
    address: Option<&str>,
) -> Result<Started, DeviceError> {
    sqlx::query(
        "DELETE FROM device_requests \
         WHERE org_id = $1 AND expires_at < clock_timestamp() - make_interval(secs => $2)",
    )
    .bind(org_id)
    .bind(KEEP_EXPIRED_SECONDS)
    .execute(&mut *conn)
    .await?;
    let device_code = opaque::generate(PREFIX, org_id)?;
    for _ in 0..DRAWS {
        let plain = draw_user_code()?;
        // `ON CONFLICT DO NOTHING` on the user code only: a clash draws again; any other refusal fails.
        let made = sqlx::query(
            "INSERT INTO device_requests (org_id, id, device_hash, user_hash, client_name, address, \
                                          requested_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp(), clock_timestamp() + make_interval(secs => $7)) \
             ON CONFLICT (org_id, user_hash) DO NOTHING",
        )
        .bind(org_id)
        .bind(Uuid::new_v4())
        .bind(device_hash(device_code.expose()).as_slice())
        .bind(user_hash(&plain).as_slice())
        .bind(name)
        .bind(address)
        .bind(f64::from(EXPIRES_SECONDS))
        .execute(&mut *conn)
        .await?;
        if made.rows_affected() == 1 {
            return Ok(Started {
                device_code,
                user_code: Secret::new(shown_user_code(&plain)),
            });
        }
    }
    Err(DeviceError::NoFreeCode)
}

/// What a poll of `/auth/token` with a device code gives (RFC 8628 section 3.5).
#[derive(Debug)]
pub enum Poll {
    /// Approved and redeemed now: the CLI token, shown once, and when it ends (seconds from now).
    Issued {
        /// The token.
        made: Made,
        /// Its seconds to live at most.
        expires_in: u64,
        /// The request's id, for the record.
        request: Uuid,
        /// The person it acts as.
        principal_id: Uuid,
    },
    /// Not decided yet: poll again after the interval.
    Pending,
    /// Polled sooner than the interval: wait longer.
    SlowDown,
    /// The person denied it.
    Denied,
    /// The codes ended unused.
    Expired,
    /// No such request of this organization, or one already redeemed.
    Unknown,
}

/// The poll of `device_code` in organization `org_id`, in the caller's transaction (which it locks the request's
/// row in). Redeems an approved request: mints the CLI token and marks the row `redeemed`, so the caller commits
/// both or neither.
///
/// # Errors
/// [`DeviceError`].
pub async fn poll(
    conn: &mut PgConnection,
    org_id: Uuid,
    device_code: &str,
) -> Result<Poll, DeviceError> {
    let row: Option<(Uuid, String, Option<Uuid>, String, bool, bool)> = sqlx::query_as(
        "SELECT id, state, principal_id, client_name, expires_at <= clock_timestamp(), \
                coalesce(polled_at > clock_timestamp() - make_interval(secs => $3), false) \
         FROM device_requests WHERE org_id = $1 AND device_hash = $2 FOR UPDATE",
    )
    .bind(org_id)
    .bind(device_hash(device_code).as_slice())
    .bind(f64::from(INTERVAL_SECONDS))
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, state, principal_id, name, expired, too_soon)) = row else {
        return Ok(Poll::Unknown);
    };
    match state.as_str() {
        "redeemed" => return Ok(Poll::Unknown),
        "denied" => return Ok(Poll::Denied),
        _ if expired => return Ok(Poll::Expired),
        _ => {}
    }
    if let ("approved", Some(principal_id)) = (state.as_str(), principal_id) {
        if !active(conn, org_id, principal_id).await? {
            sqlx::query(
                "UPDATE device_requests SET state = 'denied', polled_at = clock_timestamp() \
                 WHERE org_id = $1 AND id = $2",
            )
            .bind(org_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
            return Ok(Poll::Denied);
        }
        let (made, expires_in) = mint(conn, org_id, principal_id, &name).await?;
        sqlx::query(
            "UPDATE device_requests SET state = 'redeemed', polled_at = clock_timestamp() \
             WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
        return Ok(Poll::Issued {
            made,
            expires_in,
            request: id,
            principal_id,
        });
    }
    sqlx::query(
        "UPDATE device_requests SET polled_at = clock_timestamp() WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(if too_soon {
        Poll::SlowDown
    } else {
        Poll::Pending
    })
}

/// Whether the approving person is still `active` (one who stopped being active between approve and redeem gets
/// no token: the request is denied).
async fn active(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<bool, DeviceError> {
    let (active,): (bool,) = sqlx::query_as(
        "SELECT coalesce(bool_or(state = 'active'), false) FROM principals WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(active)
}

/// The CLI token of `principal_id`: [`token::CLI_MAX_DAYS`] days, or the organization's longest when shorter.
async fn mint(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    name: &str,
) -> Result<(Made, u64), DeviceError> {
    let days = i64::from(token::CLI_MAX_DAYS);
    let end = Timestamp::now()
        .checked_add(SignedDuration::from_hours(days * 24))
        .map_err(|_| DeviceError::Time)?
        .to_string();
    let row = |expiry| NewRow {
        kind: TokenKind::Cli,
        principal_id,
        name,
        scope: TokenScope::Write,
        expiry,
        workspaces: &[],
    };
    let made = match token::create(conn, org_id, &row(Expiry::At(&end))).await? {
        Ok(made) => made,
        // The organization's `token.max_days` is shorter than the CLI's 90 days: its longest.
        Err(token::Refused::PastLongest { .. }) => {
            token::create(conn, org_id, &row(Expiry::Longest))
                .await?
                .map_err(DeviceError::TokenRefused)?
        }
        Err(refused) => return Err(DeviceError::TokenRefused(refused)),
    };
    let (seconds,): (f64,) = sqlx::query_as(
        "SELECT extract(epoch FROM expires_at - clock_timestamp())::float8 FROM api_tokens \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(made.id.as_uuid())
    .fetch_one(&mut *conn)
    .await?;
    // A positive number of seconds under the 365-day default fits; a negative one cannot be (the end is ahead).
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the end is at most `token.max_days` ahead, a positive whole number of seconds far below u64::MAX"
    )]
    let expires_in = seconds.max(0.0) as u64;
    Ok((made, expires_in))
}

/// A pending request as the device page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// Its id.
    pub id: Uuid,
    /// The client's name.
    pub client_name: String,
    /// The peer address it came from, when the listener gave one.
    pub address: Option<String>,
    /// When it was made (RFC 3339).
    pub requested_at: String,
    /// When it ends (RFC 3339).
    pub expires_at: String,
}

/// The pending, unexpired request of the plain user code `plain` in the caller's transaction; `None` for an
/// unknown, expired or decided one (they answer alike).
///
/// # Errors
/// A database refusal as [`DeviceError::Store`].
pub async fn pending(
    conn: &mut PgConnection,
    org_id: Uuid,
    plain: &str,
) -> Result<Option<Pending>, DeviceError> {
    let row: Option<(Uuid, String, Option<String>, String, String)> = sqlx::query_as(
        "SELECT id, client_name, address, \
                to_char(requested_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
                to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
         FROM device_requests \
         WHERE org_id = $1 AND user_hash = $2 AND state = 'pending' AND expires_at > clock_timestamp()",
    )
    .bind(org_id)
    .bind(user_hash(plain).as_slice())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(
        |(id, client_name, address, requested_at, expires_at)| Pending {
            id,
            client_name,
            address,
            requested_at,
            expires_at,
        },
    ))
}

/// Approves (`approve`) or denies the pending, unexpired request of `plain` as `principal_id`, in the caller's
/// transaction. Answers the request as it was, or `None` when there is no such request (unknown, expired or
/// already decided, alike); a decided request is never decided again.
///
/// An approval is made from `session` only, a live session of `principal_id`, whose row is locked `FOR SHARE`
/// until the caller's transaction ends; with no such session (`None`, ended or expired) nothing is decided and the
/// answer is `None`. Sign out everywhere ([`crate::session::end_all`]) deletes that row before it denies the
/// person's approved requests ([`crate::token::end_cli`]), so the two are ordered: an approval that holds the lock
/// first is committed before the sign-out's deny reads, and one that comes after finds no session. An approval
/// racing a sign-out never leaves a request a device can redeem.
///
/// # Errors
/// A database refusal as [`DeviceError::Store`].
pub async fn decide(
    conn: &mut PgConnection,
    org_id: Uuid,
    plain: &str,
    principal_id: Uuid,
    approve: Option<Uuid>,
) -> Result<Option<Pending>, DeviceError> {
    if let Some(session) = approve {
        let live: Option<(i32,)> = sqlx::query_as(
            "SELECT 1 FROM sessions \
             WHERE org_id = $1 AND id = $2 AND principal_id = $3 AND expires_at > clock_timestamp() \
             FOR SHARE",
        )
        .bind(org_id)
        .bind(session)
        .bind(principal_id)
        .fetch_optional(&mut *conn)
        .await?;
        if live.is_none() {
            return Ok(None);
        }
    }
    let row: Option<(Uuid, String, Option<String>, String, String)> = sqlx::query_as(
        "UPDATE device_requests \
         SET state = CASE WHEN $4 THEN 'approved' ELSE 'denied' END, principal_id = $3, \
             decided_at = clock_timestamp() \
         WHERE org_id = $1 AND user_hash = $2 AND state = 'pending' AND expires_at > clock_timestamp() \
         RETURNING id, client_name, address, \
                to_char(requested_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
                to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(user_hash(plain).as_slice())
    .bind(principal_id)
    .bind(approve.is_some())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(
        |(id, client_name, address, requested_at, expires_at)| Pending {
            id,
            client_name,
            address,
            requested_at,
            expires_at,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_code_is_read_case_blind_with_or_without_its_dash() {
        assert_eq!(plain_user_code("bcdf-ghjk").as_deref(), Some("BCDFGHJK"));
        assert_eq!(plain_user_code(" BCDF GHJK ").as_deref(), Some("BCDFGHJK"));
        assert_eq!(plain_user_code("BCDFGHJK").as_deref(), Some("BCDFGHJK"));
        for refused in [
            "",
            "BCDF-GHJ",
            "BCDF-GHJKL",
            "ABCD-GHJK",
            "BCDF-GHJ1",
            "BCDF_GHJK",
        ] {
            assert_eq!(plain_user_code(refused), None, "{refused}");
        }
    }

    #[test]
    fn a_drawn_user_code_is_eight_letters_of_the_alphabet_shown_with_a_dash()
    -> Result<(), CredentialError> {
        for _ in 0..200 {
            let plain = draw_user_code()?;
            assert_eq!(plain_user_code(&plain).as_deref(), Some(plain.as_str()));
            let shown = shown_user_code(&plain);
            assert_eq!(shown.len(), 9);
            assert_eq!(&shown[4..5], "-");
            assert_eq!(plain_user_code(&shown), Some(plain));
        }
        Ok(())
    }

    #[test]
    fn the_two_hashes_are_of_their_own_domains() {
        assert_ne!(device_hash("BCDFGHJK"), user_hash("BCDFGHJK"));
        assert_ne!(device_hash("BCDFGHJK"), token::hash("BCDFGHJK"));
    }

    #[test]
    fn a_client_name_is_trimmed_and_bounded() {
        assert_eq!(client_name("  krishiv cli "), Some("krishiv cli"));
        assert_eq!(client_name(""), None);
        assert_eq!(client_name("   "), None);
        assert_eq!(client_name("a\u{7}b"), None);
        assert_eq!(client_name(&"x".repeat(200)).map(str::len), Some(200));
        assert_eq!(client_name(&"x".repeat(201)), None);
    }
}
