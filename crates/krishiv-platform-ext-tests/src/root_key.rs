// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The root key suite: a [`RootKey`] implementation is accepted when it passes.
//!
//! [`root_key_suite`] checks the round trip, and that a changed associated data, changed wrapped bytes and another
//! ref are each refused with [`RootKeyError::NotOpened`]. [`expect_root_error`] checks that a root the caller has
//! put into the refused or unavailable state says so, as that case and not as another.

use krishiv_platform_ext::{Key32, RootKey, RootKeyError, RootKeyRef, Wrapped};
use uuid::Uuid;

/// The suite's associated data: the shape of an organization key's, with fixed ids.
const AAD: &[u8] = b"\x00\x00\x00\x11krishiv.orgkey.v1suite";

/// A step of the suite that the implementation failed. Messages hold no key bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SuiteFailure {
    /// A call that must succeed failed.
    #[error("{step}: unexpected error: {error}")]
    Failed {
        /// The step.
        step: &'static str,
        /// What the root said.
        error: RootKeyError,
    },
    /// The round trip returned other key bytes.
    #[error("{step}: unwrap returned another key")]
    WrongKey {
        /// The step.
        step: &'static str,
    },
    /// A call that must be refused opened the key.
    #[error("{step}: opened, must be NotOpened")]
    Opened {
        /// The step.
        step: &'static str,
    },
    /// Two wraps of the same key gave the same bytes: a repeated nonce, or no nonce at all.
    #[error("wrap twice: the same bytes")]
    Repeated,
    /// A call was refused with another case than the one wanted.
    #[error("{step}: got {got:?}, want {want}")]
    WrongError {
        /// The step.
        step: &'static str,
        /// What the root said.
        got: RootKeyError,
        /// The case wanted.
        want: &'static str,
    },
}

/// Which refusal [`expect_root_error`] waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// [`RootKeyError::Refused`].
    Refused,
    /// [`RootKeyError::Unavailable`].
    Unavailable,
}

/// Runs the suite on `root` for `organization`, under `root.current(organization)`.
///
/// `other` is a second ref the same root serves (or knows), whose key is not the current one: a key wrapped under
/// the current ref must not open under it. Pass `None` for a root with one ref only.
///
/// # Errors
/// The first step the implementation failed.
pub async fn root_key_suite<R: RootKey>(
    root: &R,
    organization: Uuid,
    other: Option<&RootKeyRef>,
) -> Result<(), SuiteFailure> {
    let key_ref = root.current(organization);
    let key = Key32::from_bytes(*b"krishiv-platform-ext-tests-key32");
    let wrapped = call("wrap", root.wrap(&key_ref, AAD, &key).await)?;

    let back = call("round trip", root.unwrap(&key_ref, AAD, &wrapped).await)?;
    if back.expose() != key.expose() {
        return Err(SuiteFailure::WrongKey { step: "round trip" });
    }
    let again = call("wrap twice", root.wrap(&key_ref, AAD, &key).await)?;
    if again == wrapped {
        return Err(SuiteFailure::Repeated);
    }

    let mut aad = AAD.to_vec();
    if let Some(last) = aad.last_mut() {
        *last ^= 1;
    }
    not_opened("AAD changed", root.unwrap(&key_ref, &aad, &wrapped).await)?;
    not_opened("AAD empty", root.unwrap(&key_ref, &[], &wrapped).await)?;

    let bytes = wrapped.as_bytes();
    for index in [0, bytes.len() / 2, bytes.len().saturating_sub(1)] {
        let mut changed = bytes.to_vec();
        if let Some(b) = changed.get_mut(index) {
            *b ^= 0x80;
        }
        not_opened(
            "wrapped bytes changed",
            root.unwrap(&key_ref, AAD, &Wrapped::new(changed)).await,
        )?;
    }
    not_opened(
        "wrapped bytes cut",
        root.unwrap(
            &key_ref,
            AAD,
            &Wrapped::new(bytes[..bytes.len() / 2].to_vec()),
        )
        .await,
    )?;
    not_opened(
        "wrapped bytes empty",
        root.unwrap(&key_ref, AAD, &Wrapped::new(Vec::new())).await,
    )?;

    if let Some(other) = other {
        not_opened("another ref", root.unwrap(other, AAD, &wrapped).await)?;
    }
    Ok(())
}

/// Checks that `root`, which the caller has put into the `want` state, says so on `wrap` and `unwrap` for
/// `organization`. `wrapped` is a key the root wrapped under `aad` before the switch.
///
/// # Errors
/// A call that succeeded or answered another case.
pub async fn expect_root_error<R: RootKey>(
    root: &R,
    organization: Uuid,
    aad: &[u8],
    wrapped: &Wrapped,
    want: Want,
) -> Result<(), SuiteFailure> {
    let key_ref = root.current(organization);
    let key = Key32::from_bytes([0x5a; 32]);
    let wrap = root.wrap(&key_ref, aad, &key).await.err();
    check_case("wrap while switched", wrap, want)?;
    let unwrap = root.unwrap(&key_ref, aad, wrapped).await.err();
    check_case("unwrap while switched", unwrap, want)
}

fn call<T>(step: &'static str, result: Result<T, RootKeyError>) -> Result<T, SuiteFailure> {
    result.map_err(|error| SuiteFailure::Failed { step, error })
}

fn not_opened(step: &'static str, result: Result<Key32, RootKeyError>) -> Result<(), SuiteFailure> {
    match result {
        Ok(_) => Err(SuiteFailure::Opened { step }),
        Err(RootKeyError::NotOpened { .. }) => Ok(()),
        Err(got) => Err(SuiteFailure::WrongError {
            step,
            got,
            want: "NotOpened",
        }),
    }
}

fn check_case(
    step: &'static str,
    got: Option<RootKeyError>,
    want: Want,
) -> Result<(), SuiteFailure> {
    let (ok, name) = match (&got, want) {
        (Some(RootKeyError::Refused { .. }), Want::Refused) => (true, "Refused"),
        (Some(RootKeyError::Unavailable { .. }), Want::Unavailable) => (true, "Unavailable"),
        (_, Want::Refused) => (false, "Refused"),
        (_, Want::Unavailable) => (false, "Unavailable"),
    };
    match (ok, got) {
        (true, _) => Ok(()),
        (false, None) => Err(SuiteFailure::Opened { step }),
        (false, Some(got)) => Err(SuiteFailure::WrongError {
            step,
            got,
            want: name,
        }),
    }
}
