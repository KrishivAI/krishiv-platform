// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The queue of compute starts (T8 RT-2, K2.2): one entry per compute that waits for a start slot or holds one,
//! admitted under the install's one admission row.
//!
//! The rules are in the database (migrations `20261213225000` and, for the limit, `20261214170000` and
//! `20261214180000`), since the bounds and the fair share read every
//! tenant's entries and no role may: this module is the typed call of each function. The order is by class, then
//! round robin over the organizations, then over an organization's workspaces, then by arrival.
//!
//! **Lock order** ([`crate::claims`]): the claim row, the `computes` row, the admission row, then entries. Every
//! function here but [`next`] takes the admission row, so a caller that holds the compute's claim row calls it after
//! the locks of its own rows, and takes no claim row after it. Both roles' transactions are `READ COMMITTED`;
//! the functions refuse another level.
//!
//! The caller of [`enqueue`], [`restore`], [`admit`] and [`release`] is in a transaction set to the compute's
//! workspace; [`next`] is the cross-organization role's with no holder set.

use std::str::FromStr;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::operation::Outcome;
use krishiv_platform_store::StoreError;
use krishiv_platform_telemetry::metrics::{Metrics, StartQueue};
use krishiv_platform_types::{ApiError, ErrorCode};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::ParseError;
use crate::claims::ComputeKey;
use crate::operations;
use crate::refusal::{KRISHIV_COMPUTE_START_QUEUE_FULL, KRISHIV_COMPUTE_START_QUEUE_TIMEOUT};

/// The bounds of the limit on starts at once ([`set_limits`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartSlots {
    /// The limit never goes below it.
    pub min: i32,
    /// The limit of a new install, and the one it returns to after a slow spell.
    pub initial: i32,
    /// The limit never goes above it.
    pub max: i32,
}

/// The class of a start that can be refused; a restore ([`restore`]) is ahead of all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// A person's start, a statement or a wake on connect.
    Interactive,
    /// A scheduled job run.
    Job,
    /// A fill of a warm pool.
    Warm,
}

impl Class {
    const fn number(self) -> i16 {
        match self {
            Self::Interactive => 2,
            Self::Job => 3,
            Self::Warm => 4,
        }
    }

    /// The word of the API and the metrics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Job => "job",
            Self::Warm => "warm",
        }
    }
}

/// The metrics' word for the class of a [`restore`].
const RESTORE: &str = "restore";

/// How many waiting and parked entries the queue takes, restores not counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// For the install.
    pub install: i32,
    /// For one organization; `None` in the open edition, which has one.
    pub organization: Option<i32>,
    /// For one workspace.
    pub workspace: i32,
}

/// Why a request that waited on an earlier turn of the entry has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedAs {
    /// Past its deadline, with no wake's grace left.
    Timeout,
    /// Displaced by a share under its part.
    OverShare,
}

impl EndedAs {
    /// The word the database keeps.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::OverShare => "over_share",
        }
    }

    /// The outcome of the `:start` operation that waited on the turn.
    #[must_use]
    pub fn outcome(self) -> Outcome {
        Outcome::Failed(match self {
            Self::Timeout => operations::not_started(
                KRISHIV_COMPUTE_START_QUEUE_TIMEOUT,
                "The compute got no turn to start in time.",
                "Other computes were starting; start it again.",
                "timeout",
            ),
            Self::OverShare => operations::not_started(
                KRISHIV_COMPUTE_START_QUEUE_FULL,
                "The compute lost its place in the full queue of starts.",
                "This workspace or organization has many computes waiting to start; start it again later.",
                Full::OverShare.as_str(),
            ),
        })
    }
}

/// `Retry-After` of a start the queue did not take: about the time in which starts end and places come free. Which
/// place comes free when is not known.
pub const RETRY_AFTER_SECONDS: u32 = 10;

/// Why the queue did not take a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// The workspace or the organization is at its bound, or over its part of a full queue.
    OverShare,
    /// The whole install is the cause: the queue is full, and neither the workspace nor the organization is over its
    /// part.
    Degraded,
}

