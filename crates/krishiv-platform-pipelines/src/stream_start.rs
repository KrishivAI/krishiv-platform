// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a run that starts is told about the replication slots: which it may use or make, which tables it reads through
//! them, and which it takes out of them.
//!
//! It is worked out under the pipeline's lock and committed before the engine hears of it. A slot that cannot be used
//! fails its streams and not the run, so the other sources go on. Everything here can be done again: a start that the
//! engine refused is worked out anew and gives the same answer.

use std::sync::Arc;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use sqlx::Row as _;
use uuid::Uuid;

use crate::checks::sql_error;
use crate::deploy::refused;
use crate::plan::Planned;
use crate::runs::live_plan;
use crate::seams::Subject;
use crate::slot_plan::{Reads, SLOT_LOST, SLOT_ORPHANED, reads_of, wanted};
use crate::slot_seams::{HeldSlot, ResyncStart, SlotStanding, SlotStart, Slots, StreamStart};
use crate::streams::{
    self, Cause, FAILED, REMOVED, RESYNC_PENDING, RESYNCING, Stream, bring, current, fail, found,
    slot_gone,
};

/// What a run waits for whose slot is dropped before it is made again.
pub(crate) const SLOT_DROPPING: &str = "slot_dropping";

/// What a run does about the slots.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ready {
    /// It starts with these.
    Go(Vec<SlotStart>),
    /// It waits for this. What was written in the transaction is to be committed.
    Wait(&'static str),
}

/// A confirmed request to sync a stream again.
struct Request {
    id: Uuid,
    by: Uuid,
}

fn tag_of(request: Uuid) -> String {
    format!("krishiv_resync_{}", request.simple())
}

/// Whether nothing but a new copy brings `stream` back: changes of it are missing.
fn needs_resync(stream: &Stream) -> bool {
    stream.state == FAILED
        && matches!(
            stream.error_class.as_deref(),
            Some(SLOT_LOST | SLOT_ORPHANED)
        )
}

fn wants_resync(stream: &Stream) -> bool {
    stream.state == RESYNC_PENDING || stream.state == RESYNCING
}

async fn request_of(tx: &mut TenantTx, stream: Uuid) -> Result<Option<Request>, ApiError> {
    sqlx::query(
        "SELECT id, coalesce(confirmed_by, requested_by) AS by FROM resync_requests \
         WHERE stream_id = $1 AND state IN ('confirmed', 'running') FOR UPDATE",
    )
    .bind(stream)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .map(|row| {
        Ok(Request {
            id: row.try_get("id")?,
            by: row.try_get("by")?,
        })
    })
    .transpose()
    .map_err(sql_error)
}

/// Works out and records what the run `run` of `subject` starts with.
///
/// # Errors
/// The store failed, or a slot may not be used after all.
pub(crate) async fn ready(
    slots: Option<&Arc<dyn Slots>>,
    tx: &mut TenantTx,
    subject: &Subject,
    run: Uuid,
) -> Result<Ready, ApiError> {
    let Some(slots) = slots else {
        return Ok(Ready::Go(Vec::new()));
    };
    let (_, planned) = live_plan(tx, subject.pipeline_id).await?;
    let starting = Starting {
        slots: slots.as_ref(),
        subject,
        run,
    };
    starting.ready(tx, &planned).await
}

/// What one connection adds to the start.
enum Part {
    Start(SlotStart),
    Nothing,
    Wait,
}

struct Starting<'a> {
    slots: &'a dyn Slots,
    subject: &'a Subject,
    run: Uuid,
}

