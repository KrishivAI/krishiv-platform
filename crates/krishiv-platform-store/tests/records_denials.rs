// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Many identical denials inside an organization (AU-T7): the chain walk over `audit_denial_counts` and
//! `org_audit_denial_counts`, the router's count messages and the housekeeping sweep's summary records.

use std::error::Error;
use std::net::IpAddr;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_store::queue::housekeeping::Housekeeping;
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::denials::{
    CountSender, Denial, HIDDEN_REASON, RefusalCount, RefusalKey, Verdict, add_refusal_counts,
    count_denial,
};
use krishiv_platform_store::records::records_work;
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_testkit::{ManualClock, TestDb};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization and `n` workspaces in it.
async fn tenant(db: &TestDb, n: usize) -> Result<(Uuid, Vec<Uuid>), Box<dyn Error>> {
    let org = Uuid::new_v4();
    // The organization's row inside its own settings.
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let mut workspaces = Vec::new();
    for i in 0..n {
        let ws = Uuid::new_v4();
        let label = format!("w{i}");
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        workspaces.push(ws);
    }
    tx.commit().await?;
    Ok((org, workspaces))
}

/// One denial as `platformd` makes it: the count in `minute` (its clock's), then the record when the count says
/// so, in one transaction.
async fn deny(
    tx: &mut TenantTx,
    denial: &Denial<'_>,
    minute: Timestamp,
) -> Result<Verdict, StoreError> {
    let id = Uuid::new_v4();
    let verdict = count_denial(tx, denial, minute, id).await?;
    if verdict == Verdict::Write {
        let (action, object) = match denial {
            Denial::Data {
                action, object_id, ..
            } => (*action, Some(*object_id)),
            Denial::OrgData {
                action, object_id, ..
            } => (*action, Some(*object_id)),
            Denial::CountedCall { action, .. } => (*action, None),
            Denial::Refusal { .. } => ("network.connection.refused", None),
            Denial::SignIn { .. } => ("session.sign_in", None),
            _ => {
                return Err(StoreError::Schema(
                    "a denial kind this test does not know".to_owned(),
                ));
            }
        };
        if matches!(denial, Denial::SignIn { .. } | Denial::OrgData { .. }) {
            sqlx::query(
                "INSERT INTO org_audit_records (org_id, at, id, source, action, object_id, outcome, \
                     reason_class) \
                 VALUES (current_setting('krishiv.org_id')::uuid, now(), $1, 'platform', $2, $3, 'denied', 'r')",
            )
            .bind(id)
            .bind(action)
            .bind(object)
            .execute(&mut **tx)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, object_id, outcome, \
                     reason_class) \
                 VALUES (current_setting('krishiv.org_id')::uuid, current_setting('krishiv.workspace_id')::uuid, \
                         now(), $1, 'platform', $2, $3, 'denied', 'r')",
            )
            .bind(id)
            .bind(action)
            .bind(object)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(verdict)
}

/// Denials in `minute`, in workspace transactions of up to `per_transaction` each (1: each its own, as
/// `platformd` makes them; more: the 1,000-denial cases, a transaction's begin and commit being about a third of
/// a denial's time on a loaded runner). Answers how many were written.
async fn deny_many(
    db: &TestDb,
    org: Uuid,
    ws: Uuid,
    per_transaction: usize,
    minute: Timestamp,
    denials: impl IntoIterator<Item = Denial<'_>>,
) -> Result<usize, StoreError> {
    let mut written = 0;
    let mut denials = denials.into_iter().peekable();
    while denials.peek().is_some() {
        let mut tx = db.store.workspace(org, ws).await?;
        for denial in denials.by_ref().take(per_transaction) {
            if deny(&mut tx, &denial, minute).await? == Verdict::Write {
                written += 1;
            }
        }
        tx.commit().await?;
    }
    Ok(written)
}

/// Denials per transaction in the 1,000-denial cases.
const BATCH: usize = 50;

fn data<'a>(object_id: &'a str) -> Denial<'a> {
    Denial::Data {
        principal_id: "p-1",
        action: "table.select",
        object_id,
        reason_class: "PERMISSION_DENIED",
    }
}

