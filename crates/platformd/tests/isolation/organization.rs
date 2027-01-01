// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization, its people, teams, service principals, identity providers and workspaces.

use axum::http::StatusCode;
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_types::{
    OidcProviderId, PersonId, PlatformId, ServicePrincipalId, TeamId, TokenId, TrustRuleId,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Class, Side, TestResult, World, classes, error_shape, exec, leaks, public_gets, served, world,
};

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
    ("/api/v1/org/people", Class::Org),
    ("/api/v1/org/people/{person}", Class::Principal),
    ("/api/v1/org/people/{person}/owned", Class::Principal),
    ("/api/v1/org/teams", Class::Org),
    ("/api/v1/org/teams/{team}", Class::Principal),
    ("/api/v1/org/teams/{team}/members", Class::Principal),
    ("/api/v1/org/service-principals", Class::Org),
    (
        "/api/v1/org/service-principals/{service_principal}",
        Class::Principal,
    ),
    (
        "/api/v1/org/service-principals/{service_principal}/tokens",
        Class::Principal,
    ),
    (
        "/api/v1/org/service-principals/{service_principal}/trust-rules",
        Class::Principal,
    ),
    ("/api/v1/org/overview", Class::Org),
    ("/api/v1/org/oidc-providers", Class::Org),
    ("/api/v1/org/oidc-providers/{provider}", Class::Provider),
    (
        "/api/v1/org/mail",
        // One row per organization: the path cannot name the other one. Identity `tests/org_mail.rs` checks that one
        // organization's server is absent to the other.
        Class::NotInSuite("the organization's mail server: no object id, and none is set here"),
    ),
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
    (
        "/api/v1/w/{ws}/quotas",
        Class::NotServed("workspace quotas, the tenancy module"),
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

/// A person, a team and a service principal of one organization, with a token and a trust rule of the last, as the
/// paths name them.
struct Ids {
    person: String,
    team: String,
    sp: String,
    token: String,
    rule: String,
}

impl Ids {
    /// Ids nothing has.
    fn absent() -> Self {
        Self {
            person: PersonId::from_uuid(Uuid::new_v4()).to_string(),
            team: TeamId::from_uuid(Uuid::new_v4()).to_string(),
            sp: ServicePrincipalId::from_uuid(Uuid::new_v4()).to_string(),
            token: TokenId::from_uuid(Uuid::new_v4()).to_string(),
            rule: TrustRuleId::from_uuid(Uuid::new_v4()).to_string(),
        }
    }

    /// The side's own. The token and the trust rule are planted, because making one through the API takes a session
    /// and this suite signs in with tokens.
    async fn of(w: &World, side: &Side) -> Result<Self, Box<dyn std::error::Error>> {
        let sp = ServicePrincipalId::from_uuid(side.sp).to_string();
        let mut tx = w.db.store.organization(side.org).await?;
        let made = token::create(
            &mut tx,
            side.org,
            &NewRow {
                kind: TokenKind::Service,
                principal_id: side.sp,
                name: "loader",
                scope: TokenScope::Read,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        let rule = Uuid::new_v4();
        exec(
            &w.db,
            side.org,
            None,
            "INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, created_by) \
             VALUES ($1, $2, $3, 'github', 'https://token.actions.githubusercontent.com', \
                     '{\"repository_id\": \"1\"}', $4)",
            &[side.org, rule, side.sp, side.admin],
        )
        .await?;
        Ok(Self {
            person: PersonId::from_uuid(side.admin).to_string(),
            team: TeamId::from_uuid(side.team).to_string(),
            sp,
            token: made.id.to_string(),
            rule: TrustRuleId::from_uuid(rule).to_string(),
        })
    }

    /// `path` with these ids.
    fn fill(&self, path: &str) -> String {
        path.replace("{person}", &self.person)
            .replace("{team}", &self.team)
            .replace("{service_principal}", &self.sp)
    }

    /// Every change of a principal a token may ask for; `member` is a principal of the caller's own. Adding a person,
    /// `:reinvite`, `:reset-credentials` and making a trust rule take a session, which is refused before the id is
    /// looked at. Making a service principal's token takes one too, but the service principal is looked up first.
    fn changes(&self, member: &str) -> Vec<(&'static str, String, Option<Value>)> {
        let person = format!("/api/v1/org/people/{}", self.person);
        let team = format!("/api/v1/org/teams/{}", self.team);
        let sp = format!("/api/v1/org/service-principals/{}", self.sp);
        vec![
            ("PATCH", person.clone(), Some(json!({"name": "Taken"}))),
            ("POST", format!("{person}:deactivate"), None),
            ("POST", format!("{person}:reactivate"), None),
            ("POST", format!("{person}/sessions:revoke-all"), None),
            ("PATCH", team.clone(), Some(json!({"name": "Taken"}))),
            (
                "POST",
                format!("{team}/members"),
                Some(json!({"principal": member})),
            ),
            ("DELETE", format!("{team}/members/{}", self.person), None),
            ("DELETE", team, None),
            ("PATCH", sp.clone(), Some(json!({"name": "Taken"}))),
            ("POST", format!("{sp}:deactivate"), None),
            ("POST", format!("{sp}:reactivate"), None),
            (
                "POST",
                format!("{sp}/tokens"),
                Some(json!({"name": "taken"})),
            ),
            ("DELETE", format!("{sp}/tokens/{}", self.token), None),
            ("DELETE", format!("{sp}/trust-rules/{}", self.rule), None),
            ("DELETE", sp, None),
        ]
    }
}

/// The side's own answers to the `GET`s of [`Class::Principal`], each `200` with nothing of the other side.
async fn own_principals(
    w: &World,
    me: &Side,
    other: &Side,
    mine: &Ids,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut answers = Vec::new();
    for entry in public_gets() {
        if classes().any(|(p, c)| *p == entry.path && *c == Class::Principal) {
            let uri = mine.fill(entry.path);
            let (status, own) = w.send(me, "GET", &uri, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {uri} own: {own}");
            assert!(leaks(&own, other).is_empty(), "GET {uri} own: {own}");
            answers.push(own);
        }
    }
    assert_eq!(answers.len(), 7, "the principal GETs served");
    Ok(answers)
}

/// Whether a served route answers `method` on `path`. A path no route has answers the same `404` as an absent id, so
/// a mistyped one would pass for a tenant check.
fn is_served(method: &str, path: &str) -> bool {
    served().iter().any(|e| {
        e.method.as_str() == method
            && e.path.split('/').count() == path.split('/').count()
            && e.path
                .split('/')
                .zip(path.split('/'))
                .all(|(template, part)| {
                    let Some((before, rest)) = template.split_once('{') else {
                        return template == part;
                    };
                    let after = rest.split_once('}').map_or("", |(_, after)| after);
                    part.strip_prefix(before)
                        .and_then(|part| part.strip_suffix(after))
                        .is_some_and(|id| !id.is_empty() && !id.contains(':'))
                })
    })
}

/// A person, a team and a service principal of the other organization, by id: `404` as an absent one to every read and
/// change, also as a part of the caller's own team or service principal, and unchanged after.
#[tokio::test]
async fn the_other_organizations_principals_are_absent() -> TestResult {
    let w = world().await?;
    let absent = Ids::absent();
    let ids = [Ids::of(&w, &w.a).await?, Ids::of(&w, &w.b).await?];
    for (i, (me, other)) in w.pairs().into_iter().enumerate() {
        let (mine, theirs) = (&ids[i], &ids[1 - i]);
        own_principals(&w, me, other, mine).await?;
        let before = own_principals(&w, other, me, theirs).await?;
        let calls = |of: &Ids| {
            let mut calls: Vec<_> = public_gets()
                .iter()
                .filter(|e| classes().any(|(p, c)| *p == e.path && *c == Class::Principal))
                .map(|e| ("GET", of.fill(e.path), None))
                .collect();
            calls.extend(of.changes(&mine.sp));
            // Under the caller's own team and service principal.
            let sp = format!("/api/v1/org/service-principals/{}", mine.sp);
            calls.extend([
                (
                    "DELETE",
                    format!("/api/v1/org/teams/{}/members/{}", mine.team, of.person),
                    None,
                ),
                ("DELETE", format!("{sp}/tokens/{}", of.token), None),
                ("DELETE", format!("{sp}/trust-rules/{}", of.rule), None),
            ]);
            calls
        };
        // Both lists come from the one closure, so the calls pair up by position.
        for ((method, uri, body), (_, none_uri, none_body)) in
            calls(theirs).into_iter().zip(calls(&absent))
        {
            assert!(is_served(method, &uri), "no route: {method} {uri}");
            let (status, answer) = w.send(me, method, &uri, body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
            let (status, none) = w.send(me, method, &none_uri, none_body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {none_uri}: {none}");
            assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
        }
        // Into the caller's own team: refused as an id nothing has.
        let members = format!("/api/v1/org/teams/{}/members", mine.team);
        for (theirs, none) in [(&theirs.person, &absent.person), (&theirs.sp, &absent.sp)] {
            let add = |id: &str| Some(json!({"principal": id}));
            let (status, answer) = w.send(me, "POST", &members, add(theirs)).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
            let (status, none) = w.send(me, "POST", &members, add(none)).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{none}");
            assert_eq!(error_shape(&answer), error_shape(&none));
        }
        let after = own_principals(&w, other, me, theirs).await?;
        assert_eq!(before, after, "the other side's principals are unchanged");
    }
    Ok(())
}
