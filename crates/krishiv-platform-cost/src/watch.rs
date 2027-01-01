// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that evaluates every budget and writes its events to the outbox.
//!
//! **One budget, one transaction,** under the lock of its row: the sums and the used alerts are read, each alert that
//! came up is recorded, and its event is appended. Two replicas take turns, and the second finds nothing new.
//!
//! **One scale for both units.** [`evaluate`] gets an amount times the microseconds of an hour: core-microseconds, or
//! microseconds times the rate of an hour. Nothing is rounded before the comparison.
//!
//! **The month before** is evaluated too while it has hours that can change ([`LATE_DAYS`]), but never a month that
//! ended before the budget was made: nobody asked then.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp};
use krishiv_platform_store::cost_tag_values::{self, Place};
use krishiv_platform_store::cost_tags::Tags;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{BudgetId, PlatformId, WorkspaceId};
use serde_json::json;
use sqlx::Row as _;
use uuid::Uuid;

use crate::budgets::BudgetScope;
use crate::evaluate::{Alert, Budget, Crossing, Day, Evaluation, Gap, evaluate};
use crate::stop;

/// Microseconds in an hour: what one unit of an amount is on the scale of [`evaluate`].
pub const HOUR: u64 = 3_600_000_000;
/// The days of a new month on which the month before is still evaluated: an hour is final 48 hours after its end, and
/// the split and this job run after that.
pub const LATE_DAYS: i8 = 4;
/// The budgets that one step lists.
const BATCH: i64 = 100;
/// The time after which a step ends, so that the job's transaction stays short.
const STEP: Duration = Duration::from_secs(5);
/// How far back the paces look: two days, and four weeks before the second.
const BACK_DAYS: i32 = 40;

/// The operator's sizes, by name.
#[derive(Debug, Clone, Default)]
pub struct Sizes {
    /// The cores on all machines of each size in the list.
    pub cores: BTreeMap<String, i32>,
    /// The cost of an hour of each size that has one, in the smallest unit of the currency.
    pub rates: BTreeMap<String, u64>,
    /// The sizes in the order of the list, which the advice on a compute's size steps through.
    pub steps: Vec<SizeStep>,
}

/// One size of the operator's list, as the advice on a compute's size reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeStep {
    /// Its name.
    pub name: String,
    /// The cores of a machine.
    pub cores: u32,
    /// The memory of a machine.
    pub memory_bytes: u64,
    /// Whether a compute may be changed to it.
    pub available: bool,
}

/// Where a budget is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Key {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The budget.
    pub id: Uuid,
}

/// A budget's row, as far as the evaluation needs it.
#[derive(Debug, Clone)]
pub(crate) struct Held {
    pub name: String,
    pub dimension: String,
    pub value: String,
    pub unit: String,
    pub amount: i64,
    thresholds: Vec<u16>,
    forecast: bool,
    anomaly: bool,
    /// Whether it stops the running queries of its scope when it is used up.
    pub cancels: bool,
    pub include_jobs: bool,
    pub destinations: Vec<Uuid>,
    pub event_seq: i64,
    created_month: Date,
}

impl Held {
    /// The unit as a text names it.
    pub(crate) fn unit_words(&self) -> &'static str {
        if self.unit == "cost" {
            "minor currency units"
        } else {
            "core-hours"
        }
    }

    /// Takes the number of the budget's next event.
    pub(crate) async fn next_event(
        &mut self,
        tx: &mut TenantTx,
        key: Key,
    ) -> Result<(), StoreError> {
        self.event_seq = sqlx::query_scalar(
            "UPDATE budgets SET event_seq = event_seq + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
             RETURNING event_seq",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .fetch_one(&mut **tx)
        .await?;
        Ok(())
    }
}

/// What the sums say of a budget's scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sums {
    /// Its days on the scale of [`evaluate`].
    pub days: BTreeMap<Date, Day>,
    /// The sizes that ran in the month and have no figure in the budget's unit.
    pub missing: BTreeSet<String>,
    /// The last day before the month with such a size: of it and the days before it nothing is known.
    pub unknown_until: Option<Date>,
}

/// One row of `usage_day_sums`.
#[derive(Debug, Clone)]
pub(crate) struct SumRow {
    pub day: Date,
    pub size: String,
    pub cores: i32,
    pub quantity_us: i64,
    pub final_us: i64,
}

