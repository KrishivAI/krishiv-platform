// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A restore's rules: every table has one, open rows end within the schema's checks, and the hold ends once.

use std::collections::BTreeSet;
use std::error::Error;

use jiff::{Timestamp, ToSpan};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::restore::{self, Changed, RULES, Restored};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::{Connection, PgConnection};

type TestResult = Result<(), Box<dyn Error>>;

const NIL: &str = "'00000000-0000-0000-0000-000000000001'";

/// The backup was taken an hour before the restore; the seeded rows are two hours old.
fn times() -> Result<Restored, jiff::Error> {
    let restored_at = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
    Ok(Restored {
        taken_at: restored_at.checked_sub(1.hour())?,
        restored_at,
        keep_tokens: false,
    })
}

fn rows(changed: &[Changed], table: &str) -> Option<u64> {
    changed.iter().find(|c| c.table == table).map(|c| c.rows)
}

/// Inserts one row. References are not checked, so a row needs no others.
async fn seed(admin: &mut PgConnection, table: &str, values: &[(&str, &str)]) -> TestResult {
    let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
    let row: Vec<&str> = values.iter().map(|(_, value)| *value).collect();
    let statement = format!(
        "INSERT INTO {table} ({}) VALUES ({})",
        names.join(", "),
        row.join(", ").replace("$id", NIL)
    );
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .execute(admin)
        .await
        .map_err(|e| format!("{table}: {e}"))?;
    Ok(())
}

async fn text(admin: &mut PgConnection, query: &'static str) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(query).fetch_one(admin).await
}

async fn unforced(admin: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT relname::text FROM pg_class WHERE relnamespace = 'public'::regnamespace \
         AND relrowsecurity AND NOT relforcerowsecurity",
    )
    .fetch_all(admin)
    .await
}

#[tokio::test]
async fn every_table_has_one_rule() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let tables: BTreeSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT relname::text FROM pg_class WHERE relnamespace = 'public'::regnamespace \
         AND relkind IN ('r', 'p') AND NOT relispartition",
    )
    .fetch_all(&mut admin)
    .await?
    .into_iter()
    .collect();
    let ruled: BTreeSet<String> = RULES.iter().map(|r| r.table.to_owned()).collect();
    assert_eq!(ruled.len(), RULES.len(), "a table has two rules");
    let missing: Vec<_> = tables.difference(&ruled).collect();
    assert!(
        missing.is_empty(),
        "say in `src/restore/rules.rs` what a restore does with these tables: {missing:?}"
    );
    let gone: Vec<_> = ruled.difference(&tables).collect();
    assert!(
        gone.is_empty(),
        "rules for tables that do not exist: {gone:?}"
    );
    Ok(())
}

