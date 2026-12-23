// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The host names `serve` reads from the console's address.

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
