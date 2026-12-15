// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The member's engine settings on `kubernetes`: what `platformd` writes into the `engine.conf` key of the
//! member's settings ConfigMap, and the rules the operator checks it against (KB-E3, platform-2 12-14).
//!
//! **Client certificates are `optional` here, `required` on `docker` and `local`.** The kubelet's readiness probe
//! presents no certificate, and the engine serves one TLS configuration on both listeners. Under `optional` the
//! handshake takes a client without a certificate (one that does not verify still fails it), `/healthz` and
//! `/readyz` are unguarded, and every guarded request without a credential is refused. That holds only while no
//! bearer method is configured: a token or OIDC setting would let a caller in without a certificate. So a member's
//! settings may hold no [`is_bearer_key`] key, and the operator refuses one that does.
//!
//! What gets weaker than `required`: a client without a certificate reaches the HTTP and gRPC layers of both ports
//! before it is refused. The member's NetworkPolicy (ingress from `platformd` only) narrows who can try, where the
//! network plugin enforces it.

/// `krishiv.auth.clientCertificates` on a `kubernetes` member.
pub const CLIENT_CERTIFICATES: &str = "optional";

/// The setting [`CLIENT_CERTIFICATES`] is the value of.
pub const CLIENT_CERTIFICATES_KEY: &str = "krishiv.auth.clientCertificates";

/// The `data` key of the member's settings ConfigMap: the settings, one `KEY=VALUE` per line.
pub const ENGINE_CONF_KEY: &str = "engine.conf";

/// Whether `key` configures a bearer credential method, which would admit a caller without a certificate under
/// [`CLIENT_CERTIFICATES`].
#[must_use]
pub fn is_bearer_key(key: &str) -> bool {
    // Whole families, so a new key of one is refused too: tokens (`krishiv.auth.token`, `.tokens.*`), OIDC, the
    // Spark token's principal and Spark Connect's own token.
    [
        "krishiv.auth.token",
        "krishiv.auth.oidc",
        "krishiv.auth.sparkToken",
        "spark.connect.authenticate",
    ]
    .iter()
    .any(|p| key.starts_with(p))
}

/// The `engine.conf` text for a member from the settings `platformd` gives every member
/// (`Authority::member_trust` and the member's own): [`CLIENT_CERTIFICATES_KEY`] set to [`CLIENT_CERTIFICATES`],
/// one `KEY=VALUE` per line in the given order.
#[must_use]
pub fn engine_conf(settings: &[(String, String)]) -> String {
    settings
        .iter()
        .map(|(k, v)| {
            let v = if k == CLIENT_CERTIFICATES_KEY {
                CLIENT_CERTIFICATES
            } else {
                v.as_str()
            };
            format!("{k}={v}\n")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_conf_makes_client_certificates_optional_and_keeps_the_rest() {
        let text = engine_conf(&[
            (CLIENT_CERTIFICATES_KEY.to_owned(), "required".to_owned()),
            ("krishiv.a".to_owned(), "b=c".to_owned()),
        ]);
        assert_eq!(
            text,
            "krishiv.auth.clientCertificates=optional\nkrishiv.a=b=c\n"
        );
    }

    #[test]
    fn bearer_keys() {
        for k in [
            "krishiv.auth.tokens.x.hash",
            "krishiv.auth.oidc.issuer",
            "spark.connect.authenticate.token",
            "krishiv.auth.token",
            "krishiv.auth.sparkTokenPrincipal",
        ] {
            assert!(is_bearer_key(k), "{k}");
        }
        for k in [
            "krishiv.auth.clientCa",
            "krishiv.auth.principals.x.privileges",
            "krishiv.auth.roles.operator",
        ] {
            assert!(!is_bearer_key(k), "{k}");
        }
    }
}
