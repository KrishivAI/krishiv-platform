// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The acting principal of the Iceberg routes on the compute-internal listener (J6-E3, RT2-f). How a member names
//! the person it acts for is fixed when it starts, on its row (`compute_members.act_as_path`):
//!
//! - **`member_token`** (every member an older `platformd` started): the member calls with its own `kind=compute`
//!   token and names the owner of the statement it runs in `x-krishiv-act-as-user` (which the engine
//!   percent-encodes). A UDF can read the member's token file, so the token alone proves nothing about whom the
//!   call is for: the header is taken only when the principal owns an open statement on the token's member, in the
//!   token's workspace (customer code is refused on such a member).
//! - **`statement`**: the member calls with a `kind=statement` token, exchanged for that statement's signed
//!   assertion ([`crate::statement_exchange`]). The statement is looked up by its id and must still be open, on
//!   this member, owned by the token's principal; any `x-krishiv-act-as-user` is refused, and so is the member's
//!   own `kind=compute` token, with or without the header.
//!
//! "Open" is `pending` or `running` and younger than the 23-hour statement time limit, on both paths. Anything
//! else is `403` [`IcebergError::PrincipalRequired`] (`KRISHIV_CATALOG_PRINCIPAL_REQUIRED`) in the specification's
//! body.
//!
//! On success the layer puts the principal in the request as its [`Caller`] (the routes then decide on the
//! principal's grants through the same gate as a person's token) beside a [`TokenCap`] limited to the token's
//! workspace, so an owner who sees other workspaces is never read there through a member. The cap's scope is
//! `write` while one of the owner's open statements on the member may write (the grants decide what), else `read`:
//! code in a statement that only reads cannot change the catalog with the member's token. On the `member_token`
//! path the catalog cannot tell two open statements of one owner on one member apart, so then the one that writes
//! decides for both; a statement token names its one statement.
//!
//! On the `member_token` path a running attempt of a job's SQL task counts as open work of the principal its run
//! acts as, and always may write. It counts from the moment its session's member is stored, which is before its first
//! statement, until it ends: what an engine still sends for an attempt that is over is refused, a late commit too, unless
//! the same principal has other open work on the member. So a repair waits until the old session is closed. A job's
//! attempt has no signed assertion yet, so on a `statement` member its catalog calls are refused.
//!
//! A run of a pipeline counts the same way, on the `member_token` path only, while it is `resolving` or `running`: the
//! principal is the one its job's run acts as, and it may write. The member is the one the run started in. Until the
//! start has answered, the run names no member, so any live member of the run's compute counts.
//!
//! An open check of a pipeline counts too, on the `member_token` path only, for the principal its session acts as on
//! the member that holds it. It only reads. It counts until the check ends, or until its time is over when the program
//! that ran it stopped.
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
use krishiv_platform_catalog::iceberg::metric_views;
use krishiv_platform_catalog::iceberg::routes::{IcebergState, routes};
use krishiv_platform_computes::customer_code::ActAsPath;
use krishiv_platform_store::Store;
use uuid::Uuid;

use crate::pipeline_runs::made_us;
use crate::statement_exchange::open_statement;

/// The header that names the acting principal (the engine client's `ACT_AS_USER`).
pub(crate) const ACT_AS_USER: &str = "x-krishiv-act-as-user";

/// The refusal of any caller but a member's token.
const MEMBER_TOKEN_ONLY: &str = "the catalog takes a member's compute or statement token here";

/// The Iceberg routes for the compute-internal listener over `state` (the public listener's
/// [`crate::mounts::iceberg_state`]), behind [`act_as`].
pub(crate) fn iceberg_internal(state: IcebergState) -> Router {
    routes(state.clone()).layer(middleware::from_fn_with_state(state, act_as))
}

