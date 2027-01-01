// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The orphan sweep: removes what a backend still holds for members that are over, or that no row knows
//! (`computes.md` 6.7). The reconcile pass gives up on an object that does not delete within
//! [`DELETE_BOUND`](crate::reconcile::DELETE_BOUND); from there it is the sweep's.
//!
//! One sweep lists the backend's objects first and reads the member rows after. The pass commits a member's row
//! before it creates the object, so an object whose row the later read does not find never had one, or lost it. A
//! final row never becomes live again. So nothing is checked a second time before a delete.
//!
//! - A live member (a `draining` one included) is left alone, and so is a final one whose row still holds its
//!   reference: the pass is not done with it.
//! - A final member without a reference is removed [`GRACE`] after its row's last state write.
//! - An object with no row is removed [`GRACE`] after this process first saw it.
//! - A final member whose `compute.local_users` user is held back is taken even when the backend lists nothing for
//!   it: the user is free again once [`ComputeBackend::delete_member`] says nothing of the member is left.
//! - So is a final member that the pass gave up on and no sweep has spoken of since. Its object may have gone by itself,
//!   or, after a restore on a new machine, never have been there; the event that says so is what lets the pipelines of
//!   the compute run again.
//!
//! The held-back users are read by backend kind, not by install or host: a database is one install's, and its `local`
//! members run on one host. A second host with `local` members would answer "nothing left" for the first one's
//! members and free users their processes may still run as.
//!
//! A removal whose record fails (the database went away in between) is recorded by the next sweep of this process. A
//! process that ends in between loses that event, never a held-back user: its row brings the member back.
//!
//! Every copy of the platform sweeps on its own: the deletes are idempotent, and the claim row's lock makes the event
//! and the freed user one copy's. A sweep may be dropped at any await; the next one starts over. So the list with the
//! read of the rows, and each removal, are dropped after [`BOUND`]: a backend that never answers fails that step, not
//! every later sweep.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use uuid::Uuid;

use crate::backend::{BackendError, BackendRef, ComputeBackend, InstallId, MemberId};
use crate::claims::{ComputeKey, hold};

/// The wait between two sweeps.
pub const EVERY: Duration = Duration::from_mins(5);

/// How long an orphan is left before the sweep removes it: longer than a pass.
pub const GRACE: SignedDuration = SignedDuration::from_mins(10);

/// How long the list with the read of the rows, and each orphan's removal, may take.
pub const BOUND: Duration = Duration::from_mins(2);

/// The reason of the compute event that says the sweep removed an orphan.
pub const REMOVED: &str = "MemberOrphanRemoved";

/// Why a sweep, or the removal of one orphan, failed.
#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    /// The backend.
    #[error(transparent)]
    Backend(#[from] BackendError),
    /// The database.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The step did not end within its bound ([`BOUND`]) and was dropped.
    #[error("no answer within {} seconds", .0.as_secs_f64())]
    TimedOut(Duration),
}

impl From<sqlx::Error> for SweepError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(e.into())
    }
}

/// What one sweep did.
#[derive(Debug, Default)]
pub struct Swept {
    /// The members whose orphans were removed.
    pub removed: Vec<MemberId>,
    /// The members whose orphans could not be removed; the next sweep tries again.
    pub failed: Vec<(MemberId, SweepError)>,
    /// The orphans still in their [`GRACE`].
    pub waiting: usize,
}

impl Swept {
    /// The orphans left after the sweep.
    #[must_use]
    pub fn left(&self) -> usize {
        self.waiting + self.failed.len()
    }
}

/// A member row as the sweep needs it.
#[derive(Debug, Clone)]
struct Row {
    key: ComputeKey,
    /// `None` when the compute's row was not read.
    compute_name: Option<String>,
    ended: bool,
    has_ref: bool,
    held_back: bool,
    updated_at: Timestamp,
}

/// What a sweep does with one member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Not an orphan.
    Leave,
    /// An orphan in its [`GRACE`].
    Wait,
    /// An orphan to remove.
    Remove,
}

