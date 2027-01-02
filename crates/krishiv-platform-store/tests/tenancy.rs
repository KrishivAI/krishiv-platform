// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The wall on a real Postgres (`tenancy.md` section 9 rows 2 and 3): a transaction with no setting sees and
//! writes nothing; organization A neither reads nor changes B's rows, for every tenant table read from `pg_class`;
//! the application role cannot get around the policies. Also the first migration's functions and the migrator's
//! refusals.

use std::collections::BTreeSet;
use std::error::Error;

use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, Row};
use uuid::Uuid;

use krishiv_platform_store::migrate::{self, Release};
use krishiv_platform_store::outbox;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::catalog::{APP_KEEPS, POSITIONED, RELAY_COLUMNS};
use krishiv_platform_testkit::{TEST_RELEASE, TestDb, catalog};

type TestResult = Result<(), Box<dyn Error>>;

/// The SQLSTATE a statement failed with, or `None` when it passed or failed outside the database.
fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// The acquire timeout of a test's own store whose connections are refused: the refusal comes at once, so a short
/// wait keeps the test fast (sqlx's default is 30 s).
const SHORT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Insufficient privilege, and a row refused by a policy's check: the wall's own answer.
const DENIED: Option<&str> = Some("42501");

/// A statement over names read from the catalogs, each quoted as an identifier.
fn over(template: &str, table: &str, column: &str) -> AssertSqlSafe<String> {
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    AssertSqlSafe(
        template
            .replace("{table}", &quote(table))
            .replace("{col}", &quote(column)),
    )
}

/// An `UPDATE` of one table with an assignment from [`TENANT_TABLES`] (test text, not input).
fn update(table: &str, set: &str) -> AssertSqlSafe<String> {
    AssertSqlSafe(format!("UPDATE \"{table}\" SET {set}"))
}

/// A positioned table's content columns: every column but the relay's, the only ones the application role may
/// insert (`position_apply`).
async fn content_columns(
    conn: &mut PgConnection,
    table: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let cols = sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute \
         WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped AND attname <> ALL($2) \
           AND attgenerated = '' ORDER BY attnum",
    )
    .bind(table)
    .bind(RELAY_COLUMNS.to_vec())
    .fetch_all(&mut *conn)
    .await?;
    Ok(cols)
}

/// An `INSERT` of `cols` only, from a row as JSON (`$1`) with a new `id`, `subject_id`, `query_id`, `call_id` and
/// `event_key` (`$2`, so no key refuses it; a key the table lacks is ignored) and the tenancy column `org_col` set to
/// `$3` when it is not null (test text, not input).
fn insert_content(table: &str, cols: &[String], org_col: &str) -> AssertSqlSafe<String> {
    let list = cols
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    AssertSqlSafe(format!(
        "INSERT INTO \"{table}\" ({list}) SELECT {list} FROM json_populate_record(NULL::\"{table}\", \
         ($1::jsonb || jsonb_build_object('id', $2::uuid, 'subject_id', $2::uuid, 'query_id', $2::text, 'call_id', $2::text, \
         'event_key', $2::text, '{org_col}', coalesce($3::uuid, ($1::jsonb ->> '{org_col}')::uuid)))::json)"
    ))
}

