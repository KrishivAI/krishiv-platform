// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The lineage sink on a real Postgres (LI-1a; `KRISHIV_PLATFORM_TEST_DATABASE_URL`), with made-up records: a record
//! sent twice, also at the same time by two replicas or with its nodes in another order, is stored once; an object
//! keeps its node through a rename and a new object of the same name is another node; a day without a partition is
//! left out without failing the caller's transaction; the copy flag comes from the pipelines module; no secret of an
//! address is stored; and the coverage names what is recorded and since when.

use std::error::Error;
use std::sync::Arc;

use jiff::{Timestamp, ToSpan};
use krishiv_platform_api::lineage::{
    IsCopyFuture, LineageLeftOut, LineageNode, LineageObject, LineagePrincipalKind, LineageRecord,
    LineageRecorded, LineageRun, LineageSink, NoCopies, PipelineCopies,
};
use krishiv_platform_records::lineage::{
    Lineage, LineageSource, PART_PAIRS, coverage, register_writer,
};
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    admin: PgConnection,
    org: Uuid,
    ws: Uuid,
    sink: Lineage,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'w', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let admin = db.connect_admin().await?;
        Ok(Self {
            db,
            admin,
            org,
            ws,
            sink: Lineage::new(Arc::new(NoCopies)),
        })
    }

    fn record(&self, sources: Vec<LineageNode>, targets: Vec<LineageNode>) -> LineageRecord {
        LineageRecord {
            org: self.org,
            workspace: self.ws,
            run: LineageRun::Ingest {
                run_id: Uuid::from_u128(1),
            },
            stream: "orders".to_owned(),
            at: Timestamp::now(),
            principal_id: "p-1".to_owned(),
            principal_kind: LineagePrincipalKind::Service,
            job_id: None,
            job_run_id: None,
            pipeline_id: None,
            sources,
            targets,
        }
    }

    async fn send(&self, record: &LineageRecord) -> Result<LineageRecorded, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(record.org, record.workspace)
            .await?;
        let recorded = self.sink.record(&mut tx, record).await?;
        tx.commit().await?;
        Ok(recorded)
    }

    /// Every event and every edge, without the random ids, sorted.
    async fn rows(&mut self) -> Result<(Vec<String>, Vec<String>), sqlx::Error> {
        let events = sqlx::query_scalar(
            "SELECT (to_jsonb(e) - 'id' - 'insert_order')::text FROM lineage_events e \
             ORDER BY source_node, target_node, event_key",
        )
        .fetch_all(&mut self.admin)
        .await?;
        let edges = sqlx::query_scalar(
            "SELECT (to_jsonb(e) - 'last_event_id')::text FROM lineage_edges e ORDER BY source_node, target_node, kind",
        )
        .fetch_all(&mut self.admin)
        .await?;
        Ok((events, edges))
    }
}

fn table(id: u128, name: &str) -> LineageNode {
    LineageNode {
        object: LineageObject::Table {
            object_id: Uuid::from_u128(id),
        },
        branch_id: None,
        name_at_time: Some(name.to_owned()),
    }
}

fn path(url: &str) -> LineageNode {
    LineageNode {
        object: LineageObject::Path {
            redacted_url: url.to_owned(),
        },
        branch_id: None,
        name_at_time: None,
    }
}

const fn stored(events: u64) -> LineageRecorded {
    LineageRecorded {
        events,
        left_out: None,
    }
}

#[tokio::test]
async fn a_record_sent_again_changes_nothing() -> TestResult {
    let mut f = Fixture::new().await?;
    let mut record = f.record(
        vec![table(1, "a"), table(2, "b")],
        vec![table(3, "c"), table(1, "a")],
    );
    assert_eq!(f.send(&record).await?, stored(4));
    let before = f.rows().await?;
    // The table that is both read and written keeps the edge to itself.
    assert_eq!((before.0.len(), before.1.len()), (4, 4));

    record.sources.reverse();
    record.targets.reverse();
    record.sources.push(table(1, "a"));
    assert_eq!(f.send(&record).await?, stored(0));
    assert_eq!(f.rows().await?, before);

    // The next commit of the same stream reads something else: new events, and the shared edge counts both.
    record.sources = vec![table(1, "a")];
    record.at = record.at.checked_add(1.microsecond())?;
    assert_eq!(f.send(&record).await?, stored(2));
    let counts: Vec<i64> = sqlx::query_scalar(
        "SELECT event_count FROM lineage_edges ORDER BY source_node, target_node",
    )
    .fetch_all(&mut f.admin)
    .await?;
    assert_eq!(counts, [2, 2, 1, 1]);
    Ok(())
}

