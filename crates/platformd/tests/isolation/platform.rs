// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Operations, home, health, usage, webhooks, feature flags and backups.

use axum::http::StatusCode;
use krishiv_platform_types::{OperationId, PlatformId, WorkspaceId};
use uuid::Uuid;

use super::{Class, TestResult, classes, error_shape, leaks, public_gets, world};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/version", Class::PreAuth),
    ("/api/v1/w/{ws}/operations/{op}", Class::ById),
    ("/api/v1/org/operations/{op}", Class::ById),
    ("/api/v1/w/{ws}/home", Class::Workspace),
    ("/api/v1/w/{ws}/onboarding", Class::Workspace),
    ("/api/v1/w/{ws}/health", Class::WorkspaceFigures),
    (
        "/api/v1/org/flags",
        Class::NotInSuite("feature flags: `flag_routes.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/org/flags/{flag}",
        Class::NotInSuite("feature flags: `flag_routes.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/w/{ws}/webhooks",
        Class::NotInSuite("webhooks, `api.md` 8a: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/webhooks/{webhook}",
        Class::NotInSuite("webhooks, `api.md` 8a: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/webhooks/{webhook}/deliveries",
        Class::NotInSuite("webhooks, `api.md` 8a: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/settings/lineage-export",
        Class::NotInSuite("the lineage export: this suite does not mount it"),
    ),
    (
        "/api/v1/w/{ws}/flags",
        Class::NotInSuite("feature flags: `flag_routes.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/org/system/health",
        // An organization admin's page of the install's own state (no object of any organization), mounted by
        // `serve` only; its refusals are in `tests/system_health.rs`.
        Class::NotInSuite("system health, OP1-c2: the install's state, no organization's object"),
    ),
    (
        "/api/v1/org/system/backup-schedule",
        // As the health page: one schedule and one list for the install, for organization admins only; the refusals
        // are in `tests/backup_routes.rs`.
        Class::NotInSuite("backups: the install's state, no organization's object"),
    ),
    (
        "/api/v1/org/system/backups",
        Class::NotInSuite("backups: the install's state, no organization's object"),
    ),
    (
        "/api/v1/w/{ws}/secrets",
        Class::NotServed("secrets, CR1-T: the store and the handlers of the secrets' routes"),
    ),
    ("/api/v1/w/{ws}/usage", Class::Workspace),
];

/// An operation of the other organization, by id: `404` as an absent one, in the caller's own workspace and in its
/// organization's operations; the caller's own answers `200`.
#[tokio::test]
async fn the_other_organizations_operations_are_absent() -> TestResult {
    let w = world().await?;
    let absent = OperationId::from_uuid(Uuid::now_v7());
    let absent_ws = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if classes().find(|(p, _)| *p == entry.path).map(|(_, c)| *c) != Some(Class::ById) {
            continue;
        }
        tested += 1;
        for (me, other) in w.pairs() {
            let (own, theirs) = if entry.path.starts_with("/api/v1/org/") {
                (me.org_op, other.org_op)
            } else {
                (me.ws_op, other.ws_op)
            };
            let at = |ws: &str, op: OperationId| {
                entry
                    .path
                    .replace("{ws}", ws)
                    .replace("{op}", &op.to_string())
            };
            let uri = |op: OperationId| at(&me.ws_id(), op);
            let (status, answer) = w.send(me, "GET", &uri(own), None).await?;
            assert_eq!(status, StatusCode::OK, "GET {} own: {answer}", entry.path);
            assert!(
                leaks(&answer, other).is_empty(),
                "GET {} own: {answer}",
                entry.path
            );
            let (status, answer) = w.send(me, "GET", &uri(theirs), None).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "GET {} theirs: {answer}",
                entry.path
            );
            let (status, none) = w.send(me, "GET", &uri(absent), None).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "GET {} absent: {none}",
                entry.path
            );
            assert_eq!(
                error_shape(&answer),
                error_shape(&none),
                "GET {}",
                entry.path
            );
            // The cancel of the other side's operation is absent too, and leaves it pending.
            let cancel = format!("{}:cancel", uri(theirs));
            let (status, answer) = w.send(me, "POST", &cancel, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "POST {cancel}: {answer}");
            if !entry.path.contains("{ws}") {
                continue;
            }
            // The other side's workspace in the path, with its operation and with the caller's own: an absent
            // workspace, for the read and the cancel.
            let (status, none) = w.send(me, "GET", &at(&absent_ws, own), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "absent workspace: {none}");
            for op in [theirs, own] {
                let path = at(&other.ws_id(), op);
                for (method, uri) in [("GET", path.clone()), ("POST", format!("{path}:cancel"))] {
                    let (status, answer) = w.send(me, method, &uri, None).await?;
                    assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                    assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
                    assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
                }
            }
        }
    }
    assert_eq!(tested, 2, "the operation GETs served");
    // Both sides' operations are still pending, each read in its own scope.
    for s in [&w.a, &w.b] {
        for (scope, op) in [(Some(s.ws), s.ws_op), (None, s.org_op)] {
            let mut tx = match scope {
                Some(ws) => w.db.store.workspace(s.org, ws).await?,
                None => w.db.store.organization(s.org).await?,
            };
            let sql = match scope {
                Some(_) => "SELECT state FROM operations WHERE id = $1",
                None => "SELECT state FROM org_operations WHERE id = $1",
            };
            let state: Option<(String,)> = sqlx::query_as(sql)
                .bind(op.as_uuid())
                .fetch_optional(&mut *tx)
                .await?;
            tx.commit().await?;
            assert_eq!(state, Some(("pending".to_owned(),)), "{op}");
        }
    }
    Ok(())
}