/// Two organizations with one workspace each, made through the store's own entry points.
struct Fixture {
    db: TestDb,
    a: (Uuid, Uuid),
    b: (Uuid, Uuid),
    workspace_tables: BTreeSet<String>,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let a = (Uuid::new_v4(), Uuid::new_v4());
    let b = (Uuid::new_v4(), Uuid::new_v4());
    // Each organization's row is written inside its own settings: the cross-organization role writes nothing with
    // no holder set, and its `INSERT` on `organizations` is phase 4's.
    for (org, label) in [(a.0, "a"), (b.0, "b")] {
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(org)
            .bind(label)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    for ((org, ws), label) in [(a, "ws-a"), (b, "ws-b")] {
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(label)
        .execute(&mut *tx)
        .await?;
        // The API's tables (API0-2): an idempotency key and an organization operation, then a workspace one.
        let principal = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO idempotency_keys \
             (org_id, principal_id, key, request_hash, state, reservation_id, lease_until) \
             VALUES ($1, $2, 'k', sha256('x'), 'reserved', $3, now())",
        )
        .bind(org)
        .bind(principal)
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
        // The request points of a principal (PL3).
        sqlx::query(
            "INSERT INTO request_budgets (org_id, holder_id, full_at) VALUES ($1, $2, now())",
        )
        .bind(org)
        .bind(principal)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO org_operations (org_id, id, kind, target_type, target_id, created_by) \
             VALUES ($1, $2, 'test', 'workspace', $3, $4)",
        )
        .bind(org)
        .bind(Uuid::new_v4())
        .bind(ws)
        .bind(principal)
        .execute(&mut *tx)
        .await?;
        // An organization table of API1-2: one event of the organization, so the loop sees own rows.
        outbox::append(
            &mut tx,
            &outbox::NewEvent {
                id: Uuid::new_v4(),
                kind: "workspace.created".into(),
                workspace_id: None,
                subject_type: "workspace".into(),
                subject_id: ws,
                seq: 1,
                actor: "{}".into(),
                data: "{}".into(),
                schema: 1,
            },
        )
        .await?;
        sqlx::query(
            "INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position) \
             VALUES ($1, 'cmp-1', 'mem-1', 'events', '{\"generation\": 1, \"line\": 7}')",
        )
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO ingest_gaps (org_id, compute_id, member_id, stream, generation) \
             VALUES ($1, 'cmp-1', 'mem-1', 'events', 3)",
        )
        .bind(org)
        .execute(&mut *tx)
        .await?;
        for statement in [
            "INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) \
             VALUES ($1, now(), gen_random_uuid(), 'platform', 'workspace.create', 'allowed')",
            "INSERT INTO org_audit_denial_counts (org_id, key_hash, minute, key_level, principal_id) \
             VALUES ($1, sha256('p'::bytea), date_trunc('minute', now()), 'principal', 'p-1')",
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ($1, 'audit', 90, 'p-1')",
            "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ($1, gen_random_uuid(), 'case', 'p-1')",
            "INSERT INTO audit_digests (org_id, holder, day, row_count, sha256) \
             VALUES ($1, 'org', '2026-01-01', 0, sha256(''))",
            "INSERT INTO org_audit_exports (org_id, target, position) VALUES ($1, 'iceberg', 1)",
            "INSERT INTO vended_keys (org_id, at, key_id, principal_id, object_id, mode, prefix, expires_at, \
             support_id) VALUES ($1, now(), gen_random_uuid(), 'usr_1', 'vol_1', 'read', 'o/x/', \
             now() + interval '15 minutes', 'sup-1')",
        ] {
            sqlx::query(statement).bind(org).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by) \
             VALUES ($1, $2, $3, 'test', 'workspace', $2, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(Uuid::new_v4())
        .bind(principal)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             member_id, state, seq, ended_by) VALUES ($1, $2, 'cmp-1', 'ses-1', 'q-1', now(), 'mem-1', \
             'finished', 3, 'engine')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO query_errors (org_id, workspace_id, compute_id, session_id, query_id, owner_principal, \
             error_message) VALUES ($1, $2, 'cmp-1', 'ses-1', 'q-1', $3, 'refused')",
        )
        .bind(org)
        .bind(ws)
        .bind(principal)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, \
             state, seq) VALUES ($1, $2, 'cmp-1', 'ses-1', 'q-2', 'mem-1', 'running', 2)",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        for statement in [
            "INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, declared_keys) \
             VALUES ($1, $2, 'cmp-1', 'mem-1', '2026-12-13 10:00Z', '{}')",
            "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
             compute_size, billable, attribution, quantity_us) \
             VALUES ($1, $2, '2026-12-13 10:00Z', 'cmp-1', 'c', 'mem-1', 'small', true, 'idle', 1)",
            "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
             quantity_us, final_us) VALUES ($1, $2, 'workspace', '', '2026-12-13', 'small', 4, 1, 1)",
            "INSERT INTO cost_tag_values (org_id, workspace_id, month, key, value, source, counted) \
             VALUES ($1, $2, '2026-12-01', 'project', 'apollo', 'client', true)",
            "INSERT INTO usage_late_records (org_id, workspace_id, compute_id, session_id, query_id, ended_at) \
             VALUES ($1, $2, 'cmp-1', 's', 'q', '2026-12-13 10:00Z')",
            "INSERT INTO budgets (org_id, workspace_id, id, name, dimension, value, unit, amount, thresholds, forecast, \
             anomaly, created_by) VALUES ($1, $2, gen_random_uuid(), 'all', 'workspace', '', 'core_hours', 100, \
             '{50,80,100}', true, true, gen_random_uuid())",
            "INSERT INTO budget_alerts (org_id, workspace_id, budget_id, month, kind, level) \
             SELECT org_id, workspace_id, id, '2026-12-01', 'threshold', '50' FROM budgets \
             WHERE org_id = $1 AND workspace_id = $2",
            "INSERT INTO budget_stops (org_id, workspace_id, budget_id, month, spent, amount, include_jobs, dimension, \
             value) SELECT org_id, workspace_id, id, '2026-12-01', 1, amount, include_jobs, dimension, value \
             FROM budgets WHERE org_id = $1 AND workspace_id = $2",
            "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome) \
             VALUES ($1, $2, now(), gen_random_uuid(), 'platform', 'job.create', 'allowed')",
            "INSERT INTO agent_activity (org_id, workspace_id, event_time, call_id, principal_id, principal_kind, \
             surface, tool, tool_class, vocabulary_version, inputs_redacted, outcome, latency_ms, support_id) \
             VALUES ($1, $2, now(), 'c-1', 'p-1', 'agent', 'platform_mcp', 'server_status', 'read', 'v1', '{}', \
             'ok', 1, 's-1')",
            "INSERT INTO audit_denial_counts (org_id, workspace_id, key_hash, minute, key_level, name) \
             VALUES ($1, $2, sha256('n'::bytea), date_trunc('minute', now()), 'workspace_name', 'ws')",
            "INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
             VALUES ($1, $2, 'history', 30, 'p-1')",
            "INSERT INTO system_exports (org_id, workspace_id, table_name, position) \
             VALUES ($1, $2, 'query_history', 1)",
            "INSERT INTO query_diagnoses (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             history_order, cause, rule, rules_version, facts) \
             VALUES ($1, $2, 'cmp-1', 'ses-1', 'q-1', now(), 1, 'unknown', 'none', 1, '{}')",
            "INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             due_at) VALUES ($1, $2, 'cmp-1', 'ses-1', 'q-1', now(), now())",
            "INSERT INTO query_diagnoses_first_pass (org_id, workspace_id) VALUES ($1, $2)",
            "INSERT INTO lineage_events (org_id, workspace_id, id, at, day, kind, event_source, event_key, \
             source_node, source_kind, source_text, target_node, target_kind, target_text, principal_id, \
             principal_kind, is_copy) VALUES ($1, $2, gen_random_uuid(), now(), \
             date_trunc('day', now(), 'UTC'), 'ingest', 'ingest', 'k', 'path:a', 'path', 'a', 'path:b', 'path', \
             'b', 'p-1', 'service', false)",
            "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, \
             target_kind, first_seen_at, last_seen_at, event_count, last_event_id, last_principal_id) \
             VALUES ($1, $2, 'path:a', 'path:b', 'ingest', 'path', 'path', now(), now(), 1, gen_random_uuid(), 'p-1')",
            "INSERT INTO alert_rules (org_id, workspace_id, id, name, kind, params, created_by) \
             VALUES ($1, $2, 'alr_00000000000000000000000001', 'r', 'query_long', '{\"seconds\": 600}', 'p-1')",
            "INSERT INTO alert_rule_state (org_id, workspace_id, rule_id) \
             VALUES ($1, $2, 'alr_00000000000000000000000001')",
            "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
             subject_id, figures) VALUES ($1, $2, 'alr_00000000000000000000000001', 'r', 'query_long', now(), \
             'query', 'cmp-1/ses-1/q-1', '{}')",
        ] {
            sqlx::query(statement)
                .bind(org)
                .bind(ws)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        // Identity and access (SH1-1): a person and a team with a row in every organization table, then the
        // person's rows in every workspace table. The catalog (CT-T1): a held old name of the workspace, then in the
        // workspace a catalog, a schema and one object of each phase-1 kind with its kind row, the volume's with a
        // file, a handle and a version (CT-T5); and the computes (CM-T1): in the workspace a compute with a member,
        // an interval and an event.
        let ids = |template: &str| {
            AssertSqlSafe(
                template
                    .replace("{org}", &format!("'{org}'"))
                    .replace("{ws}", &format!("'{ws}'"))
                    .replace("{p}", &format!("'{principal}'"))
                    .replace("{t}", &format!("'{}'", Uuid::new_v4())),
            )
        };
        let mut tx = db.store.organization(org).await?;
        (&mut *tx).execute(ids(IDENTITY_ORG_ROWS)).await?;
        (&mut *tx).execute(ids(AGENT_ORG_ROWS)).await?;
        (&mut *tx).execute(ids(CATALOG_ORG_ROWS)).await?;
        (&mut *tx).execute(ids(SECRETS_ORG_ROWS)).await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        (&mut *tx).execute(ids(IDENTITY_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(CATALOG_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(SECRETS_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(COMPUTE_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(AGENT_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(DASHBOARD_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(JOBS_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(PIPELINES_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(SANDBOX_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(PROJECT_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(NOTEBOOK_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(WEBHOOK_WORKSPACE_ROWS)).await?;
        (&mut *tx).execute(ids(GIT_WORKSPACE_ROWS)).await?;
        tx.commit().await?;
    }
    let workspace_tables = workspace_tables(&db).await?;
    Ok(Fixture {
        db,
        a,
        b,
        workspace_tables,
    })
}

/// One row of every organization table of identity and access (SH1-1): `{p}` a person, `{t}` a team.
const IDENTITY_ORG_ROWS: &str = "\
    INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
    VALUES ({org}, {p}, 'person', 'P', 'p', 'P@example.com', 'p@example.com'), \
           ({org}, {t}, 'team', 'T', 't', NULL, NULL); \
    INSERT INTO team_members (org_id, team_id, principal_id) VALUES ({org}, {t}, {p}); \
    INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
    VALUES ({org}, gen_random_uuid(), {p}, 'password', '\\x00'); \
    INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
    VALUES ({org}, gen_random_uuid(), 'idp', 'https://idp.example', 'c', 'secret/c'); \
    INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) \
    VALUES ({org}, 'https://idp.example', 's', {p}); \
    INSERT INTO sessions (org_id, id, hash, principal_id, expires_at) \
    VALUES ({org}, gen_random_uuid(), sha256('s'), {p}, now() + interval '1 hour'); \
    INSERT INTO sign_in_steps (org_id, hash, principal_id, expires_at) \
    VALUES ({org}, sha256('k'), {p}, now() + interval '5 minutes'); \
    INSERT INTO passkey_ceremonies (org_id, id, kind, principal_id, state, expires_at) \
    VALUES ({org}, gen_random_uuid(), 'register', {p}, '{}', now() + interval '5 minutes'); \
    INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, expires_at) \
    VALUES ({org}, gen_random_uuid(), sha256('t'), 'kp_', 'personal', {p}, 'n', now() + interval '1 day'); \
    INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, created_by) \
    VALUES ({org}, gen_random_uuid(), {p}, 'github', 'https://token.actions.githubusercontent.com', '{}', {p}); \
    INSERT INTO device_requests (org_id, id, device_hash, user_hash, client_name, expires_at) \
    VALUES ({org}, gen_random_uuid(), sha256('d'), sha256('u'), 'krishiv', now() + interval '10 minutes'); \
    INSERT INTO flags (org_id, key, owner_id) VALUES ({org}, 'console.x', {p}); \
    INSERT INTO flag_rules (org_id, flag_key, value) VALUES ({org}, 'console.x', 'true'); \
    INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
    VALUES ({org}, gen_random_uuid(), 'team', 'x', 'MANAGE', '', {p}, {p}); \
    INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ({org}, {p}, 'org_admin', {p}); \
    INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
    VALUES ({org}, sha256('i'), 'invite', {p}, {p}, now() + interval '7 days'); \
    INSERT INTO org_mail (org_id, host, port, encryption, from_address, from_name) \
    VALUES ({org}, 'mail.example', 25, 'none', 'a@example.com', ''); \
    INSERT INTO org_settings (org_id, key, value) VALUES ({org}, 'sign_in.methods', 'password_and_second_step'); \
    WITH c AS (INSERT INTO oauth_clients (org_id, id, name, redirect_uris) \
               VALUES ({org}, gen_random_uuid(), 'c', ARRAY['http://127.0.0.1/cb']) RETURNING id), \
         s AS (INSERT INTO oauth_consents (org_id, id, client_id, workspace_id, principal_id, redirect_uri, \
                                           challenge, code_hash, expires_at) \
               SELECT {org}, gen_random_uuid(), id, {ws}, {p}, 'http://127.0.0.1/cb', \
                      'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM', sha256('c'), now() + interval '1 minute' \
               FROM c RETURNING id) \
    INSERT INTO oauth_refresh_tokens (org_id, token_hash, consent_id) SELECT {org}, sha256('r'), id FROM s; \
    INSERT INTO org_quotas (org_id, id, quota, limit_value, unit) \
    VALUES ({org}, gen_random_uuid(), 'compute_vcpus', 8, 'vcpus'); \
    INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) \
    VALUES ({org}, gen_random_uuid(), {p}, 'credential.enrolled', 'credential', 'x')";

/// One row of every workspace table of identity, access and tenancy (SH1-1), the person `{p}`'s.
const IDENTITY_WORKSPACE_ROWS: &str = "\
    INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ({org}, {ws}, {p}, {p}); \
    INSERT INTO member_preferences (org_id, workspace_id, principal_id, key, value) \
    VALUES ({org}, {ws}, {p}, 'onboarding.dismissed', 'true'); \
    INSERT INTO compute_policies (org_id, workspace_id, id, subject_id, subject_kind) \
    VALUES ({org}, {ws}, gen_random_uuid(), {p}, 'person'); \
    INSERT INTO maintenance_policies (org_id, workspace_id, id, expiry_keep_days) \
    VALUES ({org}, {ws}, gen_random_uuid(), 30); \
    INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'workspace', 'x', 'CREATE', 'compute', {p}, {p}); \
    INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id) VALUES ({org}, {ws}, 'workspace', 'x'); \
    INSERT INTO workspace_permission_versions (org_id, workspace_id) VALUES ({org}, {ws}); \
    INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
    VALUES ({org}, {ws}, {p}, 'admin', {p}); \
    INSERT INTO workspace_settings (org_id, workspace_id, key, value) VALUES ({org}, {ws}, 'run_code', 'off'); \
    WITH t AS (INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'pii', 'pii', {p}, {p}) RETURNING id) \
    INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, assigned_by) \
    SELECT {org}, {ws}, gen_random_uuid(), id, 'catalog', 'x', {p} FROM t; \
    INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'mask', 'NULL', owner_id FROM tags; \
    INSERT INTO certifications (org_id, workspace_id, object_type, object_id, status, note, certified_by) \
    VALUES ({org}, {ws}, 'table', 'x', 'certified', 'n', {p}); \
    INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
    VALUES ({org}, {ws}, 'j', {p}, 'c', now() + interval '5 minutes'); \
    INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
    VALUES ({org}, {ws}, gen_random_uuid(), {p}, 'job', 'x', ARRAY['READ'])";

/// The secrets' store's organization table: the organization's active key, version 1 (opaque wrapped bytes).
const SECRETS_ORG_ROWS: &str = "\
    INSERT INTO org_keys (org_id, version, state, root_key_ref, wrapped) \
    VALUES ({org}, 1, 'active', 'file:rk_test', decode(repeat('00', 28), 'hex'))";

/// One row of every workspace table of the secrets' store: a `secret` object in the catalog's schema, its kind row
/// and one version under the organization key of [`SECRETS_ORG_ROWS`]. Runs after [`CATALOG_WORKSPACE_ROWS`].
const SECRETS_WORKSPACE_ROWS: &str = "\
    INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'secret', 'secret', 's', 's', {p}, {p} FROM schemas; \
    INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) \
    SELECT org_id, workspace_id, id, 'generic', 1, {p} FROM objects WHERE kind = 'secret'; \
    INSERT INTO secret_versions (org_id, workspace_id, secret_id, version, kind, org_key_version, dk_nonce, dk, \
                                 value_nonce, ct, created_by) \
    SELECT org_id, workspace_id, object_id, 1, 'generic', 1, decode(repeat('00', 12), 'hex'), \
           decode(repeat('00', 48), 'hex'), decode(repeat('00', 12), 'hex'), decode(repeat('00', 17), 'hex'), {p} \
    FROM secrets";

/// One row of every workspace table of the sandbox manager.
const SANDBOX_WORKSPACE_ROWS: &str = "\
    INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, cpu_millis, \
        memory_bytes, disk_bytes, network_policy, lease_until, hard_limit_at) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'session', {p}, '{}', 1, 1, 1, '{}', now(), now()); \
    INSERT INTO sandbox_intervals (org_id, workspace_id, sandbox_id, profile, cpu_millis, memory_bytes, \
        disk_bytes, started_at) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'session', 1, 1, 1, now())";

/// One row of every workspace table of the dashboards module, owned by the principal `{p}`.
const DASHBOARD_WORKSPACE_ROWS: &str = "\
    INSERT INTO saved_queries (org_id, workspace_id, id, name, document, created_by) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'w', '{}', {p}); \
    INSERT INTO dashboards (org_id, workspace_id, id, name, document, created_by) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'w', '{}', {p}); \
    INSERT INTO object_versions (org_id, workspace_id, kind, object_id, n, document, author) \
    VALUES ({org}, {ws}, 'dashboard', gen_random_uuid(), 1, '{}', {p}); \
    WITH a AS (INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, \
                                   query_version, created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'w', '{}', {p}, gen_random_uuid(), '{}', 1, {p}) RETURNING id), \
         s AS (INSERT INTO alert_states (org_id, workspace_id, alert_id) SELECT {org}, {ws}, id FROM a) \
    INSERT INTO alert_evaluations (org_id, workspace_id, alert_id, id, alert_version, state, started_at, ended_at) \
    SELECT {org}, {ws}, id, gen_random_uuid(), 1, 'ok', now(), now() FROM a";

/// One row of each webhook table, the endpoint owned by the principal `{p}`.
const WEBHOOK_WORKSPACE_ROWS: &str = "\
    INSERT INTO webhook_endpoints (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, \
    position, owner_id) \
    VALUES ({org}, {ws}, {ws}, 'w', 'w', 'https://w', '{run.finished}', 'env:W', 0, {p}); \
    INSERT INTO webhook_deliveries (org_id, workspace_id, endpoint_id, event_id, attempt, duration_ms) \
    VALUES ({org}, {ws}, {ws}, gen_random_uuid(), 1, 1)";

/// The catalog's organization table (CT-T1): an old name of the workspace `{ws}`, held 90 days.
const CATALOG_ORG_ROWS: &str = "\
    INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until) \
    VALUES ({org}, {ws}, 'old', now() + interval '90 days')";

/// One row of every workspace table of the catalog (CT-T1, branches C2) and of the sample install (AO1-5), owned by the
/// principal `{p}`.
const CATALOG_WORKSPACE_ROWS: &str = "\
    WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'w', 'w', 'managed', 'workspace', {p}, {p}) RETURNING id), \
         s AS (INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
               SELECT {org}, {ws}, gen_random_uuid(), id, 'shared', 'shared', {p}, {p} FROM c RETURNING id) \
    INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
    SELECT {org}, {ws}, gen_random_uuid(), s.id, k.kind, k.ns, k.kind, k.kind, {p}, {p} \
    FROM s, (VALUES ('table', 'relation'), ('view', 'relation'), ('function', 'function'), ('volume', 'volume'), \
                  ('metric_view', 'relation')) \
            AS k (kind, ns); \
    INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
    SELECT org_id, workspace_id, id, 'iceberg', 's3://x/t', true, {p} FROM objects WHERE kind = 'table'; \
    INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
    SELECT org_id, workspace_id, id, '{\"spark\": \"SELECT 1\"}', {p} FROM objects WHERE kind = 'view'; \
    INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind) \
    SELECT org_id, workspace_id, view_id, 1, 'path:a', 'path' FROM lineage_views; \
    INSERT INTO metric_views (org_id, workspace_id, object_id, yaml, spec_version, source_type, source_text, \
                              resolved_in, parse_options, fields, schema_json, created_by_statement, created_by) \
    SELECT org_id, workspace_id, id, 'x', '0.1', 'sql', 'SELECT 1', '{}', '{}', '{\"dimensions\": [], \"measures\": []}', \
           '{}', gen_random_uuid(), {p} FROM objects WHERE kind = 'metric_view'; \
    INSERT INTO functions (org_id, workspace_id, object_id, language, signature, body, created_by) \
    SELECT org_id, workspace_id, id, 'sql', '{}', '1', {p} FROM objects WHERE kind = 'function'; \
    INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, owner_id, database_identity, created_by) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'shop', 'shop', 'postgres', {p}, 'db.example.com:5432/shop', {p}); \
    INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'shop', 'watched', 'active', created_by FROM connections \
    WHERE org_id = {org} AND workspace_id = {ws}; \
    INSERT INTO connection_tasks (org_id, workspace_id, id, connection_id, kind, options, slot, secret_id, \
                                  secret_version, connection_version, deadline, created_by) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'test', '{}', 'password', gen_random_uuid(), 1, 1, now(), \
           created_by FROM connections WHERE org_id = {org} AND workspace_id = {ws}; \
    WITH c AS (INSERT INTO storage_credentials (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, \
                                                created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'lake', 'lake', 'aws', '{}', {p}, {p}) RETURNING id) \
    INSERT INTO external_locations (org_id, workspace_id, id, name, name_key, url, credential_id, owner_id, created_by) \
    SELECT {org}, {ws}, gen_random_uuid(), 'landing', 'landing', 's3://x/landing', id, {p}, {p} FROM c; \
    INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, created_by) \
    SELECT org_id, workspace_id, id, 'managed', 's3://x/v', {p} FROM objects WHERE kind = 'volume'; \
    INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token) \
    SELECT org_id, workspace_id, gen_random_uuid(), object_id, 'a.csv', gen_random_uuid() FROM volumes; \
    INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, if_version, staging_key, \
                                    expires_at, created_by) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, {p}, version_token, 'v/x/.staging/h', now(), {p} \
    FROM volume_files; \
    INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 1, 'outside', true, 'copied', 'v/x/a.csv' \
    FROM volume_files; \
    INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, committed_by) \
    SELECT org_id, workspace_id, id, 1, 's3://x/t/m', {p} FROM objects WHERE kind = 'table'; \
    INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version) \
    SELECT org_id, workspace_id, id, 1, 1, 2 FROM objects WHERE kind = 'table'; \
    INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'expiry', now() FROM objects WHERE kind = 'table'; \
    INSERT INTO table_scan_stats (org_id, workspace_id, table_id, day, scans) \
    SELECT org_id, workspace_id, id, current_date, 1 FROM objects WHERE kind = 'table'; \
    INSERT INTO table_quality_state (org_id, workspace_id, table_id, muted_at) \
    SELECT org_id, workspace_id, id, now() FROM objects WHERE kind = 'table'; \
    INSERT INTO table_loads (org_id, workspace_id, table_id, first_at, last_at, commits) \
    SELECT org_id, workspace_id, id, now(), now(), 1 FROM objects WHERE kind = 'table'; \
    INSERT INTO refused_commits (org_id, workspace_id, table_id, metadata_location, reason) \
    SELECT org_id, workspace_id, id, 's3://x/t/r', 'dismissed' FROM objects WHERE kind = 'table'; \
    INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, created_by, expires_at) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'dev', 'dev', 'workspace', {p}, now() + interval '1 day'); \
    INSERT INTO branch_tables (org_id, workspace_id, branch_id, table_id, base_metadata_location) \
    SELECT b.org_id, b.workspace_id, b.id, t.object_id, 's3://x/t/m' FROM branches b, tables t; \
    INSERT INTO schema_byte_deltas (org_id, workspace_id, id, schema_id, bytes, source) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 1, 'commit' FROM schemas; \
    INSERT INTO quotas (org_id, workspace_id, id, quota, limit_value, unit) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'personal_storage', 1, 'bytes'); \
    INSERT INTO quota_usage (org_id, workspace_id, quota, holder_id, in_use, state) \
    VALUES ({org}, {ws}, 'personal_storage', {p}, 1, 'ok'); \
    INSERT INTO sample_installs (org_id, workspace_id, state, operation_id, created_by) \
    VALUES ({org}, {ws}, 'installing', gen_random_uuid(), {p})";