#[tokio::test]
async fn what_was_open_ends_and_the_policies_are_forced_again() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut admin)
        .await?;
    let old = "now() - interval '2 hours'";
    let later = "now() + interval '2 days'";
    let ws = [("org_id", "$id"), ("workspace_id", "$id")];
    let seeds: &[(&str, &[(&str, &str)])] = &[
        (
            "runs",
            &[
                ("id", "$id"),
                ("job_id", "$id"),
                ("job_name", "'j'"),
                ("job_version_id", "$id"),
                ("state", "'running'"),
                ("trigger_kind", "'manual'"),
                ("run_as_principal", "$id"),
                ("started_at", old),
            ],
        ),
        (
            "task_attempts",
            &[
                ("run_id", "$id"),
                ("task_key", "'t'"),
                ("repair_pass", "0"),
                ("attempt", "1"),
                ("state", "'pending'"),
                ("task_kind", "'sql'"),
                ("job_version_id", "$id"),
            ],
        ),
        (
            "operations",
            &[
                ("id", "$id"),
                ("kind", "'table.optimize'"),
                ("target_type", "'table'"),
                ("target_id", "$id"),
                ("created_by", "$id"),
                ("created_at", old),
            ],
        ),
        (
            "console_statements",
            &[
                ("id", "$id"),
                ("owner_principal", "$id"),
                ("origin", "'console'"),
                ("compute_id", "$id"),
                ("session_id", "$id"),
                ("operation_id", "$id"),
                ("idempotency_key", "'k'"),
                ("request_hash", "decode(repeat('00', 32), 'hex')"),
                ("expires_at", later),
                ("created_at", old),
            ],
        ),
        (
            "query_live",
            &[
                ("compute_id", "$id"),
                ("session_id", "$id"),
                ("query_id", "$id"),
                ("state", "'running'"),
                ("seq", "1"),
            ],
        ),
        (
            "backfills",
            &[
                ("id", "$id"),
                ("job_id", "$id"),
                ("job_name", "'j'"),
                ("job_version_id", "$id"),
                ("actor_principal", "$id"),
                ("run_as_principal", "$id"),
                ("operation_id", "$id"),
                ("state", "'running'"),
                ("start_at", old),
                ("end_at", later),
                ("step", "'1d'"),
                ("time_zone", "'UTC'"),
                ("max_concurrency", "1"),
                ("skip_succeeded", "false"),
                ("succeeded_steps", "0"),
                ("parameters", "'{}'"),
                ("created_at", old),
            ],
        ),
        (
            "sandboxes",
            &[
                ("id", "$id"),
                ("profile", "'session'"),
                ("owner_principal_id", "$id"),
                ("requested_by", "'{}'"),
                ("cpu_millis", "1000"),
                ("memory_bytes", "1073741824"),
                ("disk_bytes", "1073741824"),
                ("network_policy", "'{}'"),
                ("lease_until", later),
                ("hard_limit_at", later),
            ],
        ),
        (
            "computes",
            &[
                ("id", "$id"),
                ("name", "'c'"),
                ("name_key", "'c'"),
                ("endpoint_label", "'abcdefghijklmnopqrstuvwxyz'"),
                ("kind", "'serverless'"),
                ("size", "'small'"),
                ("profile", "'standard'"),
                ("backend", "'local'"),
                ("spark_version", "'4.2'"),
                ("owner_principal", "$id"),
                ("created_by", "$id"),
                ("desired_state", "'running'"),
            ],
        ),
        (
            "compute_members",
            &[
                ("id", "$id"),
                ("compute_id", "$id"),
                ("size", "'small'"),
                ("start_cause", "'start'"),
                ("accepts_new", "false"),
            ],
        ),
        ("compute_claims", &[("compute_id", "$id")]),
        (
            "result_shares",
            &[
                ("id", "$id"),
                ("sharer", "$id"),
                ("statement_id", "$id"),
                ("title", "'t'"),
                ("created_at", old),
                ("ends_at", later),
            ],
        ),
        (
            "session_grants",
            &[
                ("member_id", "$id"),
                ("session_id", "repeat('s', 22)"),
                ("id_sha256", "decode(repeat('00', 32), 'hex')"),
                ("principal_id", "$id"),
            ],
        ),
        (
            "compute_intervals",
            &[
                ("id", "$id"),
                ("compute_id", "$id"),
                ("compute_name", "'c'"),
                ("member_id", "$id"),
                ("size", "'small'"),
                ("started_at", old),
                ("billable", "true"),
                ("bill_reason", "'normal'"),
            ],
        ),
        (
            "git_operations",
            &[
                ("id", "$id"),
                ("copy_id", "$id"),
                ("kind", "'pull'"),
                ("state", "'running'"),
                ("lease_until", later),
                ("started_at", old),
            ],
        ),
    ];
    for (table, values) in seeds {
        let row: Vec<_> = ws.iter().chain(values.iter()).copied().collect();
        seed(&mut admin, table, &row).await?;
    }

    let times = times()?;
    let mut owner = db.connect(Role::Owner).await?;
    let changed = restore::begin(&mut owner, times).await?;
    for (table, _) in seeds {
        assert_eq!(rows(&changed, table), Some(1), "{table}");
    }
    assert_eq!(
        text(&mut admin, "SELECT concat_ws(' ', r.state, r.ended_at = e.restored_to, a.state, a.error_class, \
             o.state, o.error ->> 'code', s.state, s.error_class, c.desired_state, m.state, \
             i.stopped_at = e.restored_to, b.state, b.ended_at = e.restored_to, g.state, g.error ->> 'code', g.put_back_pending, \
             g.ended_at = e.restored_to, h.state, h.end_reason, h.ended_at = e.restored_to) \
             FROM restore_epoch e, runs r, task_attempts a, operations o, console_statements s, computes c, \
             compute_members m, compute_intervals i, backfills b, git_operations g, result_shares h").await?,
        "cancelled t cancelled KRISHIV_RESTORED failed conflict failed KRISHIV_RESTORED stopped stopped t stopped t failed KRISHIV_RESTORED t t ended restored t"
    );
    assert_eq!(unforced(&mut admin).await?, Vec::<String>::new());
    Ok(())
}

