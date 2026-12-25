// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants with an end (`grants.expires_at`, ID1) against a real database: what `grant_write` does with an add's end
//! and with rows past theirs, and the sweep ([`ExpiredGrants`]) that removes and records them.
//!
//! A test makes a row lapse by moving its times into the past as a superuser; no test waits for the clock.

use std::error::Error;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_access::decision::{Kind, Verb};
use krishiv_platform_access::expiry::ExpiredGrants;
use krishiv_platform_access::write::{
    Add, End, Entry, GrantOutcome, GrantWrite, WriteError, Written, grant_write,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::records::audit::{AuditRecord, Outcome, RecordTable};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// One organization and workspace; `admin` grants, `person` and `agent` receive.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    person: Uuid,
    agent: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let (admin, person, agent) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'service', $2::text, $2::text), ($1, $3, 'service', $3::text, $3::text), \
         ($1, $4, 'agent', $4::text, $4::text)",
    )
    .bind(org)
    .bind(admin)
    .bind(person)
    .bind(agent)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        admin,
        person,
        agent,
    })
}

const ACTOR: &str = r#"{"principal_id":"x"}"#;

fn call<'a>(
    w: &World,
    object_id: &'a str,
    adds: &'a [Add],
    removes: &'a [Entry],
) -> GrantWrite<'a> {
    GrantWrite {
        org: w.org,
        workspace: w.ws,
        kind: Kind::Table,
        object_id,
        object_wire: object_id,
        adds,
        removes,
        granted_by: w.admin,
        if_match: None,
        record: AuditRecord::new(
            Uuid::nil(),
            RecordTable::Workspace,
            "grant.create",
            Outcome::Allowed,
        ),
        actor: ACTOR,
    }
}

fn read(grantee: Uuid) -> Entry {
    Entry {
        verb: Verb::Read,
        grantee,
    }
}

fn add(entry: Entry, end: End) -> Add {
    Add { entry, end }
}

async fn tx(w: &World) -> Result<TenantTx, Box<dyn Error>> {
    Ok(w.db.store.workspace(w.org, w.ws).await?)
}

async fn outcome(w: &World, call: &GrantWrite<'_>) -> Result<GrantOutcome, Box<dyn Error>> {
    let mut tx = tx(w).await?;
    let outcome = grant_write(&mut tx, call).await?;
    tx.commit().await?;
    Ok(outcome)
}

async fn write(w: &World, call: &GrantWrite<'_>) -> Result<Written, Box<dyn Error>> {
    match outcome(w, call).await? {
        GrantOutcome::Written(written) => Ok(written),
        GrantOutcome::Stale { expected, current } => {
            Err(format!("stale: sent {expected}, is {current}").into())
        }
    }
}

/// The error of a call that is refused; its transaction is rolled back.
async fn refused(w: &World, call: &GrantWrite<'_>) -> Result<WriteError, Box<dyn Error>> {
    let mut tx = tx(w).await?;
    let result = grant_write(&mut tx, call).await;
    tx.rollback().await?;
    result
        .err()
        .ok_or_else(|| "the call was not refused".into())
}

/// Moves the object's rows into the past: granted two hours ago, ended one minute ago.
async fn end_now(w: &World, object_id: &str) -> Result<u64, Box<dyn Error>> {
    let mut admin = w.db.connect_admin().await?;
    Ok(sqlx::query(
        "UPDATE grants SET granted_at = now() - interval '2 hours', expires_at = now() - interval '1 minute' \
         WHERE object_id = $1",
    )
    .bind(object_id)
    .execute(&mut admin)
    .await?
    .rows_affected())
}

/// The rows the table holds, lapsed ones too, as a superuser sees them: object, grantee and end in microseconds.
async fn rows(w: &World) -> Result<Vec<(String, Uuid, Option<i64>)>, Box<dyn Error>> {
    let mut admin = w.db.connect_admin().await?;
    Ok(sqlx::query_as(
        "SELECT object_id, grantee_id, (extract(epoch FROM expires_at) * 1000000)::bigint FROM grants \
         ORDER BY object_id, grantee_id",
    )
    .fetch_all(&mut admin)
    .await?)
}

/// What the writes of an object left: its version, the workspace's permission version, the audit actions and the
/// events' types with their actor, each sorted.
#[derive(Debug, PartialEq, Eq)]
struct Left {
    version: Option<i64>,
    permission: Option<i64>,
    records: Vec<String>,
    events: Vec<(String, bool)>,
}