/// The verdict on a member at `now`; `first_seen` is when this process first saw its object.
fn verdict(row: Option<&Row>, first_seen: Timestamp, now: Timestamp) -> Verdict {
    let since = match row {
        Some(r) if !r.ended || r.has_ref => return Verdict::Leave,
        Some(r) => r.updated_at,
        None => first_seen,
    };
    if now.duration_since(since) >= GRACE {
        Verdict::Remove
    } else {
        Verdict::Wait
    }
}

/// The orphan sweep of one backend.
#[derive(Debug)]
pub struct Sweeper<'a, B, C> {
    store: &'a Store,
    backend: &'a B,
    install: InstallId,
    clock: C,
    metrics: &'a Metrics,
    bound: Duration,
    /// When this process first saw each object that has no row.
    seen: HashMap<Uuid, Timestamp>,
    /// The members whose removal is not written down yet, by the row it was decided on.
    unrecorded: HashMap<Uuid, Row>,
}

impl<'a, B, C> Sweeper<'a, B, C>
where
    B: ComputeBackend,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// A sweep of the objects `backend` holds for `install`.
    pub fn new(
        store: &'a Store,
        backend: &'a B,
        install: InstallId,
        clock: C,
        metrics: &'a Metrics,
    ) -> Self {
        Self {
            store,
            backend,
            install,
            clock,
            metrics,
            bound: BOUND,
            seen: HashMap::new(),
            unrecorded: HashMap::new(),
        }
    }

    /// The same sweep with another bound than [`BOUND`].
    #[must_use]
    pub fn with_bound(mut self, bound: Duration) -> Self {
        self.bound = bound;
        self
    }

    /// Sweeps now and then every [`EVERY`], until dropped. `on_sweep` sees every sweep's outcome (the caller logs).
    pub async fn serve<F>(&mut self, mut on_sweep: F)
    where
        F: FnMut(&Result<Swept, SweepError>),
    {
        loop {
            on_sweep(&self.sweep().await);
            tokio::time::sleep(EVERY).await;
        }
    }

    /// One sweep. One orphan that cannot be removed does not stop the others.
    ///
    /// # Errors
    /// The backend's list or the read of the member rows failed or took too long: nothing was removed, and the metric
    /// keeps its value.
    pub async fn sweep(&mut self) -> Result<Swept, SweepError> {
        let (listed, rows) = match within(self.bound, self.look()).await {
            Ok(read) => read,
            Err(e) => {
                self.metrics.compute_orphan_failed("look");
                return Err(e);
            }
        };
        let now = (self.clock)();
        self.seen
            .retain(|id, _| listed.contains_key(id) && !rows.contains_key(id));

        let mut swept = Swept::default();
        // First what an earlier sweep removed and could not write down. A member also found below is left to that
        // part, which reads its row anew.
        let owed: Vec<(Uuid, Row)> = self
            .unrecorded
            .iter()
            .filter(|(id, _)| !listed.contains_key(id) && !rows.contains_key(id))
            .map(|(id, row)| (*id, row.clone()))
            .collect();
        for (id, row) in owed {
            self.write_down(id, &row, &mut swept).await;
        }
        let members: HashSet<Uuid> = listed.keys().chain(rows.keys()).copied().collect();
        for id in members {
            let row = rows.get(&id);
            let first_seen = match row {
                Some(_) => now,
                None => *self.seen.entry(id).or_insert(now),
            };
            match verdict(row, first_seen, now) {
                Verdict::Leave => {}
                Verdict::Wait => swept.waiting += 1,
                Verdict::Remove => {
                    match within(self.bound, self.remove(id, listed.get(&id), row)).await {
                        Ok(()) => match row {
                            Some(row) => self.write_down(id, row, &mut swept).await,
                            None => swept.removed.push(MemberId(id)),
                        },
                        Err(e) => {
                            self.metrics.compute_orphan_failed("remove");
                            swept.failed.push((MemberId(id), e));
                        }
                    }
                }
            }
        }
        self.metrics
            .compute_orphans(u64::try_from(swept.left()).unwrap_or(u64::MAX));
        Ok(swept)
    }

    /// Writes down that the member's removal is done, and keeps it for the next sweep when that fails.
    async fn write_down(&mut self, id: Uuid, row: &Row, swept: &mut Swept) {
        // Before the write: a sweep dropped in it is one that failed.
        self.unrecorded.insert(id, row.clone());
        match within(self.bound, self.record(id, row)).await {
            Ok(()) => {
                self.unrecorded.remove(&id);
                swept.removed.push(MemberId(id));
            }
            Err(e) => {
                self.metrics.compute_orphan_failed("record");
                swept.failed.push((MemberId(id), e));
            }
        }
    }

    /// The backend's objects by member, then the member rows: in that order (see the module doc).
    async fn look(&self) -> Result<(HashMap<Uuid, BackendRef>, HashMap<Uuid, Row>), SweepError> {
        let listed: HashMap<Uuid, BackendRef> = self
            .backend
            .list(&self.install)
            .await?
            .into_iter()
            .map(|(m, r)| (m.0, r))
            .collect();
        let rows = self.rows(&listed).await?;
        Ok((listed, rows))
    }

    /// The rows of the listed members, and those of this backend's members whose user is held back or whose object the
    /// pass gave up on with no word of a sweep since, across organizations. A read only.
    async fn rows(
        &self,
        listed: &HashMap<Uuid, BackendRef>,
    ) -> Result<HashMap<Uuid, Row>, SweepError> {
        let ids: Vec<Uuid> = listed.keys().copied().collect();
        let mut tx = self.store.cross_organization().await?;
        // A LEFT JOIN: a member whose compute is not read must still count as known, or its object would look like
        // one with no row.
        let read = sqlx::query!(
            "SELECT m.org_id, m.workspace_id, m.id, m.compute_id, c.name AS \"compute_name?\", \
                    m.state IN ('stopped', 'failed') AS \"ended!\", m.backend_ref IS NOT NULL AS \"has_ref!\", \
                    m.local_uid_held_back AS held_back, \
                    (extract(epoch FROM m.updated_at) * 1000000)::bigint AS \"updated_us!\" \
             FROM compute_members m \
             LEFT JOIN computes c \
               ON c.org_id = m.org_id AND c.workspace_id = m.workspace_id AND c.id = m.compute_id \
             WHERE m.id = ANY($1) \
                OR (m.local_uid_held_back AND m.local_uid_freed_at IS NULL AND c.backend = $2) \
                OR (m.state IN ('stopped', 'failed') AND m.backend_ref IS NULL AND c.backend = $2 AND m.id IN ( \
                    SELECT o.member_id FROM compute_events o WHERE o.reason = 'MemberObjectOrphaned' \
                    AND NOT EXISTS (SELECT 1 FROM compute_events g WHERE g.org_id = o.org_id \
                        AND g.workspace_id = o.workspace_id AND g.compute_id = o.compute_id \
                        AND g.member_id = o.member_id AND g.reason = $3 AND g.at >= o.at)))",
            &ids[..],
            self.backend.kind(),
            REMOVED,
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(read
            .into_iter()
            .map(|r| {
                let row = Row {
                    key: ComputeKey {
                        org_id: r.org_id,
                        workspace_id: r.workspace_id,
                        compute_id: r.compute_id,
                    },
                    compute_name: r.compute_name,
                    ended: r.ended,
                    has_ref: r.has_ref,
                    held_back: r.held_back,
                    // A time out of range counts as now or later: the orphan waits.
                    updated_at: Timestamp::from_microsecond(r.updated_us).unwrap_or(Timestamp::MAX),
                };
                (r.id, row)
            })
            .collect())
    }

    /// Removes the member's object and, when its user is held back or no object is listed, whatever else the backend
    /// holds for it.
    async fn remove(
        &self,
        id: Uuid,
        object: Option<&BackendRef>,
        row: Option<&Row>,
    ) -> Result<(), SweepError> {
        if let Some(r) = object {
            // As the pass removes: a kill that may work later keeps the object; one refused for good does not keep
            // the delete from being tried.
            match self.backend.stop(r, Duration::ZERO).await {
                Err(e) if e.is_retryable() => return Err(e.into()),
                _ => {}
            }
            gone(self.backend.delete(r).await)?;
        }
        if object.is_none() || row.is_some_and(|row| row.held_back) {
            // Only this answer says that no process of the member runs as its user.
            gone(self.backend.delete_member(&MemberId(id)).await)?;
        }
        Ok(())
    }

    /// Frees the member's held-back user and writes the compute's event, once per member and time the pass gave up on it.
    async fn record(&self, id: Uuid, row: &Row) -> Result<(), SweepError> {
        let k = row.key;
        let at = (self.clock)().as_microsecond();
        let mut tx = self.store.cross_organization().await?;
        hold(&mut tx, Some(&k)).await?;
        // The claim row first (the lock order of `crate::claims`); it also serialises the event's `seq`.
        sqlx::query!(
            "SELECT compute_id FROM compute_claims \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_optional(&mut *tx)
        .await?;
        let freed = if row.held_back {
            sqlx::query_scalar!(
                "UPDATE compute_members SET local_uid_freed_at = to_timestamp($4::bigint / 1000000.0), \
                     local_uid_held_back = false, generation = generation + 1 \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('stopped', 'failed') \
                   AND backend_ref IS NULL AND local_uid_held_back AND local_uid_freed_at IS NULL \
                 RETURNING local_uid AS \"local_uid!\"",
                k.org_id,
                k.workspace_id,
                id,
                at,
            )
            .fetch_optional(&mut *tx)
            .await?
        } else {
            None
        };
        if let Some(name) = &row.compute_name {
            let user = freed.map_or_else(String::new, |uid| {
                format!("; its compute.local_users user {uid} is free again")
            });
            // Not twice: another copy may have removed the same orphan, and a backend may list an object for a
            // while after its delete.
            sqlx::query!(
                "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, \
                     reason, message, actor, at) \
                 SELECT $1, $2, $3, $4, $5, $6, coalesce(max(seq), 0) + 1, $7, $8, 'platform', \
                        to_timestamp($9::bigint / 1000000.0) \
                 FROM compute_events WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $4 \
                 HAVING coalesce(max(at) FILTER (WHERE member_id = $6 AND reason = $7) \
                     < max(at) FILTER (WHERE member_id = $6 AND reason = 'MemberObjectOrphaned'), \
                     NOT coalesce(bool_or(member_id = $6 AND reason = $7), false))",
                k.org_id,
                k.workspace_id,
                Uuid::now_v7(),
                k.compute_id,
                name,
                id,
                REMOVED,
                format!(
                    "the orphan sweep removed what the {} backend still held for the member{user}",
                    self.backend.kind()
                ),
                at,
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// `step`, dropped as [`SweepError::TimedOut`] when it takes longer than `bound`.
async fn within<T>(
    bound: Duration,
    step: impl Future<Output = Result<T, SweepError>>,
) -> Result<T, SweepError> {
    tokio::time::timeout(bound, step)
        .await
        .unwrap_or(Err(SweepError::TimedOut(bound)))
}

/// A delete's answer, where nothing to delete is a success.
fn gone(r: Result<(), BackendError>) -> Result<(), BackendError> {
    match r {
        Err(BackendError::NotFound(_)) => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> Timestamp {
        Timestamp::UNIX_EPOCH + SignedDuration::from_mins(minutes)
    }

    fn row(ended: bool, has_ref: bool) -> Row {
        Row {
            key: ComputeKey {
                org_id: Uuid::nil(),
                workspace_id: Uuid::nil(),
                compute_id: Uuid::nil(),
            },
            compute_name: None,
            ended,
            has_ref,
            held_back: false,
            updated_at: at(0),
        }
    }

    #[test]
    fn a_live_member_and_one_the_pass_still_removes_are_left_at_any_age() {
        for r in [row(false, true), row(false, false), row(true, true)] {
            assert_eq!(verdict(Some(&r), at(0), at(10_000)), Verdict::Leave);
        }
    }

    #[test]
    fn an_ended_member_waits_from_its_last_write_and_an_unknown_object_from_its_first_sight() {
        let ended = row(true, false);
        assert_eq!(verdict(Some(&ended), at(9), at(9)), Verdict::Wait);
        assert_eq!(verdict(Some(&ended), at(10), at(10)), Verdict::Remove);
        assert_eq!(verdict(None, at(3), at(12)), Verdict::Wait);
        assert_eq!(verdict(None, at(3), at(13)), Verdict::Remove);
        // A clock behind the row's never removes.
        assert_eq!(verdict(Some(&ended), at(0), at(-60)), Verdict::Wait);
    }
}
