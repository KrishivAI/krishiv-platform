// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The trash as `platformd` composes it (`catalog.md` section 5.1a "Trash"): the purge, on the housekeeping's
//! cross-organization connection, and a hard delete both take the grants with the row.

use std::error::Error;
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use platformd::purge_release::{Asked, NOTHING, ReleaseError, run};
use platformd::trash::{trash, trash_purge};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'p', 'p')",
    )
    .bind(org)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World { db, org, ws, owner })
}

impl World {
    /// A catalog of `kind` with one schema.
    async fn catalog(&self, kind: &str) -> Result<(Uuid, Uuid), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let catalog: Uuid = sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, \
                                   created_by, options) \
             VALUES ($1, $2, gen_random_uuid(), $3, $3, $3, \
                     CASE WHEN $3 = 'foreign' THEN gen_random_uuid() END, $4, $4, \
                     CASE WHEN $3 = 'foreign' THEN '{\"database\": \"db\"}'::jsonb ELSE '{}' END) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(kind)
        .bind(self.owner)
        .fetch_one(&mut *tx)
        .await?;
        let schema: Uuid = sqlx::query_scalar(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 's', 's', $4, $4) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(catalog)
        .bind(self.owner)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((catalog, schema))
    }

    async fn view(&self, schema: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'view', 'relation', $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(schema)
        .bind(name)
        .bind(self.owner)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn grant(&self, object_type: &str, object_id: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, 'READ', '', $5, $5)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(object_type)
        .bind(object_id)
        .bind(self.owner)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(object_type)
        .bind(object_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The object ids that still have a grant, each with its version row, sorted.
    async fn granted(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let grants: Vec<String> =
            sqlx::query_scalar("SELECT object_id FROM grants ORDER BY object_id")
                .fetch_all(&mut *tx)
                .await?;
        let versions: Vec<String> =
            sqlx::query_scalar("SELECT object_id FROM grant_versions ORDER BY object_id")
                .fetch_all(&mut *tx)
                .await?;
        tx.rollback().await?;
        assert_eq!(grants, versions);
        Ok(grants)
    }
}

/// The ids in the database's order (`ORDER BY object_id` follows its collation, so the test sorts both sides).
fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[tokio::test]
async fn the_purge_takes_the_grants_of_what_it_deletes() -> TestResult {
    let w = world().await?;
    let (catalog, schema) = w.catalog("managed").await?;
    let (kept, due, fresh) = (
        w.view(schema, "kept").await?,
        w.view(schema, "due").await?,
        w.view(schema, "fresh").await?,
    );
    for id in [kept, due, fresh] {
        w.grant("view", &id.to_string()).await?;
    }
    w.grant("schema", &schema.to_string()).await?;
    let now = Timestamp::now();
    let week = SignedDuration::from_hours(7 * 24);
    let trash = trash();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for (id, days) in [(due, 8), (fresh, 6)] {
        let dropped = now.checked_sub(SignedDuration::from_hours(days * 24))?;
        trash
            .drop_object(&mut tx, id, w.owner, dropped, week)
            .await?;
    }
    tx.commit().await?;
    assert_eq!(w.granted().await?.len(), 4, "a drop keeps the grants");

    let purge = async |at: Timestamp| -> TestResult {
        let work = trash.purge_work();
        loop {
            let mut tx = w.db.store.cross_organization().await?;
            let step = work.run(&mut tx, at).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(());
            }
        }
    };
    purge(now).await?;
    assert_eq!(
        sorted(w.granted().await?),
        sorted(vec![
            kept.to_string(),
            fresh.to_string(),
            schema.to_string()
        ])
    );

    // The whole tree, its catalog's and schema's grants too.
    w.grant("catalog", &catalog.to_string()).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    trash
        .drop_catalog(&mut tx, catalog, true, w.owner, now, week)
        .await?;
    tx.commit().await?;
    purge(now.checked_add(SignedDuration::from_hours(8 * 24))?).await?;
    assert_eq!(w.granted().await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_dropped_foreign_catalog_takes_the_grants_of_its_names() -> TestResult {
    let w = world().await?;
    let (catalog, schema) = w.catalog("foreign").await?;
    w.grant("foreign_catalog", &catalog.to_string()).await?;
    w.grant("foreign_schema", &format!("{catalog}/sales"))
        .await?;
    w.grant("foreign_table", &format!("{catalog}/sales/orders"))
        .await?;
    w.grant("schema", &schema.to_string()).await?;
    let elsewhere = format!("{}/sales", Uuid::new_v4());
    w.grant("foreign_schema", &elsewhere).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    trash()
        .drop_catalog(
            &mut tx,
            catalog,
            true,
            w.owner,
            Timestamp::now(),
            SignedDuration::from_hours(1),
        )
        .await?;
    tx.commit().await?;
    assert_eq!(w.granted().await?, [elsewhere]);
    Ok(())
}

/// Without a folder purge a due table is held: the log tells it once, not every run, and tells when it ends.
#[tokio::test]
async fn the_purge_logs_what_it_holds_when_that_changes() -> TestResult {
    let w = world().await?;
    let (_, schema) = w.catalog("managed").await?;
    let table = w.view(schema, "t").await?;
    let now = Timestamp::now();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE objects SET kind = 'table' WHERE id = $1")
        .bind(table)
        .execute(&mut *tx)
        .await?;
    let dropped = now.checked_sub(SignedDuration::from_hours(48))?;
    trash()
        .drop_object(
            &mut tx,
            table,
            w.owner,
            dropped,
            SignedDuration::from_hours(24),
        )
        .await?;
    tx.commit().await?;

    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let logged = Arc::clone(&lines);
    let work = trash_purge(None, move |line| {
        if let Ok(mut logged) = logged.lock() {
            logged.push(line.to_owned());
        }
    });
    let run = async || -> TestResult {
        let mut tx = w.db.store.cross_organization().await?;
        assert_eq!(work.run(&mut tx, now).await?, Step::Done);
        tx.commit().await?;
        Ok(())
    };
    run().await?;
    run().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE objects SET purge_after = purge_after + interval '30 days' WHERE id = $1")
        .bind(table)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    run().await?;
    let line =
        |n: u8| format!("{n} dropped objects past their time wait for their files to be deleted");
    assert_eq!(*lines.lock().map_err(|_| "poisoned")?, [line(1), line(0)]);
    Ok(())
}

/// `platformd purge`: `held` shows what the safety stop holds and the time to release, `release` records and allows
/// exactly that, and the binary answers a wrong command line with 2.
#[tokio::test]
async fn an_operator_releases_what_the_safety_stop_holds() -> TestResult {
    let w = world().await?;
    let store = &w.db.store;
    assert_eq!(run(store, Asked::Held).await?, format!("{NOTHING}\n"));
    let past = Timestamp::now().checked_sub(SignedDuration::from_hours(2))?;
    assert!(matches!(
        run(store, Asked::Release(past)).await,
        Err(ReleaseError::NothingHeld(_))
    ));

    let (_, schema) = w.catalog("managed").await?;
    let dropped = Timestamp::now().checked_sub(SignedDuration::from_hours(48))?;
    for i in 0..51 {
        let table = w.view(schema, &format!("t{i}")).await?;
        let mut tx = store.workspace(w.org, w.ws).await?;
        sqlx::query("UPDATE objects SET kind = 'table' WHERE id = $1")
            .bind(table)
            .execute(&mut *tx)
            .await?;
        trash()
            .drop_object(
                &mut tx,
                table,
                w.owner,
                dropped,
                SignedDuration::from_hours(24),
            )
            .await?;
        tx.commit().await?;
    }

    let text = run(store, Asked::Held).await?;
    assert!(text.contains("holds 51 dropped tables"), "{text}");
    let at: Timestamp = text
        .trim_end()
        .rsplit(' ')
        .next()
        .ok_or("no time")?
        .parse()?;
    let ahead = Timestamp::now().checked_add(SignedDuration::from_hours(1))?;
    assert!(matches!(
        run(store, Asked::Release(ahead)).await,
        Err(ReleaseError::TooLate(_))
    ));
    let text = run(store, Asked::Release(at)).await?;
    assert!(text.starts_with("released 51 dropped tables"), "{text}");
    assert_eq!(run(store, Asked::Held).await?, format!("{NOTHING}\n"));

    // One record: the refused releases wrote none.
    let mut admin = w.db.connect_admin().await?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT outcome, details->>'objects', details->>'through' FROM install_audit_records \
         WHERE action = 'purge.release'",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(rows, [("allowed".into(), "51".into(), at.to_string())]);

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_platformd"))
        .args(["purge", "release"])
        .output()?;
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr)?.contains("purge held"));
    Ok(())
}