async fn left(w: &World, object_id: &str) -> Result<Left, Box<dyn Error>> {
    let mut admin = w.db.connect_admin().await?;
    let version = sqlx::query_scalar("SELECT version FROM grant_versions WHERE object_id = $1")
        .bind(object_id)
        .fetch_optional(&mut admin)
        .await?;
    let permission = sqlx::query_scalar(
        "SELECT version FROM workspace_permission_versions WHERE workspace_id = $1",
    )
    .bind(w.ws)
    .fetch_optional(&mut admin)
    .await?;
    let records =
        sqlx::query_scalar("SELECT action FROM audit_records WHERE object_id = $1 ORDER BY action")
            .bind(object_id)
            .fetch_all(&mut admin)
            .await?;
    let events = sqlx::query_as(
        "SELECT type, actor->>'system' IS NOT NULL FROM outbox WHERE data->>'object_id' = $1 ORDER BY 1, 2",
    )
    .bind(object_id)
    .fetch_all(&mut admin)
    .await?;
    Ok(Left {
        version,
        permission,
        records,
        events,
    })
}

fn texts(of: &[&str]) -> Vec<String> {
    of.iter().map(ToString::to_string).collect()
}

fn events(of: &[(&str, bool)]) -> Vec<(String, bool)> {
    of.iter().map(|(t, s)| ((*t).to_owned(), *s)).collect()
}

fn in_hours(hours: i64) -> Result<Timestamp, jiff::Error> {
    Timestamp::now().checked_add(SignedDuration::from_hours(hours))
}

/// One step of the sweep in a loop transaction of its own.
async fn step(w: &World, work: &ExpiredGrants) -> Result<Step, Box<dyn Error>> {
    let mut tx = w.db.store.cross_organization().await?;
    let step = work.run(&mut tx, Timestamp::now()).await?;
    tx.commit().await?;
    Ok(step)
}

/// Steps until the sweep is done; how many ran.
async fn sweep(w: &World, work: &ExpiredGrants) -> Result<usize, Box<dyn Error>> {
    for ran in 1..=20 {
        if matches!(step(w, work).await?, Step::Done) {
            return Ok(ran);
        }
    }
    Err("the sweep does not end".into())
}

#[tokio::test]
async fn an_add_keeps_sets_moves_and_drops_the_end_of_a_live_row() -> TestResult {
    let w = world().await?;
    let entry = read(w.person);
    let (one, two) = (in_hours(1)?, in_hours(2)?);
    // Each step: the end asked, whether the call changes the row, and the end the row then has.
    let steps = [
        (End::At(one), true, Some(one)),
        (End::Keep, false, Some(one)),
        (End::At(one), false, Some(one)),
        (End::At(two), true, Some(two)),
        (End::Never, true, None),
        (End::Never, false, None),
        (End::Keep, false, None),
        (End::At(one), true, Some(one)),
    ];
    for (at, (end, changed, has)) in steps.into_iter().enumerate() {
        let written = write(&w, &call(&w, "t", &[add(entry, end)], &[])).await?;
        assert_eq!(written.changed, changed, "step {at}");
        assert_eq!(written.added.len(), usize::from(at == 0), "step {at}");
        assert_eq!(
            written.updated.len(),
            usize::from(changed && at > 0),
            "step {at}"
        );
        assert_eq!(
            rows(&w).await?,
            vec![("t".to_owned(), w.person, has.map(Timestamp::as_microsecond))],
            "step {at}"
        );
    }
    let left = left(&w, "t").await?;
    assert_eq!((left.version, left.permission), (Some(4), Some(4)));
    assert_eq!(
        left.records,
        texts(&[
            "grant.create",
            "grant.update",
            "grant.update",
            "grant.update"
        ])
    );
    // Another end takes no right away at once, so there is no `grant.revoked`.
    assert_eq!(left.events, events(&[("grant.changed", false); 4]));
    Ok(())
}