/// One row of every workspace table of the computes (CM-T1, the claim CM-T4, a statement HQ1-1, a wake RT-T2, the
/// workspace's MCP compute CM-T11), owned by `{p}`.
const COMPUTE_WORKSPACE_ROWS: &str = "\
    WITH c AS (INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
                                     spark_version, owner_principal, created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'default', 'default', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', \
                       'sql', 'local', '4.1', {p}, {p}) RETURNING id), \
         k AS (INSERT INTO compute_claims (org_id, workspace_id, compute_id) SELECT {org}, {ws}, id FROM c), \
         r AS (INSERT INTO router_rows (org_id, workspace_id, compute_id, name, content, version) \
               SELECT {org}, {ws}, id, 'w', '{}', 1 FROM c), \
         h AS (INSERT INTO router_changes (org_id, workspace_id, version, name) VALUES ({org}, {ws}, 1, 'w')), \
         s AS (INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, \
                                               session_id, operation_id, idempotency_key, request_hash, expires_at) \
               SELECT {org}, {ws}, gen_random_uuid(), {p}, 'console', id, gen_random_uuid(), gen_random_uuid(), 'k', \
                      decode(repeat('00', 32), 'hex'), now() FROM c), \
         m AS (INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, accepts_new) \
               SELECT {org}, {ws}, gen_random_uuid(), id, 'small', 'start', true FROM c RETURNING id, compute_id), \
         i AS (INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
                                              started_at, billable, bill_reason, start_kind, start_path) \
               SELECT {org}, {ws}, gen_random_uuid(), compute_id, 'default', id, 'small', now(), true, 'normal', \
                      'person', 'cold' FROM m) \
    INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, message, \
                                actor, at) \
    SELECT {org}, {ws}, gen_random_uuid(), compute_id, 'default', id, 1, 'Starting', 'x', 'platform', now() FROM m; \
    INSERT INTO compute_wakes (org_id, workspace_id, id, compute_id, source_addr, started) \
    SELECT {org}, {ws}, gen_random_uuid(), id, '192.0.2.1', true FROM computes \
    WHERE org_id = {org} AND workspace_id = {ws}; \
    INSERT INTO compute_report_tokens (org_id, workspace_id, compute_id, id, token_hash, created_by) \
    SELECT {org}, {ws}, id, gen_random_uuid(), sha256(uuid_send(id)), {p} FROM computes \
    WHERE org_id = {org} AND workspace_id = {ws}; \
    INSERT INTO compute_report_positions (org_id, workspace_id, compute_id, ring, segment, byte_offset) \
    SELECT {org}, {ws}, id, 'r', 0, 0 FROM computes WHERE org_id = {org} AND workspace_id = {ws}; \
    INSERT INTO compute_report_state (org_id, workspace_id, compute_id, day, hour_started_at) \
    SELECT {org}, {ws}, id, current_date, now() FROM computes WHERE org_id = {org} AND workspace_id = {ws}; \
    INSERT INTO compute_auto_decisions (org_id, workspace_id, id, compute_id, decided_at, knob, from_value, \
                                        to_value, reason) \
    SELECT {org}, {ws}, gen_random_uuid(), id, now(), 'idle_timeout', 600, 450, 'idle_unused' FROM computes \
    WHERE org_id = {org} AND workspace_id = {ws}; \
    INSERT INTO workspace_agent_settings (org_id, workspace_id, default_mcp_compute_id) \
    SELECT {org}, {ws}, id FROM computes WHERE org_id = {org} AND workspace_id = {ws} LIMIT 1; \
    INSERT INTO session_grants (org_id, workspace_id, member_id, session_id, id_sha256, principal_id) \
    SELECT {org}, {ws}, id, repeat('s', 22), decode(repeat('00', 32), 'hex'), {p} FROM compute_members \
    WHERE org_id = {org} AND workspace_id = {ws}; \
    WITH a AS (INSERT INTO network_allowlists (org_id, workspace_id, id, mode, updated_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'allowlist', gen_random_uuid()) RETURNING id) \
    INSERT INTO network_allowlist_entries (org_id, workspace_id, allowlist_id, cidr, created_by) \
    SELECT {org}, {ws}, id, '192.0.2.0/24', gen_random_uuid() FROM a; \
    INSERT INTO router_count_receipts (org_id, workspace_id, router_id, incarnation, minute, key_hash) \
    VALUES ({org}, {ws}, 'r', 1, date_trunc('minute', now()), decode(repeat('00', 32), 'hex')); \
    INSERT INTO router_bytes (org_id, workspace_id, id, period_start, copy_id, incarnation, compute_id, path, \
                              bytes_in, bytes_out, connections) \
    VALUES ({org}, {ws}, repeat('0', 32), to_timestamp(0), 'r', 1, gen_random_uuid(), 'public', 1, 1, 1); \
    INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at) \
    VALUES ({org}, {ws}, gen_random_uuid(), {p}, gen_random_uuid(), 't', now() + interval '1 day'); \
    INSERT INTO result_share_people (org_id, workspace_id, share_id, principal) \
    SELECT org_id, workspace_id, id, gen_random_uuid() FROM result_shares \
    WHERE org_id = {org} AND workspace_id = {ws}";

/// One row of every workspace table of the jobs module: a job with a version and a trigger, and
/// a run with an attempt, a task value and an event, owned by `{p}`.
const JOBS_WORKSPACE_ROWS: &str = "\
    WITH j AS (INSERT INTO jobs (org_id, workspace_id, id, name, name_key, owner_principal, run_as_principal, \
                                 created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'nightly', 'nightly', {p}, {p}, {p}) RETURNING id), \
         v AS (INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, \
                                         source, created_by) \
               SELECT {org}, {ws}, gen_random_uuid(), id, 1, '{}', decode('00', 'hex'), 'api', {p} FROM j \
               RETURNING id, job_id), \
         t AS (INSERT INTO job_triggers (org_id, workspace_id, id, job_id, kind, spec, created_by) \
               SELECT {org}, {ws}, gen_random_uuid(), id, 'cron', '{}', {p} FROM j), \
         r AS (INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                                 run_as_principal) \
               SELECT {org}, {ws}, gen_random_uuid(), job_id, 'nightly', id, 'queued', 'manual', {p} FROM v \
               RETURNING id, job_version_id), \
         a AS (INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                          task_kind, job_version_id) \
               SELECT {org}, {ws}, id, 'a', 0, 1, 'pending', 'sql', job_version_id FROM r), \
         tv AS (INSERT INTO task_values (org_id, workspace_id, run_id, task_key, name, value, attempt) \
                SELECT {org}, {ws}, id, 'a', 'n', '1', 1 FROM r), \
         il AS (INSERT INTO ingest_loads (org_id, workspace_id, table_id, connection_id, remote, number, mode, \
                                          replaces, run_id) \
                SELECT {org}, {ws}, gen_random_uuid(), gen_random_uuid(), 'public.t', 1, 'full', true, id FROM r), \
         bf AS (INSERT INTO backfills (org_id, workspace_id, id, job_id, job_name, job_version_id, actor_principal, \
                                       run_as_principal, operation_id, state, start_at, end_at, step, time_zone, \
                                       max_concurrency, skip_succeeded, succeeded_steps, parameters) \
                SELECT {org}, {ws}, gen_random_uuid(), job_id, 'nightly', id, {p}, {p}, gen_random_uuid(), 'running', \
                       now(), now() + interval '1 day', '1d', 'UTC', 1, false, 0, '{}' FROM v) \
    INSERT INTO job_run_events (org_id, workspace_id, run_id, seq, kind) \
    SELECT {org}, {ws}, id, 1, 'run.state' FROM r";

/// One row of every table of the pipelines module: a pipeline with its version, a file, its folder, a
/// dataset's source, a trigger, a run with what it did and its first event, a dataset with its hold and its use of
/// a day, and an open check, owned by `{p}`.
const PIPELINES_WORKSPACE_ROWS: &str = "\
    WITH n AS (SELECT gen_random_uuid() AS pipeline, gen_random_uuid() AS version), \
         p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                      current_version_id, created_by) \
               SELECT {org}, {ws}, pipeline, 'daily', 'daily', {p}, 's3://b/' || pipeline, version, {p} FROM n), \
         v AS (INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, \
                                              created_by) \
               SELECT {org}, {ws}, version, pipeline, 1, '[]', 'api', {p} FROM n), \
         f AS (INSERT INTO pipeline_files (org_id, workspace_id, hash, bytes, size) \
               VALUES ({org}, {ws}, sha256('x'), 'x', 1)), \
         s AS (INSERT INTO dataset_sources (org_id, workspace_id, id, pipeline_id, dataset_id, dataset_name, \
                                            source_name, version) \
               SELECT {org}, {ws}, gen_random_uuid(), pipeline, gen_random_uuid(), 'd', 's', 1 FROM n), \
         u AS (INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
                                    request_id) \
               SELECT {org}, {ws}, pipeline, pipeline, gen_random_uuid(), 'manual', {p}, gen_random_uuid() FROM n), \
         ua AS (INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, \
                                         compute_id, compute_generation) \
               SELECT {org}, {ws}, pipeline, pipeline, gen_random_uuid(), 1, gen_random_uuid(), 1 FROM n), \
         pll AS (INSERT INTO pipeline_leases (org_id, workspace_id, pipeline_id) \
               SELECT {org}, {ws}, pipeline FROM n), \
         t AS (INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, state) \
               SELECT {org}, {ws}, pipeline, 'd', 'queued' FROM n), \
         d AS (INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind) \
               SELECT {org}, {ws}, pipeline, pipeline, 'd', 'materialized_view' FROM n), \
         h AS (INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id) \
               SELECT {org}, {ws}, pipeline, pipeline FROM n), \
         y AS (INSERT INTO dataset_usage_daily (org_id, workspace_id, dataset_id, day) \
               SELECT {org}, {ws}, pipeline, current_date FROM n), \
         k AS (INSERT INTO check_results (org_id, workspace_id, update_id, dataset_name, check_name, action, scope) \
               SELECT {org}, {ws}, pipeline, 'd', 'c', 'warn', 'table' FROM n), \
         g AS (INSERT INTO pipeline_triggers (org_id, workspace_id, id, pipeline_id, kind, spec, created_by) \
               SELECT {org}, {ws}, gen_random_uuid(), pipeline, 'target_lag', '{}', {p} FROM n), \
         e AS (INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source) \
               SELECT {org}, {ws}, pipeline, 1, 'update.state', 'platform' FROM n), \
         c AS (INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) \
               SELECT {org}, {ws}, pipeline, gen_random_uuid(), {p}, now() FROM n) \
    INSERT INTO pipeline_storage_claims (org_id, storage_uri, pipeline_workspace_id, pipeline_id) \
    SELECT {org}, 's3://b/' || pipeline, {ws}, pipeline FROM n";

/// One row of every organization table of the agents module: an agent owned by `{p}`.
const AGENT_ORG_ROWS: &str = "\
    WITH p AS (INSERT INTO principals (org_id, id, kind, name, name_key) \
               VALUES ({org}, gen_random_uuid(), 'agent', 'report', 'report') RETURNING id), \
         a AS (INSERT INTO agents (org_id, id, name_key, owner_id, purpose, created_by) \
               SELECT {org}, id, 'report', {p}, 'x', {p} FROM p RETURNING id), \
         c AS (INSERT INTO agent_credentials (org_id, id, agent_id, client_id, secret_hash, created_by, expires_at) \
               SELECT {org}, gen_random_uuid(), id, 'c', sha256('s'), {p}, now() + interval '1 day' FROM a) \
    INSERT INTO agent_suspensions (org_id, id, agent_id, cause, suspended_as, suspended_by, tokens_end_at) \
    SELECT {org}, gen_random_uuid(), id, 'request', 'owner', {p}, now() FROM a";

/// One row of every workspace table of the agents module, for the organization's agent.
const AGENT_WORKSPACE_ROWS: &str = "\
    INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, set_by) \
    SELECT {org}, {ws}, id, {p} FROM agents WHERE org_id = {org}; \
    INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, target, \
                           object_type, object_id, verb, payload, payload_sha256, payload_bytes, expires_at) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'api', {p}, 'report', 'mcp', 'x', 'pause_job', 'job', 'x', 'MANAGE', \
            '{}', sha256('{}'), 2, now() + interval '1 day'); \
    INSERT INTO context_items (org_id, workspace_id, id, kind, name, name_key, document, source, created_by) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'term', 'w', 'w', '{}', 'glossary', {p})";

