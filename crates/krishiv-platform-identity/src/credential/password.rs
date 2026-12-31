// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Password hashing: argon2id at OWASP's minimum, read 2026-11-30 from the Password Storage Cheat Sheet: "Use
//! Argon2id with a minimum configuration of 19 MiB of memory, an iteration count of 2, and 1 degree of
//! parallelism" (`m=19456, t=2, p=1`). The parameters travel inside each PHC string, so a hash made with older
//! ones still verifies and [`needs_rehash`] tells the sign-in to re-hash it.
//!
//! Every call costs about 19 MiB and tens of milliseconds by design, so request paths never call [`hash`],
//! [`verify`] or [`verify_unknown`] themselves: they await [`hash_in_slot`], [`verify_in_slot`] and
//! [`verify_unknown_in_slot`], which run the call on tokio's blocking pool holding one of the process's
//! [`HASH_SLOTS`]. At most that many hashes run at once, whatever the number of requests in flight; the rest wait
//! for a slot without a worker thread. The slot is held by the blocking task itself, so a caller that goes away
//! does not free it before its hash ends. [`verify_unknown`] spends the same time for a name with no password, so
//! a sign-in answers in the same time for an unknown name and a wrong password.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use tokio::sync::Semaphore;

use super::{CredentialError, random_bytes};

/// Memory cost in KiB (OWASP minimum, 2026-11-30).
pub const M_COST_KIB: u32 = 19_456;
/// Iterations (OWASP minimum, 2026-11-30).
pub const T_COST: u32 = 2;
/// Lanes (OWASP minimum, 2026-11-30).
pub const P_COST: u32 = 1;
/// The longest password hashed, in bytes: a bound on the work one request can ask for.
pub const MAX_PASSWORD_BYTES: usize = 1024;

/// The shortest new password, in characters: NIST SP 800-63B's floor of 8. Inside the 24-hour enrolment window the
/// password alone opens the `enrol` session, so it is the whole credential.
pub const MIN_PASSWORD_CHARS: usize = 8;

/// The argon2 calls one process runs at once: with [`M_COST_KIB`], about 76 MiB of hashing memory.
pub const HASH_SLOTS: usize = 4;

/// The process's hashing slots.
static SLOTS: Semaphore = Semaphore::const_new(HASH_SLOTS);

/// Hashes running now and the most that ever ran at once (the slot test reads them).
static RUNNING: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// Takes every hashing slot until the permit drops: the pool tests hold them so that sign-ins wait.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the pool tests of this crate's modules hold the slots"
    )
)]
pub(crate) async fn take_all_slots()
-> Result<tokio::sync::SemaphorePermit<'static>, Box<dyn std::error::Error>> {
    Ok(SLOTS.acquire_many(u32::try_from(HASH_SLOTS)?).await?)
}

/// Runs `work` on the blocking pool once a slot is free; the slot moves into the blocking task.
async fn in_slot<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CredentialError> {
    let slot = SLOTS
        .acquire()
        .await
        .map_err(|e| CredentialError::Hash(e.to_string()))?;
    tokio::task::spawn_blocking(move || {
        PEAK.fetch_max(RUNNING.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        let out = work();
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        drop(slot);
        out
    })
    .await
    .map_err(|e| CredentialError::Hash(e.to_string()))
}

/// [`hash`] under a hashing slot, on the blocking pool.
///
/// # Errors
/// As [`hash`]; [`CredentialError::Hash`] also when the blocking task fails.
pub async fn hash_in_slot(password: &str) -> Result<String, CredentialError> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(CredentialError::PasswordTooLong);
    }
    let password = password.to_owned();
    in_slot(move || hash(&password)).await?
}

/// [`verify`] under a hashing slot, on the blocking pool.
///
/// # Errors
/// [`CredentialError::Hash`] when the blocking task fails; a mismatch is `Ok(false)`.
pub async fn verify_in_slot(password: &str, phc: &str) -> Result<bool, CredentialError> {
    let (password, phc) = (password.to_owned(), phc.to_owned());
    in_slot(move || verify(&password, &phc)).await
}

/// [`verify_unknown`] under a hashing slot, on the blocking pool.
///
/// # Errors
/// [`CredentialError::Hash`] when the blocking task fails.
pub async fn verify_unknown_in_slot(password: &str) -> Result<bool, CredentialError> {
    let password = password.to_owned();
    in_slot(move || verify_unknown(&password)).await
}

/// The PHC prefix of a hash made with today's parameters.
const CURRENT_PREFIX: &str = "$argon2id$v=19$m=19456,t=2,p=1$";

fn hasher() -> Result<Argon2<'static>, CredentialError> {
    let params = Params::new(M_COST_KIB, T_COST, P_COST, None)
        .map_err(|e| CredentialError::Hash(e.to_string()))?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hashes `password` with a fresh salt; the answer is the PHC string stored in `credentials.secret`.
///
/// # Errors
/// [`CredentialError::PasswordTooLong`] above [`MAX_PASSWORD_BYTES`]; [`CredentialError::Hash`] if argon2
/// refuses; [`CredentialError::Random`] if there is no salt.
pub fn hash(password: &str) -> Result<String, CredentialError> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(CredentialError::PasswordTooLong);
    }
    let salt: [u8; 16] = random_bytes()?;
    let phc = hasher()?
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map_err(|e| CredentialError::Hash(e.to_string()))?;
    Ok(phc.to_string())
}

