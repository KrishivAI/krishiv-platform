// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the sign-in routes take from the settings: the OIDC client, the routes' host and the passkeys' relying party.

use std::sync::Arc;

use krishiv_platform_identity::oidc_client::OutboundOidcClient;
use krishiv_platform_types::clock::Clock;

use super::ServeError;
use super::config::ServeConfig;

/// The OIDC client the sign-in routes reach a provider with (TA1.10 through TA1.20's outbound client): `https`
/// only, under `config`'s egress policy, client secrets from its secret source.
///
/// # Errors
/// [`ServeError::Config`] when the client's TLS configuration cannot be built, or when the secrets directory
/// ([`krishiv_platform_identity::secret_ref::SECRETS_DIR`]) is set and is not a directory (found at start, not at
/// the first sign-in).
pub fn oidc_client(
    config: &ServeConfig,
    clock: Arc<dyn Clock>,
) -> Result<OutboundOidcClient, ServeError> {
    if let Some(dir) = config.oidc_secrets.files_dir()
        && !dir.is_dir()
    {
        return Err(ServeError::Config(format!(
            "{}: `{}` is not a directory",
            krishiv_platform_identity::secret_ref::SECRETS_DIR,
            dir.display()
        )));
    }
    OutboundOidcClient::for_install(config.egress.clone(), config.oidc_secrets.clone(), clock)
        .map_err(|e| ServeError::Config(format!("the OIDC client: {e}")))
}

/// The sign-in routes' host: the console's origin without its scheme (the console is served by the public
/// listener, so its host and port are the install's).
pub(super) fn sign_in_host(console_url: &str) -> String {
    console_url
        .strip_prefix("https://")
        .or_else(|| console_url.strip_prefix("http://"))
        .unwrap_or(console_url)
        .to_owned()
}

/// The console's host name without its port, in lower case: the passkey relying party's id. `Url::parse` lowers
/// the origin's host, so an id with capitals would never be "under" it and passkeys would go off.
pub(super) fn rp_id(console_url: &str) -> String {
    let host = sign_in_host(console_url);
    let host = host.split('/').next().unwrap_or_default();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.to_ascii_lowercase()
}
