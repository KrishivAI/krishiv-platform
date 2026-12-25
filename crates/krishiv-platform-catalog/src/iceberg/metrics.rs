// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `reportMetrics`: `POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/metrics`. An engine says what a scan it
//! planned was like, and the numbers are added to the table's row of the day (`table_scan_stats`).
//!
//! The call needs `READ` on the table, and that is decided before the report is looked at. Unlike `loadTable`, it takes
//! the report of a caller to whom a row filter or a column mask applies: the answer hands out nothing of the table.
//! Only five numbers are read. The filter, the field names and the metadata of a report can hold values of the table,
//! so they are not stored, not logged and in no refusal's text. A commit's report is checked and not stored: the
//! commit itself already wrote its numbers. A report type this version does not know is taken without a look, as a
//! newer client may send one.
//!
//! The numbers are the client's word, so they are statistics and never billing, quota or access input. A report that
//! would wait on another one's row for more than `LOCK_WAIT` is dropped: a client does not wait for statistics.

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use krishiv_platform_store::TenantTx;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::iceberg::address::namespace_of_table;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Object, Verb};
use crate::iceberg::routes::{
    Asked, Call, Caught, IcebergState, Want, body, caller, no_content, open_for, path,
};
use crate::iceberg::trace::{Act, Subject};

/// The largest report read, in bytes. A report names the fields a scan reads, so a wide table's is long.
pub(crate) const MAX_REPORT: usize = 1024 * 1024;

/// How long a report waits for its row, as Postgres reads it.
const LOCK_WAIT: &str = "1s";

/// `lock_not_available`.
const LOCKED: &str = "55P03";

/// The numbers kept of one scan's report; one the report does not have is zero, which adds nothing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Scan {
    result_data_files: i64,
    result_delete_files: i64,
    total_file_bytes: i64,
    skipped_data_files: i64,
    planning_ns: i64,
}

/// What a body reports.
#[derive(Debug, PartialEq, Eq)]
enum Report {
    Scan(Scan),
    /// Nothing to keep: a commit's report, or a type this version does not know.
    Other,
}

pub(crate) async fn report_metrics(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    request: Result<Json<Value>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = report(&state, caught, names, request, &support_id).await;
    state.answer_as(&support_id, result)
}

