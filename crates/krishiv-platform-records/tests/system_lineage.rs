// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `system.lineage.tables` on a real Postgres (LI-1d; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the columns, the rows of
//! recorded runs in the order of their positions, and who may read them.

use std::error::Error;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use krishiv_platform_api::Caller;
use krishiv_platform_api::access::{HoldsCheck, HoldsFuture};
use krishiv_platform_api::lineage::{
    LineageNode, LineageObject, LineagePrincipalKind, LineageRecord, LineageRun, LineageSink,
    NoCopies,
};
use krishiv_platform_records::lineage::Lineage;
use krishiv_platform_records::system_lineage::{COLUMNS, SystemLineage, rows_after};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ErrorCode, PlatformId, TableId, VolumeId, WorkspaceId};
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

    async fn send(&self, record: &LineageRecord) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(record.org, record.workspace)
            .await?;
        self.sink.record(&mut tx, record).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Gives the events without a position theirs, in the order they were recorded.
    async fn stamp(&mut self) -> TestResult {
        sqlx::query(
            "UPDATE lineage_events e SET position = n.position, positioned_at = now() \
             FROM (SELECT id, (SELECT coalesce(max(position), 0) FROM lineage_events) \
                              + row_number() OVER (ORDER BY insert_order) AS position \
                   FROM lineage_events WHERE position IS NULL) n \
             WHERE e.id = n.id",
        )
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    async fn names(&self, after: i64, limit: i64) -> Result<Vec<(i64, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = rows_after(&mut tx, self.org, self.ws, after, limit).await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.position, r.row.source_table_name))
            .collect())
    }
}

fn node(object: LineageObject, name: Option<&str>) -> LineageNode {
    LineageNode {
        object,
        branch_id: None,
        name_at_time: name.map(str::to_owned),
    }
}

fn table(id: u128, name: &str) -> LineageNode {
    let object_id = Uuid::from_u128(id);
    node(LineageObject::Table { object_id }, Some(name))
}

/// Holds `manage` on this one workspace.
struct AdminOf(Uuid);

impl HoldsCheck for AdminOf {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let ws = WorkspaceId::from_uuid(self.0).to_string();
        let held =
            verb == "manage" && resource_kind == "workspace" && params == [("ws".to_owned(), ws)];
        Box::pin(async move { Ok(held) })
    }
}

