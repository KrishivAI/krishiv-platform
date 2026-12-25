// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Authenticator app codes (RFC 6238: HMAC-SHA-1, 30 seconds, six digits). The seed is stored only sealed
//! ([`SeedSealer`], the install's secrets store): in `credentials.secret`, and in the ceremony between the
//! enrolment's `:begin` and `:finish`. A code is accepted once: `parameters.last_step` only moves forward.
//! Guessing is bounded by the step's five tries and the per-process throttle only; no durable counter is kept, so
//! the bound is per control-plane process and starts again when it restarts.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use aws_lc_rs::hmac;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Seconds one code stands for.
const PERIOD: i64 = 30;

/// Steps either side of now that are accepted, for a clock that is off.
const WINDOW: i64 = 1;

/// Bytes of a seed (RFC 4226 section 4 recommends the hash's length).
const SEED_BYTES: usize = 20;

/// The secrets store could not seal or open a seed.
#[derive(Debug, thiserror::Error)]
#[error("the secrets store is not available: {0}")]
pub struct SeedUnavailable(pub String);

/// Whose seed: what a sealed value is bound to.
#[derive(Debug, Clone, Copy)]
pub struct SeedOf {
    /// The organization.
    pub org_id: Uuid,
    /// The person.
    pub principal_id: Uuid,
    /// The credential.
    pub credential_id: Uuid,
}

/// What a [`SeedSealer`] answers.
pub type SeedFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SeedUnavailable>> + Send + 'a>>;

/// Seals and opens seeds. Not to be called inside an open transaction: the store takes its own connection.
pub trait SeedSealer: Send + Sync + fmt::Debug {
    /// The sealed form of `seed`.
    fn seal<'a>(&'a self, of: SeedOf, seed: &'a [u8]) -> SeedFuture<'a, Vec<u8>>;

    /// The seed in `sealed`.
    fn open<'a>(&'a self, of: SeedOf, sealed: &'a [u8]) -> SeedFuture<'a, Zeroizing<Vec<u8>>>;
}

/// A new random seed.
///
/// # Errors
/// When the system's random source fails.
pub fn new_seed() -> Result<Zeroizing<Vec<u8>>, getrandom::Error> {
    let mut seed = Zeroizing::new(vec![0u8; SEED_BYTES]);
    getrandom::fill(&mut seed)?;
    Ok(seed)
}

/// Whether `typed` has the form of an authenticator code: six digits.
#[must_use]
pub fn is_code(typed: &str) -> bool {
    typed.len() == 6 && typed.bytes().all(|b| b.is_ascii_digit())
}

/// The code of one time step.
fn code_at(seed: &[u8], step: u64) -> u32 {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, seed);
    let tag = hmac::sign(&key, &step.to_be_bytes());
    let tag = tag.as_ref();
    let offset = usize::from(tag.last().copied().unwrap_or(0) & 0x0f);
    let mut word = [0u8; 4];
    if let Some(bytes) = tag.get(offset..offset + 4) {
        word.copy_from_slice(bytes);
    }
    (u32::from_be_bytes(word) & 0x7fff_ffff) % 1_000_000
}

/// The time step around `now` whose code `typed` is.
#[must_use]
pub fn matching_step(seed: &[u8], typed: &str, now: Timestamp) -> Option<i64> {
    if !is_code(typed) {
        return None;
    }
    let typed: u32 = typed.parse().ok()?;
    let current = now.as_second().div_euclid(PERIOD);
    (current - WINDOW..=current + WINDOW)
        .find(|step| u64::try_from(*step).is_ok_and(|step| code_at(seed, step) == typed))
}

/// RFC 4648 base 32 without padding, as authenticator apps take a seed.
#[must_use]
pub fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut held, mut bits) = (0u32, 0u32);
    let mut push = |index: u32| {
        if let Some(c) = ALPHABET.get((index & 31) as usize) {
            out.push(char::from(*c));
        }
    };
    for byte in bytes {
        held = (held << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            push(held >> bits);
        }
    }
    if bits > 0 {
        push(held << (5 - bits));
    }
    out
}

