// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's own account: password, passkeys, sessions, tokens and consents.

use axum::http::StatusCode;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_types::{McpClientId, OidcProviderId, PlatformId, WorkspaceId};
use serde_json::json;
use uuid::Uuid;

use super::{
    CLIENT_REDIRECT, Class, TestResult, classes, error_shape, exec, leaks, public_gets, world,
};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/auth/setup/{code}", Class::PreAuth),
    ("/api/v1/auth/oidc/{provider}/callback", Class::PreAuth),
    ("/api/v1/auth/providers/{provider}/callback", Class::PreAuth),
    ("/api/v1/auth/methods", Class::PreAuth),
    ("/api/v1/auth/authorize", Class::PreAuth),
    (
        "/api/v1/auth/invitations/{code}",
        // The code's text names its organization and only that organization's rows are read, as the setup
        // code's; a code with another organization's id is `404` (identity `tests/people_routes.rs`).
        Class::PreAuth,
    ),
    // The install's verification keys: the same public set for every organization.
    ("/api/v1/auth/keys", Class::PreAuth),
    // Figures of the caller and of their organization; the answer names no id.
    ("/api/v1/limits", Class::Me),
    ("/api/v1/me", Class::Me),
    ("/api/v1/me/tokens", Class::Me),
    ("/api/v1/me/sessions", Class::Me),
    ("/api/v1/me/credentials", Class::Me),
    ("/api/v1/me/notices", Class::Me),
    ("/api/v1/me/device-requests/{user_code}", Class::Device),
    ("/api/v1/me/client-consent", Class::Consent),
];

/// A device request's page lookup finds the caller's organization's request by its user code; the other
/// organization's user code answers as a code that names no request does.
#[tokio::test]
async fn the_other_organizations_device_request_is_absent() -> TestResult {
    let w = world().await?;
    let tested = public_gets()
        .iter()
        .filter(|e| classes().any(|(p, c)| *p == e.path && *c == Class::Device))
        .count();
    assert_eq!(tested, 1, "the device request GETs served");
    let path = |code: &str| format!("/api/v1/me/device-requests/{code}");
    for (me, other) in w.pairs() {
        let (status, answer) = w.send(me, "GET", &path(&me.user_code), None).await?;
        assert_eq!(status, StatusCode::OK, "own request: {answer}");
        assert!(leaks(&answer, other).is_empty(), "own request: {answer}");
        let (status, theirs) = w.send(me, "GET", &path(&other.user_code), None).await?;
        let (absent_status, absent) = w.send(me, "GET", &path("BCDF-GHJK"), None).await?;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the other's request: {theirs}"
        );
        assert_eq!(
            (status, error_shape(&theirs)),
            (absent_status, error_shape(&absent))
        );
    }
    Ok(())
}

/// The consent page's read shows the caller's own client and workspace; with the other organization's client it answers
/// as with a client that is not registered, and with the other's workspace as with one that does not exist.
#[tokio::test]
async fn the_other_organizations_client_and_workspace_are_absent_to_a_consent() -> TestResult {
    let w = world().await?;
    let tested = public_gets()
        .iter()
        .filter(|e| classes().any(|(p, c)| *p == e.path && *c == Class::Consent))
        .count();
    assert_eq!(tested, 1, "the consent GETs served");
    let path = |client: Uuid, ws: Uuid| {
        format!(
            "/api/v1/me/client-consent?response_type=code&client_id={}&redirect_uri={CLIENT_REDIRECT}\
             &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256\
             &resource=https://krishiv.example.com/w/{}/mcp",
            McpClientId::from_uuid(client),
            WorkspaceId::from_uuid(ws),
        )
    };
    for (me, other) in w.pairs() {
        let (status, answer) = w.send(me, "GET", &path(me.client, me.ws), None).await?;
        assert_eq!(status, StatusCode::OK, "own request: {answer}");
        assert!(leaks(&answer, other).is_empty(), "own request: {answer}");
        for (theirs, none, refused) in [
            (
                path(other.client, me.ws),
                path(Uuid::new_v4(), me.ws),
                StatusCode::BAD_REQUEST,
            ),
            (
                path(me.client, other.ws),
                path(me.client, Uuid::new_v4()),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (status, theirs) = w.send(me, "GET", &theirs, None).await?;
            let (absent_status, absent) = w.send(me, "GET", &none, None).await?;
            assert_eq!(status, refused, "the other's: {theirs}");
            assert_eq!(
                (status, error_shape(&theirs)),
                (absent_status, error_shape(&absent))
            );
        }
    }
    Ok(())
}

/// `GET /api/v1/auth/methods` shows the install's organization's providers only (`tenancy.md` section 4 rule 7):
/// with A the install's organization and an enabled provider on each side, the answer holds A's provider and not
/// B's id or name, and no other id of B (no organization was the install's, so the route answered its default set
/// and the test could not fail; A's own ids are not a leak in A's answer). A's list also holds the world's own
/// `Entra` provider (by name, so first).
#[tokio::test]
async fn the_sign_in_methods_show_the_install_organizations_providers_only() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.cross_organization().await?;
    init_identity(&mut tx, w.a.org, Some("eu-1"), None).await?;
    tx.commit().await?;
    let (a_provider, b_provider) = (Uuid::new_v4(), Uuid::new_v4());
    for (side, provider, sql) in [
        (
            &w.a,
            a_provider,
            "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
             VALUES ($1, $2, 'Okta of A', 'https://a.example.com', 'krishiv', 'env:OIDC')",
        ),
        (
            &w.b,
            b_provider,
            "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
             VALUES ($1, $2, 'Okta of B', 'https://b.example.com', 'krishiv', 'env:OIDC')",
        ),
    ] {
        exec(&w.db, side.org, None, sql, &[side.org, provider]).await?;
    }
    let (status, answer) = w.send(&w.a, "GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["oidc"],
        json!([
            {"id": OidcProviderId::from_uuid(w.a.provider).to_string(), "name": "Entra"},
            {"id": OidcProviderId::from_uuid(a_provider).to_string(), "name": "Okta of A"},
        ]),
        "{answer}"
    );
    let text = answer.to_string();
    assert!(!text.contains("Okta of B"), "{answer}");
    assert!(
        !text.contains(&OidcProviderId::from_uuid(b_provider).to_string())
            && !text.contains(&b_provider.to_string()),
        "{answer}"
    );
    assert!(leaks(&answer, &w.b).is_empty(), "{answer}");
    Ok(())
}
