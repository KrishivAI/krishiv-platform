// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The member's engine settings on `kubernetes`: what `platformd` writes into the `engine.conf` key of the
//! member's settings ConfigMap, and the rules the operator checks it against.
//!
//! **Client certificates are `optional` here, `required` on `docker` and `local`.** The kubelet's readiness probe
//! presents no certificate, and the engine serves one TLS configuration on both listeners. Under `optional` the
//! handshake takes a client without a certificate (one that does not verify still fails it), `/healthz` and
//! `/readyz` are unguarded, and every guarded request without a credential is refused. That holds only while no
//! bearer method is configured: a token or OIDC setting would let a caller in without a certificate. So a member's
//! authentication settings are an allowlist, [`is_allowed_auth_key`]: under `krishiv.auth.`
//! only the families a member needs, and no `spark.connect.authenticate*`. A denylist of today's bearer families
//! would fail open on an engine that adds a fourth method; an unknown family is refused instead.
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

/// The `data` key of the member's settings ConfigMap that holds its resource groups document, when it has one.
pub const GROUPS_KEY: &str = "resource-groups.json";

/// The engine setting that names the file of the [`GROUPS_KEY`] document, in the member's settings directory.
pub const GROUPS_FILE_SETTING: &str = "krishiv.workload.resourceGroups.file";

/// The `krishiv.auth.` keys and families a member may set: the certificate settings, the principals, roles and
/// impersonation rules `platformd` writes (`Authority::member_trust`), and the failure throttle.
pub const ALLOWED_AUTH: [&str; 7] = [
    "clientCa",
    "clientCertificates",
    "mtls.",
    "principals.",
    "roles.",
    "impersonation.",
    "failureThrottle.",
];

/// Whether a member may set `key` under [`CLIENT_CERTIFICATES`]: every key outside `krishiv.auth.` and
/// `spark.connect.authenticate`, and under `krishiv.auth.` only [`ALLOWED_AUTH`] (an entry ending in `.` is a
/// family, any other one exact). Tokens, OIDC, the Spark token and any method a later engine adds are refused,
/// since each would admit a caller without a certificate.
#[must_use]
pub fn is_allowed_auth_key(key: &str) -> bool {
    if key.starts_with("spark.connect.authenticate") {
        return false;
    }
    let Some(rest) = key.strip_prefix("krishiv.auth.") else {
        return true;
    };
    ALLOWED_AUTH.iter().any(|a| {
        if a.ends_with('.') {
            rest.len() > a.len() && rest.starts_with(a)
        } else {
            rest == *a
        }
    })
}

/// The `engine.conf` text for a member from the settings `platformd` gives every member
/// (`Authority::member_trust` and the member's own): [`CLIENT_CERTIFICATES_KEY`] set to [`CLIENT_CERTIFICATES`],
/// one `KEY=VALUE` per line in the given order.
#[must_use]
pub fn engine_conf(settings: &[(String, String)]) -> String {
    let missing = !settings.iter().any(|(k, _)| k == CLIENT_CERTIFICATES_KEY);
    let added = missing.then(|| format!("{CLIENT_CERTIFICATES_KEY}={CLIENT_CERTIFICATES}\n"));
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
        .chain(added)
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
    fn engine_conf_adds_the_client_certificates_key_when_it_is_not_given() {
        let text = engine_conf(&[("krishiv.a".to_owned(), "b".to_owned())]);
        assert_eq!(
            text,
            "krishiv.a=b\nkrishiv.auth.clientCertificates=optional\n"
        );
    }

    #[test]
    fn auth_keys_are_an_allowlist() {
        for k in [
            "krishiv.auth.tokens.x.hash",
            "krishiv.auth.oidc.issuer",
            "spark.connect.authenticate.token",
            "spark.connect.authenticate",
            "krishiv.auth.token",
            "krishiv.auth.sparkTokenPrincipal",
            // A method a later engine might add, and near misses of the allowed names.
            "krishiv.auth.saml.idp",
            "krishiv.auth.clientCaX",
            "krishiv.auth.mtls",
            "krishiv.auth.roles.",
            "krishiv.auth.",
        ] {
            assert!(!is_allowed_auth_key(k), "{k}");
        }
        for k in [
            "krishiv.auth.clientCa",
            "krishiv.auth.clientCertificates",
            "krishiv.auth.mtls.principalFrom",
            "krishiv.auth.principals.x.privileges",
            "krishiv.auth.roles.operator",
            "krishiv.auth.impersonation.roles.operator",
            "krishiv.auth.failureThrottle.maxFailures",
            "krishiv.server.tls.certFile",
            "spark.sql.ansi.enabled",
        ] {
            assert!(is_allowed_auth_key(k), "{k}");
        }
    }
}