/// Adds up the rows of a scope in the budget's unit. `first` is the first day of the month that is evaluated.
pub(crate) fn add_up(rows: &[SumRow], in_cost: bool, sizes: &Sizes, first: Date) -> Sums {
    let mut sums = Sums::default();
    let mut days: BTreeMap<Date, (i128, i128)> = BTreeMap::new();
    for row in rows {
        // The cores as they were when the time ran; the list's only where they were not known then.
        let cores = || match row.cores {
            0 => sizes.cores.get(&row.size).copied(),
            known => Some(known),
        };
        let factor = if in_cost {
            sizes.rates.get(&row.size).map(|rate| i128::from(*rate))
        } else {
            cores().map(i128::from)
        };
        let Some(factor) = factor else {
            // Hours that a correction took back entirely need no figure.
            if row.quantity_us == 0 && row.final_us == 0 {
                continue;
            }
            if row.day >= first {
                sums.missing.insert(row.size.clone());
            } else {
                sums.unknown_until = sums.unknown_until.max(Some(row.day));
            }
            continue;
        };
        let day = days.entry(row.day).or_default();
        day.0 += i128::from(row.quantity_us) * factor;
        day.1 += i128::from(row.final_us) * factor;
    }
    // A correction can leave a day below zero; the evaluation counts it as a day that cost nothing.
    let whole = |sum: i128| u64::try_from(sum.max(0)).unwrap_or(u64::MAX);
    sums.days = days
        .into_iter()
        .map(|(day, (spent, spent_final))| {
            let (spent, spent_final) = (whole(spent), whole(spent_final));
            (day, Day { spent, spent_final })
        })
        .collect();
    sums
}

/// `cost.budget_evaluate`: every 5 minutes, all budgets.
#[derive(Debug)]
pub struct BudgetWatch {
    store: Store,
    sizes: Sizes,
    /// The last budget of this run, and the first failure.
    run: Mutex<(Key, Option<StoreError>)>,
}

impl BudgetWatch {
    /// The job on `store` with the operator's sizes.
    #[must_use]
    pub fn new(store: Store, sizes: Sizes) -> Self {
        Self {
            store,
            sizes,
            run: Mutex::default(),
        }
    }

    fn run_state(&self) -> std::sync::MutexGuard<'_, (Key, Option<StoreError>)> {
        self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx, today: Date) -> Result<Step, StoreError> {
        let after = self.run_state().0;
        let keys = match listed(tx, after).await {
            Ok(keys) => keys,
            Err(e) => {
                *self.run_state() = Default::default();
                return Err(e);
            }
        };
        if keys.is_empty() {
            // The next run starts from the front. One budget that failed did not keep the others from their turn.
            let (_, failed) = std::mem::take(&mut *self.run_state());
            return failed.map_or(Ok(Step::Done), Err);
        }
        let started = Instant::now();
        for key in keys {
            let done = self.evaluate_one(key, today).await;
            let mut run = self.run_state();
            if let Err(e) = done {
                run.1.get_or_insert(e);
            }
            run.0 = key;
            drop(run);
            if started.elapsed() >= STEP {
                break;
            }
        }
        Ok(Step::More)
    }

    /// Evaluates one budget as of `today`, a day in UTC, and answers how many events it sent. A budget that is gone
    /// sends none.
    ///
    /// # Errors
    /// The database's; then nothing was recorded and nothing sent.
    pub async fn evaluate_one(&self, key: Key, today: Date) -> Result<usize, StoreError> {
        let mut tx = self.store.workspace(key.org, key.workspace).await?;
        let Some(mut held) = held(&mut tx, key, true).await? else {
            tx.rollback().await?;
            return Ok(0);
        };
        admit(&mut tx, key, &held, today).await?;
        let this = today.first_of_month();
        let mut months = vec![this];
        if today.day() <= LATE_DAYS
            && let Ok(before) = this.checked_sub(Span::new().months(1))
            && before >= held.created_month
        {
            // The older month first, so that its events come first.
            months.insert(0, before);
        }
        let mut sent = 0;
        for month in months {
            sent += self.month(&mut tx, key, &mut held, month, today).await?;
        }
        tx.commit().await?;
        Ok(sent)
    }

    async fn month(
        &self,
        tx: &mut TenantTx,
        key: Key,
        held: &mut Held,
        month: Date,
        today: Date,
    ) -> Result<usize, StoreError> {
        let looked = look(tx, &self.sizes, key, held, month, today).await?;
        let mut sent = 0;
        // Only an alert of a budget that stops queries says whether there is anything to stop.
        let scope_there = !held.cancels
            || looked.found.crossings.is_empty()
            || stop::scope_is_there(tx, key, held).await?;
        for crossing in &looked.found.crossings {
            let about = About {
                month,
                over: month != today.first_of_month(),
                found: &looked.found,
                missing: &looked.missing,
                scope_there,
            };
            sent += usize::from(record(tx, key, held, *crossing, &about).await?);
        }
        // The month before is looked at for its alerts only: it is over, so nothing of it can be stopped.
        if month == today.first_of_month() {
            sent += stop::decide(tx, key, held, month, looked.found.spending).await?;
        }
        Ok(sent)
    }
}

