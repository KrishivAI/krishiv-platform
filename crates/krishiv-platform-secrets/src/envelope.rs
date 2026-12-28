// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! AES-256-GCM, the one cipher of every level. Each encryption draws its nonce here from the operating system, so a
//! caller cannot pass one; decryption runs in place in a buffer that is zeroed on drop.

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use krishiv_platform_ext::Key32;
use zeroize::Zeroizing;

use crate::error::SecretError;
use crate::seal::{NONCE_LEN, TAG_LEN, WRAPPED_KEY_LEN};

/// A ciphertext (with its tag at the end) and the nonce it was made with.
pub(crate) struct Encrypted {
    pub(crate) nonce: [u8; NONCE_LEN],
    pub(crate) ct: Vec<u8>,
}

/// A data key under an organization key: the two columns of its row.
pub(crate) struct WrappedDataKey {
    pub(crate) nonce: [u8; NONCE_LEN],
    pub(crate) key: [u8; WRAPPED_KEY_LEN],
}

/// A fresh random key.
pub(crate) fn random_key() -> Result<Key32, SecretError> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| SecretError::Random)?;
    Key32::from_slice(&*bytes).ok_or(SecretError::Random)
}

/// Encrypts `plain` under `key` with a fresh nonce.
pub(crate) fn encrypt(key: &Key32, aad: &[u8], plain: &[u8]) -> Result<Encrypted, SecretError> {
    let mut nonce = [0_u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|_| SecretError::Random)?;
    let ct = encrypt_with(key, &nonce, aad, plain)?;
    Ok(Encrypted { nonce, ct })
}

fn encrypt_with(
    key: &Key32,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plain: &[u8],
) -> Result<Vec<u8>, SecretError> {
    // The room for the tag is there from the start: a buffer that grew would leave a copy of the plain bytes.
    let mut buffer = Zeroizing::new(Vec::with_capacity(plain.len() + TAG_LEN));
    buffer.extend_from_slice(plain);
    Aes256Gcm::new(key.expose().into())
        .encrypt_in_place(&Nonce::from(*nonce), aad, &mut *buffer)
        // The callers checked the length, the only thing the cipher refuses.
        .map_err(|_| SecretError::BadRow("plain text length"))?;
    Ok(std::mem::take(&mut *buffer))
}

/// Decrypts in place; `None` when the tag does not verify.
pub(crate) fn decrypt(
    key: &Key32,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ct: Vec<u8>,
) -> Option<Zeroizing<Vec<u8>>> {
    let mut buffer = Zeroizing::new(ct);
    Aes256Gcm::new(key.expose().into())
        .decrypt_in_place(&Nonce::from(*nonce), aad, &mut *buffer)
        .ok()?;
    Some(buffer)
}

/// Wraps a data key under an organization key.
pub(crate) fn wrap_data_key(
    org_key: &Key32,
    aad: &[u8],
    data_key: &Key32,
) -> Result<WrappedDataKey, SecretError> {
    let Encrypted { nonce, ct } = encrypt(org_key, aad, data_key.expose())?;
    let key = ct
        .try_into()
        .map_err(|_| SecretError::BadRow("a wrapped data key of another length"))?;
    Ok(WrappedDataKey { nonce, key })
}

/// Unwraps a data key; `None` when the tag does not verify.
pub(crate) fn unwrap_data_key(
    org_key: &Key32,
    aad: &[u8],
    wrapped: &WrappedDataKey,
) -> Option<Key32> {
    let bytes = decrypt(org_key, &wrapped.nonce, aad, wrapped.key.to_vec())?;
    Key32::from_slice(&bytes)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
            .collect()
    }

    /// The AES-256 cases of McGrew and Viega's GCM specification (test cases 14 and 16), which NIST's validation
    /// suite was built on.
    #[test]
    fn known_answers() -> Result<(), Box<dyn std::error::Error>> {
        let cases = [
            (
                "0000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000",
                "",
                "00000000000000000000000000000000",
                "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919",
            ),
            (
                "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308",
                "cafebabefacedbaddecaf888",
                "feedfacedeadbeeffeedfacedeadbeefabaddad2",
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525\
                 b16aedf5aa0de657ba637b39",
                "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838\
                 c5f61e6393ba7a0abcc9f66276fc6ece0f4e1768cddf8853bb2d551b",
            ),
        ];
        for (key, nonce, aad, plain, ct) in cases {
            let key = Key32::from_slice(&hex(key)).ok_or("key")?;
            let nonce: [u8; NONCE_LEN] = hex(nonce).try_into().map_err(|_| "nonce")?;
            let got = encrypt_with(&key, &nonce, &hex(aad), &hex(plain))?;
            assert_eq!(got, hex(ct));
            let back = decrypt(&key, &nonce, &hex(aad), got).ok_or("decrypt")?;
            assert_eq!(*back, hex(plain));
        }
        Ok(())
    }

    #[test]
    fn a_changed_byte_nonce_key_or_aad_does_not_open() -> Result<(), SecretError> {
        let key = random_key()?;
        let Encrypted { nonce, ct } = encrypt(&key, b"aad", b"value")?;
        assert!(decrypt(&key, &nonce, b"aad", ct.clone()).is_some());
        assert!(decrypt(&key, &nonce, b"aae", ct.clone()).is_none());
        assert!(decrypt(&random_key()?, &nonce, b"aad", ct.clone()).is_none());
        assert!(decrypt(&key, &[0; NONCE_LEN], b"aad", ct.clone()).is_none());
        for i in 0..ct.len() {
            let mut changed = ct.clone();
            changed[i] ^= 1;
            assert!(decrypt(&key, &nonce, b"aad", changed).is_none(), "byte {i}");
            assert!(
                decrypt(&key, &nonce, b"aad", ct[..i].to_vec()).is_none(),
                "cut at {i}"
            );
        }
        Ok(())
    }

    #[test]
    fn nonces_do_not_repeat() -> Result<(), SecretError> {
        let key = random_key()?;
        let mut seen = HashSet::new();
        for _ in 0..100_000 {
            assert!(seen.insert(encrypt(&key, b"", b"v")?.nonce));
        }
        Ok(())
    }
}
