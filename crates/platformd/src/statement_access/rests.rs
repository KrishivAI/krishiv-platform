// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a statement or a load that waited for its compute was allowed by besides `RUN`, asked again before it is
//! submitted: its API token or browser session, an agent's token with the workspace's agent settings, and `READ` on the volume of a load.
//! Each question is the one its own route asks of a new request.

use krishiv_platform_api::Caller;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_computes::statement_api::{AgentCall, RefusalRecord, RefusedAgain, RestsOn};
use krishiv_platform_computes::statements::Owner;
use krishiv_platform_identity::session;
use krishiv_platform_mcp::DataTools;
use krishiv_platform_mcp::errors::{TOKEN_NOT_LIVE, invalid_argument, tool_disabled};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, PlatformId, SessionId, TokenId, VolumeId, WorkspaceId,
};
use uuid::Uuid;

use super::{DecisionStatements, Refused, commit, failure, record_denial};
use crate::volume_access::volume_check;

/// The tool that explains a query without running it: its answer holds no rows.
pub(crate) const EXPLAIN: &str = "explain";

/// The tool whose `sample_rows` reads a table's first rows.
pub(crate) const DESCRIBE_TABLE: &str = "describe_table";

/// The record's reason when a token ended.
const TOKEN_ENDED: &str = "token_not_live";

/// The record's reason when a browser session ended.
const SESSION_ENDED: &str = "session_not_live";

/// A refusal: the record's reason, what was refused, and the answer.
type Ended = (&'static str, Refused, ApiError);

impl DecisionStatements {
    /// The refusal when something that the request of `owner` `rests` on ended since; `record` says whether it is
    /// recorded here.
    pub(super) async fn refused_since(
        &self,
        owner: &Owner,
        compute_id: Uuid,
        rests: &RestsOn,
        record: RefusalRecord,
    ) -> Result<Option<RefusedAgain>, ApiError> {
        let compute = Refused::Compute(compute_id);
        // Before the transaction: the check takes a connection of its own.
        let unread = match rests.volume {
            Some(volume) if !self.reads(owner, volume).await? => {
                let compute = compute_id;
                let source = Refused::Source { volume, compute };
                let reason = ErrorCode::PermissionDenied.as_str();
                Some((reason, source, ApiError::not_found()))
            }
            _ => None,
        };
        let mut tx = self
            .store
            .workspace(owner.org_id, owner.workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let mut ended: Option<Ended> = None;
        if let Some(token) = rests.token
            && !token_lives(&mut tx, owner, token.0)
                .await
                .map_err(|e| failure(&e))?
        {
            let answer = ApiError::new(
                ErrorCode::Unauthenticated,
                "The token of this request is no longer valid: nothing ran.",
            );
            ended = Some((TOKEN_ENDED, compute, answer));
        }
        if let Some(session) = rests.session
            && ended.is_none()
            && !session_lives(&mut tx, owner, SessionId::from_uuid(session.0))
                .await
                .map_err(|e| failure(&e))?
        {
            let answer = ApiError::new(
                ErrorCode::Unauthenticated,
                "You are not signed in any more: nothing ran.",
            );
            ended = Some((SESSION_ENDED, compute, answer));
        }
        if let Some(call) = &rests.agent
            && ended.is_none()
        {
            let refused = agent_settings(&mut tx, owner, call)
                .await
                .map_err(|e| failure(&e))
                .map(|settings| agent_refused(settings.as_ref(), call.tool))?;
            ended = refused.map(|(reason, answer)| (reason, compute, answer));
        }
        let Some((reason, object, answer)) = ended.or(unread) else {
            tx.commit().await.map_err(|e| failure(&e))?;
            return Ok(None);
        };
        let recorded = record == RefusalRecord::Decision;
        if recorded {
            record_denial(
                &mut tx,
                owner.principal,
                &Recorder::default(),
                None,
                reason,
                object,
                None,
                self.denial_minute(),
            )
            .await?;
        }
        commit(tx, recorded).await?;
        Ok(Some(RefusedAgain {
            answer,
            reason,
            chain: None,
        }))
    }

    /// Whether `owner` holds `READ` on `volume`.
    async fn reads(&self, owner: &Owner, volume: Uuid) -> Result<bool, ApiError> {
        let caller = Caller {
            org_id: owner.org_id,
            principal_id: owner.principal,
        };
        let params = [
            (
                "ws".to_owned(),
                WorkspaceId::from_uuid(owner.workspace_id).to_string(),
            ),
            ("vol".to_owned(), VolumeId::from_uuid(volume).to_string()),
        ];
        volume_check(&self.store)
            .holds(&caller, "read", "volume", &params)
            .await
    }
}

/// Whether the API token is still there, its owner's, and not past its end. A revoke deletes it.
async fn token_lives(tx: &mut TenantTx, owner: &Owner, token: TokenId) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM api_tokens WHERE org_id = $1 AND id = $2 AND principal_id = $3 \
         AND (expires_at IS NULL OR expires_at > clock_timestamp()))",
    )
    .bind(owner.org_id)
    .bind(token.as_uuid())
    .bind(owner.principal)
    .fetch_one(&mut **tx)
    .await?)
}