impl Starting<'_> {
    async fn ready(&self, tx: &mut TenantTx, planned: &Planned) -> Result<Ready, ApiError> {
        let reads = reads_of(&planned.run, &planned.sources)?;
        if reads.is_empty() {
            return Ok(Ready::Go(Vec::new()));
        }
        let held = self.slots.of_pipeline(tx, self.subject).await?;
        let all = current(tx, self.subject).await?;
        let (mut starts, mut waits) = (Vec::new(), false);
        for (connection, reads) in &reads {
            let slot = held.iter().find(|slot| slot.connection_id == *connection);
            let (removed, live): (Vec<&Stream>, Vec<&Stream>) = all
                .iter()
                .filter(|stream| stream.connection == *connection)
                .partition(|stream| stream.state == REMOVED);
            match self
                .part(tx, (*connection, reads), slot, &live, &removed)
                .await?
            {
                Part::Start(start) => starts.push(start),
                Part::Nothing => {}
                Part::Wait => waits = true,
            }
        }
        Ok(if waits {
            Ready::Wait(SLOT_DROPPING)
        } else {
            Ready::Go(starts)
        })
    }

    async fn part(
        &self,
        tx: &mut TenantTx,
        (connection, reads): (Uuid, &Reads),
        slot: Option<&HeldSlot>,
        live: &[&Stream],
        removed: &[&Stream],
    ) -> Result<Part, ApiError> {
        let asked = live.iter().copied().find(|stream| wants_resync(stream));
        let others = |stream: &&&Stream| !wants_resync(stream);
        match slot.map(|slot| (slot, slot.standing)) {
            Some((slot, SlotStanding::Usable)) => {
                let (id, name) = (slot.id, slot.slot_name.clone());
                let kept = (id, name, slot.publication.clone(), slot.managed);
                self.start(tx, (connection, reads), kept, live, removed)
                    .await
                    .map(Part::Start)
            }
            Some((_, SlotStanding::Orphaned)) => {
                self.fail_all(tx, live.iter(), SLOT_ORPHANED).await?;
                Ok(Part::Nothing)
            }
            Some((slot, standing)) => {
                self.fail_all(tx, live.iter().filter(others), SLOT_LOST)
                    .await?;
                let Some(asked) = asked else {
                    return Ok(Part::Nothing);
                };
                if standing == SlotStanding::Lost {
                    let by = request_of(tx, asked.id)
                        .await?
                        .map_or(self.subject.owner, |request| request.by);
                    self.slots.begin_drop(tx, self.subject, slot.id, by).await?;
                }
                Ok(Part::Wait)
            }
            None => {
                self.fail_all(tx, live.iter().filter(others), SLOT_LOST)
                    .await?;
                // The slot and its publication went as a whole.
                slot_gone(tx, self.subject, connection).await?;
                let Some(asked) = asked else {
                    return Ok(Part::Nothing);
                };
                self.anew(tx, (connection, reads), asked, live).await
            }
        }
    }

    /// Makes the record of a new slot for the streams that a person confirmed to sync again.
    async fn anew(
        &self,
        tx: &mut TenantTx,
        (connection, reads): (Uuid, &Reads),
        asked: &Stream,
        live: &[&Stream],
    ) -> Result<Part, ApiError> {
        let by = request_of(tx, asked.id)
            .await?
            .map_or(self.subject.owner, |request| request.by);
        let made = match wanted(self.slots, tx, self.subject, connection, reads).await {
            Ok(wanted) => self
                .slots
                .reserve(tx, self.subject, &wanted, by)
                .await
                .map(|id| (id, wanted.slot_name, wanted.publication, wanted.managed)),
            Err(e) => Err(e),
        };
        match made {
            Ok(slot) => {
                let asked: Vec<&Stream> = live
                    .iter()
                    .copied()
                    .filter(|stream| wants_resync(stream))
                    .collect();
                self.start(tx, (connection, reads), slot, &asked, &[])
                    .await
                    .map(Part::Start)
            }
            // Another pipeline reads the source by now, for example.
            Err(e) if refused(&e) => {
                let class = e.class().unwrap_or(SLOT_LOST).to_owned();
                let asked = live.iter().filter(|stream| wants_resync(stream));
                self.fail_all(tx, asked, &class).await?;
                Ok(Part::Nothing)
            }
            Err(e) => Err(e),
        }
    }

    async fn fail_all<'s>(
        &self,
        tx: &mut TenantTx,
        which: impl Iterator<Item = &'s &'s Stream> + Send,
        class: &str,
    ) -> Result<(), ApiError> {
        let error = found(class);
        for stream in which {
            fail(tx, self.subject, stream, &error, Cause::run(self.run)).await?;
        }
        Ok(())
    }

    async fn start(
        &self,
        tx: &mut TenantTx,
        (connection, reads): (Uuid, &Reads),
        (slot_id, slot_name, publication, managed): (Uuid, String, String, bool),
        live: &[&Stream],
        removed: &[&Stream],
    ) -> Result<SlotStart, ApiError> {
        let permission = self.slots.starting(tx, self.subject, slot_id).await?;
        let mut streams = Vec::new();
        for stream in live.iter().filter(|stream| !needs_resync(stream)) {
            let resync = if wants_resync(stream) {
                self.resync(tx, stream).await?
            } else {
                None
            };
            streams.push(StreamStart {
                stream_id: stream.id,
                object: stream.object.clone(),
                target: stream.target.clone(),
                resync,
            });
        }
        let leave = removed
            .iter()
            .filter(|stream| !(stream.detached && stream.unpublished))
            .map(|stream| StreamStart {
                stream_id: stream.id,
                object: stream.object.clone(),
                target: stream.target.clone(),
                resync: None,
            })
            .collect();
        Ok(SlotStart {
            slot_id,
            connection_id: connection,
            connection: reads.connection.clone(),
            slot_name,
            publication,
            managed,
            permission,
            streams,
            leave,
        })
    }

    /// Takes the confirmed request of `stream` into this run. A run before it may have done so and ended early: the
    /// engine knows by the request's id what of it is done.
    async fn resync(
        &self,
        tx: &mut TenantTx,
        stream: &Stream,
    ) -> Result<Option<ResyncStart>, ApiError> {
        let Some(request) = request_of(tx, stream.id).await? else {
            // Nobody asks for it any more, so it goes on from where it was.
            let cause = Cause::run(self.run);
            bring(tx, self.subject, stream, streams::PENDING, None, cause).await?;
            return Ok(None);
        };
        let tag = tag_of(request.id);
        sqlx::query(
            "UPDATE resync_requests SET state = 'running', tag_name = $2, update_id = $3, version = version + 1, \
             updated_at = now() WHERE id = $1 AND (state <> 'running' OR update_id IS DISTINCT FROM $3)",
        )
        .bind(request.id)
        .bind(&tag)
        .bind(self.run)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        let cause = Cause::run(self.run);
        bring(tx, self.subject, stream, RESYNCING, None, cause).await?;
        Ok(Some(ResyncStart {
            request_id: request.id,
            tag,
        }))
    }
}
