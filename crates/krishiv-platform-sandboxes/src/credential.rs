// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What is derived for one sandbox: the credential of its control channel and the TLS key of its agent.
//!
//! Neither is stored: each is an HMAC-SHA256 of the sandbox's id under a key of the install that has no other use. So a
//! `platformd` that starts again, or another copy of it, opens the channel of a sandbox it did not make. The row keeps
//! the id of the key, and a sandbox stays with its key until it ends.
//!
//! The bootstrap credential is not from here: it is random, so whoever reads one learns nothing about this key.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use krishiv_platform_types::{PlatformId, SandboxId};
use krishiv_sandbox_protocol::Sensitive;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::agent_tls::{AgentKey, AgentKeyError};

// What is said before the id. A change of a derivation takes another tag.
const CREDENTIAL: &[u8] = b"krishiv-sandbox-control-v1";
const AGENT_KEY: &[u8] = b"krishiv-sandbox-agent-tls-v1";

/// The install's key for what each sandbox gets of its own.
pub struct ControlKey(Hmac<Sha256>);

impl ControlKey {
    /// Takes the 32 random bytes of the stored key.
    #[must_use]
    pub fn new(key: &Zeroizing<[u8; 32]>) -> Self {
        // HMAC fills a key up to its block of 64 bytes with zeros. Done here, the length cannot be wrong.
        let mut block = Zeroizing::new([0; 64]);
        block[..32].copy_from_slice(key.as_slice());
        Self(Hmac::new((&*block).into()))
    }

    /// The credential of the sandbox, as 64 hex digits.
    #[must_use]
    pub fn credential(&self, sandbox: SandboxId) -> Sensitive {
        let mut hex = String::with_capacity(64);
        for byte in *self.derive(CREDENTIAL, sandbox) {
            for half in [byte >> 4, byte & 15] {
                hex.extend(char::from_digit(half.into(), 16));
            }
        }
        Sensitive::new(hex)
    }

    /// The TLS key of the sandbox's agent.
    pub fn agent_key(&self, sandbox: SandboxId) -> Result<AgentKey, AgentKeyError> {
        AgentKey::from_seed(&self.derive(AGENT_KEY, sandbox))
    }

    fn derive(&self, tag: &[u8], sandbox: SandboxId) -> Zeroizing<[u8; 32]> {
        let mut mac = self.0.clone();
        mac.update(tag);
        mac.update(sandbox.as_uuid().as_bytes());
        Zeroizing::new(mac.finalize().into_bytes().into())
    }
}

impl fmt::Debug for ControlKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ControlKey(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    /// The value was computed with Python's `hmac`. A change here locks `platformd` out of every running sandbox.
    #[test]
    fn the_credential_is_pinned() {
        let key = ControlKey::new(&Zeroizing::new([7; 32]));
        let id = |n| SandboxId::from_uuid(Uuid::from_u128(n));
        let first = key.credential(id(0x0193_e0f2_7d1a_7c3b_8a44_5566_7788_99aa));
        assert_eq!(
            first.expose(),
            "02ca8dc228d962954c8285c565141c92000416aa5d94392eafe33579b1eada37"
        );
        assert_ne!(first, key.credential(id(1)));
        let other = ControlKey::new(&Zeroizing::new([8; 32]));
        assert_ne!(key.credential(id(1)), other.credential(id(1)));
        assert_eq!(format!("{key:?}"), "ControlKey(<redacted>)");
    }
}
