// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Request points (PL3, PL5, PL11): how fast one person or service principal, and one organization, may call the API.
//!
//! **A call costs the points of its route** ([`RouteEntry::request_points`]): a read 1, a change 5, unless the entry
//! says otherwise. A principal's points refill at [`RequestLimits::principal_per_minute`] up to
//! [`RequestLimits::principal_burst`], over all their sessions and tokens; an organization's at
//! [`RequestLimits::organization_per_minute`], up to a tenth of a minute's points.
//!
//! **The budget is in the database** (table `request_budgets`), so every `platformd` of an install counts against the
//! same one, by the database's clock. A row holds one time, `full_at`: when the holder's points are all back. A call
//! moves it on by the time its points take to refill, and is refused when that leaves it further ahead than the burst.
//! One statement moves the principal's row and then the organization's; a refusal rolls both back, so a refused call
//! costs nothing. The table is unlogged: a crash of the database forgets the counts, which gives every holder a full
//! budget.
//!
//! The layer runs **outside** the access check and the `Idempotency-Key`: a refused `POST` does not use up its key.
//! Only a request with a [`Caller`] on a route of the public listener is counted; sign-in has its own limits, and the
//! catalog, statement and workspace protocols are not routes of the table.
//!
//! Off unless the admin turns it on ([`RequestLimits::enabled`]): then no request reads or writes a budget.

use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, http::StatusCode};
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::caller::Caller;
use crate::db::{sql_error, store_error};
use crate::extract::ApiJson;
use crate::openapi::{Answer, Doc, schema};
use crate::respond::HttpError;
use crate::route::{Audit, CHANGE_POINTS, Credential, Method, RouteEntry};
use crate::router::{ApiRouter, MountError};

/// Microseconds in a minute.
const MINUTE_US: i64 = 60_000_000;
/// The most points a minute a setting may give.
const MOST_PER_MINUTE: u32 = 1_000_000;

/// `GET /api/v1/limits`: the caller's request points.
pub static GET_LIMITS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/limits",
    Credential::Needs {
        verb: "use",
        resource_kind: "principal",
    },
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(0, 1)
.doc(Doc {
    operation_id: "get_limits",
    summary: "The caller's request limits and how much of them is left. This call costs no points.",
    request: None,
    answers: &[Answer::json(
        StatusCode::OK.as_u16(),
        "The limits of the caller and of their organization.",
        schema::<LimitsBody>,
    )],
});

/// The entries of the limits resource, which every public table includes.
#[must_use]
pub fn limits_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_LIMITS]
}

/// The settings, `[limits]` of `platformd.toml`. A key that is not set has its default; a key it does not know is
/// refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequestLimits {
    /// Whether requests are counted and refused.
    pub enabled: bool,
    /// The points a person or a service principal gets back each minute.
    pub principal_per_minute: u32,
    /// The most points a person or a service principal can have at once.
    pub principal_burst: u32,
    /// The points an organization gets back each minute, over all its principals.
    pub organization_per_minute: u32,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self {
            enabled: false,
            principal_per_minute: 600,
            principal_burst: 60,
            organization_per_minute: 3_000,
        }
    }
}

/// A setting out of its range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{key} is {value}; it must be from {min} to {max}")]
pub struct OutOfRange {
    /// The key.
    pub key: &'static str,
    /// Its value.
    pub value: u32,
    /// The smallest.
    pub min: u32,
    /// The largest.
    pub max: u32,
}

impl RequestLimits {
    /// Checks every value's range. A burst under [`CHANGE_POINTS`] would refuse every change for ever.
    ///
    /// # Errors
    /// [`OutOfRange`], the first one.
    pub fn check(&self) -> Result<(), OutOfRange> {
        for (key, value, min) in [
            ("principal_per_minute", self.principal_per_minute, 1),
            ("principal_burst", self.principal_burst, CHANGE_POINTS),
            ("organization_per_minute", self.organization_per_minute, 1),
        ] {
            if !(min..=MOST_PER_MINUTE).contains(&value) {
                return Err(OutOfRange {
                    key,
                    value,
                    min,
                    max: MOST_PER_MINUTE,
                });
            }
        }
        Ok(())
    }

    fn principal(&self) -> Rate {
        Rate {
            per_minute: self.principal_per_minute,
            burst: self.principal_burst,
        }
    }

    fn organization(&self) -> Rate {
        Rate {
            per_minute: self.organization_per_minute,
            burst: (self.organization_per_minute / 10).max(CHANGE_POINTS),
        }
    }
}

/// One holder's refill and burst.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rate {
    per_minute: u32,
    burst: u32,
}