impl Full {
    /// The `reason` of the answer.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OverShare => "over_share",
            Self::Degraded => "degraded",
        }
    }

    /// Counts the refusal of a start of `class`.
    pub(crate) fn count(self, metrics: &Metrics, class: Class) {
        metrics.start_refused(class.as_str(), self.as_str());
    }

    /// The `429` of a start the queue did not take.
    #[must_use]
    pub fn error(self) -> ApiError {
        let message = match self {
            Self::OverShare => {
                "Too many computes of this workspace or organization wait to start; try again later."
            }
            Self::Degraded => "Too many computes wait to start; try again later.",
        };
        self.answer(message)
    }

    /// The `429` of a statement whose compute's start the queue did not take: the refusal ends the statement's
    /// row, so a repeat with the same `Idempotency-Key` answers this refusal again and the statement is sent later
    /// with a new key.
    #[must_use]
    pub fn statement_error(self) -> ApiError {
        let message = match self {
            Self::OverShare => {
                "Too many computes of this workspace or organization wait to start; the statement did not run. \
                 Send it again later with a new Idempotency-Key."
            }
            Self::Degraded => {
                "Too many computes wait to start; the statement did not run. Send it again later with a new \
                 Idempotency-Key."
            }
        };
        self.answer(message)
    }

    fn answer(self, message: &str) -> ApiError {
        let mut facts = serde_json::Map::new();
        facts.insert("reason".to_owned(), self.as_str().into());
        ApiError::new(ErrorCode::RateLimited, message)
            .with_class(KRISHIV_COMPUTE_START_QUEUE_FULL, None)
            .with_facts(facts)
            .with_retry_after(RETRY_AFTER_SECONDS)
    }
}

/// A start the queue took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Queued {
    /// The turn to wait on.
    pub turn: i64,
    /// The entry holds a slot already.
    pub admitted: bool,
    /// This request revived a dead entry: why its earlier turns ended. The caller ends their operations so.
    pub ended: Option<EndedAs>,
    /// Another compute's entry was displaced: a loop has to make it due ([`next`]).
    pub displaced: bool,
}

/// What a compute's entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Waits for a slot.
    Waiting,
    /// Past its deadline and kept for a wake that comes back.
    Parked,
    /// Holds a slot.
    Admitted,
    /// Dead: its pass ends its operations and releases it.
    Dead(EndedAs),
}

impl FromStr for Standing {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "waiting" => Self::Waiting,
            "parked" => Self::Parked,
            "admitted" => Self::Admitted,
            "displaced" => Self::Dead(EndedAs::OverShare),
            "ended" => Self::Dead(EndedAs::Timeout),
            _ => return Err(ParseError::new("start queue standing", s)),
        })
    }
}

fn word(what: &'static str, word: &str) -> StoreError {
    StoreError::Refused(format!(
        "compute_start_queue: {}",
        ParseError::new(what, word)
    ))
}

pub(crate) fn ended_as(stored: Option<&str>) -> Result<Option<EndedAs>, StoreError> {
    match stored {
        None => Ok(None),
        Some("timeout") => Ok(Some(EndedAs::Timeout)),
        Some("over_share") => Ok(Some(EndedAs::OverShare)),
        Some(other) => Err(word("end of a turn", other)),
    }
}

/// Queues a start of `compute`, or attaches to its live entry. Past `deadline` the entry takes no slot; until
/// `parked_until` (a wake's grace) it keeps its place even so.
///
/// # Errors
/// The database, a deadline not after `at` among it.
pub async fn enqueue(
    tx: &mut PgConnection,
    compute: Uuid,
    class: Class,
    (deadline, parked_until): (Timestamp, Option<Timestamp>),
    at: Timestamp,
    bounds: &Bounds,
) -> Result<Result<Queued, Full>, StoreError> {
    let row = sqlx::query!(
        "SELECT answer AS \"answer!\", turn, ended_as, displaced AS \"displaced!\" \
         FROM compute_start_enqueue($1, $2, \
             to_timestamp($3::bigint / 1000000.0), \
             to_timestamp($4::bigint / 1000000.0), \
             to_timestamp($5::bigint / 1000000.0), $6, $7, $8)",
        compute,
        class.number(),
        deadline.as_microsecond(),
        parked_until.map(Timestamp::as_microsecond),
        at.as_microsecond(),
        bounds.install,
        bounds.organization,
        bounds.workspace,
    )
    .fetch_one(&mut *tx)
    .await?;
    let refused = match row.answer.as_str() {
        "queued" | "admitted" => None,
        "over_share" => Some(Full::OverShare),
        "degraded" => Some(Full::Degraded),
        other => return Err(word("answer", other)),
    };
    if let Some(full) = refused {
        return Ok(Err(full));
    }
    Ok(Ok(Queued {
        turn: row.turn.ok_or_else(|| word("turn", "null"))?,
        admitted: row.answer == "admitted",
        ended: ended_as(row.ended_as.as_deref())?,
        displaced: row.displaced,
    }))
}