/// Whether the browser session still serves its person. A sign-out and a revoke delete it.
async fn session_lives(
    tx: &mut TenantTx,
    owner: &Owner,
    session: SessionId,
) -> Result<bool, StoreError> {
    Ok(session::is_live(tx, owner.org_id, owner.principal, session).await?)
}

/// The workspace's agent settings, whether agents may come in and which data tools they have, while the call's token
/// is live.
async fn agent_settings(
    tx: &mut TenantTx,
    owner: &Owner,
    call: &AgentCall,
) -> Result<Option<(bool, String)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT coalesce(s.mcp_enabled, true), coalesce(s.mcp_data_tools, 'on') \
         FROM mcp_token_ids t \
         JOIN principals p ON p.org_id = t.org_id AND p.id = t.principal_id \
         JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
         LEFT JOIN workspace_agent_settings s \
           ON s.org_id = t.org_id AND s.workspace_id = t.workspace_id \
         WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.jti = $3 AND t.principal_id = $4 \
           AND t.client_id = $5 AND t.expires_at > clock_timestamp() AND p.kind IN ('person', 'agent') \
           AND p.state = 'active' AND w.deleted_at IS NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(&call.jti)
    .bind(owner.principal)
    .bind(&call.client_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The record's reason and the answer when `settings`, of a live token, do not serve `tool` any more.
fn agent_refused(
    settings: Option<&(bool, String)>,
    tool: &str,
) -> Option<(&'static str, ApiError)> {
    let Some((true, data_tools)) = settings else {
        let answer = ApiError::not_found().with_class(TOKEN_NOT_LIVE, None);
        return Some((TOKEN_ENDED, answer));
    };
    let denied = ErrorCode::PermissionDenied.as_str();
    match DataTools::from_setting(data_tools) {
        DataTools::On => None,
        DataTools::MetadataOnly if tool == EXPLAIN => None,
        // The tool itself is served; its rows are not.
        DataTools::MetadataOnly if tool == DESCRIBE_TABLE => Some((
            denied,
            invalid_argument(
                "`sample_rows` must be 0: this workspace allows metadata only".to_owned(),
            ),
        )),
        setting @ (DataTools::MetadataOnly | DataTools::Off) => {
            Some((denied, tool_disabled(tool, setting.as_str())))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::Arc;

    use krishiv_platform_api::{CallerSession, CallerToken};
    use krishiv_platform_computes::statement_api::StatementAccess as _;
    use krishiv_platform_mcp::vocabulary::Vocabulary;
    use krishiv_platform_testkit::TestDb;
    use krishiv_platform_types::clock::SystemClock;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    const CLIENT: &str = "cli_1";

    /// A workspace with one viewer, and the two checks' answers for it.
    struct World {
        db: TestDb,
        access: DecisionStatements,
        owner: Owner,
        compute: Uuid,
    }

    impl World {
        async fn new() -> Result<Self, Box<dyn Error>> {
            let db = TestDb::new().await?;
            let owner = Owner {
                org_id: Uuid::new_v4(),
                workspace_id: Uuid::new_v4(),
                principal: Uuid::now_v7(),
            };
            let mut tx = db.store.organization(owner.org_id).await?;
            for sql in [
                "INSERT INTO organizations (id, name, name_key) SELECT $1, 'o', 'o' WHERE $2 <> $3",
                "INSERT INTO endpoint_labels (region, label) SELECT 'local', $2::uuid::text WHERE $1 <> $3",
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
                 SELECT $1, $2, $2::text, $2::text, $2::text, 'local', 'active' WHERE $1 <> $3",
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
                 SELECT $1, $3, 'person', 'Mira', 'mira', 'mira@example.com', 'mira@example.com', 'active' \
                 WHERE $1 <> $2",
            ] {
                sqlx::query(sql)
                    .bind(owner.org_id)
                    .bind(owner.workspace_id)
                    .bind(owner.principal)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            let access = DecisionStatements::new(db.store.clone(), Arc::new(SystemClock));
            let w = Self {
                db,
                access,
                owner,
                compute: Uuid::now_v7(),
            };
            w.exec(
                "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
                &[w.owner.principal],
            )
            .await?;
            w.exec(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, $3, 'viewer', $3)",
                &[w.owner.principal],
            )
            .await?;
            Ok(w)
        }

        /// One statement in the workspace: `$1` the organization, `$2` the workspace, then `binds`.
        async fn exec(&self, sql: &'static str, binds: &[Uuid]) -> TestResult {
            let (org, ws) = (self.owner.org_id, self.owner.workspace_id);
            let mut tx = self.db.store.workspace(org, ws).await?;
            let mut query = sqlx::query(sql).bind(org).bind(ws);
            for bind in binds {
                query = query.bind(*bind);
            }
            query.execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(())
        }

        /// The code of the refusal, if `rests` ended.
        async fn refused(
            &self,
            rests: &RestsOn,
            record: RefusalRecord,
        ) -> Result<Option<ErrorCode>, ApiError> {
            let asked = self
                .access
                .still_rests(&self.owner, self.compute, rests, record);
            Ok(asked.await?.map(|refused| refused.answer.code()))
        }

        /// The object kind and the reason of each recorded refusal.
        async fn records(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
            let mut admin = self.db.connect_admin().await?;
            Ok(sqlx::query_as(
                "SELECT object_kind, reason_class FROM audit_records \
                 WHERE workspace_id = $1 AND action = 'compute.run' AND outcome = 'denied' ORDER BY id",
            )
            .bind(self.owner.workspace_id)
            .fetch_all(&mut admin)
            .await?)
        }

        /// A refusal is recorded once by the decision, and not at all when the caller records it.
        async fn refused_as(
            &self,
            rests: &RestsOn,
            code: ErrorCode,
            object: &str,
            reason: &str,
        ) -> TestResult {
            let before = self.records().await?.len();
            assert_eq!(
                self.refused(rests, RefusalRecord::Caller).await?,
                Some(code)
            );
            assert_eq!(self.records().await?.len(), before);
            assert_eq!(
                self.refused(rests, RefusalRecord::Decision).await?,
                Some(code)
            );
            let records = self.records().await?;
            assert_eq!(records.len(), before + 1);
            let last = records.last().map(|(o, r)| (o.as_str(), r.as_str()));
            assert_eq!(last, Some((object, reason)));
            Ok(())
        }

        async fn holds(&self, rests: &RestsOn) -> TestResult {
            let before = self.records().await?.len();
            assert_eq!(self.refused(rests, RefusalRecord::Decision).await?, None);
            assert_eq!(self.records().await?.len(), before);
            Ok(())
        }
    }

    #[tokio::test]
    async fn an_api_token_that_ended_refuses() -> TestResult {
        let w = World::new().await?;
        let (live, past, other) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let token = |id: Uuid| RestsOn {
            token: Some(CallerToken(TokenId::from_uuid(id))),
            ..RestsOn::default()
        };
        for id in [live, past] {
            w.exec(
                "INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, scope, expires_at) \
                 SELECT $1, $3, uuid_send($3), 'kp_x', 'personal', $4, $3::text, 'write', now() + interval '1 hour' \
                 WHERE $2 <> $3",
                &[id, w.owner.principal],
            )
            .await?;
        }
        w.holds(&token(live)).await?;
        w.holds(&token(past)).await?;
        w.exec(
            "UPDATE api_tokens SET created_at = now() - interval '2 hours', expires_at = now() - interval '1 second' \
             WHERE org_id = $1 AND id = $3 AND $2 <> $3",
            &[past],
        )
        .await?;
        let gone = ErrorCode::Unauthenticated;
        for id in [past, other] {
            w.refused_as(&token(id), gone, "compute", TOKEN_ENDED)
                .await?;
        }
        // The token of someone else is not this owner's.
        let stranger = Owner {
            principal: Uuid::now_v7(),
            ..w.owner
        };
        let asked = w
            .access
            .still_rests(&stranger, w.compute, &token(live), RefusalRecord::Caller)
            .await?;
        assert_eq!(asked.map(|refused| refused.answer.code()), Some(gone));
        w.exec(
            "DELETE FROM api_tokens WHERE org_id = $1 AND id = $3 AND $2 <> $3",
            &[live],
        )
        .await?;
        w.refused_as(&token(live), gone, "compute", TOKEN_ENDED)
            .await
    }

    #[tokio::test]
    async fn a_browser_session_that_ended_refuses() -> TestResult {
        let w = World::new().await?;
        let ids: [Uuid; 4] = std::array::from_fn(|_| Uuid::now_v7());
        let [live, past, idle, none] = ids;
        let session = |id: Uuid| RestsOn {
            session: Some(CallerSession(id)),
            ..RestsOn::default()
        };
        for id in [live, past, idle] {
            w.exec(
                "INSERT INTO sessions (org_id, id, hash, principal_id, created_at, last_seen_at, expires_at) \
                 SELECT $1, $3, uuid_send($3), $4, now() - interval '1 day', now() - interval '20 minutes', \
                        now() + interval '1 hour' WHERE $2 <> $3",
                &[id, w.owner.principal],
            )
            .await?;
            w.holds(&session(id)).await?;
        }
        for (sql, id) in [
            (
                "UPDATE sessions SET expires_at = now() - interval '1 second' \
                 WHERE org_id = $1 AND id = $3 AND $2 <> $3",
                past,
            ),
            (
                "UPDATE sessions SET last_seen_at = now() - interval '13 hours' \
                 WHERE org_id = $1 AND id = $3 AND $2 <> $3",
                idle,
            ),
        ] {
            w.exec(sql, &[id]).await?;
        }
        let gone = ErrorCode::Unauthenticated;
        for id in [past, idle, none] {
            w.refused_as(&session(id), gone, "compute", SESSION_ENDED)
                .await?;
        }
        // The session of someone else is not this owner's.
        let stranger = Owner {
            principal: Uuid::now_v7(),
            ..w.owner
        };
        let asked = w
            .access
            .still_rests(&stranger, w.compute, &session(live), RefusalRecord::Caller)
            .await?;
        assert_eq!(asked.map(|refused| refused.answer.code()), Some(gone));
        // Asking did not count as a use of it.
        let mut admin = w.db.connect_admin().await?;
        let untouched: bool = sqlx::query_scalar(
            "SELECT last_seen_at < now() - interval '19 minutes' FROM sessions WHERE id = $1",
        )
        .bind(live)
        .fetch_one(&mut admin)
        .await?;
        assert!(untouched);

        // The organization's own limit counts.
        w.exec(
            "INSERT INTO org_settings (org_id, key, value, set_by) \
             SELECT $1, 'session.idle_minutes', '15', $3 WHERE $2 <> $3",
            &[w.owner.principal],
        )
        .await?;
        w.refused_as(&session(live), gone, "compute", SESSION_ENDED)
            .await?;
        w.exec(
            "DELETE FROM org_settings WHERE org_id = $1 AND $2 <> $1",
            &[],
        )
        .await?;
        w.holds(&session(live)).await?;
        w.exec(
            "DELETE FROM sessions WHERE org_id = $1 AND id = $3 AND $2 <> $3",
            &[live],
        )
        .await?;
        w.refused_as(&session(live), gone, "compute", SESSION_ENDED)
            .await
    }

    #[tokio::test]
    async fn an_agents_call_follows_its_token_and_the_workspaces_settings() -> TestResult {
        let w = World::new().await?;
        let call = |jti: &str, client: &str, tool| RestsOn {
            agent: Some(AgentCall {
                jti: jti.to_owned(),
                client_id: client.to_owned(),
                tool,
            }),
            ..RestsOn::default()
        };
        w.exec(
            "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, issued_at, expires_at) \
             VALUES ($1, $2, 'live', $3, 'cli_1', now() - interval '2 hours', now() + interval '1 hour'), \
                    ($1, $2, 'past', $3, 'cli_1', now() - interval '2 hours', now() - interval '1 second')",
            &[w.owner.principal],
        )
        .await?;
        let run = call("live", CLIENT, "run_query");
        let explain = call("live", CLIENT, EXPLAIN);
        let sample = call("live", CLIENT, DESCRIBE_TABLE);
        w.holds(&run).await?;
        let (absent, denied) = (ErrorCode::NotFound, ErrorCode::PermissionDenied.as_str());
        for ended in [
            call("past", CLIENT, "run_query"),
            call("none", CLIENT, "run_query"),
            call("live", "cli_2", "run_query"),
        ] {
            w.refused_as(&ended, absent, "compute", TOKEN_ENDED).await?;
        }

        w.exec(
            "INSERT INTO workspace_agent_settings (org_id, workspace_id, mcp_data_tools) \
             VALUES ($1, $2, 'metadata_only')",
            &[],
        )
        .await?;
        w.holds(&explain).await?;
        for refused in [&run, &sample] {
            let code = w.refused(refused, RefusalRecord::Caller).await?;
            let code = code.ok_or("allowed")?;
            w.refused_as(refused, code, "compute", denied).await?;
        }
        w.exec(
            "UPDATE workspace_agent_settings SET mcp_data_tools = 'off' WHERE org_id = $1 AND workspace_id = $2",
            &[],
        )
        .await?;
        for refused in [&run, &sample, &explain] {
            assert!(w.refused(refused, RefusalRecord::Caller).await?.is_some());
        }
        w.exec(
            "UPDATE workspace_agent_settings SET mcp_data_tools = 'on', mcp_enabled = false \
             WHERE org_id = $1 AND workspace_id = $2",
            &[],
        )
        .await?;
        w.refused_as(&explain, absent, "compute", TOKEN_ENDED)
            .await?;
        w.exec(
            "UPDATE workspace_agent_settings SET mcp_enabled = true WHERE org_id = $1 AND workspace_id = $2",
            &[],
        )
        .await?;
        w.holds(&run).await?;
        // A revoke deletes the token's row.
        w.exec(
            "DELETE FROM mcp_token_ids WHERE org_id = $1 AND workspace_id = $2 AND jti = 'live'",
            &[],
        )
        .await?;
        w.refused_as(&run, absent, "compute", TOKEN_ENDED).await
    }

    #[tokio::test]
    async fn a_load_whose_volume_may_not_be_read_any_more_is_refused() -> TestResult {
        let w = World::new().await?;
        let (catalog, schema, volume) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let other = Uuid::now_v7();
        for (sql, binds) in [
            (
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                 VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
                vec![catalog, other],
            ),
            (
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
                vec![schema, catalog, other],
            ),
            (
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                      created_by) \
                 VALUES ($1, $2, $3, $4, 'volume', 'volume', 'v', 'v', $5, $5)",
                vec![volume, schema, other],
            ),
            (
                "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
                 VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
                vec![volume, other],
            ),
            (
                "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'schema', $3::uuid::text, 'USE', '', $5, $5), \
                        ($1, $2, gen_random_uuid(), 'volume', $4::uuid::text, 'READ', '', $5, $5)",
                vec![schema, volume, w.owner.principal],
            ),
        ] {
            w.exec(sql, &binds).await?;
        }
        let rests = RestsOn {
            volume: Some(volume),
            ..RestsOn::default()
        };
        w.holds(&rests).await?;
        w.exec(
            "DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 AND object_type = 'volume'",
            &[],
        )
        .await?;
        let denied = ErrorCode::PermissionDenied.as_str();
        w.refused_as(&rests, ErrorCode::NotFound, "volume", denied)
            .await
    }

    /// The three tools that run on a compute are refused here exactly as the server refuses a new call of them;
    /// `describe_table` only ever comes here for its rows, which the server refuses under any narrower setting.
    #[test]
    fn the_settings_refuse_what_the_server_refuses() -> TestResult {
        let vocabulary = Vocabulary::load()?;
        for setting in [DataTools::On, DataTools::MetadataOnly, DataTools::Off] {
            let settings = (true, setting.as_str().to_owned());
            for name in ["run_query", EXPLAIN, "explain_analyze"] {
                let Some(tool) = vocabulary.tool(name) else {
                    return Err(format!("no tool {name}").into());
                };
                assert_eq!(
                    agent_refused(Some(&settings), name).is_none(),
                    setting.allows(tool),
                    "{name}, {}",
                    setting.as_str()
                );
            }
            assert!(vocabulary.tool(DESCRIBE_TABLE).is_some());
            assert_eq!(
                agent_refused(Some(&settings), DESCRIBE_TABLE).is_none(),
                setting == DataTools::On
            );
        }
        Ok(())
    }
}
