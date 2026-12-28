// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ten recovery codes: each replaces a lost second step once, and they never count as a second step of their
//! own.
//!
//! A code is 80 random bits, shown once as 16 characters of the lower-case base32 alphabet in four groups
//! (`abcd-efgh-ijkm-nop2`). Each is stored as its own `credentials` row of kind `recovery` whose `secret` is
//! [`hash`]: SHA-256 of a domain tag and the code's 16 characters. With 80 bits a code cannot be guessed from its
//! hash, so no salt or slow hash is needed, and the sign-in finds a code by its hash. A used code's row is
//! deleted, so the security page's `remaining` is the count of rows.

use krishiv_platform_store::ways_in;
use krishiv_platform_types::Secret;
use sha2::Digest as _;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{CredentialError, random_bytes};

/// How many codes one enrolment makes.
pub const COUNT: usize = 10;

/// The characters of a code, without the separators.
pub const CODE_CHARS: usize = 16;

/// The lower-case base32 alphabet (RFC 4648's, lower case): no `0`, `1`, `8` or `9` to misread.
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// The domain tag hashed before the code, so a recovery code's hash is never another secret's.
const DOMAIN: &[u8] = b"krishiv.recovery.v1\0";

/// One code as shown: four groups of four, joined by `-`.
fn encode(bytes: &[u8; 10]) -> String {
    let mut bits: u128 = 0;
    for b in bytes {
        bits = (bits << 8) | u128::from(*b);
    }
    let mut out = String::with_capacity(CODE_CHARS + 3);
    for i in 0..CODE_CHARS {
        if i > 0 && i % 4 == 0 {
            out.push('-');
        }
        let shift = 5 * (CODE_CHARS - 1 - i);
        let index = usize::try_from((bits >> shift) & 31).unwrap_or(0);
        out.push(char::from(ALPHABET[index]));
    }
    out
}

/// The code's 16 characters as typed: separators (`-`, spaces) dropped, upper case folded. `None` when what is
/// left is not 16 characters of the alphabet (a six-digit one-time code, for one).
#[must_use]
pub fn normalize(typed: &str) -> Option<String> {
    let code: String = typed
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let ok = code.len() == CODE_CHARS && code.bytes().all(|b| ALPHABET.contains(&b));
    ok.then_some(code)
}

/// The stored value of a code, as typed or as shown; `None` when it is not a code ([`normalize`]).
#[must_use]
pub fn hash(typed: &str) -> Option<[u8; 32]> {
    let code = normalize(typed)?;
    let mut digest = sha2::Sha256::new();
    digest.update(DOMAIN);
    digest.update(code.as_bytes());
    Some(digest.finalize().into())
}

/// [`COUNT`] fresh codes, as shown, each with its stored hash.
///
/// # Errors
/// [`CredentialError::Random`] when the operating system has no random bytes.
pub fn generate() -> Result<Vec<(Secret, [u8; 32])>, CredentialError> {
    let mut codes = Vec::with_capacity(COUNT);
    while codes.len() < COUNT {
        let shown = encode(&random_bytes::<10>()?);
        let stored =
            hash(&shown).ok_or_else(|| CredentialError::Hash(format!("{shown:.4}… is no code")))?;
        // Two equal codes in 80 bits do not happen; if they did, the person would hold nine.
        if codes.iter().any(|(_, h)| *h == stored) {
            continue;
        }
        codes.push((Secret::new(shown), stored));
    }
    Ok(codes)
}