#[tokio::test]
async fn a_row_has_the_columns_and_what_each_kind_of_object_is_called() -> TestResult {
    let mut f = Fixture::new().await?;
    let object_id = Uuid::from_u128(7);
    let connection_id = Uuid::from_u128(8);
    let volume = node(
        LineageObject::Volume {
            object_id,
            path_prefix: String::new(),
        },
        Some("main.raw.files"),
    );
    let outside = node(
        LineageObject::Outside {
            connection_id,
            remote_name: "public.orders".to_owned(),
        },
        Some("shop"),
    );
    let path = node(
        LineageObject::Path {
            redacted_url: "s3://bucket/in".to_owned(),
        },
        None,
    );
    let unnamed = node(
        LineageObject::Table {
            object_id: Uuid::from_u128(2),
        },
        None,
    );
    let mut record = f.record(
        vec![volume, outside, path, unnamed],
        vec![table(1, "main.sales.orders")],
    );
    // A recent day, half an hour before its end in UTC: an event of a day without a partition is left out, and a new
    // database has those of the last eight days only.
    let day = TimeZone::UTC
        .to_datetime(Timestamp::now())
        .date()
        .yesterday()?;
    record.at = format!("{day}T23:30:00Z").parse()?;
    f.send(&record).await?;
    f.stamp().await?;

    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    for limit in [i64::MIN, 0] {
        let one = rows_after(&mut tx, f.org, f.ws, 0, limit).await?;
        assert_eq!(one.len(), 1, "a read always moves on");
    }
    let rows = rows_after(&mut tx, f.org, f.ws, 0, 100).await?;
    let mut sources: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r.row.source_table_name.clone(),
                r.row.source_table_id.clone(),
            )
        })
        .collect();
    sources.sort();
    let unnamed = TableId::from_uuid(Uuid::from_u128(2)).to_string();
    let mut expected = vec![
        ("connection:shop/public.orders".to_owned(), None),
        (
            "main.raw.files".to_owned(),
            Some(VolumeId::from_uuid(object_id).to_string()),
        ),
        ("s3://bucket/in".to_owned(), None),
        (unnamed.clone(), Some(unnamed)),
    ];
    expected.sort();
    assert_eq!(sources, expected);

    let row = &rows[0].row;
    assert_eq!(row.workspace_id, WorkspaceId::from_uuid(f.ws).to_string());
    assert!(
        row.event_time.starts_with(&format!("{day}T23:30:00")),
        "{row:?}"
    );
    assert_eq!(row.event_date, day.to_string());
    assert_eq!(row.target_table_name, "main.sales.orders");
    let target = TableId::from_uuid(Uuid::from_u128(1)).to_string();
    assert_eq!(row.target_table_id, Some(target));
    assert_eq!(
        (row.edge_kind.as_str(), row.principal_kind.as_str()),
        ("ingest", "service")
    );
    assert_eq!(
        (&row.compute_id, &row.session_id, &row.query_id),
        (&None, &None, &None)
    );

    // The fields are the columns, in order, and only a nullable one is null.
    let text = serde_json::to_string(row)?;
    let value = serde_json::to_value(row)?;
    let mut at = 0;
    for column in COLUMNS {
        let key = format!("\"{}\":", column.name);
        at += text[at..].find(&key).ok_or(column.name)? + key.len();
        assert!(
            column.nullable || !value[column.name].is_null(),
            "{}",
            column.name
        );
    }
    assert_eq!(
        value.as_object().map(serde_json::Map::len),
        Some(COLUMNS.len())
    );
    Ok(())
}

#[tokio::test]
async fn rows_come_in_the_order_of_their_positions_and_only_once_they_have_one() -> TestResult {
    let mut f = Fixture::new().await?;
    for n in 1..=3 {
        let mut record = f.record(vec![table(n, &format!("t{n}"))], vec![table(9, "to")]);
        record.stream = format!("s{n}");
        f.send(&record).await?;
        if n < 3 {
            f.stamp().await?;
        }
    }
    let row = |n: i64| (n, format!("t{n}"));
    assert_eq!(
        f.names(0, 100).await?,
        [row(1), row(2)],
        "the third has none"
    );
    f.stamp().await?;
    assert_eq!(f.names(0, 2).await?, [row(1), row(2)]);
    assert_eq!(f.names(2, 2).await?, [row(3)]);
    assert!(f.names(3, 2).await?.is_empty());
    assert_eq!(f.names(0, -1).await?, [row(1)], "at least one row");
    Ok(())
}

#[tokio::test]
async fn only_an_admin_of_the_workspace_reads_the_table() -> TestResult {
    let mut f = Fixture::new().await?;
    f.send(&f.record(vec![table(1, "a")], vec![table(2, "b")]))
        .await?;
    f.stamp().await?;
    let caller = Caller {
        org_id: f.org,
        principal_id: Uuid::from_u128(5),
    };
    let read = SystemLineage::new(f.db.store.clone(), Arc::new(AdminOf(f.ws)));
    assert_eq!(read.read(&caller, f.ws, 0, 10).await?.len(), 1);

    let other = SystemLineage::new(f.db.store.clone(), Arc::new(AdminOf(Uuid::from_u128(6))));
    let refused = other.read(&caller, f.ws, 0, 10).await.err().ok_or("read")?;
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    // An admin of the same workspace id in another organization sees none of it.
    let stranger = Caller {
        org_id: Uuid::new_v4(),
        ..caller
    };
    assert!(
        read.read(&stranger, f.ws, 0, 10)
            .await
            .map_or(true, |rows| rows.is_empty())
    );
    Ok(())
}