#[tokio::test]
async fn two_replicas_with_one_record_leave_one_set_of_rows() -> TestResult {
    let mut f = Fixture::new().await?;
    let there = f.record(
        (0..40).map(|n| table(n, "s")).collect(),
        (100..130).map(|n| table(n, "t")).collect(),
    );
    let mut back = there.clone();
    back.sources.reverse();
    back.targets.reverse();
    let (a, b) = tokio::join!(f.send(&there), f.send(&back));
    assert_eq!(a?.events + b?.events, 1_200);
    let (events, edges) = f.rows().await?;
    assert_eq!((events.len(), edges.len()), (1_200, 1_200));
    let most: Option<i64> = sqlx::query_scalar("SELECT max(event_count) FROM lineage_edges")
        .fetch_one(&mut f.admin)
        .await?;
    assert_eq!(most, Some(1));
    Ok(())
}

#[tokio::test]
async fn a_large_record_in_another_order_gives_the_same_rows() -> TestResult {
    let mut f = Fixture::new().await?;
    // 2,500 pairs in three parts; the second part begins and ends in the middle of a source.
    let mut record = f.record(
        (0..4).map(|n| table(n, "s")).collect(),
        (100..725).map(|n| table(n, "t")).collect(),
    );
    assert_eq!(f.send(&record).await?, stored(2_500));
    let before = f.rows().await?;
    assert_eq!((before.0.len(), before.1.len()), (2_500, 2_500));
    let parts: Vec<i64> =
        sqlx::query_scalar("SELECT count(*) FROM lineage_events GROUP BY event_key ORDER BY 1")
            .fetch_all(&mut f.admin)
            .await?;
    assert_eq!(
        parts,
        [500, i64::try_from(PART_PAIRS)?, i64::try_from(PART_PAIRS)?]
    );
    // Every pair is there, not only the right number of rows.
    let sources_and_targets: Vec<i64> = sqlx::query_scalar(
        "SELECT count(DISTINCT target_id) FROM lineage_events GROUP BY source_id",
    )
    .fetch_all(&mut f.admin)
    .await?;
    assert_eq!(sources_and_targets, [625, 625, 625, 625]);

    record.sources.rotate_left(1);
    record.targets.reverse();
    assert_eq!(f.send(&record).await?, stored(0));
    assert_eq!(f.rows().await?, before);
    Ok(())
}

/// The targets are part of the key once there is more than one part: a part's pairs depend on them.
#[tokio::test]
async fn a_large_record_with_another_target_is_another_record() -> TestResult {
    let mut f = Fixture::new().await?;
    let mut record = f.record(
        vec![table(0, "s")],
        (100..1_101).map(|n| table(n, "t")).collect(),
    );
    assert_eq!(f.send(&record).await?, stored(1_001));
    record.targets.push(table(2_000, "t"));
    assert_eq!(f.send(&record).await?, stored(1_002));
    let counts: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT event_count, count(*) FROM lineage_edges GROUP BY event_count ORDER BY 1",
    )
    .fetch_all(&mut f.admin)
    .await?;
    assert_eq!(counts, [(1, 1), (2, 1_001)]);
    Ok(())
}

#[tokio::test]
async fn the_day_of_an_event_is_the_day_in_utc() -> TestResult {
    let mut f = Fixture::new().await?;
    let midnight = Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .start_of_day()?
        .timestamp();
    let mut record = f.record(vec![table(1, "a")], vec![table(2, "b")]);
    for at in [midnight.checked_sub(1.microsecond())?, midnight] {
        record.at = at;
        assert_eq!(f.send(&record).await?, stored(1));
    }
    let days: Vec<String> = sqlx::query_scalar(
        "SELECT (day AT TIME ZONE 'UTC')::text FROM lineage_events ORDER BY day",
    )
    .fetch_all(&mut f.admin)
    .await?;
    let day = |at: Timestamp| at.strftime("%Y-%m-%d 00:00:00").to_string();
    assert_eq!(
        days,
        [day(midnight.checked_sub(1.second())?), day(midnight)]
    );
    Ok(())
}

