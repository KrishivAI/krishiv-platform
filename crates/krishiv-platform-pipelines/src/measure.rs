// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Measures the `warn` checks of a run that is over. A run that was not measured is never stored as one that passed:
//! it has no counts and a reason.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use krishiv_platform_api::store_error;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use sqlx::Row as _;
use uuid::Uuid;

use crate::{
    Check,
    advance::{COMPUTE_LOST, Progress, RUN_LOST},
    api::PipelineCheck,
    checks::{internal, sql_error},
    owner::{owner_acts, run_owner, waits_for_owner},
    pipelines::Pipelines,
    plan::Planned,
    run_state::RunEnd,
    runs::time,
    seams::{CheckQuery, Subject, Unmeasured},
};

/// How long measuring may take.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// How long after the end of its run a check can still be measured. After it, what is missing is a timeout.
    deadline: Duration,
    /// The longest that all queries of one step may take together.
    step: Duration,
}

impl Limits {
    /// Nothing waits for the counts.
    pub(crate) const PATIENT: Self = Self {
        deadline: MEASURED_WITHIN,
        step: MEASURED_WITHIN,
    };
    /// The supervisor's step has an end of its own, and must store what it has before that.
    pub(crate) const SUPERVISED: Self = Self {
        step: Duration::from_secs(45),
        ..Self::PATIENT
    };
    /// The next run of a continuous pipeline begins only after the counts.
    pub(crate) const BEFORE_RESTART: Self = Self {
        deadline: Duration::from_mins(2),
        ..Self::SUPERVISED
    };
}

/// How long after the end of a run its checks can be read at all. Every [`Limits`] ends by then.
pub(crate) const MEASURED_WITHIN: Duration = Duration::from_mins(10);

/// The longest one query may take.
const QUERY: Duration = Duration::from_secs(90);
/// What the counts are over: every row of the table, not the rows of one run.
const TABLE: &str = "table";
/// Why nothing was counted when the pipeline got another owner after the run was asked for.
const OWNER_CHANGED: &str = "owner_changed";

/// The checks of each dataset, in the version that the run `update` ran.
async fn of_run(tx: &mut TenantTx, update: Uuid) -> Result<BTreeMap<String, Vec<Check>>, ApiError> {
    let plan: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT v.plan FROM updates u JOIN pipeline_versions v ON v.org_id = u.org_id \
         AND v.workspace_id = u.workspace_id AND v.id = u.pipeline_version_id WHERE u.id = $1",
    )
    .bind(update)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .flatten();
    let Some(plan) = plan else {
        return Ok(BTreeMap::new());
    };
    Ok(Planned::of(plan)?
        .run
        .members
        .into_iter()
        .filter(|m| !m.checks.is_empty())
        .map(|m| (m.name, m.checks))
        .collect())
}

/// What was found for one check.
type Found = Result<(i64, i64), &'static str>;

async fn write(
    tx: &mut TenantTx,
    run: (Uuid, Uuid, Uuid),
    dataset: &str,
    check: &Check,
    found: Found,
) -> Result<(), ApiError> {
    let (passed, failed, reason) = match found {
        Ok((passed, failed)) => (Some(passed), Some(failed), None),
        Err(reason) => (None, None, Some(reason)),
    };
    sqlx::query(
        "INSERT INTO check_results (org_id, workspace_id, update_id, dataset_name, check_name, action, scope, \
         passed, failed, reason, measured_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())",
    )
    .bind(run.0)
    .bind(run.1)
    .bind(run.2)
    .bind(dataset)
    .bind(&check.name)
    .bind(&check.action)
    .bind(TABLE)
    .bind(passed)
    .bind(failed)
    .bind(reason)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// Writes down, in the transaction that ends the run, what its checks still need. `datasets` holds each dataset of the
/// run with its last state, and `run` the organization, workspace and id. Returns whether a step must measure.
pub(crate) async fn at_end(
    tx: &mut TenantTx,
    run: (Uuid, Uuid, Uuid),
    end: RunEnd,
    class: Option<&str>,
    datasets: &[(String, &str)],
) -> Result<bool, ApiError> {
    if datasets.is_empty() {
        return Ok(false);
    }
    let checks = of_run(tx, run.2).await?;
    let lost = match class {
        _ if end == RunEnd::Cancelled => Some("cancelled"),
        Some(COMPUTE_LOST | RUN_LOST) => Some("compute_stopped"),
        _ => None,
    };
    let mut state = None;
    for (name, last) in datasets {
        // Only a dataset that the run committed has checks to count, or to say why it was not counted.
        let Some(of_dataset) = checks.get(name).filter(|_| *last == "completed") else {
            continue;
        };
        if let Some(reason) = lost {
            for check in of_dataset {
                write(tx, run, name, check, Err(reason)).await?;
            }
            state = Some("done");
        } else {
            state = Some("pending");
        }
    }
    if let Some(state) = state {
        sqlx::query("UPDATE updates SET checks_state = $2 WHERE id = $1")
            .bind(run.2)
            .bind(state)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
    }
    Ok(state == Some("pending"))
}

/// How long after the end of its run a check that nothing measured is still awaited. After it, nothing will.
const ABANDONED: i64 = 15 * 60;

fn word(failed: Option<i64>) -> &'static str {
    match failed {
        Some(0) => "passed",
        Some(_) => "failed",
        None => "not_measured",
    }
}