/// Replaces the person's recovery codes with [`COUNT`] new ones, in the caller's transaction (the first second
/// step enrolled, or a new set asked for). Answers the codes, to be shown once.
///
/// # Errors
/// [`CredentialError::Random`]; a database refusal as [`CredentialError::Store`].
pub async fn replace(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Vec<Secret>, CredentialError> {
    let codes = generate()?;
    sqlx::query(
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'recovery'",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    let ids: Vec<Uuid> = codes.iter().map(|_| Uuid::new_v4()).collect();
    let hashes: Vec<Vec<u8>> = codes.iter().map(|(_, h)| h.to_vec()).collect();
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         SELECT $1, id, $2, 'recovery', secret FROM unnest($3::uuid[], $4::bytea[]) AS c (id, secret)",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(&ids)
    .bind(&hashes)
    .execute(&mut *conn)
    .await?;
    Ok(codes.into_iter().map(|(shown, _)| shown).collect())
}

/// Uses one of the person's recovery codes: its row is deleted in the caller's transaction, so it works once.
/// Answers whether it was one of theirs; text that is not a code at all is `false` without a query.
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn redeem(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    typed: &str,
) -> Result<bool, CredentialError> {
    let Some(stored) = hash(typed) else {
        return Ok(false);
    };
    let used = sqlx::query(
        "DELETE FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'recovery' AND secret = $3",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(stored.as_slice())
    .execute(&mut *conn)
    .await?;
    Ok(used.rows_affected() > 0)
}

/// How many of the person's recovery codes are left (the security page's `remaining`).
///
/// # Errors
/// A database refusal as [`CredentialError::Store`].
pub async fn remaining(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<u32, CredentialError> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'recovery'",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// Why [`regenerate`] made no codes. Nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegenerateRefused {
    /// The request presented a token, not a console session (`403 session_required`).
    SessionRequired,
    /// The organization's `sign_in.second_steps` leaves recovery codes out (`403`).
    NotAllowed,
    /// The person has no passkey and no one-time code, so there is no second step for a code to replace (`409
    /// no_second_step`).
    NoSecondStep,
}

/// `POST /api/v1/me/credentials/recovery:regenerate` (ux-1's finding R3): the person's old recovery codes end and
/// [`COUNT`] new ones are made, in the caller's transaction; the codes are answered to be shown once. Only a
/// console session asks ([`RegenerateRefused::SessionRequired`]): a stolen token must not trade itself for codes
/// that outlive it. The person's credential rows are locked first, so a concurrent delete of the last second step
/// and a regeneration are ordered; a person with neither a passkey nor a one-time code is
/// [`RegenerateRefused::NoSecondStep`], since a code replaces a lost second step and is never one (section 6a rule
/// 1a).
///
/// # Errors
/// [`CredentialError::Random`]; a database refusal as [`CredentialError::Store`].
pub async fn regenerate(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    presented: crate::Presented,
) -> Result<Result<Vec<Secret>, RegenerateRefused>, CredentialError> {
    if let crate::Presented::Token(_) = presented {
        return Ok(Err(RegenerateRefused::SessionRequired));
    }
    if !ways_in::allowed(conn, org_id).await?.recovery {
        return Ok(Err(RegenerateRefused::NotAllowed));
    }
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM credentials WHERE org_id = $1 AND principal_id = $2 ORDER BY id FOR UPDATE",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_all(&mut *conn)
    .await?;
    if !kinds.iter().any(|k| k == "passkey" || k == "totp") {
        return Ok(Err(RegenerateRefused::NoSecondStep));
    }
    replace(conn, org_id, principal_id).await.map(Ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn hex(stored: &[u8; 32]) -> String {
        stored.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn ten_codes_of_four_groups_differ_and_hash_to_their_stored_value() -> TestResult {
        let codes = generate()?;
        assert_eq!(codes.len(), COUNT);
        for (shown, stored) in &codes {
            let s = shown.expose();
            assert_eq!(s.len(), CODE_CHARS + 3, "{s}");
            assert_eq!(s.split('-').map(str::len).collect::<Vec<_>>(), [4, 4, 4, 4]);
            assert_eq!(hash(s), Some(*stored));
        }
        let mut hashes: Vec<String> = codes.iter().map(|(_, h)| hex(h)).collect();
        hashes.sort();
        hashes.dedup();
        assert_eq!(hashes.len(), COUNT);
        Ok(())
    }

    #[test]
    fn the_encoding_reads_all_80_bits() {
        assert_eq!(encode(&[0; 10]), "aaaa-aaaa-aaaa-aaaa");
        assert_eq!(encode(&[0xff; 10]), "7777-7777-7777-7777");
        let mut last = [0_u8; 10];
        last[9] = 1;
        assert_eq!(encode(&last), "aaaa-aaaa-aaaa-aaab");
        let mut first = [0_u8; 10];
        first[0] = 0x80;
        assert_eq!(encode(&first), "qaaa-aaaa-aaaa-aaaa");
    }

    #[test]
    fn typing_ignores_case_dashes_and_spaces_and_refuses_what_is_no_code() {
        let h = hash("abcd-efgh-ijkl-mnop");
        assert!(h.is_some());
        assert_eq!(hash("ABCD EFGH ijkl-MNOP"), h);
        assert_eq!(hash("abcdefghijklmnop"), h);
        assert_eq!(hash("123456"), None);
        assert_eq!(hash("abcd-efgh-ijkl-mno"), None);
        assert_eq!(hash("abcd-efgh-ijkl-mno1"), None);
        assert_eq!(hash("abcd-efgh-ijkl-mnopq"), None);
        assert_eq!(hash("abcd-efgh-ijkl-mnoé"), None);
    }

    #[test]
    fn the_hash_is_the_tagged_sha256_of_the_code() {
        let mut digest = sha2::Sha256::new();
        digest.update(b"krishiv.recovery.v1\0abcdefghijklmnop");
        let want: [u8; 32] = digest.finalize().into();
        assert_eq!(hash("abcd-efgh-ijkl-mnop"), Some(want));
        assert_ne!(
            hash("abcd-efgh-ijkl-mnop").map(|h| hex(&h)),
            Some(hex(&sha2::Sha256::digest(b"abcdefghijklmnop").into()))
        );
    }
}
