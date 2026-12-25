// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The retention periods and legal holds a tenant sets (10.4, 12; AU-T8): scope, versions, the plan's bound, the
//! period in effect as the deletes read it, and the record of each change. On a real Postgres.

use std::error::Error;

use krishiv_platform_store::records::audit::{
    AuditRecord, Outcome, Party, PrincipalKind, RecordTable,
};
use krishiv_platform_store::records::retention::{MAX_DAYS, period_in_effect};
use krishiv_platform_store::records::settings::{
    Changed, Class, Lifted, Period, clear_period, lift_hold, period, place_hold, set_period,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_testkit::TestDb;
use sqlx::AssertSqlSafe;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization on `plan` with two workspaces.
async fn tenant(db: &TestDb, plan: &str) -> Result<(Uuid, Uuid, Uuid), Box<dyn Error>> {
    let org = Uuid::new_v4();
    let workspaces = [Uuid::new_v4(), Uuid::new_v4()];
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key, plan) VALUES ($1, 'o', 'o', $2)")
        .bind(org)
        .bind(plan)
        .execute(&mut *tx)
        .await?;
    for ws in workspaces {
        let label = format!("w{}", ws.simple());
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
    }
    tx.commit().await?;
    Ok((org, workspaces[0], workspaces[1]))
}

/// The caller's part of a record; the table and the action are the store's to set.
fn who() -> AuditRecord<'static> {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        "caller.set",
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: "p_1",
        name: None,
        kind: PrincipalKind::Person,
    });
    record
}

fn done(changed: Changed) -> Result<Period, String> {
    match changed {
        Changed::Done(period) => Ok(period),
        other => Err(format!("{other:?}")),
    }
}

async fn read(tx: &mut TenantTx, class: Class) -> Result<Period, Box<dyn Error>> {
    Ok(period(tx, class).await?.ok_or("no holder")?)
}

/// `action object_kind object_name changes` of every record of `table`, in order.
async fn records(tx: &mut TenantTx, table: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT concat_ws(' ', action, object_kind, object_name, changes #>> '{{0,field}}', \
             coalesce(changes #>> '{{0,before}}', '-'), coalesce(changes #>> '{{0,after}}', '-')) \
         FROM {table} WHERE principal_id = 'p_1' ORDER BY at, id"
    )))
    .fetch_all(&mut **tx)
    .await
}