/// Queues the start of a compute that was running (a crash restart, a resize, a restart, a replace by the
/// platform): first of all classes, with no deadline, never refused or displaced. The reconcile loop's alone.
///
/// # Errors
/// The database.
pub async fn restore(
    tx: &mut PgConnection,
    compute: Uuid,
    at: Timestamp,
) -> Result<Queued, StoreError> {
    let row = sqlx::query!(
        "SELECT answer AS \"answer!\", turn AS \"turn!\", ended_as \
         FROM compute_start_restore($1, to_timestamp($2::bigint / 1000000.0))",
        compute,
        at.as_microsecond(),
    )
    .fetch_one(&mut *tx)
    .await?;
    Ok(Queued {
        turn: row.turn,
        admitted: row.answer == "admitted",
        ended: ended_as(row.ended_as.as_deref())?,
        displaced: false,
    })
}

/// In the compute's own fenced write: gives the compute a slot when it is among the first free ones, then answers
/// what its entry is, with its turn. `None`: it has no entry.
///
/// # Errors
/// The database.
pub async fn admit(
    tx: &mut PgConnection,
    compute: Uuid,
    at: Timestamp,
) -> Result<Option<(Standing, i64)>, StoreError> {
    sqlx::query!(
        "SELECT compute_start_recover(to_timestamp($1::bigint / 1000000.0))",
        at.as_microsecond(),
    )
    .execute(&mut *tx)
    .await?;
    let row = sqlx::query!(
        "SELECT standing AS \"standing!\", turn \
         FROM compute_start_admit($1, to_timestamp($2::bigint / 1000000.0))",
        compute,
        at.as_microsecond(),
    )
    .fetch_one(&mut *tx)
    .await?;
    let Some(turn) = row.turn else {
        return Ok(None);
    };
    let standing = row
        .standing
        .parse()
        .map_err(|e: ParseError| StoreError::Refused(format!("compute_start_queue: {e}")))?;
    Ok(Some((standing, turn)))
}

/// Whether the entry of `compute`, a compute of the workspace `tx` is set to, waits for a slot or holds one. A displaced,
/// ended or parked entry needs a new request. Takes no lock.
///
/// # Errors
/// The database.
pub async fn waits(tx: &mut PgConnection, compute: Uuid) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar!(
        "SELECT compute_start_waits($1, now()) AS \"waits!\"",
        compute
    )
    .fetch_one(&mut *tx)
    .await?)
}

/// Whether an earlier wake has a place in the queue for `compute`, a compute of the workspace `tx` is set to: it waits,
/// is parked or holds a slot, so a wake now is that one come back. Takes no lock.
///
/// # Errors
/// The database.
pub async fn woken(tx: &mut PgConnection, compute: Uuid) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar!(
        "SELECT compute_start_woken($1, now()) AS \"woken!\"",
        compute
    )
    .fetch_one(&mut *tx)
    .await?)
}

/// Removes the compute's entry and gives its slot back, in the fenced write that records how the start ended. False
/// when the entry is of a later turn (a new request revived it) or gone.
///
/// # Errors
/// The database.
pub async fn release(tx: &mut PgConnection, compute: Uuid, turn: i64) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar!(
        "SELECT compute_start_release($1, $2) AS \"released!\"",
        compute,
        turn
    )
    .fetch_one(&mut *tx)
    .await?)
}