/// The `otpauth://` address of a seed for the account `account`.
#[must_use]
pub fn uri(seed: &[u8], account: &str) -> String {
    let account: String = url::form_urlencoded::byte_serialize(account.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    format!(
        "otpauth://totp/Krishiv:{account}?secret={}&issuer=Krishiv&algorithm=SHA1&digits=6&period={PERIOD}",
        base32(seed)
    )
}

/// An enrolment between its `:begin` and `:finish`.
#[derive(Debug)]
pub struct Pending {
    /// The id the credential will have.
    pub credential_id: Uuid,
    /// The sealed seed.
    pub sealed: Vec<u8>,
}

/// The ceremony state of a [`Pending`] enrolment.
#[must_use]
pub fn state(pending: &Pending) -> serde_json::Value {
    serde_json::json!({
        "totp_seed": STANDARD.encode(&pending.sealed),
        "credential_id": pending.credential_id,
    })
}

/// Whether a ceremony's state is an authenticator enrolment's (its kind is `register`, as a passkey's).
#[must_use]
pub fn is_totp_state(state: &serde_json::Value) -> bool {
    state.get("totp_seed").is_some()
}

/// The person's live enrolment `id`, left in place: a mistyped code does not end it.
///
/// # Errors
/// The database's.
pub async fn pending(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    id: &str,
) -> Result<Option<Pending>, sqlx::Error> {
    let Ok(id) = Uuid::parse_str(id) else {
        return Ok(None);
    };
    let state: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT state FROM passkey_ceremonies WHERE org_id = $1 AND id = $2 AND principal_id = $3 \
         AND kind = 'register' AND expires_at > clock_timestamp()",
    )
    .bind(org_id)
    .bind(id)
    .bind(principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(state.and_then(|state| {
        let sealed = STANDARD.decode(state.get("totp_seed")?.as_str()?).ok()?;
        let credential_id = Uuid::parse_str(state.get("credential_id")?.as_str()?).ok()?;
        Some(Pending {
            credential_id,
            sealed,
        })
    }))
}

/// The person's authenticator, if one is enrolled: its credential id and sealed seed.
///
/// # Errors
/// The database's.
pub async fn stored(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Option<(Uuid, Vec<u8>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, secret FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'totp'",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_optional(&mut *conn)
    .await
}

/// Takes the code of `step` for the credential: `false` when that step or a later one was already used, or the
/// credential is gone.
///
/// # Errors
/// The database's.
pub async fn accept(
    conn: &mut PgConnection,
    org_id: Uuid,
    credential_id: Uuid,
    step: i64,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE credentials SET parameters = jsonb_build_object('last_step', $3::bigint), \
         last_used_at = clock_timestamp() \
         WHERE org_id = $1 AND id = $2 AND kind = 'totp' \
         AND COALESCE((parameters->>'last_step')::bigint, -1) < $3",
    )
    .bind(org_id)
    .bind(credential_id)
    .bind(step)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238 appendix B (SHA-1), the last six digits of each value.
    #[test]
    fn codes_match_the_rfc() {
        let seed = b"12345678901234567890";
        for (second, code) in [
            (59, 287_082),
            (1_111_111_109, 81_804),
            (1_111_111_111, 50_471),
            (1_234_567_890, 5_924),
            (2_000_000_000, 279_037),
            (20_000_000_000, 353_130),
        ] {
            assert_eq!(code_at(seed, second / 30), code, "{second}");
        }
    }

    #[test]
    fn a_step_either_side_is_accepted() {
        let seed = b"12345678901234567890";
        let at = |second| Timestamp::from_second(second).ok();
        for second in [29, 59, 89] {
            assert_eq!(
                at(second).and_then(|now| matching_step(seed, "287082", now)),
                Some(1)
            );
        }
        assert_eq!(
            at(119).and_then(|now| matching_step(seed, "287082", now)),
            None
        );
    }

    #[test]
    fn base32_matches_rfc_4648() {
        for (bytes, text) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(base32(bytes.as_bytes()), text);
        }
    }
}