/// `(table, key_level, rows, sum of count, sum of rows_written)` of both counter tables.
async fn counters(
    admin: &mut PgConnection,
) -> Result<Vec<(String, String, i64, i64, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT t, key_level, count(*), sum(count)::bigint, sum(rows_written)::bigint FROM ( \
             SELECT 'ws' AS t, key_level, count, rows_written FROM audit_denial_counts \
             UNION ALL SELECT 'org', key_level, count, rows_written FROM org_audit_denial_counts) c \
         GROUP BY 1, 2 ORDER BY 1, 2",
    )
    .fetch_all(admin)
    .await
}

/// The database clock's current minute: a denial's minute as `platformd`'s clock gives it, near the database's so
/// that the sweep (which reads the database clock) waits for it as for a live minute.
async fn this_minute(admin: &mut PgConnection) -> Result<Timestamp, Box<dyn Error>> {
    let minute: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM date_trunc('minute', clock_timestamp()))::bigint",
    )
    .fetch_one(admin)
    .await?;
    Ok(Timestamp::from_second(minute)?)
}

/// Runs `case` once with a pinned minute ([`this_minute`]) and answers its result, after checking its counter
/// rows are all of that minute. The caller names the minute, so the case's calls stay in it however slow the
/// runner is: no wait for a fresh minute and no rerun (Fable f7cc17c finding 1, 3266efd nit 4).
async fn in_one_minute<T, E, F, Fut>(admin: &mut PgConnection, case: F) -> Result<T, Box<dyn Error>>
where
    F: FnOnce(Timestamp) -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: Into<Box<dyn Error>>,
{
    let minute = this_minute(admin).await?;
    let out = case(minute).await.map_err(Into::into)?;
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT extract(epoch FROM minute)::bigint FROM (SELECT minute FROM audit_denial_counts \
         UNION ALL SELECT minute FROM org_audit_denial_counts) m",
    )
    .fetch_all(&mut *admin)
    .await?;
    if rows == [minute.as_second()] {
        Ok(out)
    } else {
        Err(format!("the case's counter rows are of minutes {rows:?}, not {minute}").into())
    }
}

/// Moves every counter row ten minutes back, past the sweep's wait, then runs the housekeeping loop's pass.
async fn age_and_sweep(db: &TestDb, admin: &mut PgConnection) -> TestResult {
    for statement in [
        "UPDATE audit_denial_counts SET minute = minute - interval '10 minutes'",
        "UPDATE org_audit_denial_counts SET minute = minute - interval '10 minutes'",
    ] {
        sqlx::query(statement).execute(&mut *admin).await?;
    }
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(db.store.clone(), clock, Uuid::new_v4());
    for work in records_work(&db.store, &Arc::new(RecordsCounters::default())) {
        hk.register(work)?;
    }
    hk.start().await?;
    let report = hk.pass().await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(
        report.finished.contains(&"records.denial_sweep"),
        "{:?}",
        report.finished
    );
    assert!(counters(admin).await?.is_empty(), "the sweep left rows");
    Ok(())
}

/// `(table, key_level, repeat_count, action, reason_class, principal_id, client_ip, object_name)` of every
/// summary record.
type Summary = (
    String,
    String,
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn summaries(admin: &mut PgConnection) -> Result<Vec<Summary>, sqlx::Error> {
    sqlx::query_as(
        "SELECT t, details->>'key_level', repeat_count, action, reason_class, principal_id, host(client_ip), \
                object_name FROM ( \
             SELECT 'ws' AS t, details, repeat_count, action, reason_class, principal_id, client_ip, object_name \
             FROM audit_records WHERE repeat_count IS NOT NULL \
             UNION ALL SELECT 'org', details, repeat_count, action, reason_class, principal_id, client_ip, NULL \
             FROM org_audit_records WHERE repeat_count IS NOT NULL) s ORDER BY 1, 2, 3",
    )
    .fetch_all(admin)
    .await
}

async fn records(admin: &mut PgConnection) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM audit_records WHERE repeat_count IS NULL), \
                (SELECT count(*) FROM org_audit_records WHERE repeat_count IS NULL)",
    )
    .fetch_one(admin)
    .await
}

fn row(
    t: &str,
    level: &str,
    rows: i64,
    count: i64,
    written: i64,
) -> (String, String, i64, i64, i64) {
    (t.to_owned(), level.to_owned(), rows, count, written)
}