/// Sets the bounds of the limit on starts at once, from the settings file. With several processes, the last one
/// started wins. `tx` is the cross-organization role's with no holder set.
///
/// # Errors
/// The database, also for an initial value outside the bounds.
pub async fn set_limits(tx: &mut PgConnection, slots: StartSlots) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT compute_start_limits($1, $2, $3)",
        slots.min,
        slots.initial,
        slots.max,
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Tells the limit how the start of `compute` went, which the backend accepted at `started` and which ended now: `slow`,
/// it took longer than its target or ran into the start timeout. In the fenced write that records it, before
/// [`release`]. A slow start with no other beside it is not counted. A start that failed otherwise is not told: its
/// cause is the compute's own.
///
/// # Errors
/// The database.
pub async fn sample(
    tx: &mut PgConnection,
    compute: Uuid,
    slow: bool,
    started: Timestamp,
    at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT compute_start_sample($1, $2, to_timestamp($3::bigint / 1000000.0), \
                                     to_timestamp($4::bigint / 1000000.0))",
        compute,
        slow,
        started.as_microsecond(),
        at.as_microsecond(),
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The limit on starts at once and how many starts wait, parked ones among them, over the whole install. Takes no
/// lock. `tx` is the cross-organization role's with no holder set.
///
/// # Errors
/// The database.
pub async fn counts(tx: &mut PgConnection, at: Timestamp) -> Result<StartQueue, StoreError> {
    let row = sqlx::query!(
        "SELECT slots AS \"slots!\", queued AS \"queued!\" \
         FROM compute_start_counts(to_timestamp($1::bigint / 1000000.0))",
        at.as_microsecond(),
    )
    .fetch_one(&mut *tx)
    .await?;
    Ok(StartQueue {
        slots: u64::try_from(row.slots).unwrap_or(0),
        queued: u64::try_from(row.queued).unwrap_or(0),
    })
}

/// The class and the wait of `compute`'s start when it got its slot in this transaction, [`admit`]ted at `at`; `None`
/// when it got none or had one before.
///
/// # Errors
/// The database.
pub async fn waited(
    tx: &mut PgConnection,
    compute: Uuid,
    at: Timestamp,
) -> Result<Option<(&'static str, Duration)>, StoreError> {
    let Some(row) = sqlx::query!(
        "SELECT class AS \"class!\", (extract(epoch FROM queued_at) * 1000000)::bigint AS \"queued_us!\" \
         FROM compute_start_waited($1, to_timestamp($2::bigint / 1000000.0))",
        compute,
        at.as_microsecond(),
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let class = match row.class {
        1 => RESTORE,
        2 => Class::Interactive.as_str(),
        3 => Class::Job.as_str(),
        4 => Class::Warm.as_str(),
        other => return Err(word("class", &other.to_string())),
    };
    // A clock behind the one that queued the start gives a wait of none.
    let waited = u64::try_from(at.as_microsecond().saturating_sub(row.queued_us)).unwrap_or(0);
    Ok(Some((class, Duration::from_micros(waited))))
}

/// The computes whose next pass has something to do in the queue: a free slot is theirs, or their entry is dead. A
/// loop makes each due in a transaction of its own after a slot is freed or an entry displaced, since the claim row
/// may not be taken under the admission row.
///
/// # Errors
/// The database.
pub async fn next(tx: &mut PgConnection, at: Timestamp) -> Result<Vec<ComputeKey>, StoreError> {
    Ok(sqlx::query_as!(
        ComputeKey,
        "SELECT org_id AS \"org_id!\", workspace_id AS \"workspace_id!\", compute_id AS \"compute_id!\" \
         FROM compute_start_next(to_timestamp($1::bigint / 1000000.0))",
        at.as_microsecond(),
    )
    .fetch_all(&mut *tx)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::{EndedAs, Standing, ended_as};

    #[test]
    fn a_stored_word_is_read_or_named() {
        assert_eq!("ended".parse(), Ok(Standing::Dead(EndedAs::Timeout)));
        assert_eq!("displaced".parse(), Ok(Standing::Dead(EndedAs::OverShare)));
        let unknown = "lost".parse::<Standing>().map_err(|e| e.to_string());
        assert_eq!(
            unknown,
            Err("unknown start queue standing: \"lost\"".to_owned())
        );
        assert!(ended_as(Some("lost")).is_err());
    }
}