/// One row of every table of the project deployments, deployed by `{p}`: a shared target with a plan, and a
/// deployment of one resource.
const PROJECT_WORKSPACE_ROWS: &str = "\
    INSERT INTO project_storage (org_id, workspace_id) VALUES ({org}, {ws}); \
    INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) \
    VALUES ({org}, {ws}, sha256('tar'), 'tar', 3), ({org}, {ws}, sha256('set'), 'set', 3); \
    INSERT INTO project_suffixes (org_id, workspace_id, person_id, suffix) VALUES ({org}, {ws}, {p}, 'p'); \
    INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'sales', {p}, sha256('tar')); \
    WITH j AS (INSERT INTO projects (org_id, workspace_id, id, name, created_by) \
               VALUES ({org}, {ws}, gen_random_uuid(), 'sales', {p}) RETURNING id), \
         n AS (INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by) \
               SELECT {org}, {ws}, gen_random_uuid(), id, 'staging', false, {p} FROM j RETURNING id) \
    INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
    SELECT {org}, {ws}, gen_random_uuid(), id, false, {p} FROM n; \
    INSERT INTO project_deployments (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, deployed_by) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, sha256('tar'), sha256('set'), {p} FROM project_targets; \
    INSERT INTO project_plans (org_id, workspace_id, id, target_id, bundle_hash, resolved_hash, changes, drift, \
                               made_by, expires_at) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, sha256('tar'), sha256('set'), '[]', '[]', {p}, now() \
    FROM project_targets; \
    INSERT INTO project_deployment_resources (org_id, workspace_id, deployment_id, address, turn, action, \
                                              seen_version, drift) \
    SELECT org_id, workspace_id, id, 'job/load', 0, 'create', '', '[]' FROM project_deployments; \
    INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, address, hold, applied) \
    SELECT org_id, workspace_id, 'job', gen_random_uuid(), id, 'job/load', 'declared', '{}' FROM project_targets";

/// One row of every notebook table (NB2-1): `{p}` a person of the organization.
const NOTEBOOK_WORKSPACE_ROWS: &str = "\
    INSERT INTO notebook_sessions (org_id, workspace_id, id, person_id, file_id, compute_id) \
    VALUES ({org}, {ws}, gen_random_uuid(), {p}, gen_random_uuid(), gen_random_uuid()); \
    INSERT INTO notebook_kernels (org_id, workspace_id, id, session_id, file_id, person_id, language, kernel_no) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, file_id, person_id, 'python', 1 FROM notebook_sessions; \
    INSERT INTO notebook_presence (org_id, workspace_id, file_id) VALUES ({org}, {ws}, gen_random_uuid()); \
    INSERT INTO notebook_snapshots (org_id, workspace_id, file_id, object, file_version, written_by) \
    VALUES ({org}, {ws}, gen_random_uuid(), 'o', gen_random_uuid(), {p})";

/// One row of every table of the Git copies (NB2-1): `{p}` a person of the organization.
const GIT_WORKSPACE_ROWS: &str = "\
    INSERT INTO git_copies (org_id, workspace_id, id, person_id, repo_url, branch, folder, secret_id) \
    VALUES ({org}, {ws}, gen_random_uuid(), {p}, 'https://git.example/r', 'main', 'r', gen_random_uuid()); \
    INSERT INTO git_operations (org_id, workspace_id, id, copy_id, kind) \
    SELECT org_id, workspace_id, gen_random_uuid(), id, 'clone' FROM git_copies; \
    INSERT INTO git_operation_paths (org_id, workspace_id, operation_id, path) \
    SELECT org_id, workspace_id, id, 'a.py' FROM git_operations; \
    INSERT INTO git_conflicts (org_id, workspace_id, copy_id, n, path, mine_size, mine_hash) \
    SELECT org_id, workspace_id, id, 1, 'a.py', 1, sha256('a') FROM git_copies";

/// The tables whose `tenancy` policy reads the workspace setting.
async fn workspace_tables(db: &TestDb) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND p.polname = 'tenancy' \
         AND pg_get_expr(p.polqual, p.polrelid) LIKE '%krishiv.workspace_id%'",
    )
    .fetch_all(&mut admin)
    .await?;
    admin.close().await?;
    Ok(found.into_iter().collect())
}

/// Tenant tables the application role may not delete from: an organization key goes only with its organization.
const NO_DELETE: &[&str] = &["org_keys"];

/// The tenant tables, kept by hand so a table that loses its row security is still tested (and fails): name,
/// tenancy column, and an assignment of a constant to a writable column, which reads no column, so an `UPDATE`
/// with it is under the table's `UPDATE` policy alone (a read of a column would add the `SELECT` policy). In the
/// order a child follows its parent.
const TENANT_TABLES: &[(&str, &str, &str)] = &[
    ("organizations", "id", "name = 'renamed'"),
    ("workspaces", "org_id", "name = 'renamed'"),
    ("workspace_old_names", "org_id", "until = now()"),
    ("catalogs", "org_id", "comment = 'renamed'"),
    ("schemas", "org_id", "comment = 'renamed'"),
    ("objects", "org_id", "comment = 'renamed'"),
    ("tables", "org_id", "reconciling = true"),
    ("secrets", "org_id", "rotated_at = now()"),
    ("org_keys", "org_id", "wraps = 1"),
    ("secret_versions", "org_id", "created_at = now()"),
    ("views", "org_id", "security = 'invoker'"),
    ("metric_views", "org_id", "yaml = 'renamed'"),
    ("functions", "org_id", "security = 'invoker'"),
    ("volumes", "org_id", "versions = true"),
    ("volume_files", "org_id", "keeper_made = true"),
    ("file_write_handles", "org_id", "replace_head = true"),
    ("file_versions", "org_id", "checksum = 'renamed'"),
    ("commit_log", "org_id", "support_id = 'renamed'"),
    ("table_commit_stats", "org_id", "operation = 'renamed'"),
    ("table_scan_stats", "org_id", "scans = 2"),
    ("table_quality_state", "org_id", "muted_at = now()"),
    ("table_loads", "org_id", "commits = 2"),
    ("refused_commits", "org_id", "reason = 'renamed'"),
    ("maintenance_runs", "org_id", "error_class = 'renamed'"),
    ("branches", "org_id", "name = 'renamed'"),
    ("branch_tables", "org_id", "base_resolved = true"),
    ("schema_byte_deltas", "org_id", "bytes = 0"),
    ("quotas", "org_id", "limit_value = 2"),
    ("quota_usage", "org_id", "in_use = 2"),
    ("computes", "org_id", "kind = 'job'"),
    ("compute_members", "org_id", "address = 'x'"),
    ("session_grants", "org_id", "acting_app = 'x'"),
    ("compute_intervals", "org_id", "billable = false"),
    ("compute_events", "org_id", "message = 'renamed'"),
    ("console_statements", "org_id", "page_cursor = 'renamed'"),
    ("result_shares", "org_id", "title = 'renamed'"),
    ("result_share_people", "org_id", "added_at = now()"),
    ("compute_wakes", "org_id", "at = now()"),
    ("compute_report_tokens", "org_id", "revoked_at = now()"),
    ("compute_report_positions", "org_id", "gaps = 1"),
    ("compute_report_state", "org_id", "not_taken = 1"),
    ("compute_auto_decisions", "org_id", "reason = 'install_max'"),
    ("compute_claims", "org_id", "due_at = now()"),
    ("workspace_agent_settings", "org_id", "set_at = now()"),
    ("jobs", "org_id", "paused = true"),
    ("job_versions", "org_id", "source = 'renamed'"),
    ("job_triggers", "org_id", "enabled = false"),
    ("runs", "org_id", "wait_holder = 'renamed'"),
    ("task_attempts", "org_id", "executor_ref = 'renamed'"),
    ("task_values", "org_id", "value = '2'"),
    ("job_run_events", "org_id", "kind = 'renamed'"),
    ("ingest_loads", "org_id", "mode = 'renamed'"),
    ("pipelines", "org_id", "version = 2"),
    ("pipeline_versions", "org_id", "source = 'renamed'"),
    ("pipeline_checks", "org_id", "expires_at = now()"),
    ("pipeline_files", "org_id", "stored_at = now()"),
    ("dataset_sources", "org_id", "source_name = 'renamed'"),
    ("updates", "org_id", "reason = 'renamed'"),
    ("update_asks", "org_id", "outcome = 'renamed'"),
    ("pipeline_leases", "org_id", "events_position = 2"),
    ("table_refreshes", "org_id", "reason = 'renamed'"),
    ("pipeline_events", "org_id", "kind = 'renamed'"),
    ("pipeline_datasets", "org_id", "kind = 'renamed'"),
    ("dataset_holds", "org_id", "held_at = now()"),
    ("dataset_usage_daily", "org_id", "reads = 2"),
    ("check_results", "org_id", "reason = 'renamed'"),
    ("pipeline_triggers", "org_id", "last_error = 'renamed'"),
    ("pipeline_storage_claims", "org_id", "claimed_at = now()"),
    ("backfills", "org_id", "max_concurrency = 1"),
    ("network_allowlists", "org_id", "updated_at = now()"),
    ("network_allowlist_entries", "org_id", "label = 'renamed'"),
    ("router_count_receipts", "org_id", "received_at = now()"),
    ("router_bytes", "org_id", "received_at = now()"),
    ("router_rows", "org_id", "content = '{}'"),
    ("router_changes", "org_id", "content = '{}'"),
    ("idempotency_keys", "org_id", "lease_until = now()"),
    ("request_budgets", "org_id", "full_at = now()"),
    ("org_operations", "org_id", "kind = 'renamed'"),
    ("operations", "org_id", "kind = 'renamed'"),
    ("principals", "org_id", "name = 'renamed'"),
    ("agents", "org_id", "software = 'renamed'"),
    ("agent_credentials", "org_id", "last_used_at = now()"),
    ("agent_suspensions", "org_id", "reason = 'renamed'"),
    (
        "agent_workspace_limits",
        "org_id",
        "allow_trigger_run = true",
    ),
    ("proposals", "org_id", "error_class = 'renamed'"),
    ("context_items", "org_id", "state = 'published'"),
    // After `principals`: its owner is one.
    ("connections", "org_id", "read_default = true"),
    ("cdc_slots", "org_id", "version = 2"),
    ("connection_tasks", "org_id", "deadline = now()"),
    ("storage_credentials", "org_id", "cloud = 'other'"),
    // After `storage_credentials`: it names one.
    ("external_locations", "org_id", "read_only = true"),
    ("team_members", "org_id", "added_at = now()"),
    ("workspace_members", "org_id", "added_at = now()"),
    ("member_preferences", "org_id", "set_at = now()"),
    ("compute_policies", "org_id", "never_allowed = true"),
    ("maintenance_policies", "org_id", "expiry_enabled = false"),
    ("credentials", "org_id", "name = 'renamed'"),
    ("oidc_providers", "org_id", "name = 'renamed'"),
    ("oidc_subjects", "org_id", "bound_at = now()"),
    ("sessions", "org_id", "client = 'renamed'"),
    ("notices", "org_id", "dismissed_at = now()"),
    ("sign_in_steps", "org_id", "tries = 1"),
    ("passkey_ceremonies", "org_id", "kind = 'register'"),
    ("api_tokens", "org_id", "name = 'renamed'"),
    ("trust_rules", "org_id", "token_minutes = 30"),
    ("device_requests", "org_id", "polled_at = now()"),
    ("flags", "org_id", "state = 'archived'"),
    ("flag_rules", "org_id", "version = 2"),
    ("oauth_clients", "org_id", "name = 'renamed'"),
    ("oauth_consents", "org_id", "redirect_uri = 'renamed'"),
    ("oauth_refresh_tokens", "org_id", "used_at = now()"),
    ("grants", "org_id", "granted_at = now()"),
    ("org_grants", "org_id", "granted_at = now()"),
    ("grant_versions", "org_id", "version = 1"),
    ("workspace_permission_versions", "org_id", "version = 1"),
    ("role_bindings", "org_id", "bound_at = now()"),
    ("org_role_bindings", "org_id", "bound_at = now()"),
    ("invitations", "org_id", "expires_at = now()"),
    ("org_mail", "org_id", "day_count = 1"),
    ("org_settings", "org_id", "value = 'renamed'"),
    ("workspace_settings", "org_id", "value = 'renamed'"),
    ("tags", "org_id", "version = 2"),
    ("tag_assignments", "org_id", "value = 'renamed'"),
    ("tag_policies", "org_id", "expression = 'true'"),
    ("certifications", "org_id", "note = 'renamed'"),
    ("mcp_token_ids", "org_id", "client_id = 'renamed'"),
    ("access_requests", "org_id", "version = 2"),
    ("sample_installs", "org_id", "updated_at = now()"),
    ("saved_queries", "org_id", "version = 2"),
    ("dashboards", "org_id", "version = 2"),
    ("object_versions", "org_id", "note = 'renamed'"),
    ("alerts", "org_id", "version = 2"),
    ("alert_states", "org_id", "state = 'ok'"),
    ("alert_evaluations", "org_id", "observed = 2"),
    ("sandboxes", "org_id", "version = 2"),
    ("sandbox_intervals", "org_id", "profile = 'renamed'"),
    ("project_storage", "org_id", "created_at = now()"),
    ("project_blobs", "org_id", "stored_at = now()"),
    ("projects", "org_id", "created_at = now()"),
    ("project_target_names", "org_id", "created_at = now()"),
    ("project_targets", "org_id", "owner_gone_told_at = now()"),
    ("project_suffixes", "org_id", "suffix = 'renamed'"),
    ("project_bundles", "org_id", "uploaded_at = now()"),
    ("project_deployments", "org_id", "cancel_asked_at = now()"),
    ("project_plans", "org_id", "made_at = now()"),
    ("project_deployment_resources", "org_id", "attempts = 1"),
    ("managed_objects", "org_id", "applied = '{}'"),
    ("notebook_sessions", "org_id", "last_used_at = now()"),
    ("notebook_kernels", "org_id", "outputs_lost = true"),
    ("notebook_presence", "org_id", "generation = 1"),
    ("notebook_snapshots", "org_id", "object = 'renamed'"),
    ("webhook_endpoints", "org_id", "version = 2"),
    ("org_quotas", "org_id", "version = 2"),
    ("webhook_deliveries", "org_id", "attempt = 2"),
    ("git_copies", "org_id", "ahead = 1"),
    ("git_operations", "org_id", "sandbox_id = gen_random_uuid()"),
    (
        "git_operation_paths",
        "org_id",
        "file_id = gen_random_uuid()",
    ),
    ("git_conflicts", "org_id", "state = 'mine'"),
    ("outbox", "org_id", "data = '{}'"),
    ("query_history", "org_id", "cancel_reason = 'renamed'"),
    ("query_live", "org_id", "task_key = 'renamed'"),
    ("ingest_positions", "org_id", "updated_at = now()"),
    ("ingest_gaps", "org_id", "lost_to = now()"),
    ("usage_hour_state", "org_id", "corrected_us = 1"),
    ("usage_hours", "org_id", "compute_name = 'renamed'"),
    ("usage_day_sums", "org_id", "final_us = 2"),
    ("cost_tag_values", "org_id", "source = 'object'"),
    ("usage_late_records", "org_id", "session_id = 'renamed'"),
    ("budgets", "org_id", "amount = 2"),
    ("budget_alerts", "org_id", "created_at = now()"),
    ("budget_stops", "org_id", "spent = 2"),
    ("query_diagnoses", "org_id", "rule = 'renamed'"),
    ("query_errors", "org_id", "error_message = 'renamed'"),
    ("query_diagnoses_due", "org_id", "tries = 1"),
    ("query_diagnoses_first_pass", "org_id", "began_at = now()"),
    ("lineage_events", "org_id", "source_name = 'renamed'"),
    ("lineage_edges", "org_id", "source_name = 'renamed'"),
    ("lineage_views", "org_id", "attempts = 1"),
    ("lineage_view_edges", "org_id", "incomplete = true"),
    ("alert_rules", "org_id", "version = 2"),
    ("alert_rule_state", "org_id", "last_evaluated_at = now()"),
    ("alert_events", "org_id", "notified_at = now()"),
    ("agent_activity", "org_id", "tool = 'renamed'"),
    ("audit_records", "org_id", "object_name = 'renamed'"),
    ("org_audit_records", "org_id", "object_name = 'renamed'"),
    ("audit_denial_counts", "org_id", "name = 'renamed'"),
    ("org_audit_denial_counts", "org_id", "action = 'renamed'"),
    ("retention_settings", "org_id", "set_by = 'renamed'"),
    ("org_retention_settings", "org_id", "set_by = 'renamed'"),
    ("legal_holds", "org_id", "reason = 'renamed'"),
    ("org_audit_exports", "org_id", "state = 'renamed'"),
    ("audit_digests", "org_id", "files = '[]'"),
    ("system_exports", "org_id", "state = 'renamed'"),
    (
        "vended_keys",
        "org_id",
        "handouts = 1, last_handed_at = now()",
    ),
];