#[tokio::test]
async fn a_rename_keeps_the_node_and_a_new_object_of_the_name_is_another() -> TestResult {
    let mut f = Fixture::new().await?;
    let mut record = f.record(vec![table(1, "raw")], vec![table(2, "orders")]);
    f.send(&record).await?;
    // Renamed, then dropped and made again under the old name.
    record.at = record.at.checked_add(1.millisecond())?;
    record.run = LineageRun::Ingest {
        run_id: Uuid::from_u128(2),
    };
    record.targets = vec![table(2, "orders_v2")];
    f.send(&record).await?;
    record.run = LineageRun::Ingest {
        run_id: Uuid::from_u128(3),
    };
    record.targets = vec![table(3, "orders")];
    f.send(&record).await?;
    // A late record from before the rename does not bring the old name back.
    record.at = record.at.checked_sub(1.second())?;
    record.run = LineageRun::Ingest {
        run_id: Uuid::from_u128(4),
    };
    record.targets = vec![table(2, "orders")];
    f.send(&record).await?;
    let edges: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT target_node, target_name, event_count FROM lineage_edges ORDER BY target_node",
    )
    .fetch_all(&mut f.admin)
    .await?;
    assert_eq!(
        edges,
        [
            (
                format!("table:{}", Uuid::from_u128(2)),
                "orders_v2".to_owned(),
                3
            ),
            (
                format!("table:{}", Uuid::from_u128(3)),
                "orders".to_owned(),
                1
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_day_without_a_partition_is_left_out_and_the_work_still_commits() -> TestResult {
    let mut f = Fixture::new().await?;
    let mut record = f.record(vec![table(1, "a")], vec![table(2, "b")]);
    for (days, why) in [
        (-4_000, LineageLeftOut::TooOld),
        (4_000, LineageLeftOut::ClockAhead),
    ] {
        record.at = Timestamp::now().checked_add((days * 24).hours())?;
        let mut tx = f.db.store.workspace(f.org, f.ws).await?;
        let recorded = f.sink.record(&mut tx, &record).await?;
        assert_eq!(
            recorded,
            LineageRecorded {
                events: 0,
                left_out: Some(why)
            }
        );
        // The transaction is still good.
        sqlx::query("SELECT 1").execute(&mut *tx).await?;
        tx.commit().await?;
    }
    assert_eq!(f.rows().await?, (vec![], vec![]));
    // And nothing to store is no error either.
    assert_eq!(
        f.send(&f.record(vec![], vec![table(2, "b")])).await?,
        stored(0)
    );
    Ok(())
}

/// Says that one pipeline is a copy.
struct OneCopy(Uuid);

impl PipelineCopies for OneCopy {
    fn is_copy<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        _workspace: Uuid,
        pipeline: Uuid,
    ) -> IsCopyFuture<'a> {
        Box::pin(std::future::ready(Ok(pipeline == self.0)))
    }
}

#[tokio::test]
async fn the_kind_the_key_and_the_copy_flag_come_from_the_run() -> TestResult {
    let mut f = Fixture::new().await?;
    let (copy, original) = (Uuid::from_u128(50), Uuid::from_u128(51));
    f.sink = Lineage::new(Arc::new(OneCopy(copy)));
    let update_id = Uuid::from_u128(9);
    let runs = [
        (LineageRun::Pipeline { update_id }, Some(copy)),
        (
            LineageRun::Refresh {
                dataset_id: update_id,
                refresh_id: "r/1".to_owned(),
            },
            Some(original),
        ),
        (LineageRun::Sync { run_id: update_id }, None),
    ];
    for (run, pipeline_id) in runs {
        let mut record = f.record(vec![table(1, "a")], vec![table(2, "b")]);
        record.run = run;
        record.pipeline_id = pipeline_id;
        assert_eq!(f.send(&record).await?, stored(1));
    }
    let rows: Vec<(String, String, bool, String)> = sqlx::query_as(
        "SELECT kind, event_source, is_copy, event_key FROM lineage_events ORDER BY kind",
    )
    .fetch_all(&mut f.admin)
    .await?;
    let kinds: Vec<_> = rows
        .iter()
        .map(|r| (r.0.as_str(), r.1.as_str(), r.2))
        .collect();
    assert_eq!(
        kinds,
        [
            ("pipeline", "pipeline", true),
            ("refresh", "refresh", false),
            ("sync", "sync", false)
        ]
    );
    let segments: Vec<_> = rows.iter().map(|r| r.3.split('/').count()).collect();
    assert_eq!(segments, [5, 6, 5], "{rows:?}");
    // One edge per kind.
    assert_eq!(f.rows().await?.1.len(), 3);
    Ok(())
}

#[tokio::test]
async fn an_edge_is_original_once_a_run_that_is_no_copy_recorded_it() -> TestResult {
    let mut f = Fixture::new().await?;
    let copy = Uuid::from_u128(50);
    f.sink = Lineage::new(Arc::new(OneCopy(copy)));
    let has_original = "SELECT has_original FROM lineage_edges";
    for (run, pipeline_id, wanted) in [
        (1, Some(copy), false),
        (2, None, true),
        (3, Some(copy), true),
    ] {
        let mut record = f.record(vec![table(1, "a")], vec![table(2, "b")]);
        record.run = LineageRun::Ingest {
            run_id: Uuid::from_u128(run),
        };
        record.pipeline_id = pipeline_id;
        assert_eq!(f.send(&record).await?, stored(1));
        let found: bool = sqlx::query_scalar(has_original)
            .fetch_one(&mut f.admin)
            .await?;
        assert_eq!(found, wanted, "after run {run}");
    }
    Ok(())
}

#[tokio::test]
async fn an_install_without_copies_marks_no_pipeline_as_a_copy() -> TestResult {
    let mut f = Fixture::new().await?;
    let sink: Arc<dyn LineageSink> = Arc::new(Lineage::new(Arc::new(NoCopies)));
    let copies: Arc<dyn PipelineCopies> = Arc::new(NoCopies);
    assert_eq!(format!("{sink:?} {copies:?}"), "LineageSink PipelineCopies");
    let people = [LineagePrincipalKind::Person, LineagePrincipalKind::Agent];
    for (n, principal_kind) in (1..).zip(people) {
        let mut record = f.record(vec![table(1, "a")], vec![table(2, "b")]);
        record.run = LineageRun::Pipeline {
            update_id: Uuid::from_u128(n),
        };
        record.pipeline_id = Some(Uuid::from_u128(50));
        record.principal_kind = principal_kind;
        assert_eq!(f.send(&record).await?, stored(1));
    }
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT principal_kind, is_copy FROM lineage_events ORDER BY principal_kind",
    )
    .fetch_all(&mut f.admin)
    .await?;
    assert_eq!(
        rows,
        [("agent".to_owned(), false), ("person".to_owned(), false)]
    );
    Ok(())
}