#[tokio::test]
async fn an_end_on_manage_in_the_past_or_given_twice_is_refused() -> TestResult {
    let w = world().await?;
    let manage = Entry {
        verb: Verb::Manage,
        grantee: w.person,
    };
    let entry = read(w.person);
    let soon = End::At(in_hours(1)?);
    let past = End::At(in_hours(-1)?);

    let error = refused(&w, &call(&w, "t", &[add(manage, soon)], &[])).await?;
    assert!(
        matches!(error, WriteError::EndOnManage(e) if e == manage),
        "{error:?}"
    );
    let error = refused(&w, &call(&w, "t", &[add(entry, past)], &[])).await?;
    assert!(
        matches!(error, WriteError::PastEnd(e) if e == entry),
        "{error:?}"
    );
    let twice = [add(entry, soon), add(entry, End::Never)];
    let error = refused(&w, &call(&w, "t", &twice, &[])).await?;
    assert!(
        matches!(error, WriteError::Both(e) if e == entry),
        "{error:?}"
    );
    assert!(rows(&w).await?.is_empty());

    // `null` on MANAGE says what is already so.
    assert!(
        write(&w, &call(&w, "t", &[add(manage, End::Never)], &[]))
            .await?
            .changed
    );
    Ok(())
}

#[tokio::test]
async fn a_grant_after_the_end_is_a_new_row_and_the_old_one_is_recorded() -> TestResult {
    let w = world().await?;
    let entry = read(w.person);
    let hour = [add(entry, End::At(in_hours(1)?))];
    write(&w, &call(&w, "t", &hour, &[])).await?;
    assert_eq!(end_now(&w, "t").await?, 1);

    // The end is absent: the lapsed row's is not kept.
    let again = write(&w, &call(&w, "t", &[entry.into()], &[])).await?;
    assert_eq!((again.added, again.updated), (vec![entry], vec![]));
    assert_eq!(rows(&w).await?, vec![("t".to_owned(), w.person, None)]);
    let left = left(&w, "t").await?;
    assert_eq!(left.version, Some(again.version));
    assert_eq!(left.permission, again.permission_version);
    assert_eq!(
        left.records,
        texts(&["grant.create", "grant.create", "grant.expire"])
    );
    assert_eq!(
        left.events,
        events(&[
            ("grant.changed", false),
            ("grant.changed", false),
            ("grant.revoked", true)
        ])
    );
    Ok(())
}

#[tokio::test]
async fn a_remove_after_the_end_changes_nothing_and_records_the_end() -> TestResult {
    let w = world().await?;
    let entry = read(w.person);
    write(
        &w,
        &call(&w, "t", &[add(entry, End::At(in_hours(1)?))], &[]),
    )
    .await?;
    end_now(&w, "t").await?;
    let gone = write(&w, &call(&w, "t", &[], &[entry])).await?;
    assert_eq!(
        (gone.changed, gone.version, gone.permission_version),
        (false, 2, Some(2))
    );
    assert!(gone.removed.is_empty());
    assert!(rows(&w).await?.is_empty());
    assert_eq!(
        left(&w, "t").await?,
        Left {
            version: Some(2),
            permission: Some(2),
            records: texts(&["grant.create", "grant.expire"]),
            events: events(&[
                ("grant.changed", false),
                ("grant.changed", true),
                ("grant.revoked", true)
            ]),
        }
    );
    Ok(())
}

#[tokio::test]
async fn a_list_read_before_the_end_is_stale_after_it() -> TestResult {
    let w = world().await?;
    let hour = [add(read(w.person), End::At(in_hours(1)?))];
    let version = write(&w, &call(&w, "t", &hour, &[])).await?.version;
    end_now(&w, "t").await?;
    let adds = [read(w.agent).into()];
    let mut put = call(&w, "t", &adds, &[]);
    put.if_match = Some(version);
    let stale = outcome(&w, &put).await?;
    assert_eq!(
        stale,
        GrantOutcome::Stale {
            expected: version,
            current: version + 1
        }
    );
    // The stale call removed and recorded the lapsed row and wrote none of its own.
    assert!(rows(&w).await?.is_empty());
    assert_eq!(
        left(&w, "t").await?.records,
        texts(&["grant.create", "grant.expire"])
    );
    // A fresh read is answered: the same refusal does not come twice.
    put.if_match = Some(version + 1);
    assert!(matches!(
        outcome(&w, &put).await?,
        GrantOutcome::Written(written) if written.changed
    ));
    Ok(())
}