/// The checks of the run `update` as a caller reads them: what was stored, or for a run that still waits for them the
/// checks of the datasets that it committed.
pub(crate) async fn shown(tx: &mut TenantTx, update: Uuid) -> Result<Vec<PipelineCheck>, ApiError> {
    let age: Option<i64> = sqlx::query_scalar(
        "SELECT floor(extract(epoch FROM now() - ended_at))::bigint FROM updates \
         WHERE id = $1 AND checks_state = 'pending'",
    )
    .bind(update)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some(age) = age else {
        let rows = sqlx::query(
            "SELECT dataset_name, check_name, action, passed, failed, reason, \
             (extract(epoch FROM measured_at) * 1000000)::bigint AS measured_us FROM check_results \
             WHERE update_id = $1 ORDER BY dataset_name, check_name",
        )
        .bind(update)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        return rows
            .iter()
            .map(|r| {
                let failed: Option<i64> = r.try_get("failed").map_err(sql_error)?;
                Ok(PipelineCheck {
                    dataset: r.try_get("dataset_name").map_err(sql_error)?,
                    name: r.try_get("check_name").map_err(sql_error)?,
                    action: r.try_get("action").map_err(sql_error)?,
                    state: word(failed).to_owned(),
                    passed_rows: r.try_get("passed").map_err(sql_error)?,
                    failed_rows: failed,
                    reason: r.try_get("reason").map_err(sql_error)?,
                    measured_at: match failed {
                        Some(_) => time(r, "measured_us")?,
                        None => None,
                    },
                })
            })
            .collect();
    };
    let committed: Vec<String> = sqlx::query_scalar(
        "SELECT dataset_name FROM table_refreshes WHERE update_id = $1 AND state = 'completed' \
         ORDER BY dataset_name",
    )
    .bind(update)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let mut checks = of_run(tx, update).await?;
    let (state, reason) = if age <= ABANDONED {
        ("pending", None)
    } else {
        (word(None), Some("interrupted".to_owned()))
    };
    Ok(committed
        .into_iter()
        .filter_map(|dataset| checks.remove(&dataset).map(|c| (dataset, c)))
        .flat_map(|(dataset, of_dataset)| {
            let reason = reason.clone();
            of_dataset.into_iter().map(move |check| PipelineCheck {
                dataset: dataset.clone(),
                name: check.name,
                action: check.action,
                state: state.to_owned(),
                passed_rows: None,
                failed_rows: None,
                reason: reason.clone(),
                measured_at: None,
            })
        })
        .collect())
}

/// One dataset to measure.
struct Target {
    dataset: String,
    checks: Vec<Check>,
    table: Option<Uuid>,
}

/// The `SELECT` list that counts the rows of a dataset and those that fail each of `checks`. A row passes only if the
/// expression is true.
fn counting<'a>(checks: impl IntoIterator<Item = &'a Check>) -> String {
    let mut select = "count(*)".to_owned();
    for check in checks {
        select.push_str(", count_if(NOT coalesce((");
        select.push_str(&check.expr);
        select.push_str("), false))");
    }
    select
}

