// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sign-in module's state: the OIDC client, passkeys, tokens and the hooks into the other modules.

use std::sync::Arc;

use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::exchange_keys::OutboundExchangeKeys;
use krishiv_platform_identity::oidc_client::OutboundOidcClient;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;

use super::config::ServeConfig;
use super::{ServeError, log};
use crate::computes_mount::SetupComputes;
use crate::statement_access::DecisionStatements;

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

/// The sign-in routes' state, over the install's compute manager and signer.
pub(super) fn auth_api(
    config: &ServeConfig,
    store: &Store,
    clock: &Arc<dyn Clock>,
    computes: &ComputeApi,
    signer: &TokenSignerSlot,
    oidc: Arc<OutboundOidcClient>,
) -> Result<AuthApi, ServeError> {
    // Setup's redeem also makes the compute `default` (I12).
    let auth = AuthApi::new(
        store.clone(),
        sign_in_host(&config.console_url),
        env!("CARGO_PKG_VERSION"),
    )
    .with_clock(Arc::clone(clock))
    .with_setup_compute(Arc::new(SetupComputes::new(computes.clone())))
    .with_mcp_signer(signer.clone())
    .with_compute_tokens(
        Arc::new(DecisionStatements::new(store.clone(), Arc::clone(clock))),
        signer.clone(),
    )
    .with_statement_tokens(
        Arc::new(DecisionStatements::new(store.clone(), Arc::clone(clock))),
        signer.clone(),
    )
    .with_workspace_admin(Arc::new(
        krishiv_platform_access::workspace_admin::LockedManage,
    ))
    .with_origin(config.console_url.as_str())
    // Each module's owned kinds: `/org/people/{p}/owned` and `:deactivate`'s reassign.
    .with_owned_kinds(
        krishiv_platform_catalog::OWNED_KINDS
            .iter()
            .chain(krishiv_platform_computes::OWNED_KINDS)
            .chain(krishiv_platform_jobs::OWNED_KINDS)
            .copied(),
    );
    // The passkey relying party is the console's host (WebAuthn's RP id, no port) at the console's origin. A console
    // address WebAuthn refuses (an IP address) leaves the passkey routes answering `503`; the rest still serves.
    let auth = match Party::new(&rp_id(&config.console_url), &config.console_url, "Krishiv") {
        Ok(party) => auth.with_passkeys(party),
        Err(e) => {
            log("passkeys", &format!("off: {e}"));
            auth
        }
    };
    // The token exchange (ID2-1) fetches an issuer's keys through the same egress policy, `https` only.
    let exchange_keys = OutboundExchangeKeys::for_install(config.egress.clone(), Arc::clone(clock))
        .map_err(|e| ServeError::Config(format!("the token exchange's key client: {e}")))?;
    Ok(auth
        .with_oidc(oidc)
        .with_exchange_keys(Arc::new(exchange_keys)))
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