/// What a month says of a budget.
pub(crate) struct Look {
    /// The evaluation.
    pub found: Evaluation,
    /// The sizes that keep it from being worked out.
    pub missing: BTreeSet<String>,
}

/// Evaluates one month of a budget as of `today`. Writes nothing.
pub(crate) async fn look(
    tx: &mut TenantTx,
    sizes: &Sizes,
    key: Key,
    held: &Held,
    month: Date,
    today: Date,
) -> Result<Look, StoreError> {
    let in_cost = held.unit == "cost";
    let rows = sums(tx, key, (&held.dimension, &held.value), month).await?;
    let sums = add_up(&rows, in_cost, sizes, month);
    let used = used(tx, key, month).await?;
    let gaps: BTreeSet<Gap> = (!sums.missing.is_empty())
        .then_some(if in_cost {
            Gap::CostMissing
        } else {
            Gap::CoresMissing
        })
        .into_iter()
        .collect();
    let known_from = known_from(tx, key, sums.unknown_until, today).await?;
    let Some(amount) = u64::try_from(held.amount)
        .ok()
        .and_then(|a| NonZeroU64::new(a.saturating_mul(HOUR)))
    else {
        return Err(decode(std::io::Error::other(
            "a budget's amount is above zero",
        )));
    };
    let found = evaluate(
        &Budget {
            amount,
            thresholds: &held.thresholds,
            forecast: held.forecast,
            anomaly: held.anomaly,
            known_from,
            days: &sums.days,
            used: &used,
            gaps: &gaps,
        },
        month,
        today,
    );
    Ok(Look {
        found,
        missing: sums.missing,
    })
}

/// The daily cost of a whole workspace in the month of `today` and the weeks before it, and the first day that is
/// known from its start: what [`look`] works with for a budget of the workspace in cost.
pub(crate) async fn workspace_cost(
    tx: &mut TenantTx,
    sizes: &Sizes,
    org: Uuid,
    workspace: Uuid,
    today: Date,
) -> Result<(Sums, Date), StoreError> {
    let key = Key {
        org,
        workspace,
        id: Uuid::nil(),
    };
    let month = today.first_of_month();
    let rows = sums(tx, key, ("workspace", ""), month).await?;
    let sums = add_up(&rows, true, sizes, month);
    let known_from = known_from(tx, key, sums.unknown_until, today).await?;
    Ok((sums, known_from))
}

impl Work for BudgetWatch {
    fn name(&self) -> &'static str {
        "cost.budget_evaluate"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(5)
    }

    fn begin(&self) {
        *self.run_state() = Default::default();
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now.to_zoned(TimeZone::UTC).date()))
    }
}

/// The next budgets after `after`, over all organizations, in order of their key.
async fn listed(tx: &mut CrossOrgTx, after: Key) -> Result<Vec<Key>, StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)",
    )
    .execute(&mut **tx)
    .await?;
    let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id, workspace_id, id FROM budgets WHERE (org_id, workspace_id, id) > ($1, $2, $3) \
         ORDER BY org_id, workspace_id, id LIMIT $4",
    )
    .bind(after.org)
    .bind(after.workspace)
    .bind(after.id)
    .bind(BATCH)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(org, workspace, id)| Key { org, workspace, id })
        .collect())
}