/// Checks a password a person chooses (setup, password change) before it is hashed: at least
/// [`MIN_PASSWORD_CHARS`] characters, at most [`MAX_PASSWORD_BYTES`] bytes, not only white space. A stored password re-hashed at sign-in
/// is not checked again.
///
/// # Errors
/// [`CredentialError::PasswordTooShort`], [`CredentialError::PasswordTooLong`] or
/// [`CredentialError::PasswordBlank`].
pub fn check_new(password: &str) -> Result<(), CredentialError> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(CredentialError::PasswordTooLong);
    }
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(CredentialError::PasswordTooShort);
    }
    if password.trim().is_empty() {
        return Err(CredentialError::PasswordBlank);
    }
    Ok(())
}

/// Whether `password` matches the stored PHC string. A malformed or foreign string is a mismatch, never an
/// error the caller could answer differently.
#[must_use]
pub fn verify(password: &str, phc: &str) -> bool {
    if password.len() > MAX_PASSWORD_BYTES {
        // Same work as a real check, so the length is not a timing signal.
        verify_unknown(password);
        return false;
    }
    // The verifier takes the parameters from the string itself, so older hashes still verify.
    Argon2::default()
        .verify_password(password.as_bytes(), phc)
        .is_ok()
}

/// A hash of a password nobody knows, made once per process with today's parameters.
static DUMMY: LazyLock<Option<String>> = LazyLock::new(|| {
    let secret: [u8; 32] = random_bytes().ok()?;
    let as_text: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    hash(&as_text).ok()
});

/// Spends the time of [`verify`] for a sign-in whose name has no password, and answers `false`.
pub fn verify_unknown(password: &str) -> bool {
    if let Some(phc) = DUMMY.as_deref() {
        // Cut on a character boundary at or below the bound, so a long password never reaches argon2 whole.
        let mut end = password.len().min(MAX_PASSWORD_BYTES);
        while !password.is_char_boundary(end) {
            end -= 1;
        }
        let truncated = &password[..end];
        let _ = Argon2::default().verify_password(truncated.as_bytes(), phc);
    }
    false
}

/// Whether a stored hash was made with other parameters than today's; the sign-in that verified it then stores
/// a new [`hash`] of the same password in the same transaction.
#[must_use]
pub fn needs_rehash(phc: &str) -> bool {
    !phc.starts_with(CURRENT_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_more_than_the_slots_hash_at_once() -> TestResult {
        let calls: Vec<_> = (0..=2 * HASH_SLOTS)
            .map(|i| tokio::spawn(async move { verify_unknown_in_slot(&format!("pw{i}")).await }))
            .collect();
        for call in calls {
            assert!(!call.await??);
        }
        let peak = PEAK.load(Ordering::SeqCst);
        assert!((1..=HASH_SLOTS).contains(&peak), "peak {peak}");
        assert_eq!(RUNNING.load(Ordering::SeqCst), 0);
        assert_eq!(SLOTS.available_permits(), HASH_SLOTS);
        Ok(())
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn a_hash_verifies_its_password_and_no_other() -> TestResult {
        let phc = hash("correct horse")?;
        assert!(phc.starts_with(CURRENT_PREFIX), "{phc}");
        assert!(verify("correct horse", &phc));
        assert!(!verify("correct horsf", &phc));
        assert!(!needs_rehash(&phc));
        Ok(())
    }

    #[test]
    fn two_hashes_of_one_password_differ_by_salt() -> TestResult {
        assert_ne!(hash("same")?, hash("same")?);
        Ok(())
    }

    #[test]
    fn older_parameters_verify_and_ask_for_a_rehash() -> TestResult {
        let params = Params::new(8_192, 1, 1, None).map_err(|e| e.to_string())?;
        let old = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_with_salt(b"pw", &[7_u8; 16])?
            .to_string();
        assert!(verify("pw", &old));
        assert!(needs_rehash(&old));
        Ok(())
    }

    #[test]
    fn malformed_stored_strings_and_unknown_names_are_mismatches() {
        assert!(!verify("pw", ""));
        assert!(!verify("pw", "$argon2id$garbage"));
        assert!(!verify_unknown("pw"));
    }

    #[test]
    fn the_length_bound_refuses_to_hash_and_never_verifies() -> TestResult {
        let long = "x".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(matches!(hash(&long), Err(CredentialError::PasswordTooLong)));
        let phc = hash(&long[..MAX_PASSWORD_BYTES])?;
        assert!(!verify(&long, &phc));
        assert!(hash(&long[..MAX_PASSWORD_BYTES]).is_ok());
        Ok(())
    }

    #[test]
    fn a_new_password_has_eight_characters_at_least() {
        assert!(matches!(
            check_new(""),
            Err(CredentialError::PasswordTooShort)
        ));
        assert!(matches!(
            check_new("seven77"),
            Err(CredentialError::PasswordTooShort)
        ));
        // Characters, not bytes: seven two-byte characters are still seven.
        assert!(matches!(
            check_new("ééééééé"),
            Err(CredentialError::PasswordTooShort)
        ));
        assert!(check_new("eight888").is_ok());
        assert!(check_new("éééééééé").is_ok());
        // Spaces count, but a password of nothing else is refused, an ideographic or no-break space too.
        assert!(check_new("a b c d ").is_ok());
        for blank in [" ".repeat(8), "\u{3000}\u{a0} \t ".repeat(2)] {
            assert!(matches!(
                check_new(&blank),
                Err(CredentialError::PasswordBlank)
            ));
        }
        let long = "x".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(matches!(
            check_new(&long),
            Err(CredentialError::PasswordTooLong)
        ));
    }

    #[test]
    fn an_unknown_name_with_a_long_multibyte_password_still_spends_the_time() {
        // Byte 1,024 falls inside a three-byte character: the cut moves back to its start.
        let long = format!("xx{}", "€".repeat(MAX_PASSWORD_BYTES));
        assert!(!long.is_char_boundary(MAX_PASSWORD_BYTES));
        assert!(!verify_unknown(&long));
    }
}