#[tokio::test]
async fn no_secret_of_an_address_is_stored() -> TestResult {
    let mut f = Fixture::new().await?;
    let record = f.record(
        vec![path(
            "https://user:hunter2@files.example/in.csv?sig=hunter2",
        )],
        vec![table(1, "t")],
    );
    f.send(&record).await?;
    let (events, edges) = f.rows().await?;
    assert_eq!((events.len(), edges.len()), (1, 1));
    for row in events.iter().chain(&edges) {
        assert!(row.contains("https://files.example/in.csv"), "{row}");
        assert!(!row.contains("hunter2"), "{row}");
    }
    Ok(())
}

#[tokio::test]
async fn coverage_names_what_is_recorded_and_since_when() -> TestResult {
    let mut f = Fixture::new().await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let none = coverage(&mut tx, f.org, f.ws).await?;
    assert_eq!(none.recorded, []);
    assert_eq!(
        none.not_recorded,
        [
            LineageSource::Engine,
            LineageSource::Pipeline,
            LineageSource::Ingest,
            LineageSource::View
        ]
    );
    assert_eq!(none.note(), Some("SQL and dbt: not recorded"));
    register_writer(&mut tx, LineageSource::Ingest).await?;
    register_writer(&mut tx, LineageSource::Pipeline).await?;
    tx.commit().await?;

    // The ingest writer is older than the workspace, the pipeline writer younger; a second start changes neither.
    sqlx::query(
        "UPDATE lineage_writers SET since = now() - interval '9 days' WHERE source = 'ingest'",
    )
    .execute(&mut f.admin)
    .await?;
    sqlx::query(
        "UPDATE lineage_writers SET since = '2100-01-01T00:00:00Z' WHERE source = 'pipeline'",
    )
    .execute(&mut f.admin)
    .await?;
    let created: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM created_at) * 1000000)::bigint FROM workspaces",
    )
    .fetch_one(&mut f.admin)
    .await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    register_writer(&mut tx, LineageSource::Pipeline).await?;
    register_writer(&mut tx, LineageSource::Engine).await?;
    let some = coverage(&mut tx, f.org, f.ws).await?;
    let sources: Vec<_> = some.recorded.iter().map(|c| c.source).collect();
    assert_eq!(
        sources,
        [
            LineageSource::Engine,
            LineageSource::Pipeline,
            LineageSource::Ingest
        ]
    );
    let since = |source| {
        some.recorded
            .iter()
            .find(|c| c.source == source)
            .map(|c| c.since)
    };
    assert_eq!(
        since(LineageSource::Ingest),
        Some(Timestamp::from_microsecond(created)?)
    );
    assert_eq!(
        since(LineageSource::Pipeline),
        Some("2100-01-01T00:00:00Z".parse()?)
    );
    assert_eq!(some.not_recorded, [LineageSource::View]);
    assert_eq!(some.note(), None);
    Ok(())
}