async fn report(
    state: &IcebergState,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    request: Result<Json<Value>, JsonRejection>,
    support_id: &str,
) -> Result<Response, IcebergError> {
    let (caller, cap) = caller(caught)?;
    let (prefix, namespace, name) = path(names)?;
    let want = Want {
        state,
        support_id,
        act: Act::LoadTable,
        verb: Verb::Read,
    };
    let scope = open_for(&want, caller, &cap, &prefix).await?;
    let namespace = namespace_of_table(&namespace, &name)?;
    let (scope, schema) = scope.schema_for(&want, &namespace).await?;
    let (scope, table) = scope.table_for(&want, &schema, &name).await?;
    if let Err(no) = scope.require(
        Verb::Read,
        Object::Table {
            catalog: &scope.catalog,
            schema: &schema,
            table: &table,
        },
        "reporting metrics of this table",
    ) {
        let asked = Asked {
            act: Act::LoadTable,
            verb: Verb::Read,
            subject: Subject::table(&scope.catalog, &schema, &table),
        };
        return Err(scope.refused(state, support_id, &asked, no).await);
    }
    if let Report::Scan(scan) = parse(&body(request)?)? {
        let now = state.clock.now().as_microsecond();
        let mut tx = scope.tx;
        match add(&mut tx, table.id, now, &scan).await {
            Ok(()) => tx.commit().await?,
            // Dropping the transaction rolls it back.
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some(LOCKED) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(no_content())
}

/// Adds `scan` to the table's row of the day, in UTC. A sum stops at the largest `bigint`.
async fn add(tx: &mut TenantTx, table: Uuid, now: i64, scan: &Scan) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('lock_timeout', $1, true)")
        .bind(LOCK_WAIT)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO table_scan_stats AS t (org_id, workspace_id, table_id, day, scans, result_data_files, \
                                            result_delete_files, total_file_bytes, skipped_data_files, planning_ns, \
                                            last_at) \
         SELECT o.org_id, o.workspace_id, o.id, \
                (to_timestamp($2::bigint / 1000000.0) AT TIME ZONE 'UTC')::date, 1, $3, $4, $5, $6, $7, \
                to_timestamp($2::bigint / 1000000.0) \
         FROM objects AS o WHERE o.id = $1 \
         ON CONFLICT (org_id, workspace_id, table_id, day) DO UPDATE SET \
             scans = LEAST(t.scans::numeric + 1, 9223372036854775807)::bigint, \
             result_data_files = \
                 LEAST(t.result_data_files::numeric + EXCLUDED.result_data_files, 9223372036854775807)::bigint, \
             result_delete_files = \
                 LEAST(t.result_delete_files::numeric + EXCLUDED.result_delete_files, 9223372036854775807)::bigint, \
             total_file_bytes = \
                 LEAST(t.total_file_bytes::numeric + EXCLUDED.total_file_bytes, 9223372036854775807)::bigint, \
             skipped_data_files = \
                 LEAST(t.skipped_data_files::numeric + EXCLUDED.skipped_data_files, 9223372036854775807)::bigint, \
             planning_ns = LEAST(t.planning_ns::numeric + EXCLUDED.planning_ns, 9223372036854775807)::bigint, \
             last_at = GREATEST(t.last_at, EXCLUDED.last_at)",
    )
    .bind(table)
    .bind(now)
    .bind(scan.result_data_files)
    .bind(scan.result_delete_files)
    .bind(scan.total_file_bytes)
    .bind(scan.skipped_data_files)
    .bind(scan.planning_ns)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Reads a report by hand, so no refusal repeats a value of it.
fn parse(report: &Value) -> Result<Report, IcebergError> {
    let report = report
        .as_object()
        .ok_or_else(|| bad("the report is not a JSON object"))?;
    match report.get("report-type").and_then(Value::as_str) {
        None => Err(bad("the report has no `report-type`")),
        Some("scan-report") => scan(metrics(report)?).map(Report::Scan),
        Some("commit-report") => {
            metrics(report)?;
            Ok(Report::Other)
        }
        Some(_) => Ok(Report::Other),
    }
}

fn metrics(report: &Map<String, Value>) -> Result<&Map<String, Value>, IcebergError> {
    report
        .get("metrics")
        .and_then(Value::as_object)
        .ok_or_else(|| bad("the report has no `metrics` object"))
}

fn scan(metrics: &Map<String, Value>) -> Result<Scan, IcebergError> {
    Ok(Scan {
        result_data_files: counter(metrics, "result-data-files")?,
        result_delete_files: counter(metrics, "result-delete-files")?,
        total_file_bytes: counter(metrics, "total-file-size-in-bytes")?,
        skipped_data_files: counter(metrics, "skipped-data-files")?,
        planning_ns: timer(metrics, "total-planning-duration")?,
    })
}

fn counter(metrics: &Map<String, Value>, name: &str) -> Result<i64, IcebergError> {
    match metrics.get(name) {
        None | Some(Value::Null) => Ok(0),
        Some(metric) => whole(metric.get("value"), name, "value"),
    }
}

/// A timer's total in nanoseconds.
fn timer(metrics: &Map<String, Value>, name: &str) -> Result<i64, IcebergError> {
    let metric = match metrics.get(name) {
        None | Some(Value::Null) => return Ok(0),
        Some(metric) => metric,
    };
    let unit = metric
        .get("time-unit")
        .and_then(Value::as_str)
        .and_then(nanoseconds)
        .ok_or_else(|| bad(format!("the metric `{name}` has no known `time-unit`")))?;
    Ok(whole(metric.get("total-duration"), name, "total-duration")?.saturating_mul(unit))
}

/// A Java `TimeUnit`'s length; the reference client writes it in small letters.
fn nanoseconds(unit: &str) -> Option<i64> {
    const SECOND: i64 = 1_000_000_000;
    Some(match unit.to_ascii_lowercase().as_str() {
        "nanoseconds" => 1,
        "microseconds" => 1_000,
        "milliseconds" => 1_000_000,
        "seconds" => SECOND,
        "minutes" => 60 * SECOND,
        "hours" => 3_600 * SECOND,
        "days" => 86_400 * SECOND,
        _ => return None,
    })
}

/// A whole number from zero; one past `i64` counts as the largest.
fn whole(value: Option<&Value>, metric: &str, field: &str) -> Result<i64, IcebergError> {
    value
        .and_then(Value::as_u64)
        .map(|n| i64::try_from(n).unwrap_or(i64::MAX))
        .ok_or_else(|| {
            bad(format!(
                "the metric `{metric}` needs a `{field}` that is a whole number from zero"
            ))
        })
}

fn bad(message: impl Into<String>) -> IcebergError {
    IcebergError::BadRequest(message.into())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn of(metrics: Value) -> Result<Report, IcebergError> {
        parse(&json!({"report-type": "scan-report", "table-name": "n.t", "metrics": metrics}))
    }

    #[test]
    fn a_scan_report_gives_its_numbers() -> Result<(), IcebergError> {
        let report = of(json!({
            "total-planning-duration": {"count": 1, "time-unit": "microseconds", "total-duration": 7},
            "result-data-files": {"unit": "count", "value": 3},
            "result-delete-files": {"unit": "count", "value": 1},
            "total-file-size-in-bytes": {"unit": "bytes", "value": 4096},
            "skipped-data-files": {"unit": "count", "value": 9},
            "a-later-metric": {"unit": "count", "value": -1}
        }))?;
        assert_eq!(
            report,
            Report::Scan(Scan {
                result_data_files: 3,
                result_delete_files: 1,
                total_file_bytes: 4096,
                skipped_data_files: 9,
                planning_ns: 7_000,
            })
        );
        assert_eq!(of(json!({}))?, Report::Scan(Scan::default()));
        Ok(())
    }

    #[test]
    fn numbers_past_the_largest_stop_there() -> Result<(), IcebergError> {
        let report = of(json!({
            "total-planning-duration": {"count": 1, "time-unit": "DAYS", "total-duration": i64::MAX},
            "total-file-size-in-bytes": {"unit": "bytes", "value": u64::MAX}
        }))?;
        assert_eq!(
            report,
            Report::Scan(Scan {
                total_file_bytes: i64::MAX,
                planning_ns: i64::MAX,
                ..Scan::default()
            })
        );
        Ok(())
    }

    #[test]
    fn a_malformed_report_is_refused_without_its_values() {
        for metrics in [
            json!({"result-data-files": {"unit": "count", "value": -77}}),
            json!({"result-data-files": {"unit": "count", "value": 77.5}}),
            json!({"result-data-files": {"unit": "count", "value": "secret77"}}),
            json!({"result-data-files": "secret77"}),
            json!({"total-planning-duration": {"count": 1, "time-unit": "secret77", "total-duration": 1}}),
            json!("secret77"),
        ] {
            let refused = of(metrics.clone());
            assert!(
                matches!(&refused, Err(IcebergError::BadRequest(m)) if !m.contains("77")),
                "{metrics}: {refused:?}"
            );
        }
        for report in [json!([]), json!({}), json!({"report-type": 1})] {
            assert!(parse(&report).is_err(), "{report}");
        }
    }

    #[test]
    fn other_reports_keep_nothing() -> Result<(), IcebergError> {
        let commit = json!({"report-type": "commit-report", "metrics": {}});
        assert_eq!(parse(&commit)?, Report::Other);
        assert!(parse(&json!({"report-type": "commit-report"})).is_err());
        assert_eq!(parse(&json!({"report-type": "later"}))?, Report::Other);
        Ok(())
    }
}