macro_rules! held_sql {
    () => {
        "SELECT name, dimension, value, unit, amount, thresholds, forecast, anomaly, on_exceeded, include_jobs, \
                destination_ids, event_seq, \
                date_trunc('month', created_at AT TIME ZONE 'UTC')::date::text AS created_month \
         FROM budgets WHERE org_id = $1 AND workspace_id = $2 AND id = $3"
    };
}

/// The budget, locked until the transaction ends when `lock` says so.
pub(crate) async fn held(
    tx: &mut TenantTx,
    key: Key,
    lock: bool,
) -> Result<Option<Held>, StoreError> {
    let row = sqlx::query(if lock {
        concat!(held_sql!(), " FOR UPDATE")
    } else {
        held_sql!()
    })
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let thresholds: Vec<i32> = row.try_get("thresholds")?;
    Ok(Some(Held {
        name: row.try_get("name")?,
        dimension: row.try_get("dimension")?,
        value: row.try_get("value")?,
        unit: row.try_get("unit")?,
        amount: row.try_get("amount")?,
        thresholds: thresholds
            .into_iter()
            .map(|percent| u16::try_from(percent).map_err(decode))
            .collect::<Result<_, _>>()?,
        forecast: row.try_get("forecast")?,
        anomaly: row.try_get("anomaly")?,
        cancels: row.try_get::<String, _>("on_exceeded")? == "cancel_queries",
        include_jobs: row.try_get("include_jobs")?,
        destinations: row.try_get("destination_ids")?,
        event_seq: row.try_get("event_seq")?,
        created_month: date(&row.try_get::<String, _>("created_month")?)?,
    }))
}

/// Keeps a tag's value out of "other" in this month: a budget names it, so it counts as an object's value does.
async fn admit(tx: &mut TenantTx, key: Key, held: &Held, today: Date) -> Result<(), StoreError> {
    let Some(tag) = held.dimension.strip_prefix("tag:") else {
        return Ok(());
    };
    let at = today
        .to_zoned(TimeZone::UTC)
        .map_err(decode)?
        .timestamp()
        .as_microsecond();
    let place = Place {
        org: key.org,
        workspace: key.workspace,
        at,
    };
    let tags: Tags = [(tag.to_owned(), held.value.clone())].into_iter().collect();
    cost_tag_values::admit(tx, place, &tags, &BTreeSet::new()).await?;
    Ok(())
}

/// The scope's rows of the month and of the weeks before it.
async fn sums(
    tx: &mut TenantTx,
    key: Key,
    (dimension, value): (&str, &str),
    month: Date,
) -> Result<Vec<SumRow>, StoreError> {
    let rows = sqlx::query(
        "SELECT day::text AS day, compute_size, size_cores, quantity_us, final_us FROM usage_day_sums \
         WHERE org_id = $1 AND workspace_id = $2 AND dimension = $3 AND value = $4 \
           AND day >= $5::text::date - $6::integer AND day < $5::text::date + interval '1 month'",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(dimension)
    .bind(value)
    .bind(month.to_string())
    .bind(BACK_DAYS)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(SumRow {
                day: date(&row.try_get::<String, _>("day")?)?,
                size: row.try_get("compute_size")?,
                cores: row.try_get("size_cores")?,
                quantity_us: row.try_get("quantity_us")?,
                final_us: row.try_get("final_us")?,
            })
        })
        .collect()
}

/// The first day that is known from its start: the one after the workspace's first metered day, which may have begun
/// in its middle, and after the last day that has no figure in the budget's unit.
async fn known_from(
    tx: &mut TenantTx,
    key: Key,
    unknown_until: Option<Date>,
    today: Date,
) -> Result<Date, StoreError> {
    let first: Option<String> = sqlx::query_scalar(
        "SELECT min(day)::text FROM usage_day_sums \
         WHERE org_id = $1 AND workspace_id = $2 AND dimension = 'workspace' AND value = ''",
    )
    .bind(key.org)
    .bind(key.workspace)
    .fetch_one(&mut **tx)
    .await?;
    let first = first.as_deref().map(date).transpose()?;
    Ok(first
        .max(unknown_until)
        .and_then(|day| day.tomorrow().ok())
        .unwrap_or(today))
}

