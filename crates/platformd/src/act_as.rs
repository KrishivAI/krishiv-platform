// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The acting principal of the Iceberg routes on the compute-internal listener (J6-E3). A member calls the catalog
//! with its own compute-internal token and names the principal it acts for in `x-krishiv-act-as-user`: the owner
//! of the statement it runs (which the engine percent-encodes). A UDF can read the member's token file, so the
//! token alone proves nothing about whom the call is for: the header is taken only from a `kind=compute` token,
//! and only when the principal owns an open (`pending` or `running`) statement on the token's member, in the
//! token's workspace, or a running attempt of a job's SQL task acts as it there. Anything else is `403` [`IcebergError::PrincipalRequired`]
//! (`KRISHIV_CATALOG_PRINCIPAL_REQUIRED`) in the specification's body.
//!
//! On success the layer puts the principal in the request as its [`Caller`] (the routes then decide on the
//! principal's grants through the same gate as a person's token) beside a [`TokenCap`] limited to the token's
//! workspace, so an owner who sees other workspaces is never read there through a member. The cap's scope is
//! `write` while one of the owner's open statements on the member may write (the grants decide what), else `read`:
//! code in a statement that only reads cannot change the catalog with the member's token. The catalog cannot tell
//! two open statements of one owner on one member apart, so then the one that writes decides for both.
//! A job's attempt always may write. It counts from the moment its session's member is stored, which is before its first
//! statement, until it ends: what an engine still sends for an attempt that is over is refused, a late commit too, **but
//! only while the same principal has no other open work on the member**: the check admits a principal on a member, not an
//! attempt. So a repair waits until the old session is closed; one that was told not to wait (`accept_unfinished`) and
//! runs on the same member lets the old attempt's late commit through again.
//!
//! The header is read **only** here: the public listener's authenticator never looks at it.
//!
//! **Mounted** by [`crate::compute_internal`] under its Iceberg root (J6-E4), behind the listener's token check,
//! which puts the [`InternalCaller`] this layer reads.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::middleware::{self, Next};
use axum::response::Response;
use krishiv_platform_api::internal::{InternalCaller, TokenKind};
use krishiv_platform_api::{Caller, CapScope, TokenCap};
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::routes::{IcebergState, routes};
use krishiv_platform_store::Store;
use uuid::Uuid;

/// The header that names the acting principal (the engine client's `ACT_AS_USER`).
pub(crate) const ACT_AS_USER: &str = "x-krishiv-act-as-user";

/// The Iceberg routes for the compute-internal listener over `state` (the public listener's
/// [`crate::mounts::iceberg_state`]), behind [`act_as`].
pub(crate) fn iceberg_internal(state: IcebergState) -> Router {
    routes(state.clone()).layer(middleware::from_fn_with_state(state, act_as))
}

/// The layer: refuses (through the routes' own answer, so a `5xx` writes its cause under the support id and the
/// request-id header is set), or puts the acting principal in the request.
async fn act_as(State(state): State<IcebergState>, mut request: Request, next: Next) -> Response {
    match acting(
        &state.store,
        request.extensions().get::<InternalCaller>(),
        request.headers(),
    )
    .await
    {
        Ok((caller, cap)) => {
            let extensions = request.extensions_mut();
            extensions.insert(caller);
            extensions.insert(cap);
            next.run(request).await
        }
        Err(error) => state.refuse(request.extensions_mut(), error),
    }
}

/// The caller a compute-internal request acts as, with its cap.
async fn acting(
    store: &Store,
    internal: Option<&InternalCaller>,
    headers: &HeaderMap,
) -> Result<(Caller, TokenCap), IcebergError> {
    let Some(InternalCaller::Token(token)) = internal else {
        return Err(IcebergError::PrincipalRequired(
            "the catalog takes a member's compute token here",
        ));
    };
    if token.kind != TokenKind::Compute {
        return Err(IcebergError::PrincipalRequired(
            "the catalog takes a member's compute token here",
        ));
    }
    let principal = principal(headers)?;
    let mut tx = store.workspace(token.org_id, token.workspace_id).await?;
    // NULL: no open statement. Else whether one of them may write (a row's member and mode are written together).
    let writes: Option<bool> = sqlx::query_scalar(
        "SELECT bool_or(writes) FROM ( \
             SELECT writes FROM console_statements WHERE member_id = $1 AND owner_principal = $2 \
             AND workspace_id = $3 AND state IN ('pending', 'running') \
             UNION ALL \
             SELECT true FROM task_attempts a JOIN runs r \
             ON r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
             WHERE a.engine_member_id = $1 AND r.run_as_principal = $2 AND a.workspace_id = $3 \
             AND a.state = 'running' AND a.session_closed_at IS NULL \
         ) open",
    )
    .bind(token.holder_id)
    .bind(principal)
    .bind(token.workspace_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some(writes) = writes else {
        return Err(IcebergError::PrincipalRequired(
            "the principal runs no open statement on this member",
        ));
    };
    Ok((
        Caller {
            org_id: token.org_id,
            principal_id: principal,
        },
        TokenCap {
            scope: if writes {
                CapScope::Write
            } else {
                CapScope::Read
            },
            workspaces: Arc::from([token.workspace_id]),
        },
    ))
}

