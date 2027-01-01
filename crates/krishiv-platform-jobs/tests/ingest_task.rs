// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An `ingest` task's attempts on a real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`), with tables, files, a
//! database and computes of a script.

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_jobs::dispatch::{Claim, Dispatch, WORKSPACE_RUNNING};
use krishiv_platform_jobs::ingest_loads::FileVersion;
use krishiv_platform_jobs::ingest_task::{
    Cursor, CursorKind, FILE_CHANGED, IngestRunner, Order, Origin, SETTINGS_CHANGED, Seen,
    SeenTable, StreamWork, TARGET_NOT_EMPTY, VolumeLoads,
};
use krishiv_platform_jobs::loops::{RunnerFuture, TaskRunner as _};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::sql_task::Timing;
use krishiv_platform_loads::load::{Position, SourceKey};
use krishiv_platform_loads::next::{Snapshot, Table};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use uuid::Uuid;

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, exec, texts, uncounted};
use run::{COPY, OneCompute};

const STREAMS: &str = "SELECT concat_ws(' ', attempt, stream, state, rows_written, error_class) FROM ingest_streams \
                       ORDER BY attempt, stream";
const ATTEMPTS: &str =
    "SELECT concat_ws(' ', attempt, state, error_class) FROM task_attempts ORDER BY attempt";

/// What happens to a load that is sent.
#[derive(Debug, Clone, Copy)]
enum Sent {
    /// It commits, and its answer is lost.
    Lost,
    /// The file got a new version before it was read.
    Changed,
    /// It commits nothing.
    Failed,
    /// It has no rows, so it commits nothing and succeeds.
    NoRows,
}

/// The tables, the one file and the one database of a script.
#[derive(Default)]
struct Lake {
    tables: Mutex<BTreeMap<String, SeenTable>>,
    version: Mutex<u32>,
    /// The highest cursor value in the database.
    highest: Mutex<Option<i128>>,
    /// What the next loads do; one past the script commits.
    script: Mutex<VecDeque<Sent>>,
    /// The next looks that get no answer.
    unanswered: Mutex<u32>,
    sent: Mutex<Vec<(String, Order)>>,
}

fn locked<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Lake {
    fn new(script: &[Sent]) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.iter().copied().collect()),
            ..Self::default()
        })
    }

    fn file(&self) -> FileVersion {
        FileVersion {
            id: Uuid::from_u128(0xF1),
            version: format!("v{}", locked(&self.version)),
        }
    }

    /// Adds a commit to a table, as one with `key` or as one of somebody else.
    fn commit(&self, name: &str, key: Option<&str>) {
        let mut tables = locked(&self.tables);
        let table = tables.entry(name.to_owned()).or_insert_with(empty);
        let id = i64::try_from(table.history.snapshots.len()).unwrap_or(0) + 1;
        table.history.snapshots.push(Snapshot {
            id,
            parent: table.history.current,
            write_key: key.map(str::to_owned),
        });
        table.history.current = Some(id);
        table.empty = false;
    }

    /// The table, the last part of the key, the file version and whether it replaces, of each load that was sent.
    fn loads(&self) -> Vec<String> {
        let sent = locked(&self.sent);
        sent.iter()
            .map(|(name, order)| {
                let number = order.key.rsplit('/').next().unwrap_or_default();
                let version = order.file.as_ref().map_or("-", |f| f.version.as_str());
                format!("{name} {number} {version} {}", order.range.replace)
            })
            .collect()
    }

    /// The number and the range of each load that was sent.
    fn ranges(&self) -> Vec<String> {
        let shown = |at: Option<Position>| match at {
            Some(Position::Number(n)) => n.to_string(),
            Some(Position::Time(t)) => format!("{t}us"),
            None => "-".to_owned(),
        };
        let sent = locked(&self.sent);
        sent.iter()
            .map(|(_, order)| {
                let number = order.key.rsplit('/').next().unwrap_or_default();
                format!(
                    "{number}: {} {}",
                    shown(order.range.from),
                    shown(order.range.to)
                )
            })
            .collect()
    }
}

fn empty() -> SeenTable {
    SeenTable {
        id: Uuid::now_v7(),
        history: Table::default(),
        empty: true,
    }
}