/// The row ends while `grant_write` runs, after it read the row as live.
#[tokio::test]
async fn a_row_that_ends_between_the_read_and_the_removal_is_recorded_once() -> TestResult {
    let w = world().await?;
    let entry = read(w.person);
    write(
        &w,
        &call(&w, "t", &[add(entry, End::At(in_hours(1)?))], &[]),
    )
    .await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::raw_sql(
        "ALTER FUNCTION grants_lapse(text, text) RENAME TO grants_lapse_inner; \
         CREATE FUNCTION grants_lapse(of_type text, of_id text) \
         RETURNS TABLE (id uuid, verb text, kind text, grantee_id uuid, granted_by uuid, expires_at timestamptz) \
         LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public, pg_temp AS $fn$ \
         BEGIN \
           UPDATE grants g SET granted_at = statement_timestamp() - interval '1 hour', \
                  expires_at = statement_timestamp() WHERE g.object_id = of_id; \
           RETURN QUERY SELECT * FROM grants_lapse_inner(of_type, of_id); \
         END $fn$; \
         GRANT EXECUTE ON FUNCTION grants_lapse(text, text) TO krishiv_platform_app;",
    )
    .execute(&mut admin)
    .await?;
    // Absent end on a row that was live when it was read: it is added again, not lost.
    let again = write(&w, &call(&w, "t", &[entry.into()], &[])).await?;
    assert_eq!(again.added, vec![entry]);
    assert_eq!(rows(&w).await?, vec![("t".to_owned(), w.person, None)]);
    assert_eq!(
        left(&w, "t").await?.records,
        texts(&["grant.create", "grant.create", "grant.expire"])
    );
    Ok(())
}

/// The row ends after `grant_write` read it as live and looked for lapsed rows: the `UPDATE` meets no row.
#[tokio::test]
async fn a_row_that_ends_before_its_update_is_added_again() -> TestResult {
    let w = world().await?;
    let entry = read(w.person);
    write(
        &w,
        &call(&w, "t", &[add(entry, End::At(in_hours(1)?))], &[]),
    )
    .await?;
    let mut holder = w.db.connect_admin().await?;
    sqlx::raw_sql("BEGIN").execute(&mut holder).await?;
    sqlx::query(
        "UPDATE grants SET granted_at = now() - interval '2 hours', expires_at = now() - interval '1 minute' \
         WHERE object_id = 't'",
    )
    .execute(&mut holder)
    .await?;
    let two = [add(entry, End::At(in_hours(2)?))];
    let call = call(&w, "t", &two, &[]);
    let writer = write(&w, &call);
    let ender = async {
        blocked_writers(&w, 1).await?;
        sqlx::raw_sql("COMMIT").execute(&mut holder).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (written, ended) = tokio::join!(writer, ender);
    ended?;
    let written = written?;
    assert_eq!((written.added, written.updated), (vec![entry], vec![]));
    assert_eq!(rows(&w).await?.len(), 1);
    assert_eq!(
        left(&w, "t").await?.records,
        texts(&["grant.create", "grant.create", "grant.expire"])
    );
    Ok(())
}

/// Waits until `count` connections of the test's database wait for a lock.
async fn blocked_writers(w: &World, count: i64) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut admin)
        .await?;
        if waiting >= count {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("no writer waited for a lock".into())
}

#[tokio::test]
async fn the_sweep_writes_what_a_revocation_writes_and_leaves_live_rows() -> TestResult {
    let w = world().await?;
    let hour = End::At(in_hours(1)?);
    for object in ["a", "b", "live"] {
        let adds = [add(read(w.person), hour), add(read(w.agent), End::Never)];
        write(&w, &call(&w, object, &adds, &[])).await?;
    }
    // Only the person's rows on `a` and `b` end.
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE grants SET granted_at = now() - interval '2 hours', expires_at = now() - interval '1 minute' \
         WHERE object_id IN ('a', 'b') AND grantee_id = $1",
    )
    .bind(w.person)
    .execute(&mut admin)
    .await?;
    let before = left(&w, "live").await?;

    assert_eq!(sweep(&w, &ExpiredGrants::new(w.db.store.clone())).await?, 2);
    let held: Vec<(String, Uuid)> = rows(&w).await?.into_iter().map(|r| (r.0, r.1)).collect();
    assert_eq!(held.len(), 4, "{held:?}");
    assert!(!held.contains(&("a".to_owned(), w.person)));
    assert!(!held.contains(&("b".to_owned(), w.person)));
    for object in ["a", "b"] {
        assert_eq!(
            left(&w, object).await?,
            Left {
                version: Some(2),
                // One raise for the step, not one per object.
                permission: before.permission.map(|v| v + 1),
                records: texts(&["grant.create", "grant.create", "grant.expire"]),
                events: events(&[("grant.changed", false), ("grant.revoked", true)]),
            },
            "{object}"
        );
    }
    let after = left(&w, "live").await?;
    assert_eq!(
        (after.version, after.records, after.events),
        (before.version, before.records, before.events)
    );
    let told: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox WHERE type = 'grant.changed' AND actor->>'system' IS NOT NULL",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(told, 1);
    let record: (Option<Uuid>, String, String) = sqlx::query_as(
        "SELECT principal_id, privilege, details->>'grantee_id' FROM audit_records \
         WHERE action = 'grant.expire' AND object_id = 'a'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(record, (None, "READ".to_owned(), w.person.to_string()));
    Ok(())
}

