// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A signing key and its tickets, for the tests.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_kernel_relay::{KeyList, TicketKeys};
use krishiv_platform_types::{FileId, PlatformId as _};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};

/// The notebook every ticket is for.
pub(crate) const FILE: &str = "0190a000-0000-7000-8000-0000000000f1";

/// [`FILE`] as the console writes it in a path.
pub(crate) fn file_id() -> String {
    FileId::from_uuid(FILE.parse().expect("a uuid")).to_string()
}
/// A kernel.
pub(crate) const KERNEL: &str = "0190a000-0000-7000-8000-0000000000e1";
/// The key's id.
pub(crate) const KID: &str = "k1";

/// A key made from one repeated byte.
pub(crate) fn key(byte: u8) -> SigningKey {
    SigningKey::from_slice(&[byte; 32]).expect("a key")
}

/// The key as `platformd` lists it.
pub(crate) fn listed(kid: &str, key: &SigningKey) -> Value {
    let point = key.verifying_key().to_sec1_point(false);
    let part = |from: usize| URL_SAFE_NO_PAD.encode(&point.as_bytes()[from..from + 32]);
    json!({"kty": "EC", "crv": "P-256", "x": part(1), "y": part(33), "kid": kid, "use": "sig", "alg": "ES256"})
}

/// The keys with `key(7)` loaded.
pub(crate) fn keys() -> TicketKeys {
    let keys = TicketKeys::new();
    let list: KeyList =
        serde_json::from_value(json!({"keys": [listed(KID, &key(7))]})).expect("a key list");
    assert!(keys.replace(&list).is_empty());
    keys
}

/// Seconds since 1970.
pub(crate) fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

/// The claims of a read ticket given at `now`.
pub(crate) fn claims(now: SystemTime) -> Value {
    json!({
        "iss": "platform", "aud": "krishiv-notebook-relay",
        "jti": "0190a000-0000-7000-8000-0000000000a1", "sub": "0190a000-0000-7000-8000-0000000000b1",
        "org_id": "0190a000-0000-7000-8000-0000000000c1",
        "workspace_id": "0190a000-0000-7000-8000-0000000000d1",
        "file_id": FILE, "right": "read", "iat": seconds(now), "exp": seconds(now) + 60
    })
}

/// `claims` with the members of `change` put in; a `null` takes one out.
pub(crate) fn changed(mut claims: Value, change: &Value) -> Value {
    let all = claims.as_object_mut().expect("an object");
    for (name, value) in change.as_object().expect("an object") {
        if value.is_null() {
            all.remove(name);
        } else {
            all.insert(name.clone(), value.clone());
        }
    }
    claims
}

/// A token with this header and these claims.
pub(crate) fn signed(header: &Value, claims: &Value, key: &SigningKey) -> String {
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let text = format!("{}.{}", part(header), part(claims));
    let signature: Signature = key.sign(text.as_bytes());
    format!("{text}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

/// A token signed with the loaded key.
pub(crate) fn token(claims: &Value) -> String {
    signed(
        &json!({"alg": "ES256", "typ": "JWT", "kid": KID}),
        claims,
        &key(7),
    )
}