#[tokio::test]
async fn a_workspaces_period_is_its_own_and_falls_back_to_its_organizations() -> TestResult {
    let db = TestDb::new().await?;
    let (org, a, b) = tenant(&db, "pro").await?;

    let mut tx = db.store.organization(org).await?;
    let before = read(&mut tx, Class::Audit).await?;
    assert_eq!(
        (before.days, before.bound, before.version()),
        (Some(365), 365, 0)
    );
    let set = done(set_period(&mut tx, Class::Audit, 100, Some(0), &who()).await?)?;
    assert_eq!(set.days, Some(100));
    tx.commit().await?;

    let mut tx = db.store.workspace(org, a).await?;
    assert_eq!(read(&mut tx, Class::Audit).await?.days, Some(100));
    // Longer than its organization's, within the plan's bound (section 10.1).
    let set = done(set_period(&mut tx, Class::Audit, 200, None, &who()).await?)?;
    assert_eq!(set.days, Some(200));
    assert_eq!(
        records(&mut tx, "audit_records").await?,
        ["retention.update retention audit days - 200"]
    );
    tx.commit().await?;

    let mut tx = db.store.workspace(org, b).await?;
    let other = read(&mut tx, Class::Audit).await?;
    assert_eq!((other.days, other.setting), (Some(100), None));
    assert_eq!(read(&mut tx, Class::History).await?.days, Some(30));
    done(set_period(&mut tx, Class::Audit, 50, None, &who()).await?)?;
    tx.commit().await?;

    let mut tx = db.store.workspace(org, a).await?;
    let cleared = done(clear_period(&mut tx, Class::Audit, None, &who()).await?)?;
    assert_eq!((cleared.days, cleared.setting), (Some(100), None));
    tx.commit().await?;

    // Clearing A's own row leaves B's.
    let mut tx = db.store.workspace(org, b).await?;
    assert_eq!(read(&mut tx, Class::Audit).await?.days, Some(50));
    tx.rollback().await?;

    let mut tx = db.store.organization(org).await?;
    let cleared = done(clear_period(&mut tx, Class::Audit, None, &who()).await?)?;
    assert_eq!(cleared.days, Some(365));
    assert!(matches!(
        clear_period(&mut tx, Class::Audit, None, &who()).await?,
        Changed::Unset(_)
    ));
    assert_eq!(
        records(&mut tx, "org_audit_records").await?,
        [
            "retention.update retention audit days - 100",
            "retention.delete retention audit days 100 -"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_stale_version_or_days_out_of_plan_change_and_record_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ..) = tenant(&db, "pro").await?;
    let mut tx = db.store.organization(org).await?;
    for days in [i32::MIN, 0, 366, i32::MAX] {
        assert_eq!(
            set_period(&mut tx, Class::Audit, days, None, &who()).await?,
            Changed::OutOfPlan { bound: 365 },
            "{days}"
        );
    }
    assert!(matches!(
        set_period(&mut tx, Class::Audit, 5, Some(7), &who()).await?,
        Changed::Stale(_)
    ));
    let first = done(set_period(&mut tx, Class::Audit, 365, Some(0), &who()).await?)?;
    let second = done(set_period(&mut tx, Class::Audit, 1, Some(first.version()), &who()).await?)?;
    assert_eq!(second.version(), first.version() + 1);
    assert!(matches!(
        clear_period(&mut tx, Class::Audit, Some(first.version()), &who()).await?,
        Changed::Stale(_)
    ));
    done(clear_period(&mut tx, Class::Audit, Some(second.version()), &who()).await?)?;
    // Cleared and set again: no version a reader still holds comes back.
    let third = done(set_period(&mut tx, Class::Audit, 2, None, &who()).await?)?;
    assert!(third.version() > second.version());
    assert_eq!(records(&mut tx, "org_audit_records").await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn the_open_edition_and_a_contract_are_bounded_by_the_longest_period() -> TestResult {
    let db = TestDb::new().await?;
    for (plan, default) in [("open", Some(90)), ("enterprise", None)] {
        let (org, ..) = tenant(&db, plan).await?;
        let mut tx = db.store.organization(org).await?;
        // Audit records: 90 days in the open edition, by contract otherwise.
        assert_eq!(read(&mut tx, Class::Audit).await?.days, default, "{plan}");
        let before = read(&mut tx, Class::History).await?;
        assert_eq!((before.days, before.bound), (default, MAX_DAYS), "{plan}");
        let set = done(set_period(&mut tx, Class::History, MAX_DAYS, None, &who()).await?)?;
        assert_eq!(set.days, Some(MAX_DAYS), "{plan}");
        assert_eq!(
            set_period(&mut tx, Class::History, MAX_DAYS + 1, None, &who()).await?,
            Changed::OutOfPlan { bound: MAX_DAYS }
        );
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
async fn every_period_reads_as_the_deletes_read_it() -> TestResult {
    let db = TestDb::new().await?;
    for plan in ["open", "trial", "pro", "ultra", "enterprise"] {
        let (org, a, b) = tenant(&db, plan).await?;
        for (ws, class, days) in [
            (None, "audit", 400),
            (Some(a), "audit", 40_000),
            (None, "history", 3),
            (Some(b), "samples", 12),
        ] {
            // Rows as an older plan left them, past the bound: the writer would refuse some of these.
            let mut tx = match ws {
                Some(ws) => db.store.workspace(org, ws).await?,
                None => db.store.organization(org).await?,
            };
            let sql = if ws.is_some() {
                "INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
                 VALUES ($1, current_setting('krishiv.workspace_id')::uuid, $2, $3, 'p')"
            } else {
                "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ($1, $2, $3, 'p')"
            };
            sqlx::query(sql)
                .bind(org)
                .bind(class)
                .bind(days)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        let hold = Uuid::new_v4();
        for held in [false, true] {
            if held {
                let mut tx = db.store.organization(org).await?;
                place_hold(&mut tx, hold, "case 7", &who())
                    .await?
                    .ok_or("no organization")?;
                tx.commit().await?;
            }
            for ws in [None, Some(a), Some(b)] {
                let mut xorg = db.store.cross_organization().await?;
                let deletes = period_in_effect(&mut xorg, org, ws)
                    .await?
                    .ok_or("no holder")?;
                xorg.rollback().await?;
                let mut tx = match ws {
                    Some(ws) => db.store.workspace(org, ws).await?,
                    None => db.store.organization(org).await?,
                };
                for class in Class::ALL {
                    let here = read(&mut tx, class).await?;
                    assert_eq!(
                        Some(&here.days),
                        deletes.get(class.as_str()),
                        "{plan} {ws:?} {class:?} held {held}"
                    );
                    assert_eq!(here.held, held);
                }
                tx.rollback().await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_hold_is_placed_and_lifted_once_each_recorded() -> TestResult {
    let db = TestDb::new().await?;
    let (org, a, _) = tenant(&db, "open").await?;
    let (other, ..) = tenant(&db, "open").await?;
    let id = Uuid::new_v4();

    let mut tx = db.store.organization(org).await?;
    let hold = place_hold(&mut tx, id, " case 7 ", &who())
        .await?
        .ok_or("no organization")?;
    assert_eq!(
        (
            hold.reason.as_str(),
            hold.set_by.as_str(),
            hold.lifted_at_us
        ),
        ("case 7", "p_1", None)
    );
    assert!(matches!(
        place_hold(&mut tx, Uuid::new_v4(), "  ", &who()).await,
        Err(StoreError::Refused(_))
    ));
    tx.commit().await?;

    let mut tx = db.store.organization(other).await?;
    assert_eq!(lift_hold(&mut tx, id, &who()).await?, Lifted::NotFound);
    tx.rollback().await?;

    let mut tx = db.store.workspace(org, a).await?;
    assert!(read(&mut tx, Class::Audit).await?.held);
    // A hold stops the deletes, not a setting (section 10.4): the period waits for the lift.
    let set = done(set_period(&mut tx, Class::Audit, 9, None, &who()).await?)?;
    assert_eq!(
        (set.days, set.held, set.setting.map(|s| s.days)),
        (None, true, Some(9))
    );
    for refused in [
        place_hold(&mut tx, Uuid::new_v4(), "r", &who()).await.err(),
        lift_hold(&mut tx, id, &who()).await.err(),
    ] {
        assert!(
            matches!(refused, Some(StoreError::Refused(_))),
            "{refused:?}"
        );
    }
    tx.rollback().await?;

    let mut tx = db.store.organization(org).await?;
    let Lifted::Done(lifted) = lift_hold(&mut tx, id, &who()).await? else {
        return Err("not lifted".into());
    };
    assert!(lifted.lifted_at_us >= Some(lifted.set_at_us));
    // Read back from the row: the stored reason is the trimmed one.
    assert_eq!(lifted.reason, "case 7");
    assert_eq!(
        lift_hold(&mut tx, id, &who()).await?,
        Lifted::Already(lifted)
    );
    assert!(!read(&mut tx, Class::Audit).await?.held);
    assert_eq!(
        records(&mut tx, "org_audit_records").await?,
        [
            "legal_hold.create legal_hold reason - case 7",
            "legal_hold.lift legal_hold state held lifted"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_missing_holder_or_principal_writes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ..) = tenant(&db, "open").await?;
    let mut tx = db.store.workspace(org, Uuid::new_v4()).await?;
    assert_eq!(period(&mut tx, Class::Audit).await?, None);
    assert_eq!(
        set_period(&mut tx, Class::Audit, 5, None, &who()).await?,
        Changed::NoHolder
    );
    assert_eq!(
        clear_period(&mut tx, Class::Audit, None, &who()).await?,
        Changed::NoHolder
    );
    tx.rollback().await?;
    let mut tx = db.store.organization(Uuid::new_v4()).await?;
    assert_eq!(
        place_hold(&mut tx, Uuid::new_v4(), "r", &who()).await?,
        None
    );
    tx.rollback().await?;

    let mut tx = db.store.organization(org).await?;
    let mut nobody = who();
    nobody.principal = None;
    for refused in [
        set_period(&mut tx, Class::Audit, 5, None, &nobody)
            .await
            .err(),
        clear_period(&mut tx, Class::Audit, None, &nobody)
            .await
            .err(),
        place_hold(&mut tx, Uuid::new_v4(), "r", &nobody)
            .await
            .err(),
        lift_hold(&mut tx, Uuid::new_v4(), &nobody).await.err(),
    ] {
        assert!(
            matches!(refused, Some(StoreError::Refused(_))),
            "{refused:?}"
        );
    }
    assert_eq!(records(&mut tx, "org_audit_records").await?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn two_changes_of_one_version_take_turns_and_the_second_is_stale() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ..) = tenant(&db, "open").await?;
    let mut first = db.store.organization(org).await?;
    done(set_period(&mut first, Class::Usage, 10, Some(0), &who()).await?)?;
    let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *first)
        .await?;
    let store = db.store.clone();
    let second = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        set_period(&mut tx, Class::Usage, 20, Some(0), &who()).await
    });
    // The second change is blocked by the first in Postgres itself, not only unfinished: a backend whose blockers
    // include the first's, within a bound.
    let mut admin = db.connect_admin().await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        assert!(
            !second.is_finished(),
            "the second change finished before the first committed"
        );
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid))",
        )
        .bind(first_pid)
        .fetch_one(&mut admin)
        .await?;
        if blocked > 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the second change never waited for the first"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    first.commit().await?;
    let Changed::Stale(now) = second.await?? else {
        return Err("the second change was not stale".into());
    };
    assert_eq!(now.setting.map(|s| s.days), Some(10));
    Ok(())
}

#[tokio::test]
async fn a_change_whose_record_is_refused_leaves_nothing_a_commit_keeps() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ..) = tenant(&db, "open").await?;
    let mut twice = who();
    twice.details = &[("k", "1"), ("k", "2")];
    let mut tx = db.store.organization(org).await?;
    let hold = Uuid::new_v4();
    for refused in [
        set_period(&mut tx, Class::Usage, 10, None, &twice)
            .await
            .err(),
        place_hold(&mut tx, hold, "case 7", &twice).await.err(),
    ] {
        assert!(
            matches!(refused, Some(StoreError::Refused(_))),
            "{refused:?}"
        );
    }
    // The caller commits anyway: neither change is kept, and the transaction stayed usable.
    tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    assert_eq!(read(&mut tx, Class::Usage).await?.setting, None);
    assert_eq!(lift_hold(&mut tx, hold, &who()).await?, Lifted::NotFound);
    assert_eq!(records(&mut tx, "org_audit_records").await?.len(), 0);
    Ok(())
}

#[test]
fn a_class_is_found_by_its_name() {
    for class in Class::ALL {
        assert_eq!(Class::parse(class.as_str()), Some(class));
    }
    assert_eq!(Class::parse("Audit"), None);
}