impl VolumeLoads for Lake {
    fn look<'a>(&'a self, work: &'a StreamWork) -> RunnerFuture<'a, Result<Seen, ApiError>> {
        Box::pin(async move {
            let mut unanswered = locked(&self.unanswered);
            if *unanswered > 0 {
                *unanswered -= 1;
                return Err(ApiError::new(ErrorCode::Unavailable, "no answer"));
            }
            if work.stream.path.as_deref() == Some("gone.csv") {
                return Err(ApiError::new(ErrorCode::NotFound, "There is no such file."));
            }
            let (remote, file) = match &work.from {
                Origin::Volume(_) => (work.stream.path.clone(), Some(self.file())),
                Origin::Catalog(_) => (Some(work.stream.table.clone()), None),
            };
            Ok(Seen {
                source: SourceKey {
                    connection: Uuid::from_u128(0xE1),
                    remote: remote.unwrap_or_default(),
                },
                file,
                cursor: work.stream.cursor.as_ref().map(|_| Cursor {
                    kind: CursorKind::Number,
                    highest: locked(&self.highest).map(Position::Number),
                }),
                table: locked(&self.tables).get(work.stream.target()).cloned(),
            })
        })
    }

    fn make<'a>(
        &'a self,
        work: &'a StreamWork,
        _: Option<&'a FileVersion>,
    ) -> RunnerFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            locked(&self.tables).insert(work.stream.target().to_owned(), empty());
            Ok(())
        })
    }

    fn send<'a>(
        &'a self,
        work: &'a StreamWork,
        order: &'a Order,
    ) -> RunnerFuture<'a, Result<Option<u64>, ApiError>> {
        Box::pin(async move {
            let name = work.stream.target();
            locked(&self.sent).push((name.to_owned(), order.clone()));
            let next = locked(&self.script).pop_front();
            match next {
                None => {
                    self.commit(name, Some(&order.key));
                    Ok(Some(3))
                }
                Some(Sent::Lost) => {
                    self.commit(name, Some(&order.key));
                    Err(ApiError::new(ErrorCode::Unavailable, "no answer"))
                }
                Some(Sent::Changed) => {
                    *locked(&self.version) += 1;
                    Err(ApiError::new(ErrorCode::Conflict, "changed")
                        .with_class(FILE_CHANGED, None))
                }
                Some(Sent::NoRows) => Ok(Some(0)),
                Some(Sent::Failed) => Err(ApiError::new(ErrorCode::InvalidRequest, "bad row")),
            }
        })
    }
}

fn stream(table: &str, path: &str) -> Value {
    json!({"table": table, "path": path, "format": "csv", "mode": "full"})
}

/// One ingest task with these streams, which is tried twice.
fn task(streams: &[Value]) -> Value {
    json!([{
        "key": "load", "kind": "ingest", "retries": 1,
        "ingest": {"source": {"volume": "main.raw.drop"}, "into": "main.raw", "streams": streams},
    }])
}

async fn claimed(db: &TestDb) -> Result<Claim, Box<dyn Error>> {
    let mut pass = Dispatch {
        store: &db.store,
        copy: COPY,
        kinds: &[TaskKind::Ingest],
        placement: &OneCompute,
        workspace_running: WORKSPACE_RUNNING,
        metrics: uncounted(),
    }
    .pass(Timestamp::now() + SignedDuration::from_hours(1), 10)
    .await;
    match (pass.claimed.pop(), pass.claimed.is_empty()) {
        (Some(claim), true) => Ok(claim),
        (claim, _) => Err(format!("not one claim: {claim:?} {pass:?}").into()),
    }
}

/// Claims the ready attempt and runs it to its end.
async fn attempt(db: &TestDb, lake: &Arc<Lake>) -> TestResult {
    let claim = claimed(db).await?;
    let timing = Timing {
        retry: Duration::from_millis(5),
        ..Timing::default()
    };
    let loads: Arc<dyn VolumeLoads> = Arc::<Lake>::clone(lake);
    let runner = IngestRunner::new(db.store.clone(), loads, COPY, Arc::new(Metrics::new()))
        .with_periods(timing);
    assert_eq!(runner.kind(), TaskKind::Ingest);
    tokio::time::timeout(Duration::from_secs(60), runner.run(&claim)).await?;
    Ok(())
}