/// The metric view routes for the compute-internal listener, behind [`act_as`] as the Iceberg routes are.
pub(crate) fn metric_views_internal(state: IcebergState) -> Router {
    metric_views::routes(state.clone()).layer(middleware::from_fn_with_state(state, act_as))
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
        return Err(IcebergError::PrincipalRequired(MEMBER_TOKEN_ONLY));
    };
    if !matches!(token.kind, TokenKind::Compute | TokenKind::Statement) {
        return Err(IcebergError::PrincipalRequired(MEMBER_TOKEN_ONLY));
    }
    let mut tx = store.workspace(token.org_id, token.workspace_id).await?;
    // The path is the member row's (fixed when it started). No row (a member a test or an older store names
    // without one) keeps today's check, which a statement token never passes.
    let path: Option<String> = sqlx::query_scalar(
        "SELECT act_as_path FROM compute_members WHERE id = $1 AND workspace_id = $2",
    )
    .bind(token.holder_id)
    .bind(token.workspace_id)
    .fetch_optional(&mut *tx)
    .await?;
    let statement_path = path.as_deref() == Some(ActAsPath::Statement.as_str());
    // The principal, and whether one of its open statements here may write (no row: none is open).
    let (principal, writes): (Uuid, Option<bool>) = match (token.kind, statement_path) {
        (TokenKind::Statement, true) => {
            if headers.contains_key(ACT_AS_USER) {
                return Err(IcebergError::PrincipalRequired(
                    "a statement token names its principal: send no x-krishiv-act-as-user",
                ));
            }
            let Some(claim) = token.statement.as_ref() else {
                return Err(IcebergError::PrincipalRequired(
                    "the statement token names no statement",
                ));
            };
            let writes = sqlx::query_scalar(concat!(
                "SELECT writes FROM console_statements WHERE id = $1 AND member_id = $2 \
                 AND owner_principal = $3 AND workspace_id = $4 AND ",
                open_statement!()
            ))
            .bind(claim.statement_id)
            .bind(token.holder_id)
            .bind(claim.principal_id)
            .bind(token.workspace_id)
            .fetch_optional(&mut *tx)
            .await?;
            (claim.principal_id, writes)
        }
        (TokenKind::Compute, false) => {
            let principal = principal(headers)?;
            // NULL: no open work. Else whether some of it may write (a row's member and mode are written together).
            let writes = sqlx::query_scalar(concat!(
                "SELECT bool_or(writes) FROM ( \
                     SELECT writes FROM console_statements WHERE member_id = $1 AND owner_principal = $2 \
                     AND workspace_id = $3 AND ",
                open_statement!(),
                " UNION ALL \
                     SELECT true FROM task_attempts a JOIN runs r \
                     ON r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
                     WHERE a.engine_member_id = $1 AND r.run_as_principal = $2 AND a.workspace_id = $3 \
                     AND a.state = 'running' AND a.session_closed_at IS NULL \
                     UNION ALL \
                     SELECT true FROM updates u JOIN runs r \
                     ON r.org_id = u.org_id AND r.workspace_id = u.workspace_id AND r.id = u.job_run_id \
                     JOIN compute_members m \
                     ON m.org_id = r.org_id AND m.workspace_id = r.workspace_id AND m.compute_id = r.compute_id \
                     WHERE m.id = $1 AND r.run_as_principal = $2 AND u.workspace_id = $3 \
                     AND u.state IN ('resolving', 'running') AND m.state IN ('running', 'draining') \
                     AND (u.compute_generation IS NULL OR u.compute_generation = ",
                made_us!("m."),
                ") \
                     UNION ALL \
                     SELECT false FROM pipeline_checks \
                     WHERE member_id = $1 AND principal = $2 AND workspace_id = $3 AND expires_at > now() \
                 ) open"
            ))
            .bind(token.holder_id)
            .bind(principal)
            .bind(token.workspace_id)
            .fetch_one(&mut *tx)
            .await?;
            (principal, writes)
        }
        (TokenKind::Compute, true) => {
            return Err(IcebergError::PrincipalRequired(
                "this member's catalog calls take a statement token",
            ));
        }
        _ => {
            return Err(IcebergError::PrincipalRequired(
                "a statement token is taken only on a member that exchanges them",
            ));
        }
    };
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
    principal_uuid(text).ok_or_else(bad)
}

