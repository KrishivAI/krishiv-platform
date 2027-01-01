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
//! One statement moves the principal's row and then, only when that passed, the organization's; a refusal rolls back,
//! so a refused call costs nothing, and a principal over their limit never makes the rest of the organization wait for
//! its row. A row further ahead than the burst comes from other settings (older ones, or another process's while an
//! upgrade rolls out) or from a database clock that was set back: it starts afresh. A holder has one
//! small row, which stays until its organization is deleted. The table is unlogged: a crash of the database forgets
//! the counts, which gives every holder a full budget.
//!
//! **One call of a principal at a time asks the database**, in each process ([`Limits`] and its clones): the others wait without a
//! connection, so one principal who sends many calls at once cannot empty the connection pool. It does not bound the
//! calls of many principals together.
//!
//! **A database error refuses the call** (it answers as any other database error does): the route behind it needs the
//! same database.
//!
//! The layer runs **outside** the access check and the `Idempotency-Key`: a refused `POST` does not use up its key.
//! Only a request with a [`Caller`] on a route of the public listener is counted; sign-in has its own limits, and the
//! catalog, statement, workspace and MCP protocols are not routes of the table.
//!
//! Off unless the admin turns it on ([`RequestLimits::enabled`]): then no request reads or writes a budget.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, http::StatusCode};
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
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
/// The fewest gates in [`Gates`] before the unused ones are dropped.
const GATES: usize = 1024;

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

    /// The whole points left when the budget is full in `full_in_us`: all of them when that is further ahead than the
    /// burst, a row from older settings that the next call starts afresh.
    fn left(self, full_in_us: i64) -> u32 {
        if full_in_us > self.refill_us(self.burst) {
            return self.burst;
        }
        // At most `burst` minutes' worth: no overflow.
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

/// The gates in use, and some that no longer are: those are dropped when there are [`GATES`] in all, or twice as many
/// as were in use the last time.
#[derive(Debug, Default)]
struct Gates {
    of: HashMap<Uuid, Arc<Mutex<()>>>,
    /// How many were in use when the unused ones were last dropped.
    kept: usize,
}

impl Gates {
    fn of(&mut self, principal: Uuid) -> Arc<Mutex<()>> {
        // Only once there are twice as many as were kept, so that a call seldom goes through them all.
        if self.of.len() >= GATES.max(self.kept.saturating_mul(2)) {
            // A call that holds a gate or waits for it has a clone, made under the same lock as this.
            self.of.retain(|_, gate| Arc::strong_count(gate) > 1);
            self.kept = self.of.len();
        }
        Arc::clone(self.of.entry(principal).or_default())
    }
}

/// The limiter: the store that holds the budgets, the settings, and a gate for each principal that lets one of
/// their calls at a time ask the store. A clone shares the gates.
#[derive(Debug, Clone)]
pub struct Limits {
    store: Store,
    settings: RequestLimits,
    gates: Arc<std::sync::Mutex<Gates>>,
}

impl Limits {
    /// Over `store`, with `settings` that passed [`RequestLimits::check`].
    #[must_use]
    pub fn new(store: Store, settings: RequestLimits) -> Self {
        Self {
            store,
            settings,
            gates: Arc::default(),
        }
    }

    /// The gate of a principal, theirs alone.
    fn gate(&self, principal: Uuid) -> Arc<Mutex<()>> {
        self.gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .of(principal)
    }

    /// Takes `points` from the caller's budget and their organization's, or says which one refused. A refusal takes
    /// nothing from either.
    async fn take(&self, caller: &Caller, points: u32) -> Result<Option<Refused>, ApiError> {
        let principal = self.settings.principal();
        let organization = self.settings.organization();
        // Before the connection, and until the transaction is over.
        let gate = self.gate(caller.principal_id);
        let _turn = gate.lock().await;
        let mut tx = self
            .store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        // `now()` is the transaction's start in both places, so their difference is the cost exactly. The row's lock
        // may take a while, so what is compared with `full_at` is the time after it.
        let row = sqlx::query!(
            "WITH p AS ( \
               INSERT INTO request_budgets AS b (org_id, holder_id, full_at) \
               VALUES ($1, $2, now() + $3::bigint * interval '1 microsecond') \
               ON CONFLICT (org_id, holder_id) DO UPDATE SET full_at = excluded.full_at - now() + \
                 CASE WHEN b.full_at > clock_timestamp() + $4::bigint * interval '1 microsecond' \
                 THEN clock_timestamp() ELSE greatest(b.full_at, clock_timestamp()) END \
               RETURNING (extract(epoch FROM b.full_at - clock_timestamp()) * 1000000)::bigint AS full_in_us \
             ), o AS ( \
               INSERT INTO request_budgets AS b (org_id, holder_id, full_at) \
               SELECT $1, $1, now() + $5::bigint * interval '1 microsecond' FROM p WHERE p.full_in_us <= $4 \
               ON CONFLICT (org_id, holder_id) DO UPDATE SET full_at = excluded.full_at - now() + \
                 CASE WHEN b.full_at > clock_timestamp() + $6::bigint * interval '1 microsecond' \
                 THEN clock_timestamp() ELSE greatest(b.full_at, clock_timestamp()) END \
               RETURNING (extract(epoch FROM b.full_at - clock_timestamp()) * 1000000)::bigint AS full_in_us \
             ) SELECT (SELECT full_in_us FROM p) AS \"principal!\", (SELECT full_in_us FROM o) AS organization",
            caller.org_id,
            caller.principal_id,
            principal.refill_us(points.min(principal.burst)),
            principal.refill_us(principal.burst),
            organization.refill_us(points.min(organization.burst)),
            organization.refill_us(organization.burst),
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        let over = |holder, rate: Rate, full_in_us: i64| {
            let wait_us = full_in_us - rate.refill_us(rate.burst);
            (wait_us > 0).then_some(Refused {
                holder,
                rate,
                wait_us,
            })
        };
        let refused = over(Holder::Principal, principal, row.principal).or_else(|| {
            row.organization
                .and_then(|full| over(Holder::Organization, organization, full))
        });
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
                    "Sign in to continue.",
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
    fn a_gate_in_use_is_kept_and_unused_ones_are_dropped() {
        let mut gates = Gates::default();
        let principal = Uuid::new_v4();
        let held = gates.of(principal);
        for _ in 0..GATES * 3 {
            drop(gates.of(Uuid::new_v4()));
        }
        assert!(gates.of.len() <= GATES, "{} gates", gates.of.len());
        assert!(Arc::ptr_eq(&held, &gates.of(principal)));

        // All in use: none is dropped, and the next look at them waits until there are twice as many.
        let mut gates = Gates::default();
        let used: Vec<_> = (0..=GATES).map(|_| gates.of(Uuid::new_v4())).collect();
        assert_eq!((gates.of.len(), gates.kept), (GATES + 1, GATES));
        drop(used);
        gates.of(Uuid::new_v4());
        assert_eq!((gates.of.len(), gates.kept), (GATES + 2, GATES));
        while gates.of.len() < GATES * 2 {
            gates.of(Uuid::new_v4());
        }
        gates.of(Uuid::new_v4());
        assert_eq!((gates.of.len(), gates.kept), (1, 0));
    }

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
        assert_eq!(rate.left(6_000_000), 0);
        // Further ahead than the burst: a row from older settings, which the next call starts afresh.
        assert_eq!(rate.left(6_000_001), 60);
        assert_eq!(rate.left(i64::MAX), 60);
        // The slowest refill of the largest burst.
        let slow = Rate {
            per_minute: 1,
            burst: MOST_PER_MINUTE,
        };
        assert_eq!(slow.left(slow.refill_us(MOST_PER_MINUTE)), 0);
        assert_eq!(slow.left(MINUTE_US), MOST_PER_MINUTE - 1);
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