#[tokio::test]
async fn one_principal_on_a_thousand_objects_gives_a_hundred_records_and_one_summary() -> TestResult
{
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let objects: Vec<String> = (0..1_000).map(|i| format!("t{i}")).collect();
    let (d, objects) = (&db, &objects);
    let written = in_one_minute(&mut admin, move |minute| {
        deny_many(
            d,
            org,
            ws[0],
            BATCH,
            minute,
            objects.iter().map(|o| data(o)),
        )
    })
    .await?;
    assert_eq!(written, 100);
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "principal", 1, 1_000, 100),
            row("ws", "identical", 100, 100, 100)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    assert_eq!(
        summaries(&mut admin).await?,
        [(
            "org".to_owned(),
            "principal".to_owned(),
            900,
            "access.deny".to_owned(),
            Some("many_objects".to_owned()),
            Some("p-1".to_owned()),
            None,
            None
        )]
    );
    assert_eq!(records(&mut admin).await?, (100, 0));
    admin.close().await?;
    Ok(())
}

/// What the caller may not see leaves no trace in what they may: a full cap of hidden refusals takes nothing of the
/// visible ones, and each has its own summary.
#[tokio::test]
async fn hidden_refusals_do_not_use_up_the_cap_of_the_visible_ones() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let objects: Vec<String> = (0..120).map(|i| format!("t{i}")).collect();
    let (d, w, objects) = (&db, ws[0], &objects);
    let (hidden, visible) = in_one_minute(&mut admin, move |minute| async move {
        let of = |reason_class| {
            objects.iter().map(move |object_id| Denial::Data {
                principal_id: "p-1",
                action: "table.select",
                object_id,
                reason_class,
            })
        };
        let hidden = deny_many(d, org, w, BATCH, minute, of(HIDDEN_REASON)).await?;
        let visible = deny_many(d, org, w, BATCH, minute, of("permission_denied")).await?;
        Ok::<_, StoreError>((hidden, visible))
    })
    .await?;
    assert_eq!((hidden, visible), (100, 100));
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "principal", 2, 240, 200),
            row("ws", "identical", 200, 200, 200)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    let mut reasons: Vec<_> = summaries(&mut admin)
        .await?
        .into_iter()
        .map(|(_, level, count, action, reason, ..)| (level, count, action, reason))
        .collect();
    reasons.sort();
    let summary = |reason: &str| {
        (
            "principal".to_owned(),
            20,
            "access.deny".to_owned(),
            Some(reason.to_owned()),
        )
    };
    assert_eq!(reasons, [summary(HIDDEN_REASON), summary("many_objects")]);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn one_object_a_thousand_times_from_two_callers_at_once_gives_ten_records() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let (d, w) = (&db, ws[0]);
    let written = in_one_minute(&mut admin, move |minute| async move {
        let (a, b) = tokio::join!(
            deny_many(d, org, w, BATCH, minute, (0..500).map(|_| data("t"))),
            deny_many(d, org, w, BATCH, minute, (0..500).map(|_| data("t"))),
        );
        Ok::<_, StoreError>(a? + b?)
    })
    .await?;
    assert_eq!(written, 10);
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "principal", 1, 10, 10),
            row("ws", "identical", 1, 1_000, 10)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    assert_eq!(
        summaries(&mut admin).await?,
        [(
            "ws".to_owned(),
            "identical".to_owned(),
            990,
            "table.select".to_owned(),
            Some("PERMISSION_DENIED".to_owned()),
            Some("p-1".to_owned()),
            None,
            None
        )]
    );
    assert_eq!(records(&mut admin).await?, (10, 0));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_principal_across_two_workspaces_shares_one_cap() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 2).await?;
    let mut admin = db.connect_admin().await?;
    let objects: Vec<String> = (0..500).map(|i| format!("t{i}")).collect();
    let (d, objects, w) = (&db, &objects, &ws);
    let written = in_one_minute(&mut admin, move |minute| async move {
        let (a, b) = tokio::join!(
            deny_many(d, org, w[0], BATCH, minute, objects.iter().map(|o| data(o))),
            deny_many(d, org, w[1], BATCH, minute, objects.iter().map(|o| data(o))),
        );
        Ok::<_, StoreError>(a? + b?)
    })
    .await?;
    assert_eq!(written, 100);
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "principal", 1, 1_000, 100),
            row("ws", "identical", 100, 100, 100)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    let summary = summaries(&mut admin).await?;
    assert_eq!(summary.len(), 1);
    assert_eq!((summary[0].0.as_str(), summary[0].2), ("org", 900));
    assert_eq!(records(&mut admin).await?, (100, 0));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn data_denials_and_counted_calls_share_the_principal_cap() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let objects: Vec<String> = (0..60).map(|i| format!("t{i}")).collect();
    let actions: Vec<String> = (0..60).map(|i| format!("run.log{i}")).collect();
    let (d, objects, actions, w) = (&db, &objects, &actions, ws[0]);
    // The second part, one counted call again and again (ten records under its own key), is in the same minute.
    let (written, again, rows) = in_one_minute(&mut admin, move |minute| async move {
        let calls = actions.iter().map(|a| Denial::CountedCall {
            principal_id: "p-1",
            action: a,
        });
        let written = deny_many(
            d,
            org,
            w,
            1,
            minute,
            objects.iter().map(|o| data(o)).chain(calls),
        )
        .await?;
        let mut admin = d.connect_admin().await?;
        let rows = counters(&mut admin).await?;
        admin.close().await?;
        let again = deny_many(
            d,
            org,
            w,
            1,
            minute,
            (0..20).map(|_| Denial::CountedCall {
                principal_id: "p-2",
                action: "run.log",
            }),
        )
        .await?;
        Ok::<_, Box<dyn Error>>((written, again, rows))
    })
    .await?;
    assert_eq!(written, 100);
    assert_eq!(
        rows,
        [
            row("org", "principal", 1, 120, 100),
            row("ws", "identical", 100, 100, 100)
        ]
    );
    assert_eq!(again, 10);
    admin.close().await?;
    Ok(())
}

