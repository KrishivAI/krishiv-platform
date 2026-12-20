// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the loops' tests share: a workspace and plain SQL in it.

use std::error::Error;
use std::sync::LazyLock;

use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use sqlx::Row as _;
use uuid::Uuid;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

/// Metrics no test reads.
pub(crate) fn uncounted() -> &'static Metrics {
    static METRICS: LazyLock<Metrics> = LazyLock::new(Metrics::new);
    &METRICS
}

/// Asserts that `metrics` has each of the sample lines `want`.
pub(crate) fn assert_counted(metrics: &Metrics, want: &[&str]) {
    let text = metrics.render();
    for line in want {
        assert!(text.lines().any(|l| l == *line), "{line}\n{text}");
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Workspace {
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
}

pub(crate) async fn workspace(
    db: &TestDb,
    org: Option<Uuid>,
    label: &str,
) -> Result<Workspace, Box<dyn Error>> {
    let ws = Uuid::new_v4();
    let new = org.is_none();
    let org = org.unwrap_or_else(Uuid::new_v4);
    let mut tx = db.store.organization(org).await?;
    if new {
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(org)
            .bind(label)
            .execute(&mut *tx)
            .await?;
    }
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
    tx.commit().await?;
    Ok(Workspace { org, ws })
}

pub(crate) async fn texts(
    db: &TestDb,
    w: Workspace,
    sql: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    texts_with(db, w, sql, &[]).await
}

/// [`texts`] with `binds` as `$1`, `$2` and so on.
pub(crate) async fn texts_with(
    db: &TestDb,
    w: Workspace,
    sql: &str,
    binds: &[&str],
) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()));
    for bind in binds {
        query = query.bind(*bind);
    }
    let rows = query.fetch_all(&mut *tx).await?;
    rows.iter()
        .map(|r| Ok(r.try_get::<String, _>(0)?))
        .collect()
}

pub(crate) async fn exec(db: &TestDb, w: Workspace, sql: &str) -> TestResult {
    exec_with(db, w, sql, &[]).await
}

/// [`exec`] with `binds` as `$1`, `$2` and so on.
pub(crate) async fn exec_with(db: &TestDb, w: Workspace, sql: &str, binds: &[&str]) -> TestResult {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()));
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
