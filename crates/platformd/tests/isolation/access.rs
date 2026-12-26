// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants, roles, governed tags and the members of a workspace.

use axum::http::StatusCode;
use krishiv_platform_types::{PlatformId, TagId, TagPolicyId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Class, TestResult, error_shape, leaks, world};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/w/{ws}/me/capabilities", Class::Workspace),
    ("/api/v1/org/role-bindings", Class::Org),
    ("/api/v1/org/grants", Class::Org),
    ("/api/v1/w/{ws}/members", Class::Workspace),
    ("/api/v1/w/{ws}/principals", Class::Workspace),
    ("/api/v1/w/{ws}/role-bindings", Class::Workspace),
    ("/api/v1/w/{ws}/grants", Class::Workspace),
    ("/api/v1/w/{ws}/shared", Class::Workspace),
    ("/api/v1/w/{ws}/access-requests", Class::Workspace),
    ("/api/v1/w/{ws}/certifications", Class::Workspace),
    ("/api/v1/w/{ws}/tags", Class::Workspace),
    ("/api/v1/w/{ws}/tags/{tag}", Class::Tag),
    ("/api/v1/w/{ws}/tags/{tag}/assignments", Class::Tag),
    ("/api/v1/w/{ws}/tags/{tag}/policies", Class::Tag),
];

/// A governed tag of the other organization, by id: `404` as an absent one, to a read, a change, its assignments'
/// list, an assignment, an unassignment, its policies' list, a policy's create and delete, and a delete, in the
/// caller's own workspace and in the other side's; an assignment names the caller's own table, so the tag alone
/// makes the `404`. The caller's list holds its own tag and not the other side's, and the other side's tag
/// stays.
#[tokio::test]
async fn the_other_organizations_tags_are_absent() -> TestResult {
    let w = world().await?;
    let absent = TagId::from_uuid(Uuid::new_v4()).to_string();
    let policy = TagPolicyId::from_uuid(Uuid::new_v4());
    let mut tags = Vec::new();
    for (side, key) in [(&w.a, "tag_of_a"), (&w.b, "tag_of_b")] {
        let uri = format!("/api/v1/w/{}/tags", side.ws_id());
        let body = json!({"key": key, "allowed_values": ["x"]});
        let (status, made) = w.send(side, "POST", &uri, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "POST {uri}: {made}");
        tags.push((made["id"].as_str().ok_or("a tag id")?.to_owned(), key));
    }
    let [a, b] = [&tags[0], &tags[1]];
    for (me, other, mine, theirs) in [(&w.a, &w.b, a, b), (&w.b, &w.a, b, a)] {
        for ws in [me.ws_id(), other.ws_id()] {
            let calls = |id: &str| {
                let one = format!("/api/v1/w/{ws}/tags/{id}");
                let on = format!("/api/v1/w/{ws}/objects/table/{}/tags/{id}", me.table);
                [
                    ("GET", one.clone(), None),
                    ("PATCH", one.clone(), Some(json!({"description": "taken"}))),
                    ("GET", format!("{one}/assignments"), None),
                    ("PUT", on.clone(), Some(json!({"value": "x"}))),
                    ("DELETE", on, None),
                    ("GET", format!("{one}/policies"), None),
                    (
                        "POST",
                        format!("{one}/policies"),
                        Some(json!({"kind": "mask", "expression": "NULL"})),
                    ),
                    ("DELETE", format!("{one}/policies/{policy}"), None),
                    ("DELETE", one, None),
                ]
            };
            for ((method, uri, body), (_, none_uri, none_body)) in
                calls(&theirs.0).into_iter().zip(calls(&absent))
            {
                let (status, answer) = w.send(me, method, &uri, body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                let (status, none) = w.send(me, method, &none_uri, none_body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {none_uri}: {none}");
                assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
                assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
            }
        }
        // The caller's own tag goes on its own table and not on the other side's.
        let on = |table: Uuid| {
            let ws = me.ws_id();
            format!("/api/v1/w/{ws}/objects/table/{table}/tags/{}", mine.0)
        };
        let value = || Some(json!({"value": "x"}));
        let (status, put) = w.send(me, "PUT", &on(me.table), value()).await?;
        assert_eq!(status, StatusCode::OK, "{put}");
        let (status, answer) = w.send(me, "PUT", &on(other.table), value()).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
        assert!(leaks(&answer, other).is_empty(), "{answer}");
        let uri = format!("/api/v1/w/{}/tags", me.ws_id());
        let (status, list) = w.send(me, "GET", &uri, None).await?;
        assert_eq!(status, StatusCode::OK, "GET {uri}: {list}");
        let text = list.to_string();
        assert!(text.contains(&mine.0), "GET {uri}: {list}");
        assert!(
            !text.contains(&theirs.0) && !text.contains(theirs.1),
            "GET {uri}: {list}"
        );
    }
    for (side, (id, key)) in [(&w.a, a), (&w.b, b)] {
        let uri = format!("/api/v1/w/{}/tags/{id}", side.ws_id());
        let (status, tag) = w.send(side, "GET", &uri, None).await?;
        assert_eq!(status, StatusCode::OK, "GET {uri}: {tag}");
        assert_eq!(tag["key"], json!(key), "{tag}");
        assert!(tag.get("description").is_none_or(Value::is_null), "{tag}");
    }
    Ok(())
}