/// Calls of one route refused for two reasons (the caller's records carry them, alternating) share the route's
/// key: 10 records, then one summary of 10 with `many_attempts` (section 5.4 "Summary fields").
#[tokio::test]
async fn counted_calls_of_one_route_share_its_cap_whatever_the_reason() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let (d, w) = (&db, ws[0]);
    let written = in_one_minute(&mut admin, move |minute| async move {
        let mut written = 0;
        for i in 0..20 {
            let reason = if i % 2 == 0 {
                "PERMISSION_DENIED"
            } else {
                "UNAUTHENTICATED"
            };
            let mut tx = d.store.workspace(org, w).await?;
            let id = Uuid::new_v4();
            let call = Denial::CountedCall {
                principal_id: "p-1",
                action: "run.log",
            };
            if count_denial(&mut tx, &call, minute, id).await? == Verdict::Write {
                sqlx::query(
                    "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome, \
                         reason_class) \
                     VALUES (current_setting('krishiv.org_id')::uuid, \
                             current_setting('krishiv.workspace_id')::uuid, now(), $1, 'platform', 'run.log', \
                             'denied', $2)",
                )
                .bind(id)
                .bind(reason)
                .execute(&mut *tx)
                .await?;
                written += 1;
            }
            tx.commit().await?;
        }
        Ok::<_, Box<dyn Error>>(written)
    })
    .await?;
    assert_eq!(written, 10);
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "principal", 1, 10, 10),
            row("ws", "identical", 1, 20, 10)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    assert_eq!(
        summaries(&mut admin).await?,
        [(
            "ws".to_owned(),
            "identical".to_owned(),
            10,
            "run.log".to_owned(),
            Some("many_attempts".to_owned()),
            Some("p-1".to_owned()),
            None,
            None
        )]
    );
    assert_eq!(records(&mut admin).await?, (10, 0));
    admin.close().await?;
    Ok(())
}