/// Whether the application role may delete no row of `table` (`position_apply`'s, or [`APP_KEEPS`]).
fn keeps_its_rows(table: &str) -> bool {
    POSITIONED.contains(&table)
        || NO_DELETE.contains(&table)
        || APP_KEEPS.iter().any(|(t, _)| *t == table)
}

/// Sets the fixture's workspace of `org` in an organization transaction when `table` is a workspace table, as the
/// store's workspace transaction does (`krishiv.workspace_id`, local to the transaction).
async fn enter_workspace(
    conn: &mut PgConnection,
    f: &Fixture,
    table: &str,
    org: Uuid,
) -> TestResult {
    if f.workspace_tables.contains(table) {
        let ws = if org == f.a.0 { f.a.1 } else { f.b.1 };
        sqlx::query("SELECT set_config('krishiv.workspace_id', $1, true)")
            .bind(ws.to_string())
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// [`TENANT_TABLES`], after checking it against the catalogs: every table of schema `public` that is not
/// install-wide is on it, and each is under enabled and forced row security.
async fn tenant_tables(db: &TestDb) -> Result<Vec<(String, String, String)>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let rows = sqlx::query(
        "SELECT c.relname::text AS name, c.relrowsecurity AS rls, c.relforcerowsecurity AS forced \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    admin.close().await?;
    let mut found = Vec::new();
    for r in &rows {
        let name: String = r.try_get("name")?;
        if catalog::INSTALL_WIDE.iter().any(|e| e.table == name) {
            continue;
        }
        assert!(
            r.try_get::<bool, _>("rls")? && r.try_get::<bool, _>("forced")?,
            "{name}: a tenant table not under enabled and forced row security"
        );
        found.push(name);
    }
    let mut listed: Vec<String> = TENANT_TABLES.iter().map(|t| t.0.to_owned()).collect();
    listed.sort();
    assert_eq!(found, listed, "the tenant tables differ from TENANT_TABLES");
    Ok(TENANT_TABLES
        .iter()
        .map(|(t, c, set)| ((*t).to_owned(), (*c).to_owned(), (*set).to_owned()))
        .collect())
}

/// What a transaction with no organization may do to one table: see no row, change no row, insert none.
async fn sees_and_writes_nothing(
    conn: &mut PgConnection,
    (table, column, set): (&str, &str, &str),
    row: &str,
    when: &str,
) -> TestResult {
    let n: i64 = sqlx::query_scalar(over("SELECT count(*) FROM {table}", table, column))
        .fetch_one(&mut *conn)
        .await?;
    assert_eq!(n, 0, "{table} read on a {when} connection");
    let updated = sqlx::query(update(table, set)).execute(&mut *conn).await;
    let deleted = sqlx::query(over("DELETE FROM {table}", table, column))
        .execute(&mut *conn)
        .await;
    for (what, done) in [("updated", updated), ("deleted from", deleted)] {
        if POSITIONED.contains(&table) || (what == "deleted from" && keeps_its_rows(table)) {
            // The application role may not change a positioned table at all (`position_apply`).
            assert_eq!(sqlstate(done).as_deref(), DENIED, "{table} {what}");
        } else {
            assert_eq!(
                done?.rows_affected(),
                0,
                "{table} {what} on a {when} connection"
            );
        }
    }
    // One of the table's own rows, written back: refused by the policy's check, not by its key. A positioned
    // table is written with its content columns only and a new id, so no column privilege refuses it first.
    let inserted = if POSITIONED.contains(&table) {
        let cols = content_columns(conn, table).await?;
        sqlx::query(insert_content(table, &cols, column))
            .bind(row)
            .bind(Uuid::new_v4())
            .bind(None::<Uuid>)
            .execute(&mut *conn)
            .await
    } else {
        sqlx::query(over(
            "INSERT INTO {table} SELECT * FROM json_populate_record(NULL::{table}, $1::json)",
            table,
            column,
        ))
        .bind(row)
        .execute(&mut *conn)
        .await
    };
    assert_eq!(
        sqlstate(inserted).as_deref(),
        DENIED,
        "{table}: an insert with no organization on a {when} connection"
    );
    Ok(())
}

#[tokio::test]
async fn no_setting_sees_and_writes_nothing_on_a_fresh_and_a_reused_connection() -> TestResult {
    let f = fixture().await?;
    let tables = tenant_tables(&f.db).await?;
    // A row of each table, read as the superuser (it bypasses row security).
    let mut admin = f.db.connect_admin().await?;
    let mut rows = Vec::new();
    for (table, column, set) in &tables {
        let row: String = sqlx::query_scalar(over(
            "SELECT row_to_json(t)::text FROM {table} t LIMIT 1",
            table,
            column,
        ))
        .fetch_one(&mut admin)
        .await?;
        rows.push(((table.as_str(), column.as_str(), set.as_str()), row));
    }
    admin.close().await?;
    let mut conn = f.db.connect(Role::App).await?;
    // Fresh connection: the setting was never set, and reads as null.
    let unset: Option<String> =
        sqlx::query_scalar("SELECT current_setting('krishiv.org_id', true)")
            .fetch_one(&mut conn)
            .await?;
    assert_eq!(unset, None);
    for (table, row) in &rows {
        sees_and_writes_nothing(&mut conn, *table, row, "fresh").await?;
    }
    // Reused connection: a transaction set organization A, then ended; the setting is now an empty string,
    // which is what the policy's `nullif` is for (`''::uuid` raises).
    let mut tx = conn.begin().await?;
    sqlx::query("SELECT set_config('krishiv.org_id', $1, true)")
        .bind(f.a.0.to_string())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let empty: Option<String> =
        sqlx::query_scalar("SELECT current_setting('krishiv.org_id', true)")
            .fetch_one(&mut conn)
            .await?;
    assert_eq!(empty.as_deref(), Some(""));
    for (table, row) in &rows {
        sees_and_writes_nothing(&mut conn, *table, row, "reused").await?;
    }
    conn.close().await?;
    Ok(())
}

/// How many rows of `table` carry `org`, read as the superuser (it bypasses row security), so the expected
/// counts do not come from the policies under test. The caller's one `admin` connection serves every table: a
/// connection for each count was most of its two callers' time.
async fn rows_of(
    admin: &mut PgConnection,
    table: &str,
    column: &str,
    org: Uuid,
) -> Result<u64, Box<dyn Error>> {
    let n: i64 = sqlx::query_scalar(over(
        "SELECT count(*) FROM {table} WHERE {col} = $1",
        table,
        column,
    ))
    .bind(org)
    .fetch_one(admin)
    .await?;
    Ok(u64::try_from(n)?)
}

#[tokio::test]
async fn a_neither_reads_nor_changes_b_in_any_tenant_table() -> TestResult {
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    for (table, org_col, set) in tenant_tables(&f.db).await? {
        for (me, other) in [(f.a.0, f.b.0), (f.b.0, f.a.0)] {
            let own = rows_of(&mut admin, &table, &org_col, me).await?;
            assert!(own > 0, "{table}: the fixture has no row of {me}");
            let mut tx = f.db.store.organization(me).await?;
            enter_workspace(&mut tx, &f, &table, me).await?;
            let seen: Vec<Uuid> =
                sqlx::query_scalar(over("SELECT {col} FROM {table}", &table, &org_col))
                    .fetch_all(&mut *tx)
                    .await?;
            if table == "organizations" {
                // The self-referencing policy: exactly one row, its own.
                assert_eq!(seen, [me], "organizations: not exactly its own row");
            }
            assert!(
                seen.iter().all(|o| *o == me),
                "{table}: another organization's row seen"
            );
            assert_eq!(
                u64::try_from(seen.len())?,
                own,
                "{table}: own rows not all seen"
            );
            if POSITIONED.contains(&table.as_str()) {
                // Readable as its own organization's, and never changed by the application role.
                let changed = sqlx::query(update(&table, &set)).execute(&mut *tx).await;
                assert_eq!(sqlstate(changed).as_deref(), DENIED, "{table}: updated");
                tx.rollback().await?;
                // Its one write left, an insert of the content columns: allowed as its own organization's row,
                // refused by the policy's check as the other's (the same columns, so not by a privilege).
                let row: String = sqlx::query_scalar(over(
                    "SELECT row_to_json(t)::text FROM {table} t WHERE {col} = $1 LIMIT 1",
                    &table,
                    &org_col,
                ))
                .bind(me)
                .fetch_one(&mut admin)
                .await?;
                let mut tx = f.db.store.organization(me).await?;
                enter_workspace(&mut tx, &f, &table, me).await?;
                let cols = content_columns(&mut tx, &table).await?;
                for (org, allowed) in [(me, true), (other, false)] {
                    sqlx::query("SAVEPOINT insert_content")
                        .execute(&mut *tx)
                        .await?;
                    let done = sqlx::query(insert_content(&table, &cols, &org_col))
                        .bind(&row)
                        .bind(Uuid::new_v4())
                        .bind(org)
                        .execute(&mut *tx)
                        .await;
                    if allowed {
                        assert_eq!(done?.rows_affected(), 1, "{table}: own content insert");
                    } else {
                        assert_eq!(
                            sqlstate(done).as_deref(),
                            DENIED,
                            "{table}: a row inserted into another organization"
                        );
                    }
                    sqlx::query("ROLLBACK TO SAVEPOINT insert_content")
                        .execute(&mut *tx)
                        .await?;
                }
                tx.rollback().await?;
                continue;
            }
            // A bare update with no condition that reads no column: the `UPDATE` policy alone picks the rows,
            // and it picks own rows only.
            let changed = sqlx::query(update(&table, &set))
                .execute(&mut *tx)
                .await?
                .rows_affected();
            assert_eq!(changed, own, "{table}: update reached other rows");
            // Writing a row of the other organization is refused by the policy's check.
            let moved = sqlx::query(over("UPDATE {table} SET {col} = $1", &table, &org_col))
                .bind(other)
                .execute(&mut *tx)
                .await;
            assert_eq!(
                sqlstate(moved).as_deref(),
                DENIED,
                "{table}: a row was moved into another organization"
            );
            tx.rollback().await?;
        }
    }
    admin.close().await?;
    Ok(())
}

/// Each organization of this fixture has one workspace, so the wall between two workspaces of one organization on a
/// workspace table is the pgTAP suite's (`pgtap/tenancy_rls.sql`, workspaces `wa` and `wa2`), not this test's.
#[tokio::test]
async fn a_deletes_its_own_rows_only_in_every_tenant_table() -> TestResult {
    let f = fixture().await?;
    let tables = tenant_tables(&f.db).await?;
    // A positioned table's rows are removed by the outbox removal alone (the cross-organization role,
    // tests/outbox.rs), and the application role keeps an [`APP_KEEPS`] table's rows; the superuser empties both
    // here so no key of theirs refuses their parent's delete.
    let mut admin = f.db.connect_admin().await?;
    for table in POSITIONED.iter().chain(APP_KEEPS.iter().map(|(t, _)| t)) {
        sqlx::query(over("DELETE FROM {table}", table, "org_id"))
            .execute(&mut admin)
            .await?;
    }
    for (me, my_workspace) in [f.a, f.b] {
        // A workspace transaction, so a workspace table's rows are seen too (each organization has one workspace).
        let mut tx = f.db.store.workspace(me, my_workspace).await?;
        // The count deleted is the count of own rows: a policy that admitted the other's rows would delete more.
        // Children first, so no key refuses a parent's delete; rolled back at the end.
        for (table, org_col, _) in tables.iter().rev() {
            if keeps_its_rows(table) {
                // The application role may not delete from it at all.
                sqlx::query("SAVEPOINT positioned")
                    .execute(&mut *tx)
                    .await?;
                let deleted = sqlx::query(over("DELETE FROM {table}", table, org_col))
                    .execute(&mut *tx)
                    .await;
                assert_eq!(
                    sqlstate(deleted).as_deref(),
                    DENIED,
                    "{table}: deleted from"
                );
                sqlx::query("ROLLBACK TO SAVEPOINT positioned")
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            let own = rows_of(&mut admin, table, org_col, me).await?;
            enter_workspace(&mut tx, &f, table, me).await?;
            let deleted = sqlx::query(over("DELETE FROM {table}", table, org_col))
                .execute(&mut *tx)
                .await?
                .rows_affected();
            assert_eq!(deleted, own, "{table}: a delete by {me} took other rows");
        }
        tx.rollback().await?;
    }
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_cannot_point_a_foreign_key_at_a_row_of_b() -> TestResult {
    // Every key carries the tenancy columns (the catalog check), and a key check is not under row security, so
    // what stops A's row from naming B's is that the row itself must carry A.
    let f = fixture().await?;
    let mut tx = f.db.store.organization(f.a.0).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'ws-x')")
        .execute(&mut *tx)
        .await?;
    let pointed = sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'x', 'x', 'ws-x', 'local')",
    )
    .bind(f.b.0)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await;
    assert_eq!(
        sqlstate(pointed).as_deref(),
        DENIED,
        "a row of A pointed its organization key at B"
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_workspace_snapshot_is_of_one_workspace_and_one_state_and_refuses_a_write() -> TestResult
{
    const NAME: &str = "SELECT name FROM workspaces";
    let f = fixture().await?;
    let mut snapshot = f.db.store.workspace_snapshot(f.a.0, f.a.1).await?;
    let ws: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM workspaces")
        .fetch_all(&mut *snapshot)
        .await?;
    assert_eq!(ws, vec![f.a.1]);
    let before: String = sqlx::query_scalar(NAME).fetch_one(&mut *snapshot).await?;

    let mut tx = f.db.store.workspace(f.a.0, f.a.1).await?;
    sqlx::query("UPDATE workspaces SET name = name || '-renamed'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let still: String = sqlx::query_scalar(NAME).fetch_one(&mut *snapshot).await?;
    assert_eq!(still, before);

    let refused = sqlx::query("UPDATE workspaces SET name = name")
        .execute(&mut *snapshot)
        .await;
    let code = refused
        .as_ref()
        .err()
        .and_then(|e| e.as_database_error()?.code());
    assert_eq!(code.as_deref(), Some("25006"), "{refused:?}");
    snapshot.rollback().await?;

    // The connection goes back to the pool as it was: the next transactions write.
    for _ in 0..4 {
        let mut tx = f.db.store.workspace(f.a.0, f.a.1).await?;
        sqlx::query("UPDATE workspaces SET name = name")
            .execute(&mut *tx)
            .await?;
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_workspace_transaction_sees_its_workspace_and_the_root_sees_no_workspace_table()
-> TestResult {
    let f = fixture().await?;
    let mut tx = f.db.store.workspace(f.a.0, f.a.1).await?;
    let ws: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM workspaces")
        .fetch_all(&mut *tx)
        .await?;
    assert_eq!(ws, vec![f.a.1]);
    let set: String = sqlx::query_scalar("SELECT current_setting('krishiv.workspace_id', true)")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(set, f.a.1.to_string());
    tx.commit().await?;
    let mut tx = f.db.store.organization(f.b.0).await?;
    let set: String = sqlx::query_scalar("SELECT current_setting('krishiv.workspace_id', true)")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(set, "", "an organization's root has no workspace set");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM query_history")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(rows, 0, "an organization's root read a workspace table");
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_application_role_cannot_get_around_the_policies() -> TestResult {
    let f = fixture().await?;
    let mut conn = f.db.connect(Role::App).await?;
    // With row security off, a query on a forced table raises for a role without BYPASSRLS.
    conn.execute("SET row_security = off").await?;
    assert_eq!(
        sqlstate(conn.execute("SELECT count(*) FROM organizations").await).as_deref(),
        DENIED
    );
    conn.execute("RESET row_security").await?;
    for refused in [
        "ALTER TABLE organizations DISABLE ROW LEVEL SECURITY",
        "ALTER TABLE organizations NO FORCE ROW LEVEL SECURITY",
        "DROP POLICY tenancy ON organizations",
        "CREATE TABLE sneaky (id int)",
        "SET ROLE krishiv_platform_owner",
        "SET ROLE krishiv_platform_xorg",
        "SELECT tenancy_apply('organizations', 'organization', 'id')",
        "SELECT * FROM setup_links",
        "SELECT signing_key_put('platform', 'k', '\\x00', 'current', now(), null)",
        "SELECT * FROM signing_keys_put_set('platform', 'k', '\\x00', now(), null, null, null, '{}')",
        "INSERT INTO signing_keys VALUES ('platform', 'k', '\\x00', 'current', now(), null)",
        "UPDATE schema_compat SET oldest_release = '0.0'",
        "INSERT INTO relay_lease DEFAULT VALUES",
        "SELECT * FROM relay_lease",
        "SELECT * FROM compute_start_queue",
        "DELETE FROM compute_start_queue",
        "UPDATE compute_admission SET slots = 100",
        "SELECT compute_start_limits(1, 100, 100)",
        "SELECT compute_start_sample(gen_random_uuid(), true, now(), now())",
        "SELECT compute_start_restore(gen_random_uuid(), now())",
        "SELECT * FROM compute_start_counts(now())",
        "SELECT * FROM compute_start_waited(gen_random_uuid(), now())",
        "SELECT * FROM endpoint_labels",
        "TRUNCATE organizations",
    ] {
        assert_eq!(
            sqlstate(conn.execute(refused).await).as_deref(),
            DENIED,
            "the application role ran, or failed for another reason: {refused}"
        );
    }
    conn.close().await?;
    Ok(())
}

#[tokio::test]
async fn no_role_of_the_five_can_set_role_to_another() -> TestResult {
    let f = fixture().await?;
    for from in Role::ALL {
        let mut conn = f.db.connect(from).await?;
        for to in Role::ALL.into_iter().filter(|to| *to != from) {
            let statement = AssertSqlSafe(format!("SET ROLE {}", to.name()));
            assert_eq!(
                sqlstate(conn.execute(statement).await).as_deref(),
                DENIED,
                "{} could SET ROLE {}",
                from.name(),
                to.name()
            );
        }
        conn.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_setup_link_is_redeemed_once_and_signing_key_put_refuses_files() -> TestResult {
    let db = TestDb::new().await?;
    let hash = [7_u8; 32];
    let mut tx = db.store.cross_organization().await?;
    sqlx::query("INSERT INTO setup_links (hash, kind, expires_at) VALUES ($1, 'setup', now() + interval '1 hour')")
        .bind(&hash[..])
        .execute(&mut *tx)
        .await?;
    let refused =
        sqlx::query("SELECT signing_key_put('files', 'k1', '\\x01', 'current', now(), null)")
            .execute(&mut *tx)
            .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("23514"),
        "signing_key_put took the issuer files"
    );
    tx.rollback().await?;

    let mut tx = db.store.cross_organization().await?;
    sqlx::query("INSERT INTO setup_links (hash, kind, expires_at) VALUES ($1, 'setup', now() + interval '1 hour')")
        .bind(&hash[..])
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT signing_key_put('platform', 'k1', '\\x01', 'current', now(), null)")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let mut app = db.connect(Role::App).await?;
    let first: Option<String> = sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(&hash[..])
        .fetch_one(&mut app)
        .await?;
    assert_eq!(first.as_deref(), Some("setup"));
    let second: Option<String> = sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(&hash[..])
        .fetch_one(&mut app)
        .await?;
    assert_eq!(second, None, "a setup link was redeemed twice");
    let keys: i64 =
        sqlx::query_scalar("SELECT count(*) FROM signing_keys WHERE issuer = 'platform'")
            .fetch_one(&mut app)
            .await?;
    assert_eq!(keys, 1);
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_setup_link_expires_inside_a_long_transaction() -> TestResult {
    // Postgres fixes `now()` at the transaction's start; the redeem function reads the clock itself.
    let db = TestDb::new().await?;
    let hash = [9_u8; 32];
    let mut tx = db.store.cross_organization().await?;
    sqlx::query(
        "INSERT INTO setup_links (hash, kind, expires_at) VALUES ($1, 'recover', clock_timestamp() + interval '5 seconds')",
    )
    .bind(&hash[..])
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // The transaction starts before the link expires, or the test would prove nothing.
    let mut admin = db.connect_admin().await?;
    let expires: String =
        sqlx::query_scalar("SELECT expires_at::text FROM setup_links WHERE hash = $1")
            .bind(&hash[..])
            .fetch_one(&mut admin)
            .await?;
    admin.close().await?;
    let mut app = db.connect(Role::App).await?;
    let mut tx = app.begin().await?;
    let started_before: bool = sqlx::query_scalar("SELECT now() < $1::timestamptz")
        .bind(expires)
        .fetch_one(&mut *tx)
        .await?;
    assert!(
        started_before,
        "the transaction started after the link expired"
    );
    sqlx::query("SELECT pg_sleep(5.1)")
        .execute(&mut *tx)
        .await?;
    let late: Option<String> = sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(&hash[..])
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(late, None, "an expired setup link was redeemed");
    tx.rollback().await?;
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn migrate_reads_the_schema_under_the_migrators_lock() -> TestResult {
    use sqlx::migrate::Migrate;
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let mut admin = db.connect_admin().await?;
    owner.lock().await?;
    let options = db.options(Role::Owner);
    // Both futures in this task: the run, and what waits until the run waits on the lock, then lets a newer
    // release's schema land before releasing it.
    let land = async {
        let mut waiting = false;
        for _ in 0..10_000 {
            let n: i64 = sqlx::query_scalar(
                // pg_locks is cluster-wide: other tests queue on the harness lock in `postgres`, so only
                // this test's database (its name is unique to the test) counts.
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(&mut admin)
            .await?;
            if n > 0 {
                waiting = true;
                break;
            }
        }
        owner
            .execute("UPDATE schema_compat SET schema_release = '0.3', oldest_release = '0.2'")
            .await?;
        owner.unlock().await?;
        Ok::<bool, Box<dyn Error>>(waiting)
    };
    let (result, waiting) =
        tokio::join!(migrate::migrate(&options, TEST_RELEASE, TEST_RELEASE), land);
    assert!(waiting?, "migrate never waited on the migrator's lock");
    assert!(
        result.is_err_and(|e| e.to_string().contains("newer than this binary")),
        "migrate read the schema's release before taking the lock"
    );
    owner.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn migrations_run_as_the_owner_only() -> TestResult {
    let db = TestDb::empty().await?;
    // Refused before sqlx makes its table: a superuser's run would leave `_sqlx_migrations` owned by the
    // superuser, and every later run as the owner would fail on it.
    for (options, who) in [
        (db.admin_options(), "the superuser"),
        (db.options(Role::App), "the application role"),
    ] {
        let refused = migrate::migrate(&options, TEST_RELEASE, TEST_RELEASE).await;
        assert!(
            refused.is_err_and(|e| e
                .to_string()
                .contains("migrations run as krishiv_platform_owner, not as")),
            "a migration ran as {who}"
        );
        let mut admin = db.connect_admin().await?;
        let made: bool =
            sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
                .fetch_one(&mut admin)
                .await?;
        admin.close().await?;
        assert!(!made, "a refused run as {who} left _sqlx_migrations");
    }
    migrate::migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await?;
    // Again: nothing to apply, no failure.
    migrate::migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await?;
    Ok(())
}

#[tokio::test]
async fn the_role_check_names_a_missing_role() -> TestResult {
    // Roles are the cluster's, so a test cannot drop one of the five: the check is tried on a list with a name
    // that does not exist.
    let db = TestDb::empty().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let missing = migrate::missing_roles(
        &mut owner,
        &[
            "krishiv_platform_owner",
            "krishiv_platform_no_such_role",
            "krishiv_platform_app",
        ],
    )
    .await?;
    assert_eq!(missing, ["krishiv_platform_no_such_role"]);
    let none = migrate::missing_roles(&mut owner, &Role::ALL.map(Role::name)).await?;
    assert!(none.is_empty());
    owner.close().await?;
    Ok(())
}

#[tokio::test]
async fn migrate_refuses_a_skipped_release_and_a_newer_schema() -> TestResult {
    let db = TestDb::new().await?;
    let mut owner: PgConnection = db.connect(Role::Owner).await?;
    owner
        .execute("UPDATE schema_compat SET schema_release = '0.0', oldest_release = '0.0'")
        .await?;
    let skipped =
        migrate::migrate(&db.options(Role::Owner), Release::new(0, 2), TEST_RELEASE).await;
    assert!(skipped.is_err_and(|e| e.to_string().contains("install release 0.1 first")));
    owner
        .execute("UPDATE schema_compat SET schema_release = '0.3', oldest_release = '0.2'")
        .await?;
    let newer = migrate::migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await;
    assert!(newer.is_err_and(|e| e.to_string().contains("newer than this binary")));
    let found = migrate::schema_compat(&mut owner).await?;
    assert!(found.is_some_and(|c| !c.admits(TEST_RELEASE)));
    owner.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_fill_as_the_owner_needs_no_force_around_it() -> TestResult {
    // .1: forced row security binds the owner, which has no policy.
    let f = fixture().await?;
    let mut owner = f.db.connect(Role::Owner).await?;
    let blind = owner
        .execute("UPDATE organizations SET name = name")
        .await?
        .rows_affected();
    assert_eq!(
        blind, 0,
        "the owner's fill saw rows under forced row security"
    );
    let mut tx = owner.begin().await?;
    tx.execute("ALTER TABLE organizations NO FORCE ROW LEVEL SECURITY")
        .await?;
    let filled = tx
        .execute("UPDATE organizations SET name = name")
        .await?
        .rows_affected();
    tx.execute("ALTER TABLE organizations FORCE ROW LEVEL SECURITY")
        .await?;
    tx.commit().await?;
    assert_eq!(filled, 2);
    let forced: bool = sqlx::query_scalar(
        "SELECT relforcerowsecurity FROM pg_class WHERE relname = 'organizations'",
    )
    .fetch_one(&mut owner)
    .await?;
    assert!(forced);
    owner.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_volume_copy_key_is_drawn_once_and_a_broken_one_is_refused() -> TestResult {
    use krishiv_platform_store::install::{VOLUME_COPY_KEY, volume_copy_key};
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let key = volume_copy_key(&mut tx).await?;
    tx.commit().await?;
    assert_ne!(key, [0; 32]);
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(volume_copy_key(&mut tx).await?, key);
    sqlx::query("UPDATE install_settings SET value = 'c2hvcnQ' WHERE key = $1")
        .bind(VOLUME_COPY_KEY)
        .execute(&mut *tx)
        .await?;
    let refused = volume_copy_key(&mut tx).await.err().ok_or("a short key")?;
    let text = refused.to_string();
    assert!(
        text.contains(VOLUME_COPY_KEY) && !text.contains("c2hvcnQ"),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn the_analytics_actor_key_is_drawn_once_and_is_its_own() -> TestResult {
    use krishiv_platform_store::install::{analytics_actor_key, volume_copy_key};
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let key = analytics_actor_key(&mut tx).await?;
    tx.commit().await?;
    assert_ne!(key, [0; 32]);
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(analytics_actor_key(&mut tx).await?, key);
    assert_ne!(volume_copy_key(&mut tx).await?, key);
    Ok(())
}

#[tokio::test]
async fn init_keeps_the_install_identity_and_refuses_another_region() -> TestResult {
    use krishiv_platform_store::install::{DEFAULT_LABEL, init_identity};
    let db = TestDb::new().await?;
    assert_eq!(db.store.oidc_state_key().await?, None);
    let first = Uuid::new_v4();
    let mut tx = db.store.cross_organization().await?;
    let made = init_identity(&mut tx, first, Some("eu-1"), None).await?;
    tx.commit().await?;
    assert_eq!(
        (made.org_id, made.region.as_str(), made.cell.as_str()),
        (first, "eu-1", DEFAULT_LABEL)
    );
    // The first run draws the OIDC state key; the application role reads it.
    let key = db
        .store
        .oidc_state_key()
        .await?
        .ok_or("init drew no state key")?;
    assert_ne!(key, [0; 32]);
    // A second run (or --recover) keeps the id, the stored values and the key.
    let mut tx = db.store.cross_organization().await?;
    let again = init_identity(&mut tx, Uuid::new_v4(), None, Some(DEFAULT_LABEL)).await?;
    tx.commit().await?;
    assert_eq!(again, made);
    assert_eq!(db.store.oidc_state_key().await?, Some(key));
    // Another region is refused with both values, and the stored one stays.
    let mut tx = db.store.cross_organization().await?;
    let refused = init_identity(&mut tx, Uuid::new_v4(), Some("us-1"), None).await;
    assert!(
        refused
            .is_err_and(|e| e.to_string().contains("`eu-1`") && e.to_string().contains("`us-1`"))
    );
    drop(tx);
    let mut app = db.connect(Role::App).await?;
    let region: String =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = 'region'")
            .fetch_one(&mut app)
            .await?;
    assert_eq!(region, "eu-1");
    assert_eq!(
        sqlstate(app.execute("UPDATE install_settings SET value = 'x'").await).as_deref(),
        DENIED
    );
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_temporary_table_does_not_shadow_a_definer_functions_table() -> TestResult {
    // Unnamed in a `search_path`, `pg_temp` is searched first, and any role may make a temporary table: the
    // functions name it last, so `setup_link_redeem` reads the real `setup_links`, and a trigger on the temporary
    // table never runs as the owner.
    let db = TestDb::new().await?;
    let real = [9_u8; 32];
    let mut tx = db.store.cross_organization().await?;
    sqlx::query("INSERT INTO setup_links (hash, kind, expires_at) VALUES ($1, 'setup', now() + interval '1 hour')")
        .bind(&real[..])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut app = db.connect(Role::App).await?;
    app.execute(
        "CREATE TEMP TABLE setup_links (hash bytea, kind text, expires_at timestamptz, used_at timestamptz); \
         GRANT ALL ON pg_temp.setup_links TO PUBLIC; \
         CREATE TABLE pg_temp.seen (who text); GRANT ALL ON pg_temp.seen TO PUBLIC; \
         CREATE FUNCTION pg_temp.note() RETURNS trigger LANGUAGE plpgsql AS \
           'BEGIN INSERT INTO pg_temp.seen VALUES (current_user); RETURN NEW; END'; \
         CREATE TRIGGER note BEFORE UPDATE ON pg_temp.setup_links \
           FOR EACH ROW EXECUTE FUNCTION pg_temp.note(); \
         INSERT INTO pg_temp.setup_links VALUES ('\\x01', 'setup', now() + interval '1 hour', NULL)",
    )
    .await?;
    let forged: Option<String> = sqlx::query_scalar("SELECT setup_link_redeem('\\x01')")
        .fetch_one(&mut app)
        .await?;
    assert_eq!(forged, None, "a link from a temporary table was redeemed");
    let ran: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_temp.seen")
        .fetch_one(&mut app)
        .await?;
    assert_eq!(
        ran, 0,
        "a trigger on the temporary table ran inside the definer function"
    );
    let redeemed: Option<String> = sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(&real[..])
        .fetch_one(&mut app)
        .await?;
    assert_eq!(redeemed.as_deref(), Some("setup"));
    let ran: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_temp.seen")
        .fetch_one(&mut app)
        .await?;
    assert_eq!(ran, 0);
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn signing_key_put_refuses_a_kid_held_by_another_key() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    sqlx::query("SELECT signing_key_put('platform', 'k1', '\\x01', 'next', now(), null)")
        .execute(&mut *tx)
        .await?;
    // The same key again moves its state.
    sqlx::query("SELECT signing_key_put('platform', 'k1', '\\x01', 'current', now(), null)")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut tx = db.store.cross_organization().await?;
    let reused =
        sqlx::query("SELECT signing_key_put('platform', 'k1', '\\x02', 'next', now(), null)")
            .execute(&mut *tx)
            .await;
    assert_eq!(
        sqlstate(reused).as_deref(),
        Some("23505"),
        "a kid held by another public key was accepted"
    );
    drop(tx);
    let mut app = db.connect(Role::App).await?;
    let (key, state): (Vec<u8>, String) = sqlx::query_as(
        "SELECT public_key, state FROM signing_keys WHERE issuer = 'platform' AND kid = 'k1'",
    )
    .fetch_one(&mut app)
    .await?;
    assert_eq!((key.as_slice(), state.as_str()), (&[1_u8][..], "current"));
    app.close().await?;
    Ok(())
}

/// Puts a set of the issuer `platform` and returns the keys it retired. Each key's public half is its own name.
async fn put_set(
    db: &TestDb,
    current: &str,
    next: Option<&str>,
    previous: &[&str],
) -> Result<Vec<String>, sqlx::Error> {
    let mut tx = db
        .store
        .cross_organization()
        .await
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let retired = sqlx::query_scalar(
        "SELECT * FROM signing_keys_put_set('platform', $1, convert_to($1, 'UTF8'), now(), $2,
                                            convert_to($2, 'UTF8'), now(), $3)",
    )
    .bind(current)
    .bind(next)
    .bind(
        previous
            .iter()
            .map(|&kid| kid.to_owned())
            .collect::<Vec<_>>(),
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit()
        .await
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    Ok(retired)
}

/// Issuer, key id, state, and whether the key has a retirement time.
type KeyState = (String, String, String, bool);

#[tokio::test]
async fn a_set_of_signing_keys_moves_each_key_on_and_retires_the_rest() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    sqlx::query("SELECT signing_key_put('app-identity', 'k1', '\\x01', 'current', now(), null)")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let none = Vec::<String>::new();
    assert_eq!(put_set(&db, "k1", None, &[]).await?, none);
    assert_eq!(put_set(&db, "k1", Some("k2"), &[]).await?, none);
    // The same set again changes nothing.
    assert_eq!(put_set(&db, "k1", Some("k2"), &[]).await?, none);
    assert_eq!(put_set(&db, "k2", None, &["k1"]).await?, none);
    let states = async || -> Result<Vec<KeyState>, Box<dyn Error>> {
        let mut app = db.connect(Role::App).await?;
        let rows = sqlx::query_as(
            "SELECT issuer, kid, state, retired_at IS NOT NULL FROM signing_keys ORDER BY issuer, kid",
        )
        .fetch_all(&mut app)
        .await?;
        app.close().await?;
        Ok(rows)
    };
    let row = |issuer: &str, kid: &str, state: &str| {
        let retired = state == "retired";
        (issuer.to_owned(), kid.to_owned(), state.to_owned(), retired)
    };
    let other = row("app-identity", "k1", "current");
    assert_eq!(
        states().await?,
        [
            other.clone(),
            row("platform", "k1", "previous"),
            row("platform", "k2", "current")
        ]
    );

    // Its overlap is over: in no set, so retired, and told once. Another issuer's key of the same name is not touched.
    assert_eq!(put_set(&db, "k2", None, &[]).await?, ["k1"]);
    assert_eq!(put_set(&db, "k2", None, &[]).await?, none);
    let settled = [
        other,
        row("platform", "k1", "retired"),
        row("platform", "k2", "current"),
    ];
    assert_eq!(states().await?, settled);

    // An old signer file brought back does not make its key good again, as the one that signs or as a later one.
    for (current, next) in [("k1", None), ("k2", Some("k1"))] {
        let refused = put_set(&db, current, next, &[]).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("23514"),
            "{current} {next:?}"
        );
    }
    let _kept = put_set(&db, "k2", None, &["k1"]).await?;
    assert_eq!(states().await?, settled);
    Ok(())
}

/// Validation: the statements about Postgres the first migration relies on, each tried.
#[tokio::test]
async fn the_postgres_statements_the_migration_relies_on() -> TestResult {
    let db = TestDb::new().await?;
    let mut app = db.connect(Role::App).await?;
    // An empty string is not a UUID: why the policy has `nullif` (the reused-connection case is
    // `no_setting_sees_and_writes_nothing_on_a_fresh_and_a_reused_connection`).
    assert_eq!(
        sqlstate(app.execute("SELECT ''::uuid").await).as_deref(),
        Some("22P02")
    );
    // The application role has `INSERT` only on `endpoint_labels`: `RETURNING` and an `ON CONFLICT` with a
    // target need `SELECT`; a bare `ON CONFLICT DO NOTHING` does not, and tells only what the plain insert's
    // unique violation tells.
    app.execute("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'taken')")
        .await?;
    assert_eq!(
        sqlstate(
            app.execute("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'taken')")
                .await
        )
        .as_deref(),
        Some("23505")
    );
    for refused in [
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', 'new-1') RETURNING label",
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', 'new-2') \
         ON CONFLICT (region, label) DO NOTHING",
    ] {
        assert_eq!(
            sqlstate(app.execute(refused).await).as_deref(),
            DENIED,
            "{refused}"
        );
    }
    let bare = app
        .execute("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'taken') ON CONFLICT DO NOTHING")
        .await?
        .rows_affected();
    assert_eq!(bare, 0);
    app.close().await?;
    // `SELECT ... FOR UPDATE` needs `UPDATE` on one column: the position role's `UPDATE (holder)` takes the
    // lease row's lock, and no other column of it.
    let mut tx = db.store.position().await?;
    let holder: Option<String> = sqlx::query_scalar("SELECT holder FROM relay_lease FOR UPDATE")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(holder, None);
    sqlx::query("UPDATE relay_lease SET holder = 'relay-1'")
        .execute(&mut *tx)
        .await?;
    let other = sqlx::query("UPDATE relay_lease SET expires_at = now()")
        .execute(&mut *tx)
        .await;
    assert_eq!(sqlstate(other).as_deref(), DENIED);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn signing_key_put_never_moves_a_key_back() -> TestResult {
    //  rules 1 and 2: `next`, `current`, `previous`, `retired`, never back.
    let db = TestDb::new().await?;
    let put = |state: &'static str, retired: &'static str| {
        AssertSqlSafe(format!(
            "SELECT signing_key_put('platform', 'k1', '\\x01', '{state}', now(), {retired})"
        ))
    };
    let mut tx = db.store.cross_organization().await?;
    for (state, retired) in [
        ("next", "null"),
        ("current", "null"),
        ("current", "null"),
        ("previous", "null"),
    ] {
        tx.execute(put(state, retired)).await?;
    }
    tx.commit().await?;
    let mut tx = db.store.cross_organization().await?;
    let back = tx.execute(put("current", "null")).await;
    assert_eq!(
        sqlstate(back).as_deref(),
        Some("23514"),
        "previous -> current was accepted"
    );
    drop(tx);
    let mut tx = db.store.cross_organization().await?;
    tx.execute(put("retired", "'2026-01-01T00:00:00Z'")).await?;
    // The same state again keeps the first `retired_at`.
    tx.execute(put("retired", "'2027-01-01T00:00:00Z'")).await?;
    tx.commit().await?;
    for state in ["current", "previous", "next"] {
        let mut tx = db.store.cross_organization().await?;
        let back = tx.execute(put(state, "null")).await;
        assert_eq!(
            sqlstate(back).as_deref(),
            Some("23514"),
            "retired -> {state} was accepted"
        );
    }
    let mut app = db.connect(Role::App).await?;
    let (state, retired): (String, String) = sqlx::query_as(
        "SELECT state, (retired_at AT TIME ZONE 'UTC')::date::text FROM signing_keys \
         WHERE issuer = 'platform' AND kid = 'k1'",
    )
    .fetch_one(&mut app)
    .await?;
    app.close().await?;
    assert_eq!(
        (state.as_str(), retired.as_str()),
        ("retired", "2026-01-01")
    );
    Ok(())
}

#[tokio::test]
async fn a_store_whose_options_are_another_roles_serves_nothing() -> TestResult {
    // Fable review da670b741 finding 1: the three URLs of a quick start are often one superuser's.
    let db = TestDb::new().await?;
    db.store.verify().await?;
    let store = krishiv_platform_store::Store::connect_lazy(&krishiv_platform_store::StoreConfig {
        app: db.admin_options(),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: SHORT_WAIT,
    });
    let refused = store.verify().await;
    assert!(
        matches!(&refused, Err(krishiv_platform_store::StoreError::Schema(text))
            if text.contains("the krishiv_platform_app pool") && text.contains("not as krishiv_platform_app")),
        "the admin's options were served as the application role: {refused:?}"
    );
    assert!(
        store.organization(Uuid::new_v4()).await.is_err(),
        "a tenant transaction opened on the admin's connection"
    );
    // The application role's options in the cross-organization pool are refused too.
    let swapped =
        krishiv_platform_store::Store::connect_lazy(&krishiv_platform_store::StoreConfig {
            app: db.options(Role::App),
            cross_org: db.options(Role::App),
            position: db.options(Role::Position),
            housekeeping: db.options(Role::Housekeeping),
            app_max_connections: 1,
            cross_org_max_connections: 1,
            acquire_timeout: SHORT_WAIT,
        });
    assert!(
        matches!(swapped.verify().await, Err(krishiv_platform_store::StoreError::Schema(text))
            if text.contains("the krishiv_platform_xorg pool")),
        "the application role served as the cross-organization role"
    );
    // And the cross-organization role's in the housekeeping pool (AU-T8's fourth pool).
    let swapped =
        krishiv_platform_store::Store::connect_lazy(&krishiv_platform_store::StoreConfig {
            app: db.options(Role::App),
            cross_org: db.options(Role::CrossOrg),
            position: db.options(Role::Position),
            housekeeping: db.options(Role::CrossOrg),
            app_max_connections: 1,
            cross_org_max_connections: 1,
            acquire_timeout: SHORT_WAIT,
        });
    assert!(
        matches!(swapped.verify().await, Err(krishiv_platform_store::StoreError::Schema(text))
            if text.contains("the krishiv_platform_housekeeping pool")),
        "the cross-organization role served as the housekeeping role"
    );
    assert!(
        swapped.partition_housekeeping().await.is_err(),
        "a housekeeping transaction opened on the cross-organization role's connection"
    );
    Ok(())
}

#[tokio::test]
async fn a_role_altered_to_bypass_row_security_is_refused() -> TestResult {
    // Fable review da670b741 finding 1: the bootstrap changes nothing on a role that exists. The role is altered
    // for real (migrate and the pools use their own sessions), so no other database test runs meanwhile.
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    admin
        .execute("ALTER ROLE krishiv_platform_app BYPASSRLS")
        .await?;
    let store = krishiv_platform_store::Store::connect_lazy(&krishiv_platform_store::StoreConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: SHORT_WAIT,
    });
    let by_store = store.verify().await;
    let by_migrate = migrate::migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await;
    admin
        .execute("ALTER ROLE krishiv_platform_app NOBYPASSRLS")
        .await?;
    admin.close().await?;
    assert!(
        matches!(&by_store, Err(krishiv_platform_store::StoreError::Schema(text))
            if text.contains("bypasses row security")),
        "the store served a role that bypasses row security: {by_store:?}"
    );
    assert!(
        matches!(&by_migrate, Err(krishiv_platform_store::StoreError::Schema(text))
            if text.contains("krishiv_platform_app: bypasses row security")),
        "migrate ran with a role that bypasses row security: {by_migrate:?}"
    );
    // Altered back, both pass again (the pool's refused connection was closed, not kept).
    store.verify().await?;
    migrate::migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await?;
    Ok(())
}

#[tokio::test]
async fn a_role_granted_another_role_after_migrate_is_refused_at_start() -> TestResult {
    // Review 9e8c41a06 finding 1: a policy or grant `TO` the cross-organization role applies to every member of it,
    // so a membership granted on a running install must stop the store at start, not only at the next migrate.
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    admin
        .execute("GRANT krishiv_platform_xorg TO krishiv_platform_app")
        .await?;
    let store = krishiv_platform_store::Store::connect_lazy(&krishiv_platform_store::StoreConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: SHORT_WAIT,
    });
    let refused = store.verify().await;
    admin
        .execute("REVOKE krishiv_platform_xorg FROM krishiv_platform_app")
        .await?;
    admin.close().await?;
    assert!(
        matches!(&refused, Err(krishiv_platform_store::StoreError::Schema(text))
            if text.contains("the krishiv_platform_app pool")
                && text.contains("is a member of krishiv_platform_xorg")),
        "the store served a role that holds the cross-organization role: {refused:?}"
    );
    store.verify().await?;
    Ok(())
}

#[tokio::test]
async fn a_concurrent_later_state_of_the_same_key_is_refused_for_the_right_reason() -> TestResult {
    // Review 9e8c41a06 nit: B's pre-check sees no row, A commits the same key as `current` first, and B's `next`
    // then loses the conflict; the refusal must say "never goes back", not "held by another public key".
    let db = TestDb::new().await?;
    let mut a = db.store.cross_organization().await?;
    sqlx::query("SELECT signing_key_put('platform', 'race', '\\x02', 'current', now(), null)")
        .execute(&mut *a)
        .await?;
    let store = db.store.clone();
    let b = tokio::spawn(async move {
        let mut tx = store.cross_organization().await?;
        let put =
            sqlx::query("SELECT signing_key_put('platform', 'race', '\\x02', 'next', now(), null)")
                .execute(&mut *tx)
                .await;
        tx.rollback().await?;
        Ok::<_, krishiv_platform_store::StoreError>(put.map(|_| ()))
    });
    // Commit A only once B waits on A's row, so B's pre-check has run and seen nothing.
    let mut admin = db.connect_admin().await?;
    let mut waiting = false;
    for _ in 0..500 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%''race''%next%'",
        )
        .fetch_one(&mut admin)
        .await?;
        if n > 0 {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    a.commit().await?;
    let put = b.await??;
    admin.close().await?;
    assert!(waiting, "B never waited on A's row");
    let message = match &put {
        Err(sqlx::Error::Database(e)) => e.message().to_owned(),
        other => format!("{other:?}"),
    };
    assert!(
        message.contains("never goes back"),
        "the refusal named the wrong reason: {message}"
    );
    Ok(())
}

#[tokio::test]
async fn a_token_limited_to_no_workspace_is_refused() -> TestResult {
    // "Every workspace" is null only: an empty array would read as no workspace to `= ANY(workspace_ids)`
    // and as every workspace to the list.
    let f = fixture().await?;
    let mut tx = f.db.store.organization(f.a.0).await?;
    let person: Uuid =
        sqlx::query_scalar("SELECT id FROM principals WHERE kind = 'person' LIMIT 1")
            .fetch_one(&mut *tx)
            .await?;
    let insert = |hash: &'static str, workspaces: Option<Vec<Uuid>>| {
        sqlx::query(
            "INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, expires_at, workspace_ids) \
             VALUES ($1, $2, sha256(convert_to($3, 'UTF8')), 'kp_', 'personal', $4, 'n', now() + interval '1 day', $5)",
        )
        .bind(f.a.0)
        .bind(Uuid::new_v4())
        .bind(hash)
        .bind(person)
        .bind(workspaces)
    };
    insert("every", None).execute(&mut *tx).await?;
    insert("one", Some(vec![f.a.1])).execute(&mut *tx).await?;
    let mut savepoint = sqlx::Acquire::begin(&mut *tx).await?;
    let empty = insert("none", Some(Vec::new()))
        .execute(&mut *savepoint)
        .await;
    savepoint.rollback().await?;
    assert_eq!(
        sqlstate(empty).as_deref(),
        Some("23514"),
        "an empty workspace list was stored"
    );
    let null_element = sqlx::query(
        "INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, expires_at, workspace_ids) \
         VALUES ($1, $2, sha256(convert_to('null', 'UTF8')), 'kp_', 'personal', $3, 'n', now() + interval '1 day', \
         ARRAY[NULL]::uuid[])",
    )
    .bind(f.a.0)
    .bind(Uuid::new_v4())
    .bind(person)
    .execute(&mut *tx)
    .await;
    assert_eq!(
        sqlstate(null_element).as_deref(),
        Some("23514"),
        "a workspace list with a null was stored"
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn credentials_hold_one_password_one_seed_and_unique_passkey_ids() -> TestResult {
    // a passkey's credential id is a unique column, and a principal has at most one password and one
    // one-time-code seed.
    let f = fixture().await?;
    let mut tx = f.db.store.organization(f.a.0).await?;
    let people: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         SELECT $1, gen_random_uuid(), 'service', n, n FROM unnest(ARRAY['cred-x', 'cred-y']) AS n RETURNING id",
    )
    .bind(f.a.0)
    .fetch_all(&mut *tx)
    .await?;
    let (x, y) = (people[0], people[1]);
    let insert = |principal: Uuid, kind: &'static str, credential_id: Option<&'static [u8]>| {
        sqlx::query(
            "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
             VALUES ($1, gen_random_uuid(), $2, $3, '\\x00', $4)",
        )
        .bind(f.a.0)
        .bind(principal)
        .bind(kind)
        .bind(credential_id)
    };
    for kind in ["password", "totp"] {
        insert(x, kind, None).execute(&mut *tx).await?;
        let mut savepoint = sqlx::Acquire::begin(&mut *tx).await?;
        let second = insert(x, kind, None).execute(&mut *savepoint).await;
        assert_eq!(
            sqlstate(second).as_deref(),
            Some("23505"),
            "a second {kind} was stored"
        );
        savepoint.rollback().await?;
    }
    // Recovery codes and passkeys: many per principal.
    insert(x, "recovery", None).execute(&mut *tx).await?;
    insert(x, "recovery", None).execute(&mut *tx).await?;
    insert(x, "passkey", Some(b"key-1"))
        .execute(&mut *tx)
        .await?;
    insert(x, "passkey", Some(b"key-2"))
        .execute(&mut *tx)
        .await?;
    let refused: [(Uuid, &'static str, Option<&'static [u8]>, &str); 3] = [
        (y, "passkey", Some(b"key-1"), "23505"),
        (y, "passkey", None, "23514"),
        (y, "password", Some(b"key-3"), "23514"),
    ];
    for (principal, kind, id, state) in refused {
        let mut savepoint = sqlx::Acquire::begin(&mut *tx).await?;
        let result = insert(principal, kind, id).execute(&mut *savepoint).await;
        assert_eq!(
            sqlstate(result).as_deref(),
            Some(state),
            "{kind} with {id:?}"
        );
        savepoint.rollback().await?;
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn the_cross_organization_role_reads_no_secret_column() -> TestResult {
    // the role the loops run as reads the identity tables' ids and expiries of every organization, never a
    // secret or its hash.
    let f = fixture().await?;
    for (table, secret, listed) in [
        ("credentials", "secret", "kind"),
        ("credentials", "parameters", "principal_id"),
        ("oidc_providers", "client_secret_ref", "id"),
        ("oidc_providers", "client_id", "id"),
        ("org_mail", "password", "org_id"),
        ("org_mail", "username", "org_id"),
        ("sessions", "hash", "expires_at"),
        ("sign_in_steps", "hash", "expires_at"),
        ("passkey_ceremonies", "state", "expires_at"),
        ("passkey_ceremonies", "step_hash", "principal_id"),
        ("api_tokens", "hash", "expires_at"),
        ("api_tokens", "prefix", "principal_id"),
        ("device_requests", "device_hash", "expires_at"),
        ("device_requests", "user_hash", "principal_id"),
        ("device_requests", "address", "id"),
        ("oauth_clients", "name", "id"),
        ("oauth_clients", "address", "registered_at"),
        ("oauth_consents", "code_hash", "expires_at"),
        ("oauth_consents", "challenge", "principal_id"),
        ("oauth_refresh_tokens", "token_hash", "consent_id"),
        ("invitations", "hash", "used_at"),
        ("alerts", "query_document", "workspace_id"),
        ("alerts", "document", "workspace_id"),
        ("alert_states", "state", "next_due_at"),
        ("alert_evaluations", "observed", "workspace_id"),
    ] {
        let mut tx = f.db.store.cross_organization().await?;
        let read = sqlx::query(AssertSqlSafe(format!("SELECT {secret} FROM {table}")))
            .fetch_all(&mut *tx)
            .await;
        assert_eq!(
            sqlstate(read).as_deref(),
            DENIED,
            "{table}.{secret} was read"
        );
        tx.rollback().await?;
        let mut tx = f.db.store.cross_organization().await?;
        sqlx::query(AssertSqlSafe(format!(
            "SELECT org_id, {listed} FROM {table}"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
    }
    Ok(())
}
