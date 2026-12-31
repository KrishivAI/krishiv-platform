// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform identity module (O3). Today its route table and the request and answer types (SH1-1: shapes
//! before handlers): sign-in and sign-out ([`auth`]), the caller's own ([`me`]), the organization admin's
//! ([`org`]), a workspace's members, picker, tokens and tickets ([`workspace`]), and the tenancy routes of
//! phase 1 ([`tenancy`], `tenancy.md` section 7). The handlers come with ID1-1 to ID1-5 and TN1-1; each mounts
//! by its entry here.

mod common;
mod notice_routes;

pub mod accept;
pub mod agent;
pub mod agent_limits;
pub mod agent_routes;
pub mod agent_sweep;
pub mod auth;
pub mod authn;
pub mod authority;
pub mod compute_token;
pub mod credential;
pub mod credential_routes;
pub mod device;
pub mod device_routes;
pub mod directory;
pub mod exchange_claims;
pub mod exchange_keys;
pub mod field_schema;
pub mod invitation;
pub mod jose;
pub mod mcp_routes;
pub mod mcp_sign_in;
pub mod mcp_token;
pub mod me;
pub mod method_sign_in;
pub mod oidc_callback;
pub mod oidc_client;
pub mod oidc_provider;
pub mod oidc_provider_routes;
pub mod oidc_sign_in;
pub mod opaque;
pub mod org;
pub mod org_setting_routes;
pub mod overview;
pub mod own;
pub mod passkey_routes;
pub mod password_change;
pub mod people;
pub mod people_routes;
pub mod person;
pub mod picker;
mod principal_state;
pub mod profile;
pub mod provider_sign_in;
pub mod recovery_routes;
pub mod routes;
pub mod sandbox_key;
pub mod secret_ref;
pub mod service_principal;
pub mod service_principal_routes;
pub mod session;
pub mod setup;
pub mod sign_in;
pub mod sign_in_method;
pub mod sign_in_provider;
pub mod signer;
pub mod statement_token;
pub mod team;
pub mod team_routes;
pub mod tenancy;
pub mod throttle;
pub mod time_zone_names;
pub mod token;
pub mod token_exchange;
pub mod totp_routes;
pub mod trust_rule;
pub mod trust_rule_routes;
pub mod verifier;
pub mod webauthn_schema;
pub mod workspace;
pub mod workspace_member;
pub mod workspace_member_routes;

pub use common::{
    ANSWER_NOT_STORED, CreatedToken, NewToken, PUBLIC_SECRET_ANSWERS, Presented, PrincipalKind,
    PrincipalRef, REQUEST_NOT_HASHED, Setting, SettingValue, Token, TokenKind, TokenScope,
};
use krishiv_platform_api::RouteEntry;

/// The module's route entries, which `platformd` adds to the frame's.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(auth::entries());
    entries.extend(me::entries());
    entries.extend(org::entries());
    entries.extend(agent_routes::entries());
    entries.extend(agent_limits::entries());
    entries.extend(workspace::entries());
    entries.extend(tenancy::entries());
    entries
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::{Method, Stage};

    /// Section 6a rule 2's list in one place: the routes a restricted session reaches are `GET /me` and the four
    /// enrolment steps, and no other entry of the module (or of the caller's own routes) says `.enrol()`.
    #[test]
    fn the_enrol_stage_entries_are_rule_twos_five() {
        let mut enrol: Vec<(Method, &str)> = super::entries()
            .into_iter()
            .chain(super::own::entries())
            .filter(|entry| entry.stage == Stage::Enrol)
            .map(|entry| (entry.method, entry.path))
            .collect();
        enrol.sort_unstable_by_key(|&(method, path)| (path, method));
        enrol.dedup();
        assert_eq!(
            enrol,
            [
                (Method::Get, "/api/v1/me"),
                (Method::Post, "/api/v1/me/credentials/passkey:begin"),
                (Method::Post, "/api/v1/me/credentials/passkey:finish"),
                (Method::Post, "/api/v1/me/credentials/totp:begin"),
                (Method::Post, "/api/v1/me/credentials/totp:finish"),
            ]
        );
    }
}