/// The minute function (the install counter's, `install_denial_count`): the migrations' one reads the database
/// clock's minute per call; a frozen one answers its minute; the application role, which executes it, cannot
/// replace it. `count_denial` does not read it: its denial counts in the caller's minute, not the frozen one.
#[tokio::test]
async fn the_denial_minute_is_the_callers_and_the_install_minute_the_clocks() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let (before, read, after): (i64, i64, i64) = sqlx::query_as(
        "SELECT extract(epoch FROM date_trunc('minute', clock_timestamp()))::bigint, \
                extract(epoch FROM records_denial_minute())::bigint, \
                extract(epoch FROM date_trunc('minute', clock_timestamp()))::bigint",
    )
    .fetch_one(&mut admin)
    .await?;
    assert!(
        before <= read && read <= after && read % 60 == 0,
        "{before} {read} {after}"
    );
    let mut app = db.connect(Role::App).await?;
    let replaced = sqlx::query(
        "CREATE OR REPLACE FUNCTION records_denial_minute() RETURNS timestamptz LANGUAGE sql \
         AS $fn$ SELECT now() $fn$",
    )
    .execute(&mut app)
    .await;
    let code = replaced
        .err()
        .and_then(|e| e.into_database_error())
        .and_then(|e| e.code().map(|c| c.into_owned()));
    assert_eq!(
        code.as_deref(),
        Some("42501"),
        "the application role may not replace the minute"
    );
    app.close().await?;
    let frozen = db.freeze_denial_minute().await?;
    let read: i64 =
        sqlx::query_scalar("SELECT extract(epoch FROM records_denial_minute())::bigint")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(read, frozen);
    let given = Timestamp::from_second(frozen - 3_600)?;
    assert_eq!(deny_many(&db, org, ws[0], 1, given, [data("a")]).await?, 1);
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM minute)::bigint FROM (SELECT minute FROM audit_denial_counts \
         UNION ALL SELECT minute FROM org_audit_denial_counts) m",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(rows, [given.as_second(), given.as_second()]);
    admin.close().await?;
    Ok(())
}

/// The organization's add and the workspace's add are one statement (`count_denial`'s last), so the only point a
/// kill can land between them is before that statement commits: this rolls the transaction back after the whole
/// `count_denial`, which is that point (the section 5.4 test line "a denial rolled back mid-chain").
#[tokio::test]
async fn a_denial_rolled_back_mid_chain_leaves_both_tables_unchanged() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let minute = this_minute(&mut admin).await?;
    assert_eq!(deny_many(&db, org, ws[0], 1, minute, [data("t")]).await?, 1);
    let before = counters(&mut admin).await?;
    let mut tx = db.store.workspace(org, ws[0]).await?;
    assert_eq!(
        count_denial(&mut tx, &data("t"), minute, Uuid::new_v4()).await?,
        Verdict::Write
    );
    tx.rollback().await?;
    assert_eq!(counters(&mut admin).await?, before);
    // A workspace denial in a transaction of the organization's root is refused by the workspace counters.
    let mut tx = db.store.organization(org).await?;
    assert!(matches!(
        count_denial(&mut tx, &data("u"), minute, Uuid::new_v4()).await,
        Err(StoreError::Database(_))
    ));
    tx.rollback().await?;
    admin.close().await?;
    Ok(())
}