#[tokio::test]
async fn a_first_load_makes_the_table_and_replaces_its_rows() -> TestResult {
    let (db, w) = run::run(task(&[stream("orders", "o.csv"), stream("lines", "l.csv")])).await?;
    let lake = Lake::new(&[]);
    // A look with no answer is asked for again.
    *locked(&lake.unanswered) = 2;
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["orders 1 v0 true", "lines 1 v0 true"]);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["1 succeeded"]);
    assert_eq!(
        texts(&db, w, STREAMS).await?,
        ["1 lines succeeded 3", "1 orders succeeded 3"]
    );
    Ok(())
}

#[tokio::test]
async fn a_load_whose_answer_was_lost_is_not_sent_again() -> TestResult {
    let (db, w) = run::run(task(&[stream("orders", "o.csv")])).await?;
    let lake = Lake::new(&[Sent::Lost]);
    attempt(&db, &lake).await?;
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["orders 1 v0 true"]);
    assert_eq!(
        texts(&db, w, STREAMS).await?,
        [
            "1 orders failed KRISHIV_JOB_TASK_FAILED",
            "2 orders succeeded"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_load_that_failed_is_sent_again_with_its_number() -> TestResult {
    let (db, w) = run::run(task(&[stream("orders", "o.csv")])).await?;
    let lake = Lake::new(&[Sent::Failed]);
    attempt(&db, &lake).await?;
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["orders 1 v0 true", "orders 1 v0 true"]);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?.last().map(String::as_str),
        Some("2 succeeded")
    );
    Ok(())
}

#[tokio::test]
async fn a_new_version_of_the_file_is_a_new_load() -> TestResult {
    let (db, w) = run::run(task(&[stream("orders", "o.csv")])).await?;
    let lake = Lake::new(&[Sent::Changed]);
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["orders 1 v0 true", "orders 2 v1 true"]);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["1 succeeded"]);
    Ok(())
}

#[tokio::test]
async fn a_file_that_keeps_changing_fails_the_stream() -> TestResult {
    let (db, w) = run::run(task(&[stream("orders", "o.csv")])).await?;
    let lake = Lake::new(&[Sent::Changed; 20]);
    attempt(&db, &lake).await?;
    assert_eq!(
        texts(&db, w, STREAMS).await?,
        ["1 orders failed KRISHIV_FILE_CHANGED"]
    );
    Ok(())
}

#[tokio::test]
async fn rows_of_somebody_else_stay_and_the_other_streams_load() -> TestResult {
    let (db, w) = run::run(task(&[
        stream("theirs", "o.csv"),
        stream("missing", "gone.csv"),
        stream("ours", "o.csv"),
    ]))
    .await?;
    let lake = Lake::new(&[]);
    lake.commit("theirs", None);
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["ours 1 v0 true"]);
    assert_eq!(
        texts(&db, w, STREAMS).await?,
        [
            "1 missing failed KRISHIV_JOB_TASK_FAILED".to_owned(),
            "1 ours succeeded 3".to_owned(),
            format!("1 theirs failed {TARGET_NOT_EMPTY}"),
        ]
    );
    let said = "SELECT error_message FROM task_attempts WHERE attempt = 1";
    let said = texts(&db, w, said).await?.concat();
    assert!(
        said.starts_with("2 of 3 streams failed. `theirs`: "),
        "{said}"
    );
    Ok(())
}

/// A copy of `public.orders` of the registered database `crm`.
fn copy(mode: &Value) -> Value {
    let mut stream = json!({"table": "public.orders"});
    if let (Some(stream), Some(mode)) = (stream.as_object_mut(), mode.as_object()) {
        stream.extend(mode.clone());
    }
    json!([{
        "key": "load", "kind": "ingest", "retries": 1,
        "ingest": {"source": {"catalog": "crm"}, "into": "main.raw", "streams": [stream]},
    }])
}

fn added() -> Value {
    json!({"mode": "append", "cursor": "id", "late_rows": "accepted"})
}