/// Two workspaces of one organization, three lapsed objects and a live one, two objects a step.
#[tokio::test]
async fn the_sweep_takes_a_bounded_number_of_objects_a_step_and_every_workspace() -> TestResult {
    let mut w = world().await?;
    let (first, second) = (w.ws, Uuid::new_v4());
    let label = format!("l{}", second.simple());
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'b', 'b', $3, 'local')",
    )
    .bind(w.org)
    .bind(second)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let hour = End::At(in_hours(1)?);
    for (ws, object) in [(first, "a"), (first, "b"), (second, "c"), (second, "live")] {
        w.ws = ws;
        write(&w, &call(&w, object, &[add(read(w.person), hour)], &[])).await?;
    }
    for object in ["a", "b", "c"] {
        assert_eq!(end_now(&w, object).await?, 1);
    }
    let work = ExpiredGrants::new(w.db.store.clone()).batch(2);
    assert!(matches!(step(&w, &work).await?, Step::More));
    assert_eq!(rows(&w).await?.len(), 2);
    assert!(matches!(step(&w, &work).await?, Step::More));
    let kept: Vec<String> = rows(&w).await?.into_iter().map(|r| r.0).collect();
    assert_eq!(kept, ["live"]);
    assert!(matches!(step(&w, &work).await?, Step::Done));
    // Two writes each, and at least one more version for the rows taken.
    for ws in [first, second] {
        w.ws = ws;
        assert!(left(&w, "a").await?.permission >= Some(3));
    }
    Ok(())
}

