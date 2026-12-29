// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The form every opaque secret of identity shares (`tenancy.md` section 4 rule 7): `<prefix>_<the organization
//! id's 26 characters>_<52 characters>`. The prefix lets a secret scanner find a leaked one and says what it is;
//! the organization's id says which organization's rows to look in (the text only says where to look, its hash
//! proves it); the 52 characters are 256 random bits in the ids' lower-case Crockford alphabet. Sessions
//! ([`crate::session`]) and tokens ([`crate::token`]) use it.

use krishiv_platform_types::Secret;
pub use krishiv_platform_types::opaque::SECRET_CHARS;
use krishiv_platform_types::opaque::compose;
pub(crate) use krishiv_platform_types::opaque::split;
use uuid::Uuid;

use crate::credential::{CredentialError, random_bytes};

/// A fresh text of `prefix` for the organization.
///
/// # Errors
/// [`CredentialError::Random`] when the operating system has no random bytes.
pub(crate) fn generate(prefix: &str, org_id: Uuid) -> Result<Secret, CredentialError> {
    Ok(compose(prefix, org_id, &random_bytes::<32>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_answers_the_random_part() -> Result<(), CredentialError> {
        let org = Uuid::new_v4();
        let text = generate("kpat", org)?;
        let (named, secret) =
            split("kpat", text.expose()).ok_or(CredentialError::Hash("no split".into()))?;
        assert_eq!(named, org);
        assert!(text.expose().ends_with(secret));
        assert_eq!(split("kses", text.expose()), None);
        Ok(())
    }
}
