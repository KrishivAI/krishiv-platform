// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The form every opaque secret of the platform shares: `<prefix>_<the organization id's 26 characters>_<52
//! characters>`. The prefix lets a secret scanner find a leaked one and says what it is; the organization's id says
//! which organization's rows to look in (the text only says where to look, its hash proves it); the 52 characters are
//! 256 random bits in the ids' lower-case Crockford alphabet.
//!
//! The caller draws the random bytes and hashes the text: this crate does neither.

use uuid::Uuid;

use crate::{ID_ALPHABET, ID_BODY_LEN, OrgId, PlatformId, Secret};

/// The random part's length: 256 bits in 5-bit characters.
pub const SECRET_CHARS: usize = 52;

/// The 256 random bits as 52 characters of [`ID_ALPHABET`] (the last character carries one bit and four zeros).
fn encode_secret(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(SECRET_CHARS);
    let mut acc: u16 = 0;
    let mut bits = 0_u32;
    for byte in bytes {
        acc = (acc << 8) | u16::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ID_ALPHABET[usize::from((acc >> bits) & 31)]));
        }
    }
    if bits > 0 {
        out.push(char::from(
            ID_ALPHABET[usize::from((acc << (5 - bits)) & 31)],
        ));
    }
    out
}

/// The text of `prefix` for the organization with these random bytes.
#[must_use]
pub fn compose(prefix: &str, org_id: Uuid, random: &[u8; 32]) -> Secret {
    let org = OrgId::from_uuid(org_id).to_string();
    let body = org.split_once('_').map_or(org.as_str(), |(_, body)| body);
    let secret = encode_secret(random);
    Secret::new(format!("{prefix}_{body}_{secret}"))
}

/// The organization and the random part of `prefix`'s text, read with no database call; `None` for text of
/// another form (another prefix, a malformed organization id, a random part of another length or alphabet).
#[must_use]
pub fn split<'t>(prefix: &str, text: &'t str) -> Option<(Uuid, &'t str)> {
    let rest = text.strip_prefix(prefix)?.strip_prefix('_')?;
    let (org, secret) = rest.split_at_checked(ID_BODY_LEN)?;
    let secret = secret.strip_prefix('_')?;
    let ok = secret.len() == SECRET_CHARS && secret.bytes().all(|b| ID_ALPHABET.contains(&b));
    if !ok {
        return None;
    }
    let org: OrgId = format!("{}_{org}", OrgId::KIND.prefix).parse().ok()?;
    Some((org.as_uuid(), secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_uses_every_bit() {
        assert_eq!(encode_secret(&[0; 32]), "0".repeat(SECRET_CHARS));
        let ones = encode_secret(&[0xff; 32]);
        assert_eq!(ones.len(), SECRET_CHARS);
        // 255 bits of ones fill 51 characters; the last holds one bit and four zeros.
        assert_eq!(&ones[..51], "z".repeat(51));
        assert_eq!(&ones[51..], "g");
    }

    #[test]
    fn split_reads_what_compose_wrote() {
        let org = Uuid::from_u128(0x0191_5f6e_2a3b_7c4d_8e9f_a0b1_c2d3_e4f5);
        let text = compose("kpat", org, &[7; 32]);
        let secret = encode_secret(&[7; 32]);
        assert_eq!(split("kpat", text.expose()), Some((org, secret.as_str())));
        assert_eq!(split("kses", text.expose()), None);
        assert_eq!(split("kpat", &text.expose()[..80]), None);
    }
}
