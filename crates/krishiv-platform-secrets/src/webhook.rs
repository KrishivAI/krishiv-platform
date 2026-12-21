// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A webhook's signing secret : made by the server, shown once, sealed
//! in the endpoint's own row with [`crate::seal::Purpose::WebhookSigning`].

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use zeroize::Zeroizing;

use crate::error::SecretError;
use crate::value::SecretValue;

/// The shown secret's prefix.
pub const SIGNING_SECRET_PREFIX: &str = "whsec_";

/// The shown secret's length: the prefix and 43 characters of unpadded base64url (32 random bytes).
pub const SIGNING_SECRET_LEN: usize = SIGNING_SECRET_PREFIX.len() + 43;

/// A new signing secret: 32 bytes from the operating system's random source, as `whsec_` and their unpadded
/// base64url. The HMAC key is this string's UTF-8 bytes, prefix included, so a receiver uses what it was shown as
/// it is. The only maker of a webhook secret; what is sealed is this string.
///
/// # Errors
/// [`SecretError::Random`] when the random source fails.
pub fn generate_signing_secret() -> Result<SecretValue, SecretError> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| SecretError::Random)?;
    let mut shown = Zeroizing::new(Vec::with_capacity(SIGNING_SECRET_LEN));
    shown.extend_from_slice(SIGNING_SECRET_PREFIX.as_bytes());
    let mut encoded = Zeroizing::new(String::with_capacity(43));
    URL_SAFE_NO_PAD.encode_string(bytes.as_slice(), &mut encoded);
    shown.extend_from_slice(encoded.as_bytes());
    Ok(SecretValue::from_zeroizing(shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_the_prefix_and_43_base64url_characters_and_never_repeats()
    -> Result<(), SecretError> {
        let a = generate_signing_secret()?;
        let b = generate_signing_secret()?;
        for s in [&a, &b] {
            let text = s.expose();
            assert_eq!(text.len(), SIGNING_SECRET_LEN);
            assert!(text.starts_with(SIGNING_SECRET_PREFIX.as_bytes()));
            let body = &text[SIGNING_SECRET_PREFIX.len()..];
            assert!(
                body.iter()
                    .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
            );
            assert_eq!(URL_SAFE_NO_PAD.decode(body).map(|d| d.len()).ok(), Some(32));
        }
        assert_ne!(a.expose(), b.expose());
        assert_eq!(
            format!("{a:?}"),
            format!("SecretValue({SIGNING_SECRET_LEN} bytes)")
        );
        Ok(())
    }
}