impl Rate {
    /// How long `points` take to come back, in microseconds.
    fn refill_us(self, points: u32) -> i64 {
        i64::from(points) * MINUTE_US / i64::from(self.per_minute.max(1))
    }

    /// The whole points left when the budget is full in `full_in_us`.
    fn left(self, full_in_us: i64) -> u32 {
        let used = (full_in_us.max(0) * i64::from(self.per_minute) + MINUTE_US - 1) / MINUTE_US;
        self.burst
            .saturating_sub(u32::try_from(used).unwrap_or(u32::MAX))
    }
}

/// Which budget refused a call: `details.reason` of the `429`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    Principal,
    Organization,
}

impl Holder {
    const fn reason(self) -> &'static str {
        match self {
            Self::Principal => "rate_principal",
            Self::Organization => "rate_organization",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::Principal => "You sent too many requests. Wait, then try again.",
            Self::Organization => "Your organization sent too many requests. Wait, then try again.",
        }
    }
}

/// A refused call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refused {
    holder: Holder,
    rate: Rate,
    wait_us: i64,
}

impl Refused {
    /// `Retry-After`: the wait in whole seconds, rounded up, and up to a quarter more (at least one second), so that
    /// the clients one refusal stopped do not all come back at once. `spread` is a random byte.
    fn retry_after(self, spread: u8) -> i64 {
        let wait = self.wait_us.max(1).div_euclid(1_000_000) + 1;
        let most = (wait / 4).max(1);
        wait + i64::from(spread) % (most + 1)
    }

    fn answer(self) -> Response {
        let [spread, ..] = Uuid::new_v4().into_bytes();
        let seconds = self.retry_after(spread);
        let facts = serde_json::Map::from_iter([
            ("reason".to_owned(), self.holder.reason().into()),
            ("limit_per_minute".to_owned(), self.rate.per_minute.into()),
            ("burst".to_owned(), self.rate.burst.into()),
            ("retry_after_seconds".to_owned(), seconds.into()),
        ]);
        let error = ApiError::new(ErrorCode::RateLimited, self.holder.message()).with_facts(facts);
        let mut response = HttpError(error).into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        response
    }
}

/// One holder's limit and what is left of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PointsBody {
    /// The points that come back each minute.
    pub per_minute: u32,
    /// The most points there can be at once.
    pub burst: u32,
    /// The points left now.
    pub remaining: u32,
}

/// The body of `GET /api/v1/limits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct LimitsBody {
    /// Whether this install limits requests. When it does not, there are no limits to show.
    pub enabled: bool,
    /// The caller's own points, over all their sessions and tokens.
    pub principal: Option<PointsBody>,
    /// The points of the caller's organization, over everyone in it.
    pub organization: Option<PointsBody>,
}

/// The limiter: the store that holds the budgets, and the settings.
#[derive(Debug, Clone)]
pub struct Limits {
    store: Store,
    settings: RequestLimits,
}

impl Limits {
    /// Over `store`, with `settings` that passed [`RequestLimits::check`].
    #[must_use]
    pub const fn new(store: Store, settings: RequestLimits) -> Self {
        Self { store, settings }
    }