/// The backup does not know what happened on the sources since, so nothing there is dropped or made by itself.
#[tokio::test]
async fn a_slot_that_was_made_or_dropped_waits_for_a_person() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut admin)
        .await?;
    let common = [
        ("org_id", "$id"),
        ("workspace_id", "$id"),
        ("connection_id", "$id"),
        ("created_by", "$id"),
        ("id", "gen_random_uuid()"),
    ];
    for (name, origin, state) in [
        ("'creating'", "'managed'", "'creating'"),
        ("'active'", "'managed'", "'active'"),
        ("'watched'", "'watched'", "'active'"),
    ] {
        let own = [("slot_name", name), ("origin", origin), ("state", state)];
        let row: Vec<_> = common.iter().chain(&own).copied().collect();
        seed(&mut admin, "cdc_slots", &row).await?;
    }
    let dropping = [
        ("slot_name", "'dropping'"),
        ("origin", "'managed'"),
        ("state", "'dropping'"),
        ("drop_task_id", "$id"),
        ("drop_started_at", "now() - interval '2 hours'"),
        ("drop_handed_out", "true"),
        ("next_drop_at", "now()"),
    ];
    let row: Vec<_> = common.iter().chain(&dropping).copied().collect();
    seed(&mut admin, "cdc_slots", &row).await?;

    let mut owner = db.connect(Role::Owner).await?;
    restore::begin(&mut owner, times()?).await?;
    let after: Vec<String> = sqlx::query_scalar(
        "SELECT concat_ws(' ', slot_name, state, orphan_cause, creation_unsure, drop_handed_out, \
         num_nonnulls(drop_task_id, drop_started_at, next_drop_at), version) FROM cdc_slots ORDER BY slot_name",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        after,
        [
            "active active f f 0 1",
            "creating creating t f 0 2",
            "dropping orphaned check_refused f f 0 2",
            "watched active f f 0 1",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn readers_of_events_are_sent_past_every_position_they_can_hold() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let mut owner = db.connect(Role::Owner).await?;
    let first = times()?;
    restore::begin(&mut owner, first).await?;
    let (removed, removing, next): (i64, i64, i64) = sqlx::query_as(
        "SELECT removed_through, removing_through, nextval('outbox_position') FROM outbox_floor",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(removed, first.restored_at.as_microsecond());
    assert_eq!((removing, next), (removed, removed + 1));

    // The same backup again, with the position it holds: past what was given out since the first restore.
    let backup = "SELECT setval('outbox_position', 1)::text";
    let floor = "SELECT removed_through::text FROM outbox_floor";
    let forget = "DELETE FROM restore_epoch";
    text(&mut admin, backup).await?;
    sqlx::query(forget).execute(&mut admin).await?;
    let second = Restored {
        restored_at: first.restored_at.checked_add(1.hours())?,
        ..first
    };
    restore::begin(&mut owner, second).await?;
    let again: i64 = text(&mut admin, floor).await?.parse()?;
    assert_eq!(again, second.restored_at.as_microsecond());

    // A clock that went back: still higher.
    sqlx::query(forget).execute(&mut admin).await?;
    restore::begin(&mut owner, first).await?;
    let back: i64 = text(&mut admin, floor).await?.parse()?;
    assert_eq!(back, again + 1_000_000_000);
    Ok(())
}

#[tokio::test]
async fn a_dropped_object_keeps_its_whole_period_from_the_restore_and_from_the_release()
-> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut admin)
        .await?;
    // Dropped 6 days ago with 7 days to keep: a day was left.
    seed(
        &mut admin,
        "catalogs",
        &[
            ("org_id", "$id"),
            ("workspace_id", "$id"),
            ("id", "$id"),
            ("name", "'c'"),
            ("name_key", "'c'"),
            ("kind", "'managed'"),
            ("owner_id", "$id"),
            ("created_by", "$id"),
            ("deleted_at", "now() - interval '6 days'"),
            ("purge_after", "now() + interval '1 day'"),
        ],
    )
    .await?;
    let times = times()?;
    let mut owner = db.connect(Role::Owner).await?;
    restore::begin(&mut owner, times).await?;
    assert_eq!(
        text(
            &mut admin,
            "SELECT (purge_after - restored_at)::text FROM catalogs, restore_epoch"
        )
        .await?,
        "7 days"
    );
    let released = times.restored_at.checked_add(50.hours())?;
    restore::files::checked(&mut owner, times.restored_at, &[]).await?;
    let changed = restore::release(&mut owner, released)
        .await?
        .ok_or("not held")?;
    assert_eq!(rows(&changed, "catalogs"), Some(1));
    assert_eq!(
        text(
            &mut admin,
            "SELECT (purge_after - released_at)::text FROM catalogs, restore_epoch"
        )
        .await?,
        "7 days"
    );
    assert_eq!(unforced(&mut admin).await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_hold_ends_once_and_never_before_it_began() -> TestResult {
    let db = TestDb::new().await?;
    let mut owner = db.connect(Role::Owner).await?;
    assert!(!restore::held(&mut owner).await?);
    assert_eq!(restore::last_release(&mut owner).await?, None);
    assert!(
        restore::release(&mut owner, Timestamp::now())
            .await?
            .is_none()
    );

    let first = times()?;
    restore::begin(&mut owner, first).await?;
    let mut app = db.connect(Role::App).await?;
    assert!(
        restore::held(&mut app).await?,
        "the app role cannot see the hold"
    );
    let early = restore::release(&mut owner, first.taken_at).await;
    assert!(matches!(early, Err(StoreError::Refused(_))), "{early:?}");
    assert!(restore::held(&mut owner).await?);

    // A backup taken during the hold, restored: one hold, the new one.
    let second = Restored {
        taken_at: first.restored_at.checked_add(1.hour())?,
        restored_at: first.restored_at.checked_add(2.hours())?,
        ..first
    };
    restore::begin(&mut owner, second).await?;
    let end = second.restored_at.checked_add(1.hour())?;
    restore::files::checked(&mut owner, second.restored_at, &[]).await?;
    assert!(restore::release(&mut owner, end).await?.is_some());
    assert!(restore::release(&mut owner, end).await?.is_none());
    assert_eq!(restore::last_release(&mut app).await?, Some(end));
    Ok(())
}

#[tokio::test]
async fn tokens_and_consents_end_unless_the_restore_keeps_them() -> TestResult {
    let secret = "decode(repeat('ab', 32), 'hex')";
    let later = "now() + interval '30 days'";
    let service = "'00000000-0000-0000-0000-000000000002'";
    for keep_tokens in [false, true] {
        let db = TestDb::new().await?;
        let mut admin = db.connect_admin().await?;
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut admin)
            .await?;
        // A person's token with an end, and a service's without one.
        for (id, hash, kind, ends) in [
            ("$id", secret, "'personal'", later),
            (
                service,
                "decode(repeat('cd', 32), 'hex')",
                "'service'",
                "NULL",
            ),
        ] {
            seed(
                &mut admin,
                "api_tokens",
                &[
                    ("org_id", "$id"),
                    ("id", id),
                    ("hash", hash),
                    ("prefix", "'kp_test'"),
                    ("kind", kind),
                    ("principal_id", "$id"),
                    ("name", kind),
                    ("scope", "'read'"),
                    ("created_at", "now() - interval '2 hours'"),
                    ("expires_at", ends),
                ],
            )
            .await?;
        }
        seed(
            &mut admin,
            "agent_credentials",
            &[
                ("org_id", "$id"),
                ("id", "$id"),
                ("agent_id", "$id"),
                ("client_id", "'client'"),
                ("secret_hash", secret),
                ("created_by", "$id"),
                ("created_at", "now() - interval '2 hours'"),
                ("expires_at", later),
            ],
        )
        .await?;
        // A compute's report token, which has no end of its own.
        seed(
            &mut admin,
            "compute_report_tokens",
            &[
                ("org_id", "$id"),
                ("workspace_id", "$id"),
                ("compute_id", "$id"),
                ("id", "$id"),
                ("token_hash", secret),
                ("created_by", "$id"),
                ("created_at", "now() - interval '2 hours'"),
            ],
        )
        .await?;
        // An MCP token with no consent row, so no consent's deletion takes it along.
        seed(
            &mut admin,
            "mcp_token_ids",
            &[
                ("org_id", "$id"),
                ("workspace_id", "$id"),
                ("jti", "'token'"),
                ("principal_id", "$id"),
                ("client_id", "'client'"),
                ("expires_at", later),
            ],
        )
        .await?;
        let mut owner = db.connect(Role::Owner).await?;
        let changed = restore::begin(
            &mut owner,
            Restored {
                keep_tokens,
                ..times()?
            },
        )
        .await?;
        assert_eq!(rows(&changed, "oauth_consents").is_some(), !keep_tokens);
        assert!(
            rows(&changed, "sessions").is_some(),
            "sessions end either way"
        );
        // The rows stay, so the summary can name what to make again; every reader refuses an ended one.
        let live: (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE expires_at IS NULL OR expires_at > now()) FROM \
             (SELECT expires_at FROM api_tokens UNION ALL SELECT expires_at FROM agent_credentials \
             UNION ALL SELECT expires_at FROM compute_report_tokens) t",
        )
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(live, (4, if keep_tokens { 4 } else { 0 }));
        let mcp: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_token_ids")
            .fetch_one(&mut admin)
            .await?;
        assert_eq!(mcp, i64::from(keep_tokens));
        let kept: bool = sqlx::query_scalar("SELECT tokens_kept FROM restore_epoch")
            .fetch_one(&mut admin)
            .await?;
        assert_eq!(kept, keep_tokens);
        admin.close().await?;
    }
    Ok(())
}