/// The alerts that the month has used up.
async fn used(tx: &mut TenantTx, key: Key, month: Date) -> Result<BTreeSet<Alert>, StoreError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind, level FROM budget_alerts \
         WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 AND month = $4::text::date",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(month.to_string())
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|(kind, level)| {
            Ok(match kind.as_str() {
                "threshold" => Alert::Threshold(level.parse().map_err(decode)?),
                "forecast" => Alert::Forecast,
                "anomaly" => Alert::Anomaly(date(level)?),
                _ => Alert::Incomplete,
            })
        })
        .collect()
}

/// The month an alert is about and what was found in it.
struct About<'a> {
    month: Date,
    /// Whether the month has ended.
    over: bool,
    found: &'a Evaluation,
    missing: &'a BTreeSet<String>,
    /// Whether the team or compute of the budget is still there.
    scope_there: bool,
}

/// Records an alert and appends its event. Answers whether it sent one.
async fn record(
    tx: &mut TenantTx,
    key: Key,
    held: &mut Held,
    crossing: Crossing,
    about: &About<'_>,
) -> Result<bool, StoreError> {
    let (kind, level) = match crossing.alert {
        Alert::Threshold(percent) => ("threshold", percent.to_string()),
        Alert::Forecast => ("forecast", String::new()),
        Alert::Anomaly(day) => ("anomaly", day.to_string()),
        Alert::Incomplete => ("incomplete", String::new()),
    };
    let event = crossing.send.then(Uuid::now_v7);
    sqlx::query(
        "INSERT INTO budget_alerts (org_id, workspace_id, budget_id, month, kind, level, event_id) \
         VALUES ($1, $2, $3, $4::text::date, $5, $6, $7)",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(about.month.to_string())
    .bind(kind)
    .bind(&level)
    .bind(event)
    .execute(&mut **tx)
    .await?;
    let Some(id) = event else { return Ok(false) };
    held.next_event(tx, key).await?;
    outbox::append(
        tx,
        &NewEvent {
            id,
            kind: match crossing.alert {
                Alert::Threshold(_) => "budget.threshold_crossed",
                Alert::Forecast => "budget.forecast",
                Alert::Anomaly(_) => "budget.anomaly",
                Alert::Incomplete => "budget.incomplete",
            }
            .to_owned(),
            workspace_id: Some(key.workspace),
            subject_type: "budget".to_owned(),
            subject_id: key.id,
            seq: held.event_seq,
            actor: json!({ "system": "cost.budget_evaluate" }).to_string(),
            data: data(key, held, crossing.alert, about)?.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(true)
}

/// What the event carries: all that the sender needs, since it cannot read a budget. No person and no query.
/// The budget and its scope have the form of the API's answers.
fn data(
    key: Key,
    held: &Held,
    alert: Alert,
    about: &About<'_>,
) -> Result<serde_json::Value, StoreError> {
    let scope = BudgetScope::stored(&held.dimension, &held.value)?;
    let budget = BudgetId::from_uuid(key.id).to_string();
    let unit = held.unit_words();
    let spending = about.found.spending;
    let used_up = spending.is_some_and(|s| s.spent >= stop::amount(held));
    let then = match (held.cancels, about.over, used_up) {
        (false, ..) => "Nothing was stopped.",
        // The month before still sends its alerts, and a stop is only for the month of now.
        (true, true, _) => "That month is over, so nothing is stopped for it now.",
        (true, false, _) if !about.scope_there => {
            "Nothing is stopped: what the budget is for was deleted."
        }
        (true, false, true) => {
            "Running console and agent queries are stopped soon. Queries of notebooks and other clients are not."
        }
        // An alert below the amount: the stop comes only with the whole of it.
        (true, false, false) => {
            "Nothing is stopped yet. When the whole amount is used, running console and agent queries are stopped; \
             queries of notebooks and other clients are not."
        }
    };
    let month = about.month.strftime("%Y-%m").to_string();
    let spent = spending.map(|s| s.spent / HOUR);
    let forecast = spending.and_then(|s| s.forecast);
    let shown = spent.unwrap_or(0);
    let (name, amount) = (&held.name, held.amount);
    let (title, text) = match alert {
        Alert::Threshold(percent) => (
            format!("Budget {name} reached {percent}%"),
            format!("{shown} of {amount} {unit} are used in {month}. {then}"),
        ),
        Alert::Forecast => (
            format!("Budget {name} is on its way past its amount"),
            format!(
                "At the pace of the last days it uses {} of {amount} {unit} in {month}; {shown} so far. {then}",
                forecast.map_or(shown, |f| f.spent / HOUR)
            ),
        ),
        Alert::Anomaly(day) => (
            format!("Budget {name}: {day} was unusual"),
            format!(
                "{day} used more than twice what its weekday usually does. {shown} of {amount} {unit} are used in {month}."
            ),
        ),
        Alert::Incomplete => (
            format!("Budget {name} cannot be worked out"),
            format!(
                "It sends no other alert for {month}: these compute sizes have no {}: {}.",
                if held.unit == "cost" {
                    "rate"
                } else {
                    "core count"
                },
                about
                    .missing
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
    };
    Ok(json!({
        "budget_id": budget,
        "destination_ids": held.destinations,
        "title": title,
        "text": text,
        "link": format!(
            "/w/{}/budgets/{}",
            WorkspaceId::from_uuid(key.workspace),
            budget
        ),
        "name": name,
        "scope": scope,
        "unit": held.unit,
        "amount": amount,
        "month": month,
        "threshold": match alert { Alert::Threshold(percent) => Some(percent), _ => None },
        "day": match alert { Alert::Anomaly(day) => Some(day.to_string()), _ => None },
        "spent": spent,
        "spent_final": spending.map(|s| s.spent_final / HOUR),
        "forecast": forecast.map(|f| f.spent / HOUR),
        "forecast_date": forecast.and_then(|f| f.reached_on).map(|d| d.to_string()),
        "missing_sizes": about.missing,
    }))
}

pub(crate) fn date(text: &str) -> Result<Date, StoreError> {
    text.parse().map_err(decode)
}

pub(crate) fn decode(error: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::from(sqlx::Error::Decode(Box::new(error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[expect(
        clippy::expect_used,
        reason = "the tests' own fixed days; a bad one must fail the test"
    )]
    fn day(text: &str) -> Date {
        text.parse().expect("a day")
    }

    fn row(on: &str, size: &str, cores: i32, quantity_us: i64, final_us: i64) -> SumRow {
        SumRow {
            day: day(on),
            size: size.to_owned(),
            cores,
            quantity_us,
            final_us,
        }
    }

    /// The sums of December with one size in the list: 8 cores, 100 an hour.
    fn december(rows: &[SumRow], in_cost: bool) -> Sums {
        let sizes = Sizes {
            cores: [("S".to_owned(), 8)].into(),
            rates: [("S".to_owned(), 100)].into(),
            steps: Vec::new(),
        };
        add_up(rows, in_cost, &sizes, day("2026-12-01"))
    }

    #[test]
    fn the_cores_are_those_of_the_time_and_the_lists_only_where_unknown() {
        let rows = [
            row("2026-12-02", "S", 4, 10, 5),
            row("2026-12-02", "S", 0, 1, 0),
        ];
        let sums = december(&rows, false);
        let expected = Day {
            spent: 48,
            spent_final: 20,
        };
        assert_eq!(sums.days, [(day("2026-12-02"), expected)].into());
        assert!(sums.missing.is_empty());
    }

    #[test]
    fn money_is_not_rounded() {
        let sums = december(&[row("2026-12-02", "S", 4, 3, 1)], true);
        let expected = Day {
            spent: 300,
            spent_final: 100,
        };
        assert_eq!(sums.days, [(day("2026-12-02"), expected)].into());
    }

    #[test]
    fn a_size_without_a_figure_is_named_in_its_month_and_ends_what_is_known_before_it() {
        let rows = [
            row("2026-11-20", "L", 0, 7, 7),
            row("2026-11-18", "L", 0, 7, 7),
            row("2026-12-02", "L", 0, 0, 0),
        ];
        let sums = december(&rows, false);
        assert!(sums.missing.is_empty(), "nothing of it is left in December");
        assert_eq!(sums.unknown_until, Some(day("2026-11-20")));
        let sums = december(&[row("2026-12-02", "L", 4, 7, 0)], true);
        assert_eq!(sums.missing, ["L".to_owned()].into());
    }

    #[test]
    fn a_day_below_zero_costs_nothing() {
        let sums = december(&[row("2026-12-02", "S", 4, -3, -3)], false);
        assert_eq!(sums.days, [(day("2026-12-02"), Day::default())].into());
    }
}