/// The sweep found the row lapsed, and an extension committed before the sweep got the object's lock.
#[tokio::test]
async fn the_sweep_respects_an_end_moved_while_it_waited() -> TestResult {
    let w = world().await?;
    write(
        &w,
        &call(&w, "t", &[add(read(w.person), End::At(in_hours(1)?))], &[]),
    )
    .await?;
    end_now(&w, "t").await?;
    let mut holder = w.db.connect_admin().await?;
    sqlx::raw_sql(
        "BEGIN; SELECT version FROM grant_versions WHERE object_id = 't' FOR UPDATE; \
         UPDATE grants SET expires_at = now() + interval '1 hour' WHERE object_id = 't'",
    )
    .execute(&mut holder)
    .await?;
    let work = ExpiredGrants::new(w.db.store.clone());
    let extender = async {
        blocked_writers(&w, 1).await?;
        sqlx::raw_sql("COMMIT").execute(&mut holder).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (stepped, extended) = tokio::join!(step(&w, &work), extender);
    extended?;
    assert!(matches!(stepped?, Step::Done));
    assert_eq!(rows(&w).await?.len(), 1);
    assert_eq!(left(&w, "t").await?.records, texts(&["grant.create"]));
    Ok(())
}

/// A writer holds the second object while the sweep takes both; then it writes: neither waits for the other forever.
#[tokio::test]
async fn the_sweep_and_a_writer_of_its_second_object_do_not_deadlock() -> TestResult {
    let w = world().await?;
    let hour = End::At(in_hours(1)?);
    for object in ["a", "b"] {
        write(&w, &call(&w, object, &[add(read(w.person), hour)], &[])).await?;
        end_now(&w, object).await?;
    }
    let mut writer = tx(&w).await?;
    sqlx::query("SELECT version FROM grant_versions WHERE object_id = 'b' FOR UPDATE")
        .execute(&mut *writer)
        .await?;
    let adds = [read(w.agent).into()];
    let put = call(&w, "b", &adds, &[]);
    let work = ExpiredGrants::new(w.db.store.clone());
    let write = async {
        blocked_writers(&w, 1).await?;
        // Takes the permission version while the sweep waits for `b`.
        let written = grant_write(&mut writer, &put).await?;
        writer.commit().await?;
        Ok::<_, Box<dyn Error>>(written)
    };
    let (stepped, written) = tokio::join!(step(&w, &work), write);
    assert!(matches!(stepped?, Step::More));
    assert!(matches!(written?, GrantOutcome::Written(w) if w.changed));
    let held: Vec<(String, Uuid)> = rows(&w).await?.into_iter().map(|r| (r.0, r.1)).collect();
    assert_eq!(held, vec![("b".to_owned(), w.agent)]);
    for object in ["a", "b"] {
        let expired = left(&w, object).await?.records;
        assert_eq!(
            expired.iter().filter(|a| *a == "grant.expire").count(),
            1,
            "{object}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_failing_step_writes_nothing() -> TestResult {
    let w = world().await?;
    write(
        &w,
        &call(&w, "t", &[add(read(w.person), End::At(in_hours(1)?))], &[]),
    )
    .await?;
    end_now(&w, "t").await?;
    let before = left(&w, "t").await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::raw_sql(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
         $fn$ BEGIN RAISE EXCEPTION 'no'; END $fn$; \
         CREATE TRIGGER refuse BEFORE INSERT OR UPDATE ON workspace_permission_versions \
         FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .execute(&mut admin)
    .await?;
    let work = ExpiredGrants::new(w.db.store.clone());
    assert!(step(&w, &work).await.is_err());
    assert_eq!(rows(&w).await?.len(), 1);
    assert_eq!(left(&w, "t").await?, before);

    sqlx::raw_sql("DROP TRIGGER refuse ON workspace_permission_versions")
        .execute(&mut admin)
        .await?;
    sweep(&w, &work).await?;
    assert!(rows(&w).await?.is_empty());
    Ok(())
}

/// A grantee is deleted while the application's role cannot see the lapsed row that names it.
#[tokio::test]
async fn a_principal_with_only_lapsed_grants_can_be_deleted() -> TestResult {
    let w = world().await?;
    write(
        &w,
        &call(&w, "t", &[add(read(w.person), End::At(in_hours(1)?))], &[]),
    )
    .await?;
    end_now(&w, "t").await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let deleted = sqlx::query("DELETE FROM principals WHERE id = $1")
        .bind(w.person)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    assert_eq!(deleted, 1);
    assert!(rows(&w).await?.is_empty());
    Ok(())
}

/// An object is purged (its version and the grants the application's role sees go with it) while a lapsed row of it
/// stays, hidden. The sweep removes that row and tells nobody: there is no object left to say it of, and no version
/// is made for it.
#[tokio::test]
async fn the_lapsed_rows_of_a_purged_object_go_without_an_event() -> TestResult {
    let w = world().await?;
    let adds = [
        add(read(w.person), End::At(in_hours(1)?)),
        add(read(w.agent), End::Never),
    ];
    write(&w, &call(&w, "t", &adds, &[])).await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE grants SET granted_at = now() - interval '2 hours', expires_at = now() - interval '1 minute' \
         WHERE object_id = 't' AND grantee_id = $1",
    )
    .bind(w.person)
    .execute(&mut admin)
    .await?;
    let mut tx = tx(&w).await?;
    for sql in [
        "DELETE FROM grants WHERE workspace_id = $1 AND object_id = 't'",
        "DELETE FROM grant_versions WHERE workspace_id = $1 AND object_id = 't'",
    ] {
        let gone = sqlx::query(sql)
            .bind(w.ws)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        assert_eq!(gone, 1, "{sql}");
    }
    tx.commit().await?;
    assert_eq!(rows(&w).await?.len(), 1);
    let before = left(&w, "t").await?;
    assert_eq!(before.version, None);

    sweep(&w, &ExpiredGrants::new(w.db.store.clone())).await?;
    assert!(rows(&w).await?.is_empty());
    assert_eq!(left(&w, "t").await?, before);
    Ok(())
}

/// The statements of a server of the release before, which knows nothing of `expires_at`.
#[tokio::test]
async fn a_server_that_does_not_know_the_column_reads_and_writes_right() -> TestResult {
    let w = world().await?;
    write(
        &w,
        &call(&w, "t", &[add(read(w.person), End::At(in_hours(1)?))], &[]),
    )
    .await?;
    end_now(&w, "t").await?;
    let mut tx = tx(&w).await?;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM grants WHERE object_id = 't'")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(seen, 0);
    let inserted = sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, 'table', 't', 'READ', '', $3, $4) \
         ON CONFLICT DO NOTHING",
    )
    .bind(w.ws)
    .bind(Uuid::new_v4())
    .bind(w.person)
    .bind(w.admin)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    assert_eq!(inserted, 1);
    assert_eq!(rows(&w).await?, vec![("t".to_owned(), w.person, None)]);
    Ok(())
}