fn reason(why: Unmeasured) -> &'static str {
    match why {
        Unmeasured::Masked => "masked",
        Unmeasured::Unavailable => "unavailable",
        Unmeasured::ComputeStopped => "compute_stopped",
        Unmeasured::Timeout => "timeout",
        Unmeasured::Error => "error",
    }
}

/// The counts in `row`: the rows, then the failing ones of each of `checks` checks.
fn counts(row: &[i64], checks: usize) -> Result<Vec<Found>, ApiError> {
    let Some((total, failed)) = row.split_first().filter(|(_, f)| f.len() == checks) else {
        return Err(internal("a query of checks answered with other columns"));
    };
    Ok(failed.iter().map(|f| Ok((total - f, *f))).collect())
}

impl Pipelines {
    async fn read_counts(
        &self,
        subject: &Subject,
        compute: Uuid,
        table: Uuid,
        checks: &[Check],
        started: Instant,
        left: Duration,
    ) -> Result<Result<Vec<Found>, Unmeasured>, ApiError> {
        let Some(checker) = &self.checker else {
            return Ok(Err(Unmeasured::Unavailable));
        };
        let within = left.saturating_sub(started.elapsed()).min(QUERY);
        if within.is_zero() {
            return Ok(Err(Unmeasured::Timeout));
        }
        let query = CheckQuery {
            compute,
            table,
            select: counting(checks),
        };
        match checker.read(subject, &query, within).await? {
            Ok(row) => Ok(Ok(counts(&row, checks.len())?)),
            Err(why) => Ok(Err(why)),
        }
    }

    /// What each check of `target` finds. An expression that fails fails the whole query, so it is then asked once per
    /// check, and only the bad one is not measured.
    async fn check_results_of(
        &self,
        subject: &Subject,
        update: Uuid,
        compute: Option<Uuid>,
        target: &Target,
        started: Instant,
        left: Duration,
    ) -> Result<Vec<Found>, ApiError> {
        let all = |why: &'static str| vec![Err(why); target.checks.len()];
        let Some(compute) = compute else {
            return Ok(all(reason(Unmeasured::ComputeStopped)));
        };
        let Some(table) = target.table else {
            return Ok(all(reason(Unmeasured::Unavailable)));
        };
        let read = self
            .read_counts(subject, compute, table, &target.checks, started, left)
            .await?;
        match read {
            Ok(found) => Ok(found),
            Err(Unmeasured::Error) if target.checks.len() > 1 => {
                let mut each = Vec::with_capacity(target.checks.len());
                for check in &target.checks {
                    // The owner may have changed while the query before this one ran.
                    if !self.is_the_owners(subject, update).await? {
                        each.push(Err(OWNER_CHANGED));
                        continue;
                    }
                    let one = std::slice::from_ref(check);
                    match self
                        .read_counts(subject, compute, table, one, started, left)
                        .await?
                    {
                        Ok(found) => each.extend(found),
                        Err(why) => each.push(Err(reason(why))),
                    }
                }
                Ok(each)
            }
            Err(why) => Ok(all(reason(why))),
        }
    }