/// The principal `x-krishiv-act-as-user` names: exactly one value, percent-decoded (a bad escape refused), a
/// principal id.
fn principal(headers: &HeaderMap) -> Result<Uuid, IcebergError> {
    let mut values = headers.get_all(ACT_AS_USER).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return Err(IcebergError::PrincipalRequired(
            "name one principal in x-krishiv-act-as-user",
        ));
    };
    let bad = || IcebergError::PrincipalRequired("x-krishiv-act-as-user names no principal");
    let decoded = percent_decode(value.as_bytes()).ok_or_else(bad)?;
    let text = std::str::from_utf8(&decoded).map_err(|_| bad())?;
    // The hyphenated form only (`Uuid::try_parse` also takes the braced, `urn:uuid:` and 32-digit forms).
    if text.len() != 36 {
        return Err(bad());
    }
    Uuid::try_parse(text).map_err(|_| bad())
}

/// RFC 3986 percent-decoding: `%XX` is the byte `XX`; any other `%` is refused.
fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'%' {
            let [high, low, after @ ..] = tail else {
                return None;
            };
            let hex = |b: u8| char::from(b).to_digit(16);
            let byte = hex(*high)? * 16 + hex(*low)?;
            out.push(u8::try_from(byte).ok()?);
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderValue, StatusCode};

    use super::*;

    fn headers(values: &[&str]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for value in values {
            if let Ok(value) = HeaderValue::from_str(value) {
                map.append(ACT_AS_USER, value);
            }
        }
        map
    }

    #[test]
    fn the_header_names_one_percent_encoded_principal_id() {
        let id = Uuid::new_v4();
        assert_eq!(principal(&headers(&[&id.to_string()])).ok(), Some(id));
        // `-` is unreserved, but an encoder may still escape it; the hex digits may be upper case too.
        let escaped = id.to_string().replace('-', "%2D");
        assert_eq!(principal(&headers(&[&escaped])).ok(), Some(id));
        let upper = id.to_string().to_uppercase();
        assert_eq!(principal(&headers(&[&upper])).ok(), Some(id));
    }

    #[test]
    fn a_missing_repeated_badly_escaped_or_non_id_header_is_refused() {
        let braced = format!("{{{}}}", Uuid::new_v4());
        let simple = Uuid::new_v4().simple().to_string();
        for other_form in [braced, simple] {
            assert!(principal(&headers(&[&other_form])).is_err(), "{other_form}");
        }
        let id = Uuid::new_v4().to_string();
        for case in [
            vec![],
            vec![id.as_str(), id.as_str()],
            vec!["%"],
            vec!["%4"],
            vec!["%zz"],
            vec!["asha"],
            vec![""],
        ] {
            let refused = principal(&headers(&case));
            assert!(
                matches!(refused, Err(IcebergError::PrincipalRequired(_))),
                "{case:?}: {refused:?}"
            );
        }
        let truncated = format!("{}%", &id[..35]);
        assert!(principal(&headers(&[&truncated])).is_err());
    }

    /// One organization, workspace `w` (and `w2`), person `asha`, compute `c1`, and asha's statements on members
    /// in the given states.
    struct World {
        db: krishiv_platform_testkit::TestDb,
        org: Uuid,
        ws: Uuid,
        asha: Uuid,
        member: Uuid,
    }

    async fn world(states: &[(&str, Uuid)]) -> Result<World, Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let (org, ws, asha, compute) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
        )
        .bind(org)
        .bind(asha)
        .execute(&mut *tx)
        .await?;
        let label = format!("l{}", ws.simple());
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by, idle_timeout) \
             VALUES ($1, $2, $3, 'C1', 'c1', 'caaaaaaaaaaaaaaaaaaaaaaaab', 'shared', 'small', 'sql', 'local', '4.1', \
             $4, $4, 1800)",
        )
        .bind(org)
        .bind(ws)
        .bind(compute)
        .bind(asha)
        .execute(&mut *tx)
        .await?;
        for (n, (state, member)) in states.iter().enumerate() {
            sqlx::query(
                "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
                 member_id, session_id, operation_id, idempotency_key, request_hash, state, error_class, \
                 submitted_at, finished_at, expires_at) \
                 VALUES ($1, $2, gen_random_uuid(), $3, 'console', $4, $5, gen_random_uuid(), gen_random_uuid(), \
                 $6, sha256('r'::bytea), $7, CASE WHEN $7 = 'failed' THEN 'X' END, now(), \
                 CASE WHEN $7 IN ('pending', 'running') THEN NULL ELSE now() END, now() + interval '1 hour')",
            )
            .bind(org)
            .bind(ws)
            .bind(asha)
            .bind(compute)
            .bind(member)
            .bind(format!("k{n}"))
            .bind(*state)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(World {
            db,
            org,
            ws,
            asha,
            member: states.first().map_or_else(Uuid::new_v4, |s| s.1),
        })
    }

    fn token(w: &World, kind: TokenKind, member: Uuid) -> InternalCaller {
        InternalCaller::Token(krishiv_platform_api::internal::TokenCaller {
            kind,
            holder_id: member,
            workspace_id: w.ws,
            org_id: w.org,
            workload: None,
            person_id: None,
        })
    }

    #[tokio::test]
    async fn an_open_statement_of_the_principal_on_the_member_admits_it_in_that_workspace_only()
    -> Result<(), Box<dyn std::error::Error>> {
        for state in ["pending", "running"] {
            let w = world(&[(state, Uuid::new_v4())]).await?;
            let caller = token(&w, TokenKind::Compute, w.member);
            let (acting, cap) =
                acting(&w.db.store, Some(&caller), &headers(&[&w.asha.to_string()]))
                    .await
                    .map_err(|e| format!("{state}: {e}"))?;
            assert_eq!(acting.principal_id, w.asha);
            assert_eq!(acting.org_id, w.org);
            assert_eq!(&*cap.workspaces, &[w.ws]);
        }
        Ok(())
    }

    /// A job's attempt opens the catalog to the principal its run acts as, on its session's member, while it runs.
    #[tokio::test]
    async fn a_running_attempt_acts_as_its_runs_principal_until_it_ends()
    -> Result<(), Box<dyn std::error::Error>> {
        let w = world(&[]).await?;
        let (run, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        for statement in [
            "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
             run_as_principal) VALUES ($1, $2, $3, $3, 'j', $3, 'running', 'manual', $4)",
            "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
             task_kind, job_version_id) \
             SELECT $1, $2, $3, 't', 0, 1, 'running', 'sql', $3 WHERE $4::uuid IS NOT NULL",
        ] {
            sqlx::query(statement)
                .bind(w.org)
                .bind(w.ws)
                .bind(run)
                .bind(w.asha)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        let scope = async |member: Uuid, who: Uuid| {
            let caller = token(&w, TokenKind::Compute, member);
            acting(&w.db.store, Some(&caller), &headers(&[&who.to_string()]))
                .await
                .ok()
                .map(|(_, cap)| cap.scope)
        };
        let set = async |change: &'static str| -> Result<(), Box<dyn std::error::Error>> {
            let mut tx = w.db.store.workspace(w.org, w.ws).await?;
            let done = sqlx::query(change).bind(w.member).execute(&mut *tx).await?;
            assert_eq!(done.rows_affected(), 1);
            tx.commit().await?;
            Ok(())
        };
        assert_eq!(scope(w.member, w.asha).await, None, "no session is stored");
        set("UPDATE task_attempts SET engine_session_id = gen_random_uuid(), engine_server_session_id = 's', \
             engine_member_id = $1")
        .await?;
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Write));
        assert_eq!(scope(other, w.asha).await, None, "another member");
        assert_eq!(scope(w.member, other).await, None, "another principal");
        set("UPDATE task_attempts SET session_closed_at = now() WHERE engine_member_id = $1")
            .await?;
        assert_eq!(scope(w.member, w.asha).await, None, "the session is closed");
        set(
            "UPDATE task_attempts SET session_closed_at = NULL, state = 'failed', ended_at = now() \
             WHERE engine_member_id = $1",
        )
        .await?;
        assert_eq!(scope(w.member, w.asha).await, None, "the attempt is over");
        Ok(())
    }

    /// Only an open statement that may write, on this member, gives the catalog calls the `write` scope.
    #[tokio::test]
    async fn the_cap_writes_only_while_an_open_statement_on_the_member_may_write()
    -> Result<(), Box<dyn std::error::Error>> {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        // The rows, in order (the first one's member asks), and which of them may write.
        for (rows, writing, scope) in [
            (vec![("running", a)], vec![], CapScope::Read),
            (vec![("running", a)], vec![0], CapScope::Write),
            (
                vec![("pending", a), ("running", a)],
                vec![1],
                CapScope::Write,
            ),
            (
                vec![("running", a), ("succeeded", a)],
                vec![1],
                CapScope::Read,
            ),
            (
                vec![("running", a), ("running", b)],
                vec![1],
                CapScope::Read,
            ),
        ] {
            let w = world(&rows).await?;
            let mut tx = w.db.store.workspace(w.org, w.ws).await?;
            for n in &writing {
                let done = sqlx::query(
                    "UPDATE console_statements SET writes = true WHERE idempotency_key = $1",
                )
                .bind(format!("k{n}"))
                .execute(&mut *tx)
                .await?;
                assert_eq!(done.rows_affected(), 1);
            }
            tx.commit().await?;
            let caller = token(&w, TokenKind::Compute, w.member);
            let (_, cap) = acting(&w.db.store, Some(&caller), &headers(&[&w.asha.to_string()]))
                .await
                .map_err(|e| format!("{rows:?}: {e}"))?;
            assert_eq!(cap.scope, scope, "{rows:?}, writing {writing:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn no_open_statement_on_this_member_or_another_token_kind_is_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        let other_member = Uuid::new_v4();
        let w = world(&[("succeeded", Uuid::new_v4()), ("running", other_member)]).await?;
        let asha = headers(&[&w.asha.to_string()]);
        let refused = |r: Result<(Caller, TokenCap), IcebergError>| {
            matches!(r, Err(IcebergError::PrincipalRequired(_)))
        };
        // A finished statement on the member.
        assert!(refused(
            acting(
                &w.db.store,
                Some(&token(&w, TokenKind::Compute, w.member)),
                &asha
            )
            .await
        ));
        // Someone else's principal on the member that runs asha's statement.
        let nobody = headers(&[&Uuid::new_v4().to_string()]);
        assert!(refused(
            acting(
                &w.db.store,
                Some(&token(&w, TokenKind::Compute, other_member)),
                &nobody
            )
            .await
        ));
        // A collector's token on that member, and no internal caller at all.
        assert!(refused(
            acting(
                &w.db.store,
                Some(&token(&w, TokenKind::Collector, other_member)),
                &asha
            )
            .await
        ));
        assert!(refused(acting(&w.db.store, None, &asha).await));
        // The control: the compute token of that member is admitted.
        assert!(
            acting(
                &w.db.store,
                Some(&token(&w, TokenKind::Compute, other_member)),
                &asha
            )
            .await
            .is_ok()
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_router_answers_a_refusal_in_the_specifications_body_with_the_class()
    -> Result<(), Box<dyn std::error::Error>> {
        use tower::ServiceExt as _;
        let w = world(&[("running", Uuid::new_v4())]).await?;
        let app = Router::new().nest(
            krishiv_platform_catalog::iceberg::routes::ROOT,
            iceberg_internal(crate::mounts::iceberg_state(
                w.db.store.clone(),
                Arc::new(crate::mounts::NoCommits),
            )),
        );
        let ask = |principal: Uuid| -> Result<Request, axum::http::Error> {
            let mut request = axum::http::Request::builder()
                .uri(format!(
                    "{}/v1/config?warehouse=w/main",
                    krishiv_platform_catalog::iceberg::routes::ROOT
                ))
                .header(ACT_AS_USER, principal.to_string())
                .body(axum::body::Body::empty())?;
            request
                .extensions_mut()
                .insert(token(&w, TokenKind::Compute, w.member));
            Ok(request)
        };
        let response = app.clone().oneshot(ask(Uuid::new_v4())?).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await?;
        let body: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(body["error"]["type"], "ForbiddenException", "{body}");
        assert_eq!(
            body["error"]["krishiv_error_class"], "KRISHIV_CATALOG_PRINCIPAL_REQUIRED",
            "{body}"
        );
        let support_id = body["error"]["support_id"].as_str().unwrap_or_default();
        assert!(!support_id.is_empty(), "the routes' support id: {body}");
        // Admitted: past the layer, asha sees no catalog `main` (there is none), an absent warehouse.
        let response = app.oneshot(ask(w.asha)?).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        Ok(())
    }

    #[test]
    fn percent_decoding_is_strict() {
        assert_eq!(percent_decode(b"a%20b").as_deref(), Some(&b"a b"[..]));
        assert_eq!(
            percent_decode(b"%C3%A9").as_deref(),
            Some(&[0xC3, 0xA9][..])
        );
        assert_eq!(percent_decode(b"%"), None);
        assert_eq!(percent_decode(b"%G0"), None);
        assert_eq!(percent_decode(b"%+1"), None);
    }
}