/// The lake after another run issued load 1 for the rows up to 10 and the first of `script` happened to it. The task
/// then has one more attempt, and the database's highest value is `now`.
async fn earlier(
    db: &TestDb,
    w: Workspace,
    script: &[Sent],
    now: i128,
) -> Result<Arc<Lake>, Box<dyn Error>> {
    let lake = Lake::new(script);
    *locked(&lake.highest) = Some(10);
    attempt(db, &lake).await?;
    exec(db, w, "UPDATE ingest_loads SET run_id = gen_random_uuid()").await?;
    *locked(&lake.highest) = Some(now);
    Ok(lake)
}

#[tokio::test]
async fn a_full_copy_reads_the_whole_table_and_names_no_file() -> TestResult {
    let (db, w) = run::run(copy(&json!({"mode": "full"}))).await?;
    let lake = Lake::new(&[]);
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["orders 1 - true"]);
    assert_eq!(lake.ranges(), ["1: - -"]);
    assert_eq!(texts(&db, w, STREAMS).await?, ["1 orders succeeded 3"]);
    Ok(())
}

#[tokio::test]
async fn a_first_append_copies_up_to_the_highest_value() -> TestResult {
    let (db, w) = run::run(copy(&added())).await?;
    let lake = Lake::new(&[]);
    *locked(&lake.highest) = Some(10);
    attempt(&db, &lake).await?;
    assert_eq!(lake.loads(), ["orders 1 - false"]);
    assert_eq!(lake.ranges(), ["1: - 10"]);
    assert_eq!(texts(&db, w, STREAMS).await?, ["1 orders succeeded 3"]);
    Ok(())
}

#[tokio::test]
async fn an_append_from_an_empty_table_makes_the_table_and_loads_nothing() -> TestResult {
    let (db, w) = run::run(copy(&added())).await?;
    let lake = Lake::new(&[]);
    attempt(&db, &lake).await?;
    assert!(lake.loads().is_empty());
    assert!(locked(&lake.tables).contains_key("orders"));
    assert_eq!(texts(&db, w, STREAMS).await?, ["1 orders succeeded"]);
    Ok(())
}

#[tokio::test]
async fn an_append_goes_on_after_the_rows_an_earlier_run_loaded() -> TestResult {
    let (db, w) = run::run(copy(&added())).await?;
    let lake = earlier(&db, w, &[Sent::Lost], 20).await?;
    attempt(&db, &lake).await?;
    assert_eq!(lake.ranges(), ["1: - 10", "2: 10 20"]);
    Ok(())
}

#[tokio::test]
async fn an_earlier_runs_load_is_finished_before_the_newer_rows() -> TestResult {
    let (db, w) = run::run(copy(&added())).await?;
    let lake = earlier(&db, w, &[Sent::Failed], 20).await?;
    attempt(&db, &lake).await?;
    assert_eq!(lake.ranges(), ["1: - 10", "1: - 10", "2: 10 20"]);
    assert_eq!(
        texts(&db, w, STREAMS).await?.last().map(String::as_str),
        Some("2 orders succeeded 6")
    );
    Ok(())
}

#[tokio::test]
async fn a_load_without_rows_leaves_its_range_to_the_next_one() -> TestResult {
    let (db, w) = run::run(copy(&added())).await?;
    let lake = earlier(&db, w, &[Sent::Failed, Sent::NoRows], 20).await?;
    attempt(&db, &lake).await?;
    assert_eq!(lake.ranges(), ["1: - 10", "1: - 10", "2: - 20"]);
    Ok(())
}

#[tokio::test]
async fn a_stream_with_another_cursor_or_mode_stops_and_says_so() -> TestResult {
    for change in [
        "cursor_column = 'updated_at'",
        "mode = 'full', cursor_column = NULL",
    ] {
        let (db, w) = run::run(copy(&added())).await?;
        let lake = earlier(&db, w, &[Sent::Lost], 20).await?;
        exec(&db, w, &format!("UPDATE ingest_loads SET {change}")).await?;
        attempt(&db, &lake).await?;
        assert_eq!(lake.ranges(), ["1: - 10"], "{change}");
        assert_eq!(
            texts(&db, w, STREAMS).await?.last(),
            Some(&format!("2 orders failed {SETTINGS_CHANGED}")),
            "{change}"
        );
    }
    Ok(())
}