/// The principal id `text` is: the hyphenated form only (`Uuid::try_parse` also takes the braced, `urn:uuid:` and
/// 32-digit forms).
pub(crate) fn principal_uuid(text: &str) -> Option<Uuid> {
    (text.len() == 36)
        .then(|| Uuid::try_parse(text).ok())
        .flatten()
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
        compute: Uuid,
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
            compute,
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
            statement: None,
        })
    }

    /// The member's row, on `path`.
    async fn member_row(
        w: &World,
        member: Uuid,
        path: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, act_as_path) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, $5)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(member)
        .bind(w.compute)
        .bind(path)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs `sql` on the workspace with `$1` the idempotency key of row `n`.
    async fn change(
        w: &World,
        n: usize,
        sql: &'static str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let done = sqlx::query(sql)
            .bind(format!("k{n}"))
            .execute(&mut *tx)
            .await?;
        assert_eq!(done.rows_affected(), 1, "{sql}");
        tx.commit().await?;
        Ok(())
    }

    /// The id of row `n`.
    async fn statement_id(w: &World, n: usize) -> Result<Uuid, Box<dyn std::error::Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let id = sqlx::query_scalar("SELECT id FROM console_statements WHERE idempotency_key = $1")
            .bind(format!("k{n}"))
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A `statement` token of `member` for `statement`, acting for `principal`.
    fn statement_token(
        w: &World,
        member: Uuid,
        statement: Uuid,
        principal: Uuid,
    ) -> InternalCaller {
        InternalCaller::Token(krishiv_platform_api::internal::TokenCaller {
            kind: TokenKind::Statement,
            holder_id: member,
            workspace_id: w.ws,
            org_id: w.org,
            workload: None,
            person_id: None,
            statement: Some(krishiv_platform_api::internal::StatementClaim {
                statement_id: statement,
                principal_id: principal,
            }),
        })
    }

    fn refused(result: &Result<(Caller, TokenCap), IcebergError>) -> bool {
        matches!(result, Err(IcebergError::PrincipalRequired(_)))
    }

    /// RT2-f: on a `statement` member, only a statement token for an open statement of its own opens the catalog,
    /// as that statement's owner, with that statement's mode.
    #[tokio::test]
    async fn a_statement_member_takes_its_open_statements_token_and_nothing_else()
    -> Result<(), Box<dyn std::error::Error>> {
        let w = world(&[("running", Uuid::new_v4()), ("pending", Uuid::new_v4())]).await?;
        member_row(&w, w.member, "statement").await?;
        let first = statement_id(&w, 0).await?;
        let no_header = HeaderMap::new();
        let asha = headers(&[&w.asha.to_string()]);
        let good = statement_token(&w, w.member, first, w.asha);
        let (caller, cap) = acting(&w.db.store, Some(&good), &no_header).await?;
        assert_eq!((caller.org_id, caller.principal_id), (w.org, w.asha));
        assert_eq!((cap.scope, &*cap.workspaces), (CapScope::Read, &[w.ws][..]));
        change(
            &w,
            0,
            "UPDATE console_statements SET writes = true WHERE idempotency_key = $1",
        )
        .await?;
        let (_, cap) = acting(&w.db.store, Some(&good), &no_header).await?;
        assert_eq!(cap.scope, CapScope::Write);

        // The header is refused beside a statement token, even naming the same principal.
        assert!(refused(&acting(&w.db.store, Some(&good), &asha).await));
        // The member's own token, with or without the header.
        let compute = token(&w, TokenKind::Compute, w.member);
        assert!(refused(&acting(&w.db.store, Some(&compute), &asha).await));
        assert!(refused(
            &acting(&w.db.store, Some(&compute), &no_header).await
        ));
        // A statement token without its claim, for another principal, another statement, or one on another member.
        let unnamed = token(&w, TokenKind::Statement, w.member);
        let second = statement_id(&w, 1).await?;
        for caller in [
            unnamed,
            statement_token(&w, w.member, first, Uuid::new_v4()),
            statement_token(&w, w.member, Uuid::new_v4(), w.asha),
            statement_token(&w, w.member, second, w.asha),
        ] {
            assert!(
                refused(&acting(&w.db.store, Some(&caller), &no_header).await),
                "{caller:?}"
            );
        }
        // Past the 23-hour limit, before the housekeeping pass ends it; then finished.
        change(
            &w,
            0,
            "UPDATE console_statements SET created_at = now() - interval '24 hours', \
             submitted_at = now() - interval '23 hours 1 minute' WHERE idempotency_key = $1",
        )
        .await?;
        assert!(refused(&acting(&w.db.store, Some(&good), &no_header).await));
        change(
            &w,
            0,
            "UPDATE console_statements SET submitted_at = now(), state = 'succeeded', finished_at = now() \
             WHERE idempotency_key = $1",
        )
        .await?;
        assert!(refused(&acting(&w.db.store, Some(&good), &no_header).await));
        Ok(())
    }

    /// A statement token opens nothing on a `member_token` member, nor on a member without a row; the member
    /// token keeps today's check there, with the same 23-hour limit.
    #[tokio::test]
    async fn a_member_token_member_keeps_todays_check_and_refuses_statement_tokens()
    -> Result<(), Box<dyn std::error::Error>> {
        let rowless = Uuid::new_v4();
        let w = world(&[("running", Uuid::new_v4()), ("running", rowless)]).await?;
        member_row(&w, w.member, "member_token").await?;
        let asha = headers(&[&w.asha.to_string()]);
        for (n, member) in [(0, w.member), (1, rowless)] {
            let id = statement_id(&w, n).await?;
            let caller = statement_token(&w, member, id, w.asha);
            assert!(refused(
                &acting(&w.db.store, Some(&caller), &HeaderMap::new()).await
            ));
            assert!(refused(&acting(&w.db.store, Some(&caller), &asha).await));
            let compute = token(&w, TokenKind::Compute, member);
            assert!(acting(&w.db.store, Some(&compute), &asha).await.is_ok());
        }
        change(
            &w,
            0,
            "UPDATE console_statements SET created_at = now() - interval '24 hours', \
             submitted_at = now() - interval '23 hours 1 minute' WHERE idempotency_key = $1",
        )
        .await?;
        let compute = token(&w, TokenKind::Compute, w.member);
        assert!(refused(&acting(&w.db.store, Some(&compute), &asha).await));
        Ok(())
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
        let key = krishiv_platform_computes::claims::ComputeKey {
            org_id: w.org,
            workspace_id: w.ws,
            compute_id: w.compute,
        };
        let open = async || crate::compute_specs::has_open_work(&w.db.store, &key, w.member).await;
        assert!(!open().await?, "no session is stored");
        assert_eq!(scope(w.member, w.asha).await, None, "no session is stored");
        set("UPDATE task_attempts SET engine_session_id = gen_random_uuid(), engine_server_session_id = 's', \
             engine_member_id = $1")
        .await?;
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Write));
        assert!(open().await?, "a running attempt");
        assert_eq!(scope(other, w.asha).await, None, "another member");
        assert_eq!(scope(w.member, other).await, None, "another principal");
        set("UPDATE task_attempts SET session_closed_at = now() WHERE engine_member_id = $1")
            .await?;
        assert!(!open().await?, "the session is closed");
        assert_eq!(scope(w.member, w.asha).await, None, "the session is closed");
        set(
            "UPDATE task_attempts SET session_closed_at = NULL, state = 'failed', ended_at = now() \
             WHERE engine_member_id = $1",
        )
        .await?;
        assert_eq!(scope(w.member, w.asha).await, None, "the attempt is over");

        // A running attempt sends no signed assertion, so a member on the statement path refuses its catalog calls.
        set("UPDATE task_attempts SET state = 'running', ended_at = NULL WHERE engine_member_id = $1")
            .await?;
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Write));
        member_row(&w, w.member, "statement").await?;
        assert_eq!(scope(w.member, w.asha).await, None, "a statement member");
        Ok(())
    }

    /// A run of a pipeline opens the catalog to the principal its job's run acts as, on its member, until it is over.
    #[tokio::test]
    async fn a_pipeline_run_acts_as_its_runs_principal_on_its_member_until_it_ends()
    -> Result<(), Box<dyn std::error::Error>> {
        let w = world(&[]).await?;
        member_row(&w, w.member, "member_token").await?;
        let other = Uuid::new_v4();
        member_row(&w, other, "member_token").await?;
        let (run, pipeline, version) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query(
            "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, \
             trigger_kind, run_as_principal, compute_id) \
             VALUES ($1, $2, $3, $3, 'j', $3, 'running', 'manual', $4, $5)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(run)
        .bind(w.asha)
        .bind(w.compute)
        .execute(&mut *tx)
        .await?;
        // The pipeline's current version is checked at commit.
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, \
             created_by, storage_uri, current_version_id) \
             VALUES ($1, $2, $3, 'p', 'p', $4, $4, 's3://b/p', $5)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(pipeline)
        .bind(w.asha)
        .bind(version)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, \
             source, created_by) VALUES ($1, $2, $3, $4, 1, '[]', 'api', $5)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(version)
        .bind(pipeline)
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, \
             trigger_kind, requested_by, request_id) \
             VALUES ($1, $2, $3, $4, $5, 'resolving', 'manual', $6, $3)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(Uuid::new_v4())
        .bind(pipeline)
        .bind(run)
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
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
        let key = krishiv_platform_computes::claims::ComputeKey {
            org_id: w.org,
            workspace_id: w.ws,
            compute_id: w.compute,
        };
        let open = async || crate::compute_specs::has_open_work(&w.db.store, &key, w.member).await;
        assert!(open().await?, "a run of a pipeline");
        // The start has not answered: the run names no member yet.
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Write));
        assert_eq!(scope(w.member, other).await, None, "another principal");
        set(
            "UPDATE updates u SET state = 'running', compute_id = m.compute_id, \
             compute_generation = (extract(epoch FROM m.created_at) * 1000000)::bigint \
             FROM compute_members m WHERE m.id = $1",
        )
        .await?;
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Write));
        assert_eq!(scope(other, w.asha).await, None, "another member");
        set("UPDATE updates SET state = 'completed', ended_at = now() \
             WHERE compute_id = (SELECT compute_id FROM compute_members WHERE id = $1)")
        .await?;
        assert!(!open().await?, "the run is over");
        assert_eq!(scope(w.member, w.asha).await, None, "the run is over");
        Ok(())
    }

    /// An open check opens the catalog to its principal on its member, to read only, until it ends or expires.
    #[tokio::test]
    async fn a_check_of_a_pipeline_reads_as_its_principal_until_it_ends()
    -> Result<(), Box<dyn std::error::Error>> {
        let w = world(&[]).await?;
        member_row(&w, w.member, "member_token").await?;
        let other = Uuid::new_v4();
        member_row(&w, other, "member_token").await?;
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
        assert_eq!(scope(w.member, w.asha).await, None, "no check");
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query(
            "INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) \
             VALUES ($1, $2, $3, $4, $5, now() + interval '2 minutes')",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(Uuid::new_v4())
        .bind(w.member)
        .bind(w.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Read));
        assert_eq!(scope(w.member, other).await, None, "another principal");
        assert_eq!(scope(other, w.asha).await, None, "another member");
        set("UPDATE pipeline_checks SET expires_at = now() WHERE member_id = $1").await?;
        assert_eq!(scope(w.member, w.asha).await, None, "its time is over");
        set("UPDATE pipeline_checks SET expires_at = now() + interval '2 minutes' WHERE member_id = $1")
            .await?;
        assert_eq!(scope(w.member, w.asha).await, Some(CapScope::Read));
        set("DELETE FROM pipeline_checks WHERE member_id = $1").await?;
        assert_eq!(scope(w.member, w.asha).await, None, "the check is over");
        Ok(())
    }

    /// The rows that keep a member from being replaced for a new catalog
    /// ([`has_open_work`](crate::compute_specs::has_open_work)), each opened and ended in turn.
    #[tokio::test]
    async fn open_work_is_seen_on_its_member_until_it_ends()
    -> Result<(), Box<dyn std::error::Error>> {
        let member = Uuid::new_v4();
        let w = world(&[("running", member)]).await?;
        member_row(&w, member, "statement").await?;
        let key = krishiv_platform_computes::claims::ComputeKey {
            org_id: w.org,
            workspace_id: w.ws,
            compute_id: w.compute,
        };
        let open = async |member: Uuid| {
            crate::compute_specs::has_open_work(&w.db.store, &key, member).await
        };
        let set = async |change: &'static str| -> Result<(), Box<dyn std::error::Error>> {
            let mut tx = w.db.store.workspace(w.org, w.ws).await?;
            let done = sqlx::query(change)
                .bind(member)
                .bind(w.org)
                .bind(w.ws)
                .bind(w.asha)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("{change}: {e}"))?;
            assert_eq!(done.rows_affected(), 1, "{change}");
            tx.commit().await?;
            Ok(())
        };
        assert!(open(member).await?, "a running statement");
        assert!(!open(Uuid::new_v4()).await?, "another member");
        for (begin, end) in [
            // The statement ends and nobody has read its result yet, and the housekeeping asks about it; then its only
            // page is read.
            (
                "UPDATE console_statements SET state = 'succeeded', finished_at = now(), \
                 updated_at = now() + interval '1 second' \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
                "UPDATE console_statements SET result_read_at = now() \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
            ),
            // The same, and nobody reads it for more than five minutes, while the housekeeping goes on.
            (
                "UPDATE console_statements SET finished_at = now(), result_read_at = NULL \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
                "UPDATE console_statements SET finished_at = now() - interval '6 minutes', updated_at = now() \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
            ),
            // A page was read long before the statement ended and more are left; then nobody reads them.
            (
                "UPDATE console_statements SET page_cursor = 'p', finished_at = now(), \
                 result_read_at = now() - interval '6 minutes' \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
                "UPDATE console_statements SET finished_at = now() - interval '6 minutes', updated_at = now() \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
            ),
            // A load's preview that nobody has read yet; an append has no rows to read.
            (
                "UPDATE console_statements SET origin = 'load', writes = false, page_cursor = NULL, \
                 finished_at = now(), result_read_at = NULL \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
                "UPDATE console_statements SET writes = true \
                 WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4",
            ),
            (
                "INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) \
                 VALUES ($2, $3, gen_random_uuid(), $1, $4, now() + interval '2 minutes')",
                "UPDATE pipeline_checks SET expires_at = now() WHERE member_id = $1 AND org_id = $2 \
                 AND workspace_id = $3 AND principal = $4",
            ),
            (
                "INSERT INTO session_grants (org_id, workspace_id, member_id, session_id, id_sha256, principal_id) \
                 VALUES ($2, $3, $1, gen_random_uuid()::text, sha256('g'::bytea), $4)",
                "UPDATE session_grants SET renewed_at = now() - interval '11 minutes' WHERE member_id = $1 \
                 AND org_id = $2 AND workspace_id = $3 AND principal_id = $4",
            ),
        ] {
            set(begin).await?;
            assert!(open(member).await?, "{begin}");
            set(end).await?;
            assert!(!open(member).await?, "{end}");
        }
        // The read of a page marks the row: with pages left it stays open work, after the last one it does not.
        set("UPDATE console_statements SET origin = 'console', writes = false, finished_at = now(), \
             result_read_at = NULL \
             WHERE member_id = $1 AND org_id = $2 AND workspace_id = $3 AND owner_principal = $4")
        .await?;
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM console_statements WHERE member_id = $1")
            .bind(member)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        let owner = krishiv_platform_computes::statements::Owner {
            org_id: w.org,
            workspace_id: w.ws,
            principal: w.asha,
        };
        assert!(open(member).await?, "unread");
        for (cursor, held) in [(Some("p"), true), (None, false)] {
            let now = jiff::Timestamp::now();
            let read = krishiv_platform_computes::statements::page_read(
                &w.db.store,
                &owner,
                id,
                cursor,
                None,
                now,
            )
            .await?;
            assert!(read, "the owner's row");
            assert_eq!(open(member).await?, held, "next page: {cursor:?}");
        }
        // A query of the console's own session is over with its statement; a direct client's session is not.
        set("INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             principal_id, state, ended_by, seq) \
             SELECT $2, $3, compute_id::text, session_id::text, 'q1', now(), $1::text, $4::text, 'finished', \
             'engine', 1 FROM console_statements WHERE member_id = $1")
        .await?;
        assert!(!open(member).await?, "the console's own query");
        set("INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             principal_id, state, ended_by, seq) \
             VALUES ($2, $3, 'c', gen_random_uuid()::text, 'q2', now(), $1::text, $4::text, 'finished', 'engine', 1)")
        .await?;
        assert!(open(member).await?, "a direct client's session");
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