    /// One measuring step of the run `update`, which is over as `over` says and has checks to measure.
    pub(crate) async fn measure(
        &self,
        subject: &Subject,
        update: Uuid,
        over: Progress,
        limits: Limits,
    ) -> Result<Progress, ApiError> {
        let (org, ws) = (subject.org_id, subject.workspace_id);
        let started = Instant::now();
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let run = sqlx::query(
            "SELECT compute_id, floor(extract(epoch FROM now() - ended_at))::bigint AS age FROM updates \
             WHERE id = $1 AND checks_state = 'pending'",
        )
        .bind(update)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        let Some(run) = run else {
            return Ok(over);
        };
        let compute: Option<Uuid> = run.try_get("compute_id").map_err(sql_error)?;
        let age: i64 = run.try_get("age").map_err(sql_error)?;
        let age = Duration::from_secs(u64::try_from(age).unwrap_or(0));
        let left = limits.deadline.saturating_sub(age).min(limits.step);
        let mut checks = of_run(&mut tx, update).await?;
        let completed = sqlx::query(
            "SELECT r.dataset_name, t.table_id FROM table_refreshes r LEFT JOIN pipeline_datasets t \
             ON t.org_id = r.org_id AND t.workspace_id = r.workspace_id AND t.pipeline_id = $2 \
             AND t.name = r.dataset_name WHERE r.update_id = $1 AND r.state = 'completed' \
             ORDER BY r.dataset_name",
        )
        .bind(update)
        .bind(subject.pipeline_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut targets = Vec::new();
        for row in completed {
            let dataset: String = row.try_get("dataset_name").map_err(sql_error)?;
            if let Some(checks) = checks.remove(&dataset) {
                targets.push(Target {
                    table: row.try_get("table_id").map_err(sql_error)?,
                    dataset,
                    checks,
                });
            }
        }
        let mut results = Vec::with_capacity(targets.len());
        for target in targets {
            // Asked before each: a deactivation waits for no checks.
            let found = if self.is_the_owners(subject, update).await? {
                self.check_results_of(subject, update, compute, &target, started, left)
                    .await?
            } else {
                vec![Err(OWNER_CHANGED); target.checks.len()]
            };
            results.push((target, found));
        }
        self.keep(subject, update, results).await?;
        Ok(over)
    }

    /// Whether `subject` has the owner that the run `update` was asked for by, who owns the pipeline still,
    /// may act, and agreed. The checks are that owner's code, so they never read with the rights of another one.
    async fn is_the_owners(&self, subject: &Subject, update: Uuid) -> Result<bool, ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        let same = sqlx::query_scalar(concat!(
            "SELECT EXISTS (SELECT 1 FROM updates u JOIN pipelines p ON p.org_id = u.org_id \
             AND p.workspace_id = u.workspace_id AND p.id = u.pipeline_id \
             WHERE u.id = $1 AND ",
            run_owner!("u"),
            " = $2 AND p.owner_principal = $2 AND NOT ",
            waits_for_owner!("p"),
            " AND ",
            owner_acts!("p"),
            ")"
        ))
        .bind(update)
        .bind(subject.owner)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        Ok(same)
    }

    /// Writes `results` once: whoever finds the run no longer pending writes nothing.
    async fn keep(
        &self,
        subject: &Subject,
        update: Uuid,
        results: Vec<(Target, Vec<Found>)>,
    ) -> Result<(), ApiError> {
        let (org, ws) = (subject.org_id, subject.workspace_id);
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let taken = sqlx::query(
            "UPDATE updates SET checks_state = 'done' WHERE id = $1 AND checks_state = 'pending'",
        )
        .bind(update)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        if taken.rows_affected() == 0 {
            return Ok(());
        }
        for (target, found) in results {
            // A later run that writes this dataset may have committed before the query read it. One that began again
            // forgets its engine run for a while, so its `restarted` event counts too.
            let superseded: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM updates l, updates u WHERE u.id = $1 AND l.pipeline_id = u.pipeline_id \
                 AND l.id <> u.id AND (((l.state = 'resolving' OR l.engine_run_id IS NOT NULL) \
                 AND coalesce(l.started_at, now()) >= u.ended_at) \
                 OR EXISTS (SELECT 1 FROM pipeline_events e WHERE e.update_id = l.id AND e.kind = 'restarted' \
                 AND e.at >= u.ended_at)) \
                 AND (l.selected_datasets = '{}' OR $2 = ANY(l.selected_datasets)))",
            )
            .bind(update)
            .bind(&target.dataset)
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)?;
            for (check, found) in target.checks.iter().zip(found) {
                let found = if superseded { Err("superseded") } else { found };
                write(&mut tx, (org, ws, update), &target.dataset, check, found).await?;
            }
        }
        tx.commit().await.map_err(store_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(expr: &str) -> Check {
        Check {
            name: "c".to_owned(),
            expr: expr.to_owned(),
            action: "warn".to_owned(),
        }
    }

    #[test]
    fn a_null_row_counts_as_failing() {
        assert_eq!(
            counting([&check("`a` > 0"), &check("`b` IS NOT NULL")]),
            "count(*), count_if(NOT coalesce((`a` > 0), false)), \
             count_if(NOT coalesce((`b` IS NOT NULL), false))"
        );
    }

    #[test]
    fn counts_give_the_passing_rows_and_refuse_another_shape() {
        assert_eq!(counts(&[5, 2], 1).ok(), Some(vec![Ok((3, 2))]));
        assert_eq!(counts(&[0, 0], 1).ok(), Some(vec![Ok((0, 0))]));
        assert!(counts(&[5], 1).is_err());
        assert!(counts(&[], 0).is_err());
    }
}