/// Minute m and minute m + 1 count in separate rows: the eleventh identical denial of m is only counted, the first
/// of m + 1 is written again, and each minute has its own rows. A minute that does not start a minute is refused
/// and counts nothing.
#[tokio::test]
async fn each_minute_counts_in_its_own_rows_and_a_minute_starts_a_minute() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let m = this_minute(&mut admin).await?;
    let next = Timestamp::from_second(m.as_second() + 60)?;
    assert_eq!(
        deny_many(&db, org, ws[0], 1, m, (0..11).map(|_| data("t"))).await?,
        10
    );
    assert_eq!(deny_many(&db, org, ws[0], 1, next, [data("t")]).await?, 1);
    let rows: Vec<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT extract(epoch FROM minute)::bigint, key_level, count, rows_written FROM ( \
             SELECT minute, key_level, count, rows_written FROM audit_denial_counts \
             UNION ALL SELECT minute, key_level, count, rows_written FROM org_audit_denial_counts) c \
         ORDER BY 1, 2",
    )
    .fetch_all(&mut admin)
    .await?;
    let (a, b) = (m.as_second(), next.as_second());
    assert_eq!(
        rows,
        [
            (a, "identical".to_owned(), 11, 10),
            (a, "principal".to_owned(), 10, 10),
            (b, "identical".to_owned(), 1, 1),
            (b, "principal".to_owned(), 1, 1),
        ]
    );
    let before = counters(&mut admin).await?;
    for off in [Timestamp::from_second(a + 1)?, Timestamp::new(a, 1)?] {
        let mut tx = db.store.workspace(org, ws[0]).await?;
        let refused = count_denial(&mut tx, &data("t"), off, Uuid::new_v4()).await;
        assert!(
            matches!(&refused, Err(StoreError::Refused(m)) if m.contains("starts a minute")),
            "{refused:?}"
        );
        tx.rollback().await?;
    }
    assert_eq!(counters(&mut admin).await?, before);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn router_refusals_and_counts_give_per_address_and_many_sources_summaries() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db, 1).await?;
    let mut admin = db.connect_admin().await?;
    let addresses: Vec<IpAddr> = (0..150u8).map(|i| IpAddr::from([10, 0, 0, i])).collect();
    // 150 addresses, one single each, then 15 more from the first: past (workspace, name)'s 100, a refusal is
    // counted under that wider key only and makes no per-address row.
    let (d, a, w) = (&db, &addresses, ws[0]);
    let written = in_one_minute(&mut admin, move |minute| {
        let singles = a
            .iter()
            .chain(std::iter::repeat_n(&a[0], 15))
            .map(|a| Denial::Refusal {
                source_address: *a,
                name: "ep",
            });
        deny_many(d, org, w, 1, minute, singles)
    })
    .await?;
    assert_eq!(written, 100);
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("ws", "identical", 100, 100, 100),
            row("ws", "workspace_name", 1, 165, 100)
        ]
    );
    // A router copy's minute-end counts for the same minute as the refusals: 7 for the name, 5 for one address
    // (one upsert each, no record).
    let minute: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM min(minute))::bigint FROM audit_denial_counts",
    )
    .fetch_one(&mut admin)
    .await?;
    let minute = Timestamp::from_second(minute)?;
    let mut tx = db.store.workspace(org, ws[0]).await?;
    let sender = CountSender {
        router_id: "router-a",
        incarnation: 1,
    };
    let count = |key, minute, count| RefusalCount {
        key,
        sent_minute: minute,
        minute,
        count,
    };
    let name = RefusalKey::Name { name: "ep" };
    let message = [
        count(name, minute, 7),
        count(
            RefusalKey::Address {
                source_address: addresses[3],
                name: "ep",
            },
            minute,
            5,
        ),
    ];
    assert_eq!(add_refusal_counts(&mut tx, sender, &message).await?, 2);
    // Sent again after a lost answer: nothing is added.
    assert_eq!(add_refusal_counts(&mut tx, sender, &message).await?, 0);
    // Refused: no count, or a minute that does not start a minute.
    for (n, at) in [
        (0, minute),
        (1, minute + jiff::SignedDuration::from_secs(1)),
    ] {
        assert!(matches!(
            add_refusal_counts(&mut tx, sender, &[count(name, at, n)]).await,
            Err(StoreError::Refused(_))
        ));
    }
    tx.commit().await?;
    age_and_sweep(&db, &mut admin).await?;
    let refused = "network.connection.refused".to_owned();
    assert_eq!(
        summaries(&mut admin).await?,
        [
            (
                "ws".to_owned(),
                "identical".to_owned(),
                5,
                refused.clone(),
                Some("many_attempts".to_owned()),
                None,
                Some("10.0.0.3".to_owned()),
                Some("ep".to_owned())
            ),
            (
                "ws".to_owned(),
                "workspace_name".to_owned(),
                72,
                refused,
                Some("many_sources".to_owned()),
                None,
                None,
                Some("ep".to_owned())
            ),
        ]
    );
    assert_eq!(records(&mut admin).await?, (100, 0));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn failed_sign_ins_of_a_known_organization_are_counted_in_its_table() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = tenant(&db, 0).await?;
    let mut admin = db.connect_admin().await?;
    let address = IpAddr::from([192, 0, 2, 9]);
    let d = &db;
    let written = in_one_minute(&mut admin, move |minute| async move {
        let mut written = 0;
        for i in 0..120u8 {
            let mut tx = d.store.organization(org).await?;
            let denial = Denial::SignIn {
                source_address: address,
                name_hash: [i; 32],
            };
            if deny(&mut tx, &denial, minute).await? == Verdict::Write {
                written += 1;
            }
            tx.commit().await?;
        }
        Ok::<_, StoreError>(written)
    })
    .await?;
    assert_eq!(written, 100);
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "identical", 100, 100, 100),
            row("org", "organization", 1, 100, 100),
            row("org", "source_address", 1, 120, 100)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    assert_eq!(
        summaries(&mut admin).await?,
        [(
            "org".to_owned(),
            "source_address".to_owned(),
            20,
            "session.sign_in".to_owned(),
            Some("many_attempts".to_owned()),
            None,
            Some("192.0.2.9".to_owned()),
            None
        )]
    );
    assert_eq!(records(&mut admin).await?, (0, 100));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn organization_data_denials_are_counted_in_its_table_and_share_the_principal_cap()