    /// Takes `points` from the caller's budget and their organization's, or says which one refused. A refusal takes
    /// nothing from either.
    async fn take(&self, caller: &Caller, points: u32) -> Result<Option<Refused>, ApiError> {
        let rates = [
            (
                Holder::Principal,
                caller.principal_id,
                self.settings.principal(),
            ),
            (
                Holder::Organization,
                caller.org_id,
                self.settings.organization(),
            ),
        ];
        let ids = rates.map(|(_, id, _)| id);
        let costs = rates.map(|(_, _, rate)| rate.refill_us(points.min(rate.burst)));
        let mut tx = self
            .store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        // `now()` is the transaction's start in both places, so their difference is the cost exactly. The row's lock
        // may take a while, so what is compared with `full_at` is the time after it.
        let rows = sqlx::query!(
            "INSERT INTO request_budgets AS b (org_id, holder_id, full_at) \
             SELECT $1, h.id, now() + h.cost * interval '1 microsecond' \
             FROM unnest($2::uuid[], $3::bigint[]) WITH ORDINALITY AS h (id, cost, place) ORDER BY h.place \
             ON CONFLICT (org_id, holder_id) DO UPDATE \
             SET full_at = greatest(b.full_at, clock_timestamp()) + (excluded.full_at - now()) \
             RETURNING b.holder_id, \
             (extract(epoch FROM b.full_at - clock_timestamp()) * 1000000)::bigint AS \"full_in_us!\"",
            caller.org_id,
            &ids,
            &costs,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        let refused = rates
            .into_iter()
            .filter_map(|(holder, id, rate)| {
                let row = rows.iter().find(|row| row.holder_id == id)?;
                let wait_us = row.full_in_us - rate.refill_us(rate.burst);
                (wait_us > 0).then_some(Refused {
                    holder,
                    rate,
                    wait_us,
                })
            })
            .max_by_key(|refused| refused.wait_us);
        if refused.is_some() {
            tx.rollback().await.map_err(store_error)?;
        } else {
            tx.commit().await.map_err(store_error)?;
        }
        Ok(refused)
    }

    /// The caller's limits and what is left of them.
    async fn read(&self, caller: &Caller) -> Result<LimitsBody, ApiError> {
        let mut tx = self
            .store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query!(
            "SELECT holder_id, \
             (extract(epoch FROM full_at - clock_timestamp()) * 1000000)::bigint AS \"full_in_us!\" \
             FROM request_budgets WHERE org_id = $1 AND holder_id = ANY($2)",
            caller.org_id,
            &[caller.principal_id, caller.org_id],
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let points = |id: Uuid, rate: Rate| PointsBody {
            per_minute: rate.per_minute,
            burst: rate.burst,
            remaining: rate.left(
                rows.iter()
                    .find(|row| row.holder_id == id)
                    .map_or(0, |row| row.full_in_us),
            ),
        };
        Ok(LimitsBody {
            enabled: true,
            principal: Some(points(caller.principal_id, self.settings.principal())),
            organization: Some(points(caller.org_id, self.settings.organization())),
        })
    }
}

/// The layer in front of a route: takes the entry's points from the caller's budget, or answers `429`.
pub(crate) async fn limit(
    State((entry, limits)): State<(&'static RouteEntry, Limits)>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(caller) = request.extensions().get::<Caller>().copied() {
        match limits.take(&caller, entry.request_points).await {
            Ok(None) => {}
            Ok(Some(refused)) => return refused.answer(),
            Err(error) => return HttpError(error).into_response(),
        }
    }
    next.run(request).await
}

/// Mounts [`GET_LIMITS`] on `router`, answered from its [`ApiRouter::limits`]; without them it says that this install
/// does not limit requests.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`]; [`MountError::NoAccessCheck`] without the access check.
pub fn mount_limits<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let limits = router.request_limits().cloned();
    router.mount(
        &GET_LIMITS,
        move |caller: Option<Extension<Caller>>| async move {
            let Some(Extension(caller)) = caller else {
                return Err(HttpError(ApiError::new(
                    ErrorCode::Unauthenticated,
                    "Sign in first.",
                )));
            };
            let Some(limits) = limits else {
                return Ok(ApiJson(LimitsBody {
                    enabled: false,
                    principal: None,
                    organization: None,
                }));
            };
            limits.read(&caller).await.map(ApiJson).map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::READ_POINTS;

    #[test]
    fn a_setting_out_of_its_range_is_refused() {
        let good = RequestLimits::default();
        assert_eq!(good.check(), Ok(()));
        for (settings, key) in [
            (
                RequestLimits {
                    principal_per_minute: 0,
                    ..good
                },
                "principal_per_minute",
            ),
            (
                RequestLimits {
                    principal_burst: CHANGE_POINTS - 1,
                    ..good
                },
                "principal_burst",
            ),
            (
                RequestLimits {
                    organization_per_minute: MOST_PER_MINUTE + 1,
                    ..good
                },
                "organization_per_minute",
            ),
        ] {
            assert_eq!(settings.check().err().map(|e| e.key), Some(key));
        }
    }

    #[test]
    fn points_left_are_the_burst_less_what_has_not_come_back() {
        let rate = RequestLimits::default().principal();
        // 600 a minute: one point comes back every 100 ms.
        assert_eq!(rate.refill_us(READ_POINTS), 100_000);
        assert_eq!(rate.left(-5), 60);
        assert_eq!(rate.left(0), 60);
        assert_eq!(rate.left(100_000), 59);
        assert_eq!(rate.left(100_001), 58);
        assert_eq!(rate.left(i64::from(u32::MAX)), 0);
    }

    #[test]
    fn retry_after_is_the_wait_rounded_up_and_at_most_a_quarter_more() {
        let refused = |wait_us| Refused {
            holder: Holder::Principal,
            rate: RequestLimits::default().principal(),
            wait_us,
        };
        let range = |wait_us| {
            let all: Vec<i64> = (0..=u8::MAX)
                .map(|b| refused(wait_us).retry_after(b))
                .collect();
            (all.iter().min().copied(), all.iter().max().copied())
        };
        assert_eq!(range(1), (Some(1), Some(2)));
        assert_eq!(range(999_999), (Some(1), Some(2)));
        assert_eq!(range(39_500_000), (Some(40), Some(50)));
    }
}
