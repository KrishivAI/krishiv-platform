// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The OpenAPI schemas of a passkey ceremony's `credential`: WebAuthn's JSON form, as `webauthn-rs-proto` reads it.
//!
//! The routes take the credential as JSON and read it with `webauthn-rs-proto`; a value it cannot read is `400`.
//! These schemas state what it reads, so a value the document calls valid is never refused for its shape: every
//! binary field is unpadded base64url whose last character carries no unused bits (the `base64` crate refuses
//! one that does). Fields the reader would ignore are not admitted.

use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{Object, Schema};

/// Unpadded base64url with no unused bits in its last character.
pub const BASE64URL: &str =
    "^(?:[A-Za-z0-9_-]{4})*(?:[A-Za-z0-9_-][AQgw]|[A-Za-z0-9_-]{2}[AEIMQUYcgkosw048])?$";

/// The sign-in answer: `PublicKeyCredential` (an assertion).
#[must_use]
pub fn assertion() -> RefOr<Schema> {
    credential(
        "The `PublicKeyCredential` of `navigator.credentials.get`, as WebAuthn's JSON form.",
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["authenticatorData", "clientDataJSON", "signature"],
            "properties": {
                "authenticatorData": {"type": "string", "pattern": BASE64URL},
                "clientDataJSON": {"type": "string", "pattern": BASE64URL},
                "signature": {"type": "string", "pattern": BASE64URL},
                "userHandle": {"type": "string", "pattern": BASE64URL},
            },
        }),
    )
}

/// The registration answer: `RegisterPublicKeyCredential` (an attestation).
#[must_use]
pub fn attestation() -> RefOr<Schema> {
    credential(
        "The `PublicKeyCredential` of `navigator.credentials.create`, as WebAuthn's JSON form.",
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["attestationObject", "clientDataJSON"],
            "properties": {
                "attestationObject": {"type": "string", "pattern": BASE64URL},
                "clientDataJSON": {"type": "string", "pattern": BASE64URL},
            },
        }),
    )
}

fn credential(description: &str, response: serde_json::Value) -> RefOr<Schema> {
    let value = serde_json::json!({
        "description": description,
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "rawId", "response", "type"],
        "properties": {
            "id": {"type": "string"},
            "rawId": {"type": "string", "pattern": BASE64URL},
            "response": response,
            "type": {"type": "string"},
        },
    });
    // The value above is a fixed, valid schema; the test below proves it reads.
    serde_json::from_value(value).unwrap_or_else(|_| RefOr::T(Schema::Object(Object::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schemas_read_and_keep_their_patterns() {
        for schema in [assertion(), attestation()] {
            let text = serde_json::to_string(&schema).unwrap_or_default();
            assert!(text.contains("rawId"), "{text}");
            assert!(text.contains("[AQgw]"), "{text}");
        }
    }

    /// Every canonical encoding is read, and an encoding with unused bits set is refused: the pattern's last
    /// character classes are needed.
    #[test]
    fn webauthn_rs_reads_canonical_base64url_only() {
        use base64::Engine as _;
        use webauthn_rs::prelude::{PublicKeyCredential, RegisterPublicKeyCredential};
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let sign_in = |b: &str| {
            serde_json::from_value::<PublicKeyCredential>(serde_json::json!({
                "id": "x", "rawId": b, "type": "public-key",
                "response": {"authenticatorData": b, "clientDataJSON": b, "signature": b, "userHandle": b},
            }))
        };
        let register = |b: &str| {
            serde_json::from_value::<RegisterPublicKeyCredential>(serde_json::json!({
                "id": "x", "rawId": b, "type": "public-key",
                "response": {"attestationObject": b, "clientDataJSON": b},
            }))
        };
        for len in 0..9u8 {
            let bytes: Vec<u8> = (0..len)
                .map(|i| i.wrapping_mul(37).wrapping_add(11))
                .collect();
            let text = engine.encode(&bytes);
            assert!(sign_in(&text).is_ok(), "{text}");
            assert!(register(&text).is_ok(), "{text}");
        }
        // `AB`: the `B` sets bits past the one byte; `ABC`: the `C` sets bits past the two bytes.
        for bad in ["AB", "ABC", "A"] {
            assert!(sign_in(bad).is_err(), "{bad}");
            assert!(register(bad).is_err(), "{bad}");
        }
    }
}
