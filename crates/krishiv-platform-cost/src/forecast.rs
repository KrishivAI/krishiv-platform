// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the present month of a workspace is expected to cost. The amounts are those that a budget of the whole
//! workspace in cost has at the same time: the same rows, the same rates and the same [`expected`].

use axum::Extension;
use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use jiff::tz::TimeZone;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_types::Currency;
use serde::Serialize;

use crate::budgets::{Budgets, workspace_of};
use crate::evaluate::{TooEarly, expected};
use crate::record::{failed, signed_in};
use crate::watch::{self, HOUR};

/// Why there is no expected cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoForecast {
    /// A size that ran this month has no rate.
    NoRate,
    /// The month has not reached its fourth day.
    MonthTooYoung,
    /// Fewer than three of the last seven full days are known.
    TooLittleHistory,
}

impl From<TooEarly> for NoForecast {
    fn from(early: TooEarly) -> Self {
        match early {
            TooEarly::MonthTooYoung => Self::MonthTooYoung,
            TooEarly::TooLittleHistory => Self::TooLittleHistory,
        }
    }
}

/// What the present month has cost and is expected to cost.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct UsageForecast {
    /// The month in UTC, `2026-12`.
    pub month: String,
    /// The cost so far at the rates set now, in the smallest unit of the currency, rounded down; null when a size has
    /// no rate.
    pub spent: Option<u64>,
    /// The cost at the month's end: `spent`, and the median daily cost of the last full days for each day after today.
    pub expected: Option<u64>,
    /// How many of the last seven full days that median is of; null without `expected`.
    pub pace_days: Option<usize>,
    /// Why `expected` is null.
    pub reason: Option<NoForecast>,
    /// The sizes that ran this month and have no rate.
    pub cost_missing_sizes: Vec<String>,
    /// What the amounts are in, as three capital letters; null when the operator set no currency.
    #[schema(value_type = Option<String>)]
    pub currency: Option<Currency>,
}

/// `GET /api/v1/w/{ws}/usage/forecast`.
pub static FORECAST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/usage/forecast",
    Credential::Needs {
        verb: "manage",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_usage_forecast",
    summary: "What a workspace's present month has cost and is expected to cost.",
    request: None,
    answers: &[Answer::json(200, "The forecast.", schema::<UsageForecast>)],
});

/// The module's entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&FORECAST]
}

/// Mounts [`entries`] on `router`, answered from the store, clock and sizes of `budgets`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(router: ApiRouter<S>, budgets: &Budgets) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let budgets = budgets.clone();
    router.mount(
        &FORECAST,
        move |who: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
            forecast(&budgets, who, &ws).await
        },
    )
}

async fn forecast(
    budgets: &Budgets,
    who: Option<Extension<Caller>>,
    ws: &str,
) -> Result<Response, HttpError> {
    let caller = signed_in(who)?;
    let workspace = workspace_of(ws)?;
    let today = budgets.now().to_zoned(TimeZone::UTC).date();
    let month = today.first_of_month();
    let mut tx = budgets
        .store()
        .workspace(caller.org_id, workspace)
        .await
        .map_err(failed)?;
    let (sums, known_from) =
        watch::workspace_cost(&mut tx, budgets.sizes(), caller.org_id, workspace, today)
            .await
            .map_err(failed)?;
    tx.rollback().await.map_err(failed)?;
    let (spent, found) = if sums.missing.is_empty() {
        let spent = sums
            .days
            .range(month..=month.last_of_month())
            .fold(0_u64, |sum, (_, day)| sum.saturating_add(day.spent));
        let found = expected(&sums.days, known_from, spent, today).map_err(NoForecast::from);
        (Some(spent / HOUR), found)
    } else {
        (None, Err(NoForecast::NoRate))
    };
    Ok(ApiJson(UsageForecast {
        month: month.strftime("%Y-%m").to_string(),
        spent,
        expected: found.ok().map(|e| e.spent / HOUR),
        pace_days: found.ok().map(|e| e.pace_days),
        reason: found.err(),
        cost_missing_sizes: sums.missing.into_iter().collect(),
        currency: budgets.currency,
    })
    .into_response())
}