-> TestResult {
    let db = TestDb::new().await?;
    let (org, workspaces) = tenant(&db, 1).await?;
    let ws = workspaces[0];
    let mut admin = db.connect_admin().await?;
    let d = &db;
    let (in_org, in_workspace) = in_one_minute(&mut admin, move |minute| async move {
        let mut in_org = 0;
        for _ in 0..12 {
            let mut tx = d.store.organization(org).await?;
            let denial = Denial::OrgData {
                principal_id: "p-1",
                action: "org_grant.create",
                object_id: "team/t-1",
                reason_class: "KRISHIV_AGENT_GRANT_NOT_ALLOWED",
            };
            if deny(&mut tx, &denial, minute).await? == Verdict::Write {
                in_org += 1;
            }
            tx.commit().await?;
        }
        let objects: Vec<String> = (0..95).map(|i| format!("t-{i}")).collect();
        let in_workspace = deny_many(
            d,
            org,
            ws,
            1,
            minute,
            objects.iter().map(|o| data(o.as_str())),
        )
        .await?;
        Ok::<_, StoreError>((in_org, in_workspace))
    })
    .await?;
    // The identical key stops the org denials at 10; the principal's cap of 100 is one over both tables.
    assert_eq!((in_org, in_workspace), (10, 90));
    assert_eq!(
        counters(&mut admin).await?,
        [
            row("org", "identical", 1, 12, 10),
            row("org", "principal", 1, 105, 100),
            row("ws", "identical", 90, 90, 90)
        ]
    );
    age_and_sweep(&db, &mut admin).await?;
    let levels: Vec<(String, String, i64)> = summaries(&mut admin)
        .await?
        .into_iter()
        .map(|s| (s.0, s.1, s.2))
        .collect();
    assert_eq!(
        levels,
        [
            ("org".to_owned(), "identical".to_owned(), 2),
            ("org".to_owned(), "principal".to_owned(), 5)
        ]
    );
    assert_eq!(records(&mut admin).await?, (90, 10));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_sweeps_holder_lookup_reads_the_two_minute_indexes() -> TestResult {
    // Every sweep step finds its holder with no holder set: the oldest due minute of either counter table. Without
    // an index that leads with `minute` that is a scan and sort of both whole tables once per holder, so a run over
    // H holders reads about H² × r rows (review f16f00c, finding 1). With the two indexes each side is one ordered
    // index probe under its own `LIMIT 1`, and only their two rows are sorted. Sequential and bitmap scans are off
    // so the plan does not depend on the empty tables' statistics.
    // The cutoff is a subquery (an InitPlan): a bare volatile `clock_timestamp()` is a filter, never an index
    // condition, and the planner then reads the primary keys and sorts.
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    for knob in [
        "SET LOCAL enable_seqscan = off",
        "SET LOCAL enable_bitmapscan = off",
    ] {
        sqlx::query(knob).execute(&mut *tx).await?;
    }
    // The text of `sweep_denials`'s holder lookup.
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT org_id, workspace_id FROM ( \
             (SELECT org_id, workspace_id, minute FROM audit_denial_counts \
              WHERE minute <= (SELECT clock_timestamp() - interval '3 minutes') \
              ORDER BY minute LIMIT 1) \
             UNION ALL \
             (SELECT org_id, NULL::uuid, minute FROM org_audit_denial_counts \
              WHERE minute <= (SELECT clock_timestamp() - interval '3 minutes') \
              ORDER BY minute LIMIT 1) \
         ) due ORDER BY minute LIMIT 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let plan = plan.join("\n");
    for table in ["audit_denial_counts", "org_audit_denial_counts"] {
        assert!(
            plan.contains(&format!("Index Scan using {table}_minute on {table} ")),
            "the holder lookup does not read {table} in minute order:\n{plan}"
        );
    }
    // The only sort is the outer one over the two sides' single rows.
    assert_eq!(
        plan.matches("Sort Key").count(),
        1,
        "the holder lookup sorts a table:\n{plan}"
    );
    Ok(())
}
