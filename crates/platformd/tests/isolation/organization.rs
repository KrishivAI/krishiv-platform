// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization, its people, teams, service principals, identity providers and workspaces.

use axum::http::StatusCode;
use krishiv_platform_types::{OidcProviderId, PlatformId};
use serde_json::json;
use uuid::Uuid;

use super::{Class, TestResult, classes, error_shape, public_gets, world};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/org",
        Class::NotServed("organization read, TN1-1 part c"),
    ),
    (
        "/api/v1/org/quotas",
        Class::NotServed("organization quotas, the tenancy module"),
    ),
    (
        "/api/v1/org/workspaces",
        Class::NotServed("workspace list, TN1-1 part a"),
    ),
    (
        "/api/v1/org/workspaces/{ws}",
        Class::NotServed("workspace read, TN1-1 part a"),
    ),
    ("/api/v1/org/people", Class::NotServed("people, ID1-5")),
    (
        "/api/v1/org/people/{person}",
        Class::NotServed("people, ID1-5"),
    ),
    (
        "/api/v1/org/people/{person}/owned",
        Class::NotServed("people, ID1-5"),
    ),
    ("/api/v1/org/teams", Class::NotServed("teams, ID1-5")),
    ("/api/v1/org/teams/{team}", Class::NotServed("teams, ID1-5")),
    (
        "/api/v1/org/teams/{team}/members",
        Class::NotServed("teams, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals",
        Class::NotServed("service principals, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals/{service_principal}",
        Class::NotServed("service principals, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals/{service_principal}/tokens",
        Class::NotServed("service principals, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals/{service_principal}/trust-rules",
        Class::NotServed("service principals, ID1-5"),
    ),
    ("/api/v1/org/overview", Class::Org),
    ("/api/v1/org/oidc-providers", Class::Org),
    ("/api/v1/org/oidc-providers/{provider}", Class::Provider),
    (
        "/api/v1/org/settings/{key}",
        // A key of a closed list, no object id: the path cannot name the other organization. Identity
        // `tests/org_settings.rs` checks that one organization's write leaves the other's value at its default.
        Class::NotInSuite("organization settings: a closed list of keys, no organization's object"),
    ),
    (
        "/api/v1/w/{ws}/settings/{key}",
        Class::NotServed("workspace settings, TN1-1 part c"),
    ),
];

/// An OIDC provider of the other organization, by id: `404` as an absent one to `GET`, `PATCH` and `DELETE`, and
/// unchanged after; each side's list shows only its own, though both name the same issuer (one per issuer is a
/// rule inside an organization).
#[tokio::test]
async fn the_other_organizations_oidc_providers_are_absent() -> TestResult {
    let w = world().await?;
    const LIST: &str = "/api/v1/org/oidc-providers";
    let mut ids = Vec::new();
    for s in [&w.a, &w.b] {
        let body = json!({
            "name": "Okta",
            "issuer": "https://shared.okta.example.com",
            "client_id": "krishiv",
            "client_secret_ref": "env:OIDC",
            "owns_email_domains": false,
        });
        let (status, answer) = w.send(s, "POST", LIST, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        ids.push(answer["id"].as_str().ok_or("an id")?.to_owned());
    }
    let absent = OidcProviderId::from_uuid(Uuid::new_v4()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if classes().find(|(p, _)| *p == entry.path).map(|(_, c)| *c) != Some(Class::Provider) {
            continue;
        }
        tested += 1;
        for (i, (me, _)) in w.pairs().into_iter().enumerate() {
            let (mine, theirs) = (&ids[i], &ids[1 - i]);
            let world_made = OidcProviderId::from_uuid(me.provider).to_string();
            let (status, list) = w.send(me, "GET", LIST, None).await?;
            assert_eq!(status, StatusCode::OK, "{list}");
            let listed: Vec<&str> = list["items"]
                .as_array()
                .ok_or("items")?
                .iter()
                .filter_map(|p| p["id"].as_str())
                .collect();
            assert_eq!(listed, [world_made.as_str(), mine.as_str()], "{list}");
            let uri = |id: &str| entry.path.replace("{provider}", id);
            let (status, own) = w.send(me, "GET", &uri(mine), None).await?;
            assert_eq!(status, StatusCode::OK, "{own}");
            let (status, none) = w.send(me, "GET", &uri(&absent), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{none}");
            for (method, body) in [
                ("GET", None),
                ("PATCH", Some(json!({"enabled": false}))),
                ("DELETE", None),
            ] {
                let (status, answer) = w.send(me, method, &uri(theirs), body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} theirs: {answer}");
                assert_eq!(error_shape(&answer), error_shape(&none), "{method}");
            }
            // `:test` reaches the provider's issuer: never for another organization's provider.
            let (status, answer) = w
                .send(me, "POST", &format!("{}:test", uri(theirs)), None)
                .await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "POST :test theirs: {answer}");
            assert_eq!(error_shape(&answer), error_shape(&none), ":test");
        }
    }
    assert_eq!(tested, 1, "the provider GET served");
    for (s, id) in [(&w.a, &ids[0]), (&w.b, &ids[1])] {
        let (status, answer) = w.send(s, "GET", &format!("{LIST}/{id}"), None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            (&answer["enabled"], &answer["version"]),
            (&json!(true), &json!(1))
        );
    }
    Ok(())
}
